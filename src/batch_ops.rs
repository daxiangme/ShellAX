//! Multi-Host Batch Runner & Fleet Health-Check Engine.
//!
//! Features:
//! - Built-in read-only operational presets (`LinuxHealthCheck`, `WindowsHealthCheck`,
//!   `DiskUsage`, `ServiceStatus`, `UptimeAndLoad`) plus `CustomCommand`.
//! - Pre-flight risk assessment via [`crate::policy::classify`] flagging `R3/R4/Hard`
//!   and production targets before execution.
//! - Bounded-concurrency async executor (`run_batch_ssh`, default concurrency 8) with
//!   per-host timeout, cooperative cancellation (`Arc<AtomicBool>`), live progress updates
//!   (`flume::Sender<BatchUpdate>`), credential template resolution, and optional WinRM
//!   execution via [`WinOpsClient`] when configured.
//! - Export helpers (`export_results_markdown`, `export_results_csv`) and `failed_targets`
//!   for one-click retry of failed hosts.

use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

use russh::ChannelMsg;
use serde::{Deserialize, Serialize};

use crate::credentials::{
    apply_credentials_to_target, resolve_winrm_target, CredentialTemplate,
};
use crate::ext::sidecar_rpc::WinOpsClient;
use crate::hosts::{self, HostEntry, HostOs, SshOpts};
use crate::hosttools;
use crate::policy::{self, Risk};
use crate::ssh::{self, OutputDecoder, OutputEncoding};

/// Default maximum parallel host executions.
pub const DEFAULT_MAX_CONCURRENCY: usize = 8;
/// Default per-host timeout in seconds.
pub const DEFAULT_PER_HOST_TIMEOUT_SECS: u64 = 30;

/// Built-in fleet operation presets.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum BatchPreset {
    #[default]
    CustomCommand,
    LinuxHealthCheck,
    WindowsHealthCheck,
    DiskUsage,
    ServiceStatus,
    UptimeAndLoad,
}

impl BatchPreset {
    pub const ALL: [BatchPreset; 6] = [
        BatchPreset::CustomCommand,
        BatchPreset::LinuxHealthCheck,
        BatchPreset::WindowsHealthCheck,
        BatchPreset::DiskUsage,
        BatchPreset::ServiceStatus,
        BatchPreset::UptimeAndLoad,
    ];

    pub fn id(self) -> &'static str {
        match self {
            BatchPreset::CustomCommand => "custom",
            BatchPreset::LinuxHealthCheck => "linux_health",
            BatchPreset::WindowsHealthCheck => "windows_health",
            BatchPreset::DiskUsage => "disk_usage",
            BatchPreset::ServiceStatus => "service_status",
            BatchPreset::UptimeAndLoad => "uptime_load",
        }
    }

    pub fn is_read_only(self) -> bool {
        !matches!(self, BatchPreset::CustomCommand)
    }

    /// Resolves the command to run on a host with `os`.
    /// Returns `None` if this preset does not apply to `os` (the host will be marked `Skipped`)
    /// or if `CustomCommand` has an empty command string.
    pub fn command_for_os(self, os: HostOs, custom_cmd: &str) -> Option<String> {
        let is_win = os.is_windows();
        match self {
            BatchPreset::CustomCommand => {
                let c = custom_cmd.trim();
                (!c.is_empty()).then(|| c.to_string())
            }
            BatchPreset::LinuxHealthCheck => {
                if is_win {
                    return None;
                }
                Some(
                    "echo \"=== HOST ===\"; hostname; uname -sr; uptime; echo \"=== MEM ===\"; (free -h 2>/dev/null || vm_stat | head -n 6); echo \"=== DISK ===\"; (df -hP -x tmpfs -x devtmpfs 2>/dev/null || df -hP)"
                        .to_string(),
                )
            }
            BatchPreset::WindowsHealthCheck => {
                if matches!(os, HostOs::Linux | HostOs::Macos) {
                    return None;
                }
                Some(hosttools::powershell_encoded_command(
                    WIN_HEALTH_CHECK_SCRIPT,
                ))
            }
            BatchPreset::DiskUsage => {
                if is_win {
                    Some(hosttools::powershell_encoded_command(WIN_DISK_USAGE_SCRIPT))
                } else {
                    Some("(df -hP -x tmpfs -x devtmpfs 2>/dev/null || df -hP)".to_string())
                }
            }
            BatchPreset::ServiceStatus => {
                if is_win {
                    Some(hosttools::powershell_encoded_command(
                        WIN_SERVICE_STATUS_SCRIPT,
                    ))
                } else {
                    Some(
                        "if command -v systemctl >/dev/null 2>&1; then echo '=== FAILED ==='; systemctl --failed --no-pager --no-legend; echo '=== RUNNING ==='; systemctl list-units --type=service --state=running --no-pager --no-legend | wc -l; else service --status-all 2>&1 | head -n 40; fi"
                            .to_string(),
                    )
                }
            }
            BatchPreset::UptimeAndLoad => {
                if is_win {
                    Some(hosttools::powershell_encoded_command(
                        WIN_UPTIME_LOAD_SCRIPT,
                    ))
                } else {
                    Some("hostname && uptime".to_string())
                }
            }
        }
    }

    /// Raw PowerShell script when running directly over WinRM (`shell = "powershell"`).
    pub fn winrm_powershell_for(self, custom_cmd: &str) -> Option<String> {
        match self {
            BatchPreset::CustomCommand => {
                let c = custom_cmd.trim();
                (!c.is_empty()).then(|| c.to_string())
            }
            BatchPreset::LinuxHealthCheck => None,
            BatchPreset::WindowsHealthCheck => Some(WIN_HEALTH_CHECK_SCRIPT.to_string()),
            BatchPreset::DiskUsage => Some(WIN_DISK_USAGE_SCRIPT.to_string()),
            BatchPreset::ServiceStatus => Some(WIN_SERVICE_STATUS_SCRIPT.to_string()),
            BatchPreset::UptimeAndLoad => Some(WIN_UPTIME_LOAD_SCRIPT.to_string()),
        }
    }
}

const WIN_HEALTH_CHECK_SCRIPT: &str = r#"$os=Get-CimInstance Win32_OperatingSystem;$cpu=(Get-CimInstance Win32_Processor|Measure-Object -Property LoadPercentage -Average).Average;$up=((Get-Date)-$os.LastBootUpTime);Write-Output ("Host: {0} | OS: {1}" -f $env:COMPUTERNAME,$os.Caption);Write-Output ("Uptime: {0}d {1}h {2}m | CPU: {3}%" -f $up.Days,$up.Hours,$up.Minutes,[int]$cpu);$used=[math]::Round(($os.TotalVisibleMemorySize-$os.FreePhysicalMemory)/1MB,2);$tot=[math]::Round($os.TotalVisibleMemorySize/1MB,2);Write-Output ("RAM: {0}/{1} GB" -f $used,$tot);Get-CimInstance Win32_LogicalDisk -Filter 'DriveType=3'|ForEach-Object{$t=[math]::Round($_.Size/1GB,1);$f=[math]::Round($_.FreeSpace/1GB,1);$p=if($_.Size -gt 0){[int][math]::Round((($_.Size-$_.FreeSpace)*100)/$_.Size)}else{0};Write-Output ("Disk {0} {1}% used ({2} GB free / {3} GB)" -f $_.DeviceID,$p,$f,$t)};$stopped=@(Get-CimInstance Win32_Service -Filter "StartMode='Auto' AND State!='Running'" -ErrorAction SilentlyContinue);Write-Output ("Auto Services Stopped: {0}" -f $stopped.Count)"#;

const WIN_DISK_USAGE_SCRIPT: &str = r#"Get-CimInstance Win32_LogicalDisk -Filter 'DriveType=3'|ForEach-Object{$t=[math]::Round($_.Size/1GB,1);$f=[math]::Round($_.FreeSpace/1GB,1);$u=[math]::Round(($_.Size-$_.FreeSpace)/1GB,1);$p=if($_.Size -gt 0){[int][math]::Round((($_.Size-$_.FreeSpace)*100)/$_.Size)}else{0};Write-Output ("{0,-4} {1,6} GB used / {2,6} GB total ({3}% used, {4} GB free)" -f $_.DeviceID,$u,$t,$p,$f)}"#;

const WIN_SERVICE_STATUS_SCRIPT: &str = r#"$running=@(Get-Service|Where-Object{$_.Status -eq 'Running'}).Count;$stoppedAuto=@(Get-CimInstance Win32_Service -Filter "StartMode='Auto' AND State!='Running'" -ErrorAction SilentlyContinue);Write-Output ("Running services: {0}" -f $running);Write-Output ("Stopped automatic services: {0}" -f $stoppedAuto.Count);$stoppedAuto|Select-Object -First 20|ForEach-Object{Write-Output ("  [STOPPED] {0} ({1})" -f $_.Name,$_.DisplayName)}"#;

const WIN_UPTIME_LOAD_SCRIPT: &str = r#"$os=Get-CimInstance Win32_OperatingSystem;$cpu=(Get-CimInstance Win32_Processor|Measure-Object -Property LoadPercentage -Average).Average;$up=((Get-Date)-$os.LastBootUpTime);Write-Output ("{0} | up {1}d {2}h {3}m | CPU {4}%" -f $env:COMPUTERNAME,$up.Days,$up.Hours,$up.Minutes,[int]$cpu)"#;

/// Target host for a batch run.
#[derive(Debug, Clone, PartialEq)]
pub struct BatchTarget {
    pub host_name: String,
    pub host_addr: String,
    pub os: HostOs,
    pub entry: HostEntry,
}

impl BatchTarget {
    pub fn from_entry(entry: HostEntry) -> Self {
        Self {
            host_name: entry.name.clone(),
            host_addr: entry.host.clone(),
            os: entry.effective_os(),
            entry,
        }
    }
}

/// Execution status of one host within a batch run.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum BatchHostStatus {
    Pending,
    Running,
    Ok,
    Failed,
    Skipped,
}

impl BatchHostStatus {
    pub fn as_str(self) -> &'static str {
        match self {
            BatchHostStatus::Pending => "pending",
            BatchHostStatus::Running => "running",
            BatchHostStatus::Ok => "ok",
            BatchHostStatus::Failed => "failed",
            BatchHostStatus::Skipped => "skipped",
        }
    }
}

/// Per-host output and timing from a batch execution.
#[derive(Debug, Clone, PartialEq)]
pub struct BatchHostResult {
    pub target: BatchTarget,
    pub status: BatchHostStatus,
    pub exit_code: Option<i32>,
    pub stdout: String,
    pub stderr: String,
    pub duration_ms: u64,
    pub error: Option<String>,
}

/// Aggregated report for a completed batch run.
#[derive(Debug, Clone, PartialEq)]
pub struct BatchReport {
    pub preset: BatchPreset,
    pub command: String,
    pub started_at: i64,
    pub finished_at: i64,
    pub results: Vec<BatchHostResult>,
}

impl BatchReport {
    pub fn total(&self) -> usize {
        self.results.len()
    }

    pub fn ok_count(&self) -> usize {
        self.results
            .iter()
            .filter(|r| r.status == BatchHostStatus::Ok)
            .count()
    }

    pub fn failed_count(&self) -> usize {
        self.results
            .iter()
            .filter(|r| r.status == BatchHostStatus::Failed)
            .count()
    }

    pub fn skipped_count(&self) -> usize {
        self.results
            .iter()
            .filter(|r| r.status == BatchHostStatus::Skipped)
            .count()
    }
}

/// Live progress messages emitted during [`run_batch_ssh`].
#[derive(Debug, Clone)]
pub enum BatchUpdate {
    HostStarted {
        index: usize,
        host_name: String,
    },
    HostFinished {
        index: usize,
        result: BatchHostResult,
    },
    Completed(BatchReport),
}

/// Pre-flight risk assessment returned by [`assess_batch_risk`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BatchRiskAssessment {
    pub risk: Risk,
    pub requires_confirmation: bool,
    pub has_production_hosts: bool,
    pub production_hosts: Vec<String>,
    pub blocked: bool,
    pub reason: String,
}

/// Classifies the command risk via [`policy::classify`] and inspects whether any selected
/// target is tagged as production so UI can block `Hard` commands or require confirmation
/// on `R3/R4` or production hosts.
pub fn assess_batch_risk(
    preset: BatchPreset,
    command: &str,
    targets: &[BatchTarget],
) -> BatchRiskAssessment {
    let risk = match preset {
        BatchPreset::CustomCommand => policy::classify(command),
        _ => {
            // Built-in presets are strictly read-only inspection scripts.
            // Still pass through policy::classify for any custom/compound sanity check,
            // capping read-only built-in telemetry presets below R3 unless Hard.
            let mut max_risk = Risk::R0;
            for os in [HostOs::Linux, HostOs::Windows] {
                if let Some(cmd) = preset.command_for_os(os, command) {
                    let r = policy::classify(&cmd);
                    if r == Risk::Hard {
                        max_risk = Risk::Hard;
                    } else if r <= Risk::R1 {
                        max_risk = max_risk.max(r);
                    }
                }
            }
            max_risk
        }
    };

    let production_hosts: Vec<String> = targets
        .iter()
        .filter(|t| t.entry.production)
        .map(|t| t.host_name.clone())
        .collect();
    let has_production_hosts = !production_hosts.is_empty();
    let blocked = risk == Risk::Hard;
    let requires_confirmation =
        blocked || risk >= Risk::R3 || (has_production_hosts && (risk >= Risk::R1 || preset == BatchPreset::CustomCommand));

    let reason = if blocked {
        format!(
            "Command classified as {} (hard-blocked destructive operation)",
            risk.label()
        )
    } else if risk >= Risk::R3 && has_production_hosts {
        format!(
            "High-risk command ({}) targeting {} production host(s): {}",
            risk.label(),
            production_hosts.len(),
            production_hosts.join(", ")
        )
    } else if risk >= Risk::R3 {
        format!(
            "High-risk command ({}) requires explicit confirmation before batch execution",
            risk.label()
        )
    } else if has_production_hosts && requires_confirmation {
        format!(
            "Targets {} production host(s) ({}); confirmation required ({})",
            production_hosts.len(),
            production_hosts.join(", "),
            risk.label()
        )
    } else {
        format!("Risk level {}", risk.label())
    };

    BatchRiskAssessment {
        risk,
        requires_confirmation,
        has_production_hosts,
        production_hosts,
        blocked,
        reason,
    }
}

/// Execution configuration for [`run_batch_ssh`].
#[derive(Clone)]
pub struct BatchRunOptions {
    pub preset: BatchPreset,
    pub command: String,
    pub max_concurrency: usize,
    pub per_host_timeout: Duration,
    pub known_hosts: PathBuf,
    pub all_hosts: Vec<HostEntry>,
    pub ssh_opts: SshOpts,
    pub credentials: Vec<CredentialTemplate>,
    /// When true and a host has `winrm_port` configured AND the `win-ops` sidecar is installed,
    /// executes via WinRM instead of SSH.
    pub use_winrm_when_configured: bool,
}

impl Default for BatchRunOptions {
    fn default() -> Self {
        Self {
            preset: BatchPreset::CustomCommand,
            command: String::new(),
            max_concurrency: DEFAULT_MAX_CONCURRENCY,
            per_host_timeout: Duration::from_secs(DEFAULT_PER_HOST_TIMEOUT_SECS),
            known_hosts: PathBuf::new(),
            all_hosts: Vec::new(),
            ssh_opts: SshOpts::default(),
            credentials: Vec::new(),
            use_winrm_when_configured: false,
        }
    }
}

/// Executes a command or preset concurrently across `targets` with bounded concurrency,
/// per-host timeout, cooperative cancellation, and live progress updates.
pub async fn run_batch_ssh(
    targets: Vec<BatchTarget>,
    opts: BatchRunOptions,
    prompts: ssh::Prompts,
    cancel: Arc<AtomicBool>,
    progress_tx: Option<flume::Sender<BatchUpdate>>,
) -> BatchReport {
    let started_at = chrono::Utc::now().timestamp();
    let concurrency = opts.max_concurrency.clamp(1, 32);
    let sem = Arc::new(tokio::sync::Semaphore::new(concurrency));
    let opts = Arc::new(opts);

    // Optional shared WinOpsClient when any target wants WinRM.
    let wants_winrm = opts.use_winrm_when_configured
        && targets.iter().any(|t| t.entry.winrm_port.is_some());
    let winops_client: Option<Arc<WinOpsClient>> = if wants_winrm {
        tokio::task::spawn_blocking(WinOpsClient::spawn)
            .await
            .ok()
            .and_then(|r| r.ok())
            .map(Arc::new)
    } else {
        None
    };

    let mut handles = Vec::with_capacity(targets.len());
    for (index, target) in targets.into_iter().enumerate() {
        let sem = sem.clone();
        let opts = opts.clone();
        let prompts = prompts.clone();
        let cancel = cancel.clone();
        let tx = progress_tx.clone();
        let winops = winops_client.clone();

        handles.push(tokio::spawn(async move {
            if cancel.load(Ordering::Relaxed) {
                let res = BatchHostResult {
                    target,
                    status: BatchHostStatus::Skipped,
                    exit_code: None,
                    stdout: String::new(),
                    stderr: String::new(),
                    duration_ms: 0,
                    error: Some("cancelled".into()),
                };
                if let Some(t) = &tx {
                    let _ = t.send(BatchUpdate::HostFinished {
                        index,
                        result: res.clone(),
                    });
                }
                return (index, res);
            }

            let Ok(_permit) = sem.acquire_owned().await else {
                let res = BatchHostResult {
                    target,
                    status: BatchHostStatus::Skipped,
                    exit_code: None,
                    stdout: String::new(),
                    stderr: String::new(),
                    duration_ms: 0,
                    error: Some("cancelled".into()),
                };
                return (index, res);
            };

            if cancel.load(Ordering::Relaxed) {
                let res = BatchHostResult {
                    target,
                    status: BatchHostStatus::Skipped,
                    exit_code: None,
                    stdout: String::new(),
                    stderr: String::new(),
                    duration_ms: 0,
                    error: Some("cancelled".into()),
                };
                if let Some(t) = &tx {
                    let _ = t.send(BatchUpdate::HostFinished {
                        index,
                        result: res.clone(),
                    });
                }
                return (index, res);
            }

            if let Some(t) = &tx {
                let _ = t.send(BatchUpdate::HostStarted {
                    index,
                    host_name: target.host_name.clone(),
                });
            }

            let res = execute_one_host(target, &opts, &prompts, &cancel, winops).await;
            if let Some(t) = &tx {
                let _ = t.send(BatchUpdate::HostFinished {
                    index,
                    result: res.clone(),
                });
            }
            (index, res)
        }));
    }

    let mut indexed: Vec<(usize, BatchHostResult)> = Vec::with_capacity(handles.len());
    for h in handles {
        if let Ok(item) = h.await {
            indexed.push(item);
        }
    }
    if let Some(client) = winops_client {
        let _ = tokio::task::spawn_blocking(move || {
            let _ = client.shutdown();
            drop(client);
        })
        .await;
    }
    indexed.sort_by_key(|(idx, _)| *idx);
    let results: Vec<BatchHostResult> = indexed.into_iter().map(|(_, r)| r).collect();

    let finished_at = chrono::Utc::now().timestamp();
    let report = BatchReport {
        preset: opts.preset,
        command: opts.command.clone(),
        started_at,
        finished_at,
        results,
    };
    if let Some(tx) = &progress_tx {
        let _ = tx.send(BatchUpdate::Completed(report.clone()));
    }
    report
}

/// Maximum bytes captured per stream (`stdout` / `stderr`) for a single host in a batch run.
pub const MAX_BATCH_OUTPUT_BYTES: usize = 2 * 1024 * 1024;
const BATCH_TRUNCATED_MARKER: &str = "\n[output truncated: exceeded 2 MB limit]\n";

fn truncate_batch_string(mut s: String, limit: usize) -> String {
    if s.len() <= limit {
        return s;
    }
    let mut end = limit;
    while end > 0 && !s.is_char_boundary(end) {
        end -= 1;
    }
    s.truncate(end);
    s.push_str(BATCH_TRUNCATED_MARKER);
    s
}

async fn wait_for_cancel(cancel: &AtomicBool) {
    while !cancel.load(Ordering::Relaxed) {
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
}

async fn execute_one_host(
    target: BatchTarget,
    opts: &BatchRunOptions,
    prompts: &ssh::Prompts,
    cancel: &AtomicBool,
    winops: Option<Arc<WinOpsClient>>,
) -> BatchHostResult {
    let t0 = Instant::now();

    // Optional WinRM path when configured and sidecar is available.
    if opts.use_winrm_when_configured && target.entry.winrm_port.is_some() {
        if let Some(client) = winops {
            let Some(ps_cmd) = opts.preset.winrm_powershell_for(&opts.command) else {
                return BatchHostResult {
                    target,
                    status: BatchHostStatus::Skipped,
                    exit_code: None,
                    stdout: String::new(),
                    stderr: String::new(),
                    duration_ms: 0,
                    error: Some("preset not applicable to Windows host".into()),
                };
            };
            let entry = target.entry.clone();
            let creds = opts.credentials.clone();
            let timeout_secs = opts.per_host_timeout.as_secs().max(5);
            let cancel_client = client.clone();
            let mut join = tokio::task::spawn_blocking(move || {
                let winrm_target = resolve_winrm_target(&entry, &creds, ssh::SECRETS.get());
                client.winrm_exec(&winrm_target, &ps_cmd, "powershell", timeout_secs)
            });
            let res = tokio::select! {
                r = &mut join => Some(r),
                () = wait_for_cancel(cancel) => {
                    let _ = tokio::task::spawn_blocking(move || {
                        let _ = cancel_client.shutdown();
                    });
                    None
                }
            };
            let dur = t0.elapsed().as_millis() as u64;
            let Some(res) = res else {
                return BatchHostResult {
                    target,
                    status: BatchHostStatus::Skipped,
                    exit_code: None,
                    stdout: String::new(),
                    stderr: String::new(),
                    duration_ms: dur,
                    error: Some("cancelled".into()),
                };
            };
            return match res {
                Ok(Ok(exec)) => {
                    let ok = exec.exit_code == 0;
                    BatchHostResult {
                        target,
                        status: if ok {
                            BatchHostStatus::Ok
                        } else {
                            BatchHostStatus::Failed
                        },
                        exit_code: Some(exec.exit_code),
                        stdout: truncate_batch_string(exec.stdout, MAX_BATCH_OUTPUT_BYTES),
                        stderr: truncate_batch_string(exec.stderr, MAX_BATCH_OUTPUT_BYTES),
                        duration_ms: exec.duration_ms.max(dur),
                        error: (!ok).then(|| format!("exit code {}", exec.exit_code)),
                    }
                }
                Ok(Err(e)) => BatchHostResult {
                    target,
                    status: BatchHostStatus::Failed,
                    exit_code: None,
                    stdout: String::new(),
                    stderr: String::new(),
                    duration_ms: dur,
                    error: Some(e),
                },
                Err(e) => BatchHostResult {
                    target,
                    status: BatchHostStatus::Failed,
                    exit_code: None,
                    stdout: String::new(),
                    stderr: String::new(),
                    duration_ms: dur,
                    error: Some(format!("WinRM task failed: {e}")),
                },
            };
        }
    }

    // Pre-check OS applicability when OS is explicitly known.
    if target.os != HostOs::Auto && opts.preset.command_for_os(target.os, &opts.command).is_none() {
        let os_name = target.os.as_str();
        return BatchHostResult {
            target,
            status: BatchHostStatus::Skipped,
            exit_code: None,
            stdout: String::new(),
            stderr: String::new(),
            duration_ms: 0,
            error: Some(format!(
                "preset '{}' not applicable to {os_name}",
                opts.preset.id()
            )),
        };
    }

    let ssh_target = hosts::resolve(
        &target.entry,
        &opts.known_hosts,
        &opts.all_hosts,
        &opts.ssh_opts,
    );
    let entry = target.entry.clone();
    let creds = opts.credentials.clone();
    let ssh_target = tokio::task::spawn_blocking(move || {
        let mut ssh_target = ssh_target;
        apply_credentials_to_target(&entry, &mut ssh_target, &creds, ssh::SECRETS.get());
        ssh_target
    })
    .await
    .unwrap_or_else(|_| {
        hosts::resolve(
            &target.entry,
            &opts.known_hosts,
            &opts.all_hosts,
            &opts.ssh_opts,
        )
    });

    let timeout = opts.per_host_timeout.max(Duration::from_secs(1));
    let conn = match tokio::time::timeout(timeout, ssh::connect_shared(&ssh_target, prompts)).await
    {
        Ok(Ok((c, _))) => c,
        Ok(Err(e)) => {
            return BatchHostResult {
                target,
                status: BatchHostStatus::Failed,
                exit_code: None,
                stdout: String::new(),
                stderr: String::new(),
                duration_ms: t0.elapsed().as_millis() as u64,
                error: Some(format!("{e:#}")),
            };
        }
        Err(_) => {
            return BatchHostResult {
                target,
                status: BatchHostStatus::Failed,
                exit_code: None,
                stdout: String::new(),
                stderr: String::new(),
                duration_ms: t0.elapsed().as_millis() as u64,
                error: Some(format!("connection timed out after {}s", timeout.as_secs())),
            };
        }
    };

    if cancel.load(Ordering::Relaxed) {
        return BatchHostResult {
            target,
            status: BatchHostStatus::Skipped,
            exit_code: None,
            stdout: String::new(),
            stderr: String::new(),
            duration_ms: t0.elapsed().as_millis() as u64,
            error: Some("cancelled".into()),
        };
    }

    // Resolve effective OS when host OS is Auto.
    let effective_os = if target.os == HostOs::Auto {
        if conn.is_windows().await {
            HostOs::Windows
        } else {
            HostOs::Linux
        }
    } else {
        target.os
    };

    let Some(cmd) = opts.preset.command_for_os(effective_os, &opts.command) else {
        return BatchHostResult {
            target,
            status: BatchHostStatus::Skipped,
            exit_code: None,
            stdout: String::new(),
            stderr: String::new(),
            duration_ms: t0.elapsed().as_millis() as u64,
            error: Some(format!(
                "preset '{}' not applicable to {}",
                opts.preset.id(),
                effective_os.as_str()
            )),
        };
    };

    let encoding = OutputEncoding::from_target(&ssh_target);
    let remaining = timeout
        .checked_sub(t0.elapsed())
        .unwrap_or(Duration::from_secs(1))
        .max(Duration::from_secs(1));

    match exec_ssh_split(&conn, &cmd, remaining, encoding, cancel).await {
        Ok((exit_code, stdout, stderr)) => {
            let ok = exit_code.unwrap_or(0) == 0;
            BatchHostResult {
                target,
                status: if ok {
                    BatchHostStatus::Ok
                } else {
                    BatchHostStatus::Failed
                },
                exit_code,
                stdout,
                stderr,
                duration_ms: t0.elapsed().as_millis() as u64,
                error: (!ok).then(|| format!("exit code {}", exit_code.unwrap_or(-1))),
            }
        }
        Err((err_msg, stdout, stderr, cancelled)) => BatchHostResult {
            target,
            status: if cancelled {
                BatchHostStatus::Skipped
            } else {
                BatchHostStatus::Failed
            },
            exit_code: None,
            stdout,
            stderr,
            duration_ms: t0.elapsed().as_millis() as u64,
            error: Some(err_msg),
        },
    }
}

async fn exec_ssh_split(
    conn: &ssh::Conn,
    cmd: &str,
    timeout: Duration,
    encoding: OutputEncoding,
    cancel: &AtomicBool,
) -> Result<(Option<i32>, String, String), (String, String, String, bool)> {
    let mut ch = conn
        .handle
        .channel_open_session()
        .await
        .map_err(|e| (format!("open SSH channel failed: {e}"), String::new(), String::new(), false))?;
    ch.exec(true, cmd)
        .await
        .map_err(|e| (format!("SSH exec failed: {e}"), String::new(), String::new(), false))?;

    let mut out_dec = OutputDecoder::new(encoding);
    let mut err_dec = OutputDecoder::new(encoding);
    let mut stdout_bytes = Vec::new();
    let mut stderr_bytes = Vec::new();
    let mut stdout_truncated = false;
    let mut stderr_truncated = false;
    let mut exit_code: Option<i32> = None;

    let finalize_buf = |bytes: &[u8], truncated: bool| -> String {
        let mut s = String::from_utf8_lossy(bytes).into_owned();
        if truncated {
            s.push_str(BATCH_TRUNCATED_MARKER);
        }
        s
    };

    let deadline = tokio::time::Instant::now() + timeout;
    loop {
        if cancel.load(Ordering::Relaxed) {
            let _ = ch.close().await;
            return Err((
                "cancelled".into(),
                finalize_buf(&stdout_bytes, stdout_truncated),
                finalize_buf(&stderr_bytes, stderr_truncated),
                true,
            ));
        }
        let now = tokio::time::Instant::now();
        if now >= deadline {
            let _ = ch.close().await;
            return Err((
                format!("command timed out after {}s", timeout.as_secs()),
                finalize_buf(&stdout_bytes, stdout_truncated),
                finalize_buf(&stderr_bytes, stderr_truncated),
                false,
            ));
        }
        let step_wait = (deadline - now).min(Duration::from_millis(200));
        match tokio::time::timeout(step_wait, ch.wait()).await {
            Ok(Some(ChannelMsg::Data { data })) => {
                let decoded = out_dec.push(&data);
                ssh::append_capped_bytes(
                    &mut stdout_bytes,
                    &decoded,
                    MAX_BATCH_OUTPUT_BYTES,
                    &mut stdout_truncated,
                );
            }
            Ok(Some(ChannelMsg::ExtendedData { data, .. })) => {
                let decoded = err_dec.push(&data);
                ssh::append_capped_bytes(
                    &mut stderr_bytes,
                    &decoded,
                    MAX_BATCH_OUTPUT_BYTES,
                    &mut stderr_truncated,
                );
            }
            Ok(Some(ChannelMsg::ExitStatus { exit_status })) => {
                exit_code = Some(exit_status as i32);
            }
            Ok(Some(ChannelMsg::Close)) | Ok(None) => break,
            Ok(Some(_)) => {}
            Err(_) => {
                // Step poll tick to re-check cancellation & overall deadline.
            }
        }
    }

    let rem_out = out_dec.flush();
    if !rem_out.is_empty() {
        ssh::append_capped_bytes(
            &mut stdout_bytes,
            &rem_out,
            MAX_BATCH_OUTPUT_BYTES,
            &mut stdout_truncated,
        );
    }
    let rem_err = err_dec.flush();
    if !rem_err.is_empty() {
        ssh::append_capped_bytes(
            &mut stderr_bytes,
            &rem_err,
            MAX_BATCH_OUTPUT_BYTES,
            &mut stderr_truncated,
        );
    }

    Ok((
        exit_code,
        finalize_buf(&stdout_bytes, stdout_truncated),
        finalize_buf(&stderr_bytes, stderr_truncated),
    ))
}

/// Returns cloned [`HostEntry`] items for every failed target in `report` (for 1-click retry).
pub fn failed_targets(report: &BatchReport) -> Vec<HostEntry> {
    report
        .results
        .iter()
        .filter(|r| r.status == BatchHostStatus::Failed)
        .map(|r| r.target.entry.clone())
        .collect()
}

fn escape_md_cell(s: &str) -> String {
    s.replace('|', "\\|").replace(['\r', '\n'], " ")
}

fn fenced_block(body: &str) -> String {
    let fence = if body.contains("```") { "~~~~" } else { "```" };
    let trimmed = body.trim_end_matches('\n');
    format!("{fence}\n{trimmed}\n{fence}\n")
}

/// Exports a [`BatchReport`] as a clean Markdown report (summary table + per-host output blocks).
pub fn export_results_markdown(report: &BatchReport) -> String {
    let mut out = String::new();
    out.push_str("# Batch Execution Report\n\n");
    out.push_str(&format!("- **Preset**: `{}`\n", report.preset.id()));
    if !report.command.trim().is_empty() {
        out.push_str(&format!(
            "- **Command**: `{}`\n",
            report.command.replace('`', "'").replace(['\r', '\n'], " ")
        ));
    }
    out.push_str(&format!(
        "- **Summary**: {} total · {} ok · {} failed · {} skipped\n\n",
        report.total(),
        report.ok_count(),
        report.failed_count(),
        report.skipped_count()
    ));

    out.push_str("| Host | Address | OS | Status | Exit | Duration (ms) | Error |\n");
    out.push_str("| --- | --- | --- | --- | --- | ---: | --- |\n");
    for r in &report.results {
        let exit_str = r
            .exit_code
            .map(|c| c.to_string())
            .unwrap_or_else(|| "-".to_string());
        let err_str = r.error.as_deref().unwrap_or("");
        out.push_str(&format!(
            "| {} | {} | {} | {} | {} | {} | {} |\n",
            escape_md_cell(&r.target.host_name),
            escape_md_cell(&r.target.host_addr),
            r.target.os.as_str(),
            r.status.as_str(),
            exit_str,
            r.duration_ms,
            escape_md_cell(err_str),
        ));
    }

    for r in &report.results {
        out.push_str(&format!(
            "\n## {} ({}) — {}\n\n",
            r.target.host_name,
            r.target.host_addr,
            r.status.as_str()
        ));
        if let Some(err) = r.error.as_deref().filter(|s| !s.is_empty()) {
            out.push_str(&format!("**Error**: `{}`\n\n", err.replace('`', "'")));
        }
        if !r.stdout.trim().is_empty() {
            out.push_str("**stdout**\n\n");
            out.push_str(&fenced_block(&r.stdout));
        }
        if !r.stderr.trim().is_empty() {
            out.push_str("\n**stderr**\n\n");
            out.push_str(&fenced_block(&r.stderr));
        }
    }
    out
}

/// RFC 4180 CSV field escaping.
pub fn escape_csv_field(field: &str) -> String {
    if field.contains([',', '"', '\n', '\r']) {
        format!("\"{}\"", field.replace('"', "\"\""))
    } else {
        field.to_string()
    }
}

/// Exports a [`BatchReport`] as RFC 4180 CSV with proper escaping.
pub fn export_results_csv(report: &BatchReport) -> String {
    let mut out = String::from(
        "host_name,host_addr,os,status,exit_code,duration_ms,stdout,stderr,error\n",
    );
    for r in &report.results {
        let exit_str = r.exit_code.map(|c| c.to_string()).unwrap_or_default();
        let err_str = r.error.as_deref().unwrap_or("");
        let row = [
            escape_csv_field(&r.target.host_name),
            escape_csv_field(&r.target.host_addr),
            escape_csv_field(r.target.os.as_str()),
            escape_csv_field(r.status.as_str()),
            escape_csv_field(&exit_str),
            r.duration_ms.to_string(),
            escape_csv_field(&r.stdout),
            escape_csv_field(&r.stderr),
            escape_csv_field(err_str),
        ];
        out.push_str(&row.join(","));
        out.push('\n');
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample_target(name: &str, addr: &str, os: HostOs, prod: bool) -> BatchTarget {
        BatchTarget::from_entry(HostEntry {
            name: name.into(),
            host: addr.into(),
            os: Some(os),
            production: prod,
            ..Default::default()
        })
    }

    #[test]
    fn batch_presets_generate_os_appropriate_commands() {
        assert!(BatchPreset::CustomCommand
            .command_for_os(HostOs::Linux, "   ")
            .is_none());
        assert_eq!(
            BatchPreset::CustomCommand
                .command_for_os(HostOs::Linux, "uname -a")
                .as_deref(),
            Some("uname -a")
        );

        // OS-specific health checks skip mismatched OS
        assert!(BatchPreset::LinuxHealthCheck
            .command_for_os(HostOs::Linux, "")
            .is_some());
        assert!(BatchPreset::LinuxHealthCheck
            .command_for_os(HostOs::Windows, "")
            .is_none());
        assert!(BatchPreset::WindowsHealthCheck
            .command_for_os(HostOs::Windows, "")
            .is_some_and(|c| c.contains("-EncodedCommand")));
        assert!(BatchPreset::WindowsHealthCheck
            .command_for_os(HostOs::Linux, "")
            .is_none());

        // Cross-OS presets produce POSIX or PowerShell commands respectively
        for preset in [
            BatchPreset::DiskUsage,
            BatchPreset::ServiceStatus,
            BatchPreset::UptimeAndLoad,
        ] {
            let lin = preset.command_for_os(HostOs::Linux, "").unwrap();
            let win = preset.command_for_os(HostOs::Windows, "").unwrap();
            assert!(!lin.is_empty());
            assert!(win.starts_with("powershell.exe "));
            assert!(preset.winrm_powershell_for("").is_some());
        }
    }

    #[test]
    fn batch_risk_classification_flags_dangerous_and_production_hosts() {
        let dev_targets = vec![sample_target("dev-1", "10.0.0.1", HostOs::Linux, false)];
        let prod_targets = vec![
            sample_target("dev-1", "10.0.0.1", HostOs::Linux, false),
            sample_target("prod-web", "10.0.1.5", HostOs::Linux, true),
        ];

        // Read-only custom command on non-prod -> R0, no confirmation
        let r0 = assess_batch_risk(BatchPreset::CustomCommand, "ls -la /var/log", &dev_targets);
        assert_eq!(r0.risk, Risk::R0);
        assert!(!r0.blocked);
        assert!(!r0.requires_confirmation);
        assert!(!r0.has_production_hosts);

        // Read-only preset on prod -> R0, no confirmation needed for safe built-in telemetry
        let r_preset = assess_batch_risk(BatchPreset::UptimeAndLoad, "", &prod_targets);
        assert_eq!(r_preset.risk, Risk::R0);
        assert!(r_preset.has_production_hosts);
        assert!(!r_preset.blocked);
        assert!(!r_preset.requires_confirmation);

        // Custom command on production host -> requires confirmation
        let r_prod = assess_batch_risk(BatchPreset::CustomCommand, "uptime", &prod_targets);
        assert!(r_prod.has_production_hosts);
        assert_eq!(r_prod.production_hosts, vec!["prod-web"]);
        assert!(r_prod.requires_confirmation);
        assert!(!r_prod.blocked);

        // Destructive R3/R4 command -> requires confirmation even on dev hosts
        let r_high = assess_batch_risk(
            BatchPreset::CustomCommand,
            "rm -rf /var/tmp/cache",
            &dev_targets,
        );
        assert!(r_high.risk >= Risk::R3);
        assert!(r_high.requires_confirmation);
        assert!(!r_high.blocked);

        // Hard-blocked command -> blocked == true
        let r_hard = assess_batch_risk(BatchPreset::CustomCommand, "rm -rf /", &dev_targets);
        assert_eq!(r_hard.risk, Risk::Hard);
        assert!(r_hard.blocked);
        assert!(r_hard.requires_confirmation);
    }

    #[test]
    fn export_markdown_csv_and_failed_targets_filtering() {
        let t_ok = sample_target("web-01", "10.0.0.11", HostOs::Linux, false);
        let t_fail = sample_target("win-01", "10.0.0.21", HostOs::Windows, true);
        let t_skip = sample_target("win-02", "10.0.0.22", HostOs::Windows, false);

        let report = BatchReport {
            preset: BatchPreset::DiskUsage,
            command: "df -hP".into(),
            started_at: 1700000000,
            finished_at: 1700000002,
            results: vec![
                BatchHostResult {
                    target: t_ok.clone(),
                    status: BatchHostStatus::Ok,
                    exit_code: Some(0),
                    stdout: "Filesystem,Size\n/dev/sda1, \"50G\"\n".into(),
                    stderr: String::new(),
                    duration_ms: 145,
                    error: None,
                },
                BatchHostResult {
                    target: t_fail.clone(),
                    status: BatchHostStatus::Failed,
                    exit_code: Some(1),
                    stdout: "partial ```code``` line".into(),
                    stderr: "Access denied, \"Admin\" required".into(),
                    duration_ms: 310,
                    error: Some("exit code 1".into()),
                },
                BatchHostResult {
                    target: t_skip.clone(),
                    status: BatchHostStatus::Skipped,
                    exit_code: None,
                    stdout: String::new(),
                    stderr: String::new(),
                    duration_ms: 0,
                    error: Some("cancelled".into()),
                },
            ],
        };

        assert_eq!(report.total(), 3);
        assert_eq!(report.ok_count(), 1);
        assert_eq!(report.failed_count(), 1);
        assert_eq!(report.skipped_count(), 1);

        // 1-click retry-failed returns only failed HostEntry items
        let retry = failed_targets(&report);
        assert_eq!(retry.len(), 1);
        assert_eq!(retry[0].name, "win-01");
        assert_eq!(retry[0].host, "10.0.0.21");

        // Markdown export includes summary, table, and safe fence escaping for triple backticks
        let md = export_results_markdown(&report);
        assert!(md.contains("3 total · 1 ok · 1 failed · 1 skipped"));
        assert!(md.contains("| web-01 | 10.0.0.11 | linux | ok | 0 | 145 |  |"));
        assert!(md.contains("| win-01 | 10.0.0.21 | windows | failed | 1 | 310 | exit code 1 |"));
        assert!(md.contains("~~~~\npartial ```code``` line\n~~~~"));

        // CSV export properly quotes commas, embedded quotes, and newlines
        let csv = export_results_csv(&report);
        assert!(csv.starts_with(
            "host_name,host_addr,os,status,exit_code,duration_ms,stdout,stderr,error\n"
        ));
        assert!(csv.contains("\"Filesystem,Size\n/dev/sda1, \"\"50G\"\"\n\""));
        assert!(csv.contains("\"Access denied, \"\"Admin\"\" required\""));
        assert_eq!(escape_csv_field("plain"), "plain");
        assert_eq!(escape_csv_field("a,b"), "\"a,b\"");
        assert_eq!(escape_csv_field("a\"b"), "\"a\"\"b\"");
    }

    #[tokio::test]
    async fn run_batch_ssh_handles_cancellation_and_os_skips() {
        let targets = vec![
            sample_target("win-1", "127.0.0.1", HostOs::Windows, false),
            sample_target("lin-1", "127.0.0.1", HostOs::Linux, false),
        ];
        let cancel = Arc::new(AtomicBool::new(true));
        let (tx, rx) = flume::unbounded();
        let report = run_batch_ssh(
            targets,
            BatchRunOptions {
                preset: BatchPreset::LinuxHealthCheck,
                ..Default::default()
            },
            ssh::Prompts::reject_all(),
            cancel,
            Some(tx),
        )
        .await;

        assert_eq!(report.total(), 2);
        assert_eq!(report.skipped_count(), 2);
        assert!(report
            .results
            .iter()
            .all(|r| r.status == BatchHostStatus::Skipped));

        let updates: Vec<BatchUpdate> = rx.try_iter().collect();
        assert!(updates
            .iter()
            .any(|u| matches!(u, BatchUpdate::Completed(_))));
    }

    #[test]
    fn truncate_batch_string_respects_utf8_boundaries_and_appends_marker() {
        assert_eq!(truncate_batch_string("short".into(), 16), "short");
        // Multi-byte UTF-8: each Chinese char is 3 bytes; limit=7 must back up to byte 6 ("你好")
        let s = truncate_batch_string("你好世界".into(), 7);
        assert!(s.starts_with("你好\n[output truncated:"));
        assert!(!s.contains("世"));
    }

    #[tokio::test]
    async fn wait_for_cancel_unblocks_promptly_when_flag_set() {
        let cancel = Arc::new(AtomicBool::new(false));
        let c2 = cancel.clone();
        let setter = tokio::spawn(async move {
            tokio::time::sleep(Duration::from_millis(40)).await;
            c2.store(true, Ordering::Relaxed);
        });
        tokio::time::timeout(Duration::from_secs(1), wait_for_cancel(&cancel))
            .await
            .expect("wait_for_cancel must return promptly when cancelled");
        setter.await.unwrap();
    }
}
