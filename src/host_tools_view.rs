//! Host tools panel: monitor / processes / services / Docker (plus Windows Event Logs,
//! Scheduled Tasks, and IIS on Windows hosts) for the focused pane's host
//! (local, SSH via the pooled connection, or WinRM fallback via `win-ops` sidecar).
//! Writes go through the permission engine.
use std::sync::{Arc, Mutex};
use std::time::Duration;

use gpui::{div, prelude::*, px, AnyElement, Context, FontWeight, SharedString, Window};
use ssh_term_proto::credentials;
use ssh_term_proto::ext::{self, WinOpsClient};
use ssh_term_proto::hosts::HostEntry;
use ssh_term_proto::hosttools::{self, Action, Tab};
use ssh_term_proto::i18n::{t, tf};
use ssh_term_proto::policy::{self, Effect, Risk};
use ssh_term_proto::ssh::{self, SshTarget};

use crate::config;
use crate::theme::{c, cur, hover_bg, selected_bg, sub_bg};
use crate::ui::{self, icon, IconName};

#[allow(dead_code)]
pub enum HostToolsEvent {
    Close,
    OpenExtensionsSettings,
}
impl gpui::EventEmitter<HostToolsEvent> for HostToolsView {}

pub struct HostToolsView {
    pub target: Option<SshTarget>,
    /// Matching saved HostEntry (used for WinRM fallback when configured).
    host_entry: Option<HostEntry>,
    /// True when the remote SSH/WinRM host is configured or probed as Windows.
    is_windows: bool,
    /// Cached availability of the `win-ops` extension sidecar (re-checked on Retry/Refresh).
    winops_installed: bool,
    rt: tokio::runtime::Handle,
    prompts: ssh::Prompts,
    /// Active tab: Services/Docker on Linux/macOS; full `Tab::WINDOWS_ALL` on Windows.
    tab: Tab,
    /// Windows Event Log filter: log name (`System` | `Application` | `Security`).
    event_log: String,
    /// Windows Event Log level filter (`None` = All, `Some("error")`, `Some("warning")`).
    event_level: Option<String>,
    out: Option<Result<String, String>>,
    busy: bool,
    read_seq: u64,
    mon: Option<Result<String, String>>,
    ps: Option<Result<String, String>>,
    /// Previous `/proc/net/dev` sample for per-second rates.
    net: Option<(std::time::Instant, Vec<hosttools::NetIf>)>,
    net_rate: Vec<(String, f64, f64)>,
    stats_busy: bool,
    /// Write waiting for confirmation: (action, command, reason).
    pending: Option<(Action, String, String)>,
    note: Option<(String, bool)>,
    /// Reusable `shellax-ext-winops` sidecar client for WinRM operations (cleaned up on Drop).
    winops_client: Arc<Mutex<Option<Arc<WinOpsClient>>>>,
}

fn get_or_spawn_winops(
    slot: &Mutex<Option<Arc<WinOpsClient>>>,
) -> Result<Arc<WinOpsClient>, String> {
    let mut guard = slot
        .lock()
        .map_err(|_| "winops client mutex poisoned".to_string())?;
    if let Some(existing) = guard.as_ref() {
        if existing.is_alive() {
            return Ok(existing.clone());
        }
    }
    let fresh = Arc::new(WinOpsClient::spawn()?);
    *guard = Some(fresh.clone());
    Ok(fresh)
}

fn clear_dead_winops(slot: &Mutex<Option<Arc<WinOpsClient>>>, client: &Arc<WinOpsClient>) {
    if !client.is_alive() {
        if let Ok(mut guard) = slot.lock() {
            if guard.as_ref().is_some_and(|c| Arc::ptr_eq(c, client)) {
                *guard = None;
            }
        }
    }
}

impl Drop for HostToolsView {
    fn drop(&mut self) {
        if let Ok(mut guard) = self.winops_client.lock() {
            if let Some(client) = guard.take() {
                std::thread::spawn(move || {
                    let _ = client.shutdown();
                });
            }
        }
    }
}

fn find_matching_host_entry(target: Option<&SshTarget>) -> Option<HostEntry> {
    let tg = target?;
    let all = config::get().all_hosts();
    let mut first_match = None;
    for h in all {
        if h.host.eq_ignore_ascii_case(&tg.host) && h.port.unwrap_or(22) == tg.port {
            if h.user
                .as_deref()
                .is_some_and(|u| u.eq_ignore_ascii_case(&tg.user))
            {
                return Some(h);
            }
            if first_match.is_none() {
                first_match = Some(h);
            }
        }
    }
    first_match
}

/// Converts a Windows `powershell.exe ... -EncodedCommand <utf16le_b64>` or `-Command "..."`
/// invocation into a raw PowerShell script for `WinOpsClient::winrm_exec(..., "powershell", ...)`.
fn unwrap_winrm_script(cmd: &str) -> String {
    if let Some(idx) = cmd.find("-EncodedCommand ") {
        let b64 = cmd[idx + "-EncodedCommand ".len()..].trim();
        if !b64.is_empty() && !b64.contains(char::is_whitespace) {
            use base64::Engine as _;
            if let Ok(bytes) = base64::engine::general_purpose::STANDARD.decode(b64) {
                if bytes.len() % 2 == 0 {
                    let units: Vec<u16> = bytes
                        .chunks_exact(2)
                        .map(|c| u16::from_le_bytes([c[0], c[1]]))
                        .collect();
                    if let Ok(decoded) = String::from_utf16(&units) {
                        return decoded;
                    }
                }
            }
        }
    }
    if let Some(idx) = cmd.find("-Command \"") {
        let rest = &cmd[idx + "-Command \"".len()..];
        if let Some(inner) = rest.strip_suffix('"') {
            return inner.to_string();
        }
    }
    cmd.to_string()
}

fn winrm_monitor_to_json(sample: &hosttools::WinMonitorSample) -> String {
    let m = &sample.monitor;
    let disks: Vec<serde_json::Value> = m
        .disks
        .iter()
        .map(|d| {
            serde_json::json!({
                "mount": d.mount,
                "size_kb": d.size_kb,
                "used_kb": d.used_kb,
                "pct": d.pct,
            })
        })
        .collect();
    serde_json::json!({
        "cpu": sample.cpu_pct,
        "cpus": m.cpus,
        "mem_total_kb": m.mem_total_kb,
        "mem_avail_kb": m.mem_avail_kb,
        "swap_total_kb": m.swap_total_kb,
        "swap_free_kb": m.swap_free_kb,
        "uptime": m.uptime,
        "disks": disks,
    })
    .to_string()
}

fn winrm_procs_to_json(procs: &[hosttools::Proc]) -> String {
    let items: Vec<serde_json::Value> = procs
        .iter()
        .map(|p| {
            serde_json::json!({
                "pid": p.pid,
                "user": p.user,
                "cpu": p.cpu,
                "mem": p.mem,
                "rss_kb": p.rss_kb,
                "comm": p.comm,
            })
        })
        .collect();
    serde_json::Value::Array(items).to_string()
}

fn winrm_services_to_json(svcs: &[hosttools::Service]) -> String {
    let items: Vec<serde_json::Value> = svcs
        .iter()
        .map(|s| {
            serde_json::json!({
                "unit": s.unit,
                "load": s.load,
                "active": s.active,
                "sub": s.sub,
                "desc": s.desc,
            })
        })
        .collect();
    serde_json::Value::Array(items).to_string()
}

fn is_winrm_primary_entry(entry: Option<&HostEntry>) -> bool {
    entry.is_some_and(|h| h.effective_default_connect() == "winrm")
}

async fn exec_winrm_cmd(
    entry: HostEntry,
    winops_slot: Arc<Mutex<Option<Arc<WinOpsClient>>>>,
    cmd: String,
    timeout: Duration,
) -> Result<(Option<u32>, String), String> {
    let script = unwrap_winrm_script(&cmd);
    let timeout_secs = timeout.as_secs().max(5);
    let wr = tokio::task::spawn_blocking(move || {
        let templates = credentials::load_templates();
        let wt = credentials::resolve_winrm_target(&entry, &templates, ssh::SECRETS.get());
        let client = get_or_spawn_winops(&winops_slot)?;
        let res = client.winrm_exec(&wt, &script, "powershell", timeout_secs);
        if res.is_err() {
            clear_dead_winops(&winops_slot, &client);
        }
        res
    })
    .await;
    match wr {
        Ok(Ok(exec)) => {
            let combined = if exec.stderr.trim().is_empty() {
                exec.stdout
            } else if exec.stdout.trim().is_empty() {
                exec.stderr
            } else {
                format!("{}\n{}", exec.stdout, exec.stderr)
            };
            Ok((Some(exec.exit_code as u32), combined))
        }
        Ok(Err(e)) => Err(e),
        Err(e) => Err(e.to_string()),
    }
}

async fn exec_winrm_monitor(
    entry: HostEntry,
    winops_slot: Arc<Mutex<Option<Arc<WinOpsClient>>>>,
) -> Result<(Option<u32>, String, bool), String> {
    let wr = tokio::task::spawn_blocking(move || {
        let templates = credentials::load_templates();
        let wt = credentials::resolve_winrm_target(&entry, &templates, ssh::SECRETS.get());
        let client = get_or_spawn_winops(&winops_slot)?;
        let res = client.winrm_stats(&wt);
        if res.is_err() {
            clear_dead_winops(&winops_slot, &client);
        }
        Ok::<_, String>(winrm_monitor_to_json(&res?))
    })
    .await;
    match wr {
        Ok(Ok(json)) => Ok((Some(0), json, true)),
        Ok(Err(e)) => Err(e),
        Err(e) => Err(e.to_string()),
    }
}

async fn exec_winrm_tab_read(
    entry: HostEntry,
    winops_slot: Arc<Mutex<Option<Arc<WinOpsClient>>>>,
    tab: Tab,
    event_log: String,
    event_level: Option<String>,
) -> Result<(Option<u32>, String, bool), String> {
    let wr = tokio::task::spawn_blocking(move || {
        let templates = credentials::load_templates();
        let wt = credentials::resolve_winrm_target(&entry, &templates, ssh::SECRETS.get());
        let client = get_or_spawn_winops(&winops_slot)?;
        let res: Result<String, String> = (|| match tab {
            Tab::Monitor => Ok(winrm_monitor_to_json(&client.winrm_stats(&wt)?)),
            Tab::Processes => Ok(winrm_procs_to_json(&client.winrm_processes(&wt)?)),
            Tab::Services => Ok(winrm_services_to_json(&client.winrm_services(&wt)?)),
            Tab::WinEvents => serde_json::to_string(&client.winrm_events(
                &wt,
                &event_log,
                event_level.as_deref(),
                80,
            )?)
            .map_err(|e| e.to_string()),
            Tab::WinTasks => {
                serde_json::to_string(&client.winrm_tasks(&wt)?).map_err(|e| e.to_string())
            }
            Tab::WinIis => {
                serde_json::to_string(&client.winrm_iis(&wt)?).map_err(|e| e.to_string())
            }
            Tab::Docker => {
                let cmd = unwrap_winrm_script(&Tab::Docker.read_command_for_os(true));
                let res = client.winrm_exec(&wt, &cmd, "powershell", 20)?;
                Ok(if res.stdout.trim().is_empty() {
                    res.stderr
                } else {
                    res.stdout
                })
            }
        })();
        if res.is_err() {
            clear_dead_winops(&winops_slot, &client);
        }
        res
    })
    .await;
    match wr {
        Ok(Ok(json)) => Ok((Some(0), json, true)),
        Ok(Err(e)) => Err(e),
        Err(e) => Err(e.to_string()),
    }
}

impl HostToolsView {
    pub fn new(
        target: Option<SshTarget>,
        rt: tokio::runtime::Handle,
        prompts: ssh::Prompts,
        cx: &mut Context<Self>,
    ) -> Self {
        Self::new_for_entry(target, None, rt, prompts, cx)
    }
    pub fn new_for_entry(
        target: Option<SshTarget>,
        explicit_entry: Option<HostEntry>,
        rt: tokio::runtime::Handle,
        prompts: ssh::Prompts,
        cx: &mut Context<Self>,
    ) -> Self {
        let host_entry = explicit_entry.or_else(|| find_matching_host_entry(target.as_ref()));
        let is_windows = target.as_ref().is_some_and(|t| t.is_windows())
            || host_entry.as_ref().is_some_and(|h| {
                h.is_windows() || h.winrm_port.is_some() || h.effective_default_connect() == "winrm"
            });
        let winops_installed = ext::resolve_winops_binary().is_some();
        let mut me = Self {
            target,
            host_entry,
            is_windows,
            winops_installed,
            rt,
            prompts,
            tab: if is_windows {
                Tab::Monitor
            } else {
                Tab::Services
            },
            event_log: "System".to_string(),
            event_level: None,
            out: None,
            busy: false,
            read_seq: 0,
            mon: None,
            ps: None,
            net: None,
            net_rate: vec![],
            stats_busy: false,
            pending: None,
            note: None,
            winops_client: Arc::new(Mutex::new(None)),
        };
        me.refresh_stats(cx);
        // live while the card is open: the loop ends once the view is dropped
        cx.spawn(async move |this, cx| loop {
            cx.background_executor().timer(Duration::from_secs(5)).await;
            if this.update(cx, |v, cx| v.refresh_stats(cx)).is_err() {
                break;
            }
        })
        .detach();
        me
    }
    fn host(&self) -> String {
        self.target
            .as_ref()
            .map(|t| t.host.clone())
            .unwrap_or_else(|| "local".into())
    }
    pub fn label(&self) -> String {
        self.target
            .as_ref()
            .map(|t| t.label())
            .unwrap_or_else(|| t("hosttools.local").into())
    }
    fn is_winrm_primary(&self) -> bool {
        is_winrm_primary_entry(self.host_entry.as_ref())
    }
    fn winrm_entry(&self) -> Option<HostEntry> {
        self.host_entry
            .clone()
            .filter(|h| h.winrm_port.is_some() || h.effective_default_connect() == "winrm")
    }
    fn winrm_primary_missing_sidecar(&self) -> bool {
        self.is_winrm_primary() && !self.winops_installed
    }
    fn winrm_fallback_missing_sidecar(&self) -> bool {
        !self.is_winrm_primary()
            && self
                .host_entry
                .as_ref()
                .is_some_and(|h| h.winrm_port.is_some())
            && !self.winops_installed
    }
    fn recheck_winops(&mut self, cx: &mut Context<Self>) {
        self.winops_installed = ext::resolve_winops_binary().is_some();
        if self.winops_installed {
            self.mon = None;
            self.ps = None;
            self.out = None;
            self.refresh_stats(cx);
            if !matches!(self.tab, Tab::Monitor | Tab::Processes) {
                self.refresh_force(cx);
            }
        }
        cx.notify();
    }
    fn run(
        &self,
        cmd: String,
        timeout: Duration,
    ) -> flume::Receiver<Result<(Option<u32>, String), String>> {
        let (tx, rx) = flume::bounded(1);
        match self.target.clone() {
            Some(tg) => {
                let p = self.prompts.clone();
                let winrm_primary = self.is_winrm_primary();
                let winrm_entry = self.winrm_entry();
                let winops_slot = self.winops_client.clone();
                self.rt.spawn(async move {
                    if winrm_primary {
                        let out = if ext::resolve_winops_binary().is_none() {
                            Err(t("host.winops_missing").into())
                        } else if let Some(entry) = winrm_entry {
                            exec_winrm_cmd(entry, winops_slot, cmd, timeout).await
                        } else {
                            Err(t("host.winops_missing").into())
                        };
                        let _ = tx.send(out);
                        return;
                    }
                    let ssh_res = async {
                        let (c, _) = ssh::connect_shared(&tg, &p).await?;
                        c.exec(&cmd, timeout).await
                    }
                    .await;
                    let out = match ssh_res {
                        Ok((code, o)) => Ok((code, String::from_utf8_lossy(&o).into_owned())),
                        Err(ssh_err) => {
                            if let Some(entry) =
                                winrm_entry.filter(|_| ext::resolve_winops_binary().is_some())
                            {
                                exec_winrm_cmd(entry, winops_slot, cmd, timeout)
                                    .await
                                    .map_err(|e| format!("{ssh_err:#} (WinRM fallback: {e})"))
                            } else {
                                Err(format!("{ssh_err:#}"))
                            }
                        }
                    };
                    let _ = tx.send(out);
                });
            }
            None => {
                let unsupported = t("hosttools.local_unsupported").to_string();
                std::thread::spawn(move || {
                    // 没有 /proc 的系统（Windows、Mac）：概览、进程、网络用原生采集；Windows 也没有 sh
                    #[cfg(not(target_os = "linux"))]
                    if let Some(out) = ssh_term_proto::localstats::native_output(&cmd) {
                        let _ = tx.send(Ok((Some(0), out)));
                        return;
                    }
                    if cfg!(windows) {
                        let _ = tx.send(Err(unsupported));
                        return;
                    }
                    let r = std::process::Command::new("sh")
                        .arg("-c")
                        .arg(&cmd)
                        .output();
                    let _ = tx.send(
                        r.map(|o| {
                            (
                                o.status.code().map(|c| c as u32),
                                format!(
                                    "{}{}",
                                    String::from_utf8_lossy(&o.stdout),
                                    String::from_utf8_lossy(&o.stderr)
                                ),
                            )
                        })
                        .map_err(|e| e.to_string()),
                    );
                });
            }
        }
        rx
    }
    /// Run a read command built according to the remote host's detected OS (`false` for local,
    /// where `localstats::native_output` matches the POSIX command strings on macOS/Windows).
    fn run_for_os(
        &self,
        cmd_for_os: impl Fn(bool) -> String,
        timeout: Duration,
    ) -> flume::Receiver<Result<(Option<u32>, String, bool), String>> {
        let (tx, rx) = flume::bounded(1);
        match self.target.clone() {
            Some(tg) => {
                let p = self.prompts.clone();
                let winrm_primary = self.is_winrm_primary();
                let winrm_entry = self.winrm_entry();
                let winops_slot = self.winops_client.clone();
                let cmd_win = cmd_for_os(true);
                let cmd_posix = if winrm_primary {
                    String::new()
                } else {
                    cmd_for_os(false)
                };
                self.rt.spawn(async move {
                    if winrm_primary {
                        let out = if ext::resolve_winops_binary().is_none() {
                            Err(t("host.winops_missing").into())
                        } else if let Some(entry) = winrm_entry {
                            exec_winrm_cmd(entry, winops_slot, cmd_win, timeout)
                                .await
                                .map(|(code, out)| (code, out, true))
                        } else {
                            Err(t("host.winops_missing").into())
                        };
                        let _ = tx.send(out);
                        return;
                    }
                    let ssh_r: Result<(Option<u32>, String, bool), String> = async {
                        let (c, _) = ssh::connect_shared(&tg, &p)
                            .await
                            .map_err(|e| format!("{e:#}"))?;
                        let is_win = tg.is_windows() || c.is_windows().await;
                        let cmd = if is_win { &cmd_win } else { &cmd_posix };
                        let (code, o) = c
                            .exec(cmd, timeout)
                            .await
                            .map_err(|e| format!("{e:#}"))?;
                        Ok((code, String::from_utf8_lossy(&o).into_owned(), is_win))
                    }
                    .await;
                    let r = match ssh_r {
                        Ok(v) => Ok(v),
                        Err(ssh_err) => {
                            if let Some(entry) =
                                winrm_entry.filter(|_| ext::resolve_winops_binary().is_some())
                            {
                                exec_winrm_cmd(entry, winops_slot, cmd_win, timeout)
                                    .await
                                    .map(|(code, out)| (code, out, true))
                                    .map_err(|e| format!("{ssh_err} (WinRM: {e})"))
                            } else {
                                Err(ssh_err)
                            }
                        }
                    };
                    let _ = tx.send(r);
                });
                rx
            }
            None => {
                let inner = self.run(cmd_for_os(false), timeout);
                std::thread::spawn(move || {
                    let r = inner
                        .recv()
                        .unwrap_or_else(|_| Err("cancelled".into()))
                        .map(|(code, out)| (code, out, false));
                    let _ = tx.send(r);
                });
                rx
            }
        }
    }
    /// Monitor text. SSH hosts go through the shared sampler (the path bar reads the same sample, so the
    /// host is never polled twice); WinRM-primary hosts route directly to WinRM; SSH hosts with `winrm_port`
    /// fall back to WinRM sidecar on SSH failure; local goes through `run`.
    fn run_monitor(&self) -> flume::Receiver<Result<(Option<u32>, String, bool), String>> {
        let Some(tg) = self.target.clone() else {
            return self.run_for_os(
                |win| Tab::Monitor.read_command_for_os(win),
                Duration::from_secs(20),
            );
        };
        let (tx, rx) = flume::bounded(1);
        let p = self.prompts.clone();
        let winrm_primary = self.is_winrm_primary();
        let winrm_entry = self.winrm_entry();
        let winops_slot = self.winops_client.clone();
        self.rt.spawn(async move {
            if winrm_primary {
                let r = if ext::resolve_winops_binary().is_none() {
                    Err(t("host.winops_missing").into())
                } else if let Some(entry) = winrm_entry {
                    exec_winrm_monitor(entry, winops_slot).await
                } else {
                    Err(t("host.winops_missing").into())
                };
                let _ = tx.send(r);
                return;
            }
            let ssh_r: Result<(Option<u32>, String, bool), String> = async {
                let (c, _) = ssh::connect_shared(&tg, &p)
                    .await
                    .map_err(|e| format!("{e:#}"))?;
                let is_win = tg.is_windows() || c.is_windows().await;
                let s = ssh_term_proto::hoststats::refresh(
                    &tg.pool_key(),
                    &c,
                    Duration::from_millis(ssh_term_proto::hoststats::FRESH_MS),
                )
                .await?;
                if s.monitor_text.is_empty() {
                    let cmd = Tab::Monitor.read_command_for_os(is_win);
                    let (code, o) = c
                        .exec(&cmd, Duration::from_secs(20))
                        .await
                        .map_err(|e| format!("{e:#}"))?;
                    Ok((code, String::from_utf8_lossy(&o).into_owned(), is_win))
                } else {
                    Ok((None, s.monitor_text, is_win || s.windows))
                }
            }
            .await;
            let r = match ssh_r {
                Ok(v) => Ok(v),
                Err(ssh_err) => {
                    if let Some(entry) =
                        winrm_entry.filter(|_| ext::resolve_winops_binary().is_some())
                    {
                        exec_winrm_monitor(entry, winops_slot)
                            .await
                            .map_err(|e| format!("{ssh_err} (WinRM: {e})"))
                    } else {
                        Err(ssh_err)
                    }
                }
            };
            let _ = tx.send(r);
        });
        rx
    }
    /// Run a tab read command over SSH PowerShell/POSIX (or directly via `WinOpsClient::winrm_*`
    /// for WinRM-primary hosts), falling back to WinRM when `host_entry.winrm_port` is configured
    /// and SSH is unavailable.
    fn run_tab_read(
        &self,
        tab: Tab,
        event_log: String,
        event_level: Option<String>,
    ) -> flume::Receiver<Result<(Option<u32>, String, bool), String>> {
        let Some(tg) = self.target.clone() else {
            return self.run_for_os(
                move |win| match tab {
                    Tab::WinEvents => {
                        hosttools::win_events_command(&event_log, event_level.as_deref(), 80)
                    }
                    _ => tab.read_command_for_os(win),
                },
                Duration::from_secs(20),
            );
        };
        let (tx, rx) = flume::bounded(1);
        let p = self.prompts.clone();
        let winrm_primary = self.is_winrm_primary();
        let winrm_entry = self.winrm_entry();
        let winops_slot = self.winops_client.clone();
        self.rt.spawn(async move {
            if winrm_primary {
                let r = if ext::resolve_winops_binary().is_none() {
                    Err(t("host.winops_missing").into())
                } else if let Some(entry) = winrm_entry {
                    exec_winrm_tab_read(entry, winops_slot, tab, event_log, event_level).await
                } else {
                    Err(t("host.winops_missing").into())
                };
                let _ = tx.send(r);
                return;
            }
            let ssh_r: Result<(Option<u32>, String, bool), String> = async {
                let (c, _) = ssh::connect_shared(&tg, &p)
                    .await
                    .map_err(|e| format!("{e:#}"))?;
                let is_win = tg.is_windows() || c.is_windows().await;
                let cmd = if is_win && tab == Tab::WinEvents {
                    hosttools::win_events_command(&event_log, event_level.as_deref(), 80)
                } else {
                    tab.read_command_for_os(is_win)
                };
                let (code, o) = c
                    .exec(&cmd, Duration::from_secs(20))
                    .await
                    .map_err(|e| format!("{e:#}"))?;
                Ok((code, String::from_utf8_lossy(&o).into_owned(), is_win))
            }
            .await;
            let r = match ssh_r {
                Ok(v) => Ok(v),
                Err(ssh_err) => {
                    if let Some(entry) =
                        winrm_entry.filter(|_| ext::resolve_winops_binary().is_some())
                    {
                        exec_winrm_tab_read(entry, winops_slot, tab, event_log, event_level)
                            .await
                            .map_err(|e| format!("{ssh_err} (WinRM: {e})"))
                    } else {
                        Err(ssh_err)
                    }
                }
            };
            let _ = tx.send(r);
        });
        rx
    }
    /// Overview / CPU / memory / disk / network / processes.
    pub fn refresh_stats(&mut self, cx: &mut Context<Self>) {
        if self.stats_busy || self.winrm_primary_missing_sidecar() {
            return;
        }
        self.stats_busy = true;
        let m = self.run_monitor();
        let p = self.run_tab_read(Tab::Processes, self.event_log.clone(), self.event_level.clone());
        let n = self.run_for_os(hosttools::net_command_for_os, Duration::from_secs(20));
        cx.spawn(async move |this, cx| {
            let m = m
                .recv_async()
                .await
                .unwrap_or_else(|_| Err("cancelled".into()));
            let p = p
                .recv_async()
                .await
                .unwrap_or_else(|_| Err("cancelled".into()));
            let n = n
                .recv_async()
                .await
                .unwrap_or_else(|_| Err("cancelled".into()));
            let _ = this.update(cx, |v, cx| {
                v.stats_busy = false;
                let was_win = v.is_windows;
                if let Ok((_, _, win)) = &m {
                    v.is_windows = *win;
                } else if let Ok((_, _, win)) = &p {
                    v.is_windows = *win;
                } else if let Ok((_, _, win)) = &n {
                    v.is_windows = *win;
                }
                if !was_win && v.is_windows && v.out.is_none() {
                    v.tab = Tab::Monitor;
                }
                let (m, p) = (Some(m.map(|x| x.1)), Some(p.map(|x| x.1)));
                let old_rate = std::mem::take(&mut v.net_rate);
                let mut changed = v.mon != m || v.ps != p;
                v.mon = m;
                v.ps = p;
                let now = std::time::Instant::now();
                let cur = n.map(|x| hosttools::parse_netdev(&x.1)).unwrap_or_default();
                v.net_rate = match &v.net {
                    Some((t0, prev)) => {
                        let dt = now.duration_since(*t0).as_secs_f64().max(0.5);
                        cur.iter()
                            .filter_map(|i| {
                                prev.iter().find(|p| p.name == i.name).map(|p| {
                                    (
                                        i.name.clone(),
                                        i.rx.saturating_sub(p.rx) as f64 / dt,
                                        i.tx.saturating_sub(p.tx) as f64 / dt,
                                    )
                                })
                            })
                            .collect()
                    }
                    None => cur.iter().map(|i| (i.name.clone(), 0., 0.)).collect(),
                };
                v.net = if cur.is_empty() {
                    None
                } else {
                    Some((now, cur))
                };
                // displayed rates are rounded, so compare what is shown
                let shown = |r: &Vec<(String, f64, f64)>| {
                    r.iter()
                        .map(|(n, a, b)| format!("{n}{}{}", rate(*a), rate(*b)))
                        .collect::<Vec<_>>()
                };
                changed |= shown(&old_rate) != shown(&v.net_rate);
                if changed {
                    cx.notify();
                }
            });
        })
        .detach();
        // nothing visible changes until the data arrives
    }
    pub fn refresh(&mut self, cx: &mut Context<Self>) {
        if self.busy {
            return;
        }
        self.refresh_force(cx);
    }
    fn refresh_force(&mut self, cx: &mut Context<Self>) {
        if self.winrm_primary_missing_sidecar() {
            return;
        }
        if matches!(self.tab, Tab::Monitor | Tab::Processes) && self.is_windows {
            self.refresh_stats(cx);
            return;
        }
        self.read_seq = self.read_seq.wrapping_add(1);
        let seq = self.read_seq;
        self.busy = true;
        let tab = self.tab;
        let rx = self.run_tab_read(tab, self.event_log.clone(), self.event_level.clone());
        cx.spawn(async move |this, cx| {
            let r = rx
                .recv_async()
                .await
                .unwrap_or_else(|_| Err("cancelled".into()));
            let _ = this.update(cx, |v, cx| {
                if v.read_seq != seq {
                    return;
                }
                v.busy = false;
                if let Ok((_, _, win)) = &r {
                    v.is_windows = *win;
                }
                if v.tab == tab {
                    v.out = Some(r.map(|x| x.1));
                }
                cx.notify();
            });
        })
        .detach();
        cx.notify();
    }
    fn set_tab(&mut self, tab: Tab, cx: &mut Context<Self>) {
        if self.tab != tab || self.out.is_none() {
            self.tab = tab;
            self.pending = None;
            if matches!(tab, Tab::Monitor | Tab::Processes) && self.is_windows {
                self.read_seq = self.read_seq.wrapping_add(1);
                self.busy = false;
                self.refresh_stats(cx);
                cx.notify();
                return;
            }
            self.out = None;
            self.refresh_force(cx);
        }
    }
    fn set_event_filter(&mut self, log: String, level: Option<String>, cx: &mut Context<Self>) {
        self.event_log = log;
        self.event_level = level;
        self.out = None;
        self.refresh_force(cx);
    }

    /// Permission-engine verdict for a tool action on this host (user principal "hosttools").
    fn decide(&self, cmd: &str) -> (Effect, Risk, String) {
        let cfg = config::get();
        let max = match cfg.permissions.max_auto_risk.as_str() {
            "R0" => Risk::R0,
            "R2" => Risk::R2,
            _ => Risk::R1,
        };
        let prod =
            cfg.permissions.prod_confirm && self.target.as_ref().is_some_and(|t| t.production);
        let (e, why) = policy::decide_host(
            cfg.permissions.mode,
            max,
            &cfg.permissions.rules,
            "hosttools",
            "exec",
            cmd,
            cfg.permissions.dangerous_confirm,
            prod,
            &self.host(),
        );
        (e, policy::classify(cmd), why)
    }
    fn act(&mut self, a: Action, cx: &mut Context<Self>) {
        let is_win = self.is_windows || self.target.as_ref().is_some_and(|t| t.is_windows());
        let cmd = match a.command_for_os(is_win) {
            Ok(c) => c,
            Err(e) => {
                self.note = Some((e, true));
                cx.notify();
                return;
            }
        };
        let (eff, risk, why) = self.decide(&cmd);
        let _ = crate::audit_log().append(
            "hosttools.decision",
            "policy",
            &format!(
                "host={} risk={} effect={eff:?} command={cmd:?} reason={why:?}",
                self.host(),
                risk.label()
            ),
        );
        if !a.is_write() {
            self.execute(cmd, "read", cx);
            return;
        }
        match eff {
            Effect::Allow => self.execute(cmd, "policy", cx),
            Effect::Ask => {
                self.pending = Some((a, cmd, format!("{} · {why}", risk.label())));
                cx.notify();
            }
            Effect::Deny => {
                self.note = Some((
                    tf("hosttools.denied", &[("cmd", &cmd), ("why", &why)]),
                    true,
                ));
                cx.notify();
            }
        }
    }
    fn execute(&mut self, cmd: String, by: &'static str, cx: &mut Context<Self>) {
        self.pending = None;
        let host = self.host();
        let rx = self.run(cmd.clone(), Duration::from_secs(60));
        cx.spawn(async move |this, cx| {
            let r = rx
                .recv_async()
                .await
                .unwrap_or_else(|_| Err("cancelled".into()));
            let _ = this.update(cx, |v, cx| {
                let (msg, err) = match &r {
                    Ok((Some(0), o)) => (
                        tf(
                            "hosttools.done",
                            &[("cmd", &cmd), ("out", &o.lines().last().unwrap_or(""))],
                        ),
                        false,
                    ),
                    Ok((code, o)) => (
                        tf(
                            "hosttools.failed",
                            &[
                                ("cmd", &cmd),
                                ("code", &format!("{code:?}")),
                                ("out", &o.lines().last().unwrap_or("")),
                            ],
                        ),
                        true,
                    ),
                    Err(e) => (format!("{cmd}: {e}"), true),
                };
                let _ = crate::audit_log().append(
                    "hosttools.exec",
                    by,
                    &format!("host={host} command={cmd:?} ok={}", !err),
                );
                if cmd.starts_with("docker logs") {
                    if let Ok((_, o)) = &r {
                        v.note = Some((
                            o.lines()
                                .rev()
                                .take(30)
                                .collect::<Vec<_>>()
                                .into_iter()
                                .rev()
                                .collect::<Vec<_>>()
                                .join("\n"),
                            false,
                        ));
                    }
                } else {
                    v.note = Some((msg, err));
                }
                v.refresh_stats(cx);
                if v.out.is_some() {
                    v.refresh(cx);
                }
            });
        })
        .detach();
        cx.notify();
    }
}

use ssh_term_proto::hoststats::fmt_kb as kb;
fn rate(b: f64) -> String {
    if b >= 1048576. {
        format!("{:.1} MB/s", b / 1048576.)
    } else if b >= 1024. {
        format!("{:.0} KB/s", b / 1024.)
    } else {
        format!("{b:.0} B/s")
    }
}

impl HostToolsView {
    fn bar(pct: f32, col: gpui::Hsla) -> AnyElement {
        div()
            .flex_1()
            .min_w(px(60.))
            .h(px(6.))
            .rounded_full()
            .bg(hover_bg())
            .child(
                div()
                    .h_full()
                    .rounded_full()
                    .bg(col)
                    .w(gpui::relative(pct.clamp(0., 1.))),
            )
            .into_any_element()
    }
    /// 停靠栏里的带标题子卡片（`sub_card`：淡底 + 发丝边框 + `R_SUB`）。
    fn card(title: impl Into<SharedString>, ic: IconName, right: Option<String>) -> gpui::Div {
        let th = cur();
        crate::card_layout::sub_card()
            .flex_shrink_0()
            .p(px(crate::card_layout::CARD_PAD + 4.))
            .flex()
            .flex_col()
            .gap(px(crate::card_layout::CARD_PAD))
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap_2()
                    .text_size(px(ui::fs_body()))
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(c(th.text))
                    .child(icon(ic, ui::IC_SM, c(th.overlay1)))
                    .child(div().flex_1().child(title.into()))
                    .children(right.map(|r| {
                        div()
                            .text_size(px(ui::fs_small()))
                            .font_weight(FontWeight::NORMAL)
                            .text_color(c(th.subtext))
                            .child(r)
                    })),
            )
    }
    fn meter(label: impl Into<SharedString>, pct: f32, value: String) -> gpui::Div {
        Self::meter_colored(label, pct, crate::theme::usage_color(pct), value)
    }
    fn meter_colored(
        label: impl Into<SharedString>,
        pct: f32,
        col: gpui::Hsla,
        value: String,
    ) -> gpui::Div {
        let th = cur();
        div()
            .flex()
            .items_center()
            .gap_2()
            .text_size(px(ui::fs_small()))
            .text_color(c(th.subtext))
            .child(
                div()
                    .w(px(64.))
                    .flex_shrink_0()
                    .overflow_hidden()
                    .text_ellipsis()
                    .whitespace_nowrap()
                    .child(label.into()),
            )
            .child(Self::bar(pct, col))
            .child(div().flex_shrink_0().text_color(c(th.text)).child(value))
    }
    fn muted(s: impl Into<SharedString>) -> AnyElement {
        div()
            .text_size(px(ui::fs_small()))
            .text_color(c(cur().overlay1))
            .child(s.into())
            .into_any_element()
    }

    fn error_block(&self, id: &'static str, err: &str, cx: &mut Context<Self>) -> AnyElement {
        let th = cur();
        let mut col = div().flex().flex_col().gap_2().child(
            div()
                .text_size(px(ui::fs_small()))
                .text_color(c(th.error))
                .whitespace_normal()
                .child(err.to_string()),
        );
        if self.winrm_fallback_missing_sidecar() {
            col = col.child(
                div()
                    .p_2()
                    .rounded(px(ui::R_MD))
                    .bg(c(th.warning).opacity(0.10))
                    .border_1()
                    .border_color(c(th.warning).opacity(0.28))
                    .flex()
                    .flex_col()
                    .gap_2()
                    .child(
                        div()
                            .flex()
                            .items_start()
                            .gap(px(6.))
                            .child(
                                div()
                                    .flex_shrink_0()
                                    .pt(px(1.))
                                    .child(icon(IconName::TriangleAlert, ui::IC_SM, c(th.warning))),
                            )
                            .child(
                                div()
                                    .flex_1()
                                    .min_w_0()
                                    .text_size(px(ui::fs_small()))
                                    .text_color(c(th.text))
                                    .whitespace_normal()
                                    .child(t("hosttools.winrm_fallback_missing_hint")),
                            ),
                    )
                    .child(
                        div()
                            .flex()
                            .flex_wrap()
                            .items_center()
                            .gap_2()
                            .child(
                                ui::button_sm((id, 0usize), t("host.install_winops"), 1).on_click(
                                    cx.listener(|_, _, _, cx| {
                                        cx.emit(HostToolsEvent::OpenExtensionsSettings);
                                    }),
                                ),
                            )
                            .child(
                                ui::button_sm((id, 1usize), t("hosttools.retry_refresh"), 0)
                                    .on_click(cx.listener(|v, _, _, cx| v.recheck_winops(cx))),
                            ),
                    ),
            );
        }
        col.into_any_element()
    }

    fn missing_winops_card(&self, cx: &mut Context<Self>) -> AnyElement {
        let th = cur();
        crate::card_layout::sub_card()
            .m_auto()
            .w(px(380.))
            .max_w_full()
            .p_5()
            .flex()
            .flex_col()
            .items_center()
            .gap_3()
            .child(
                div()
                    .size(px(44.))
                    .rounded(px(ui::R_LG))
                    .bg(selected_bg())
                    .flex()
                    .items_center()
                    .justify_center()
                    .child(icon(IconName::Monitor, ui::IC_LG, c(th.accent))),
            )
            .child(
                div()
                    .text_size(px(ui::fs_title()))
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(c(th.text))
                    .text_center()
                    .whitespace_normal()
                    .child(t("hosttools.winops_missing_title")),
            )
            .child(
                div()
                    .text_size(px(ui::fs_body()))
                    .text_color(c(th.subtext))
                    .text_center()
                    .whitespace_normal()
                    .child(t("hosttools.winops_missing_desc")),
            )
            .child(
                div()
                    .w_full()
                    .flex()
                    .flex_col()
                    .gap_2()
                    .pt_2()
                    .child(
                        ui::button("ht-go-ext", t("hosttools.go_install_ext"), 1)
                            .w_full()
                            .justify_center()
                            .on_click(cx.listener(|_, _, _, cx| {
                                cx.emit(HostToolsEvent::OpenExtensionsSettings);
                            })),
                    )
                    .child(
                        ui::button_sm("ht-retry-winops", t("hosttools.retry_refresh"), 0)
                            .w_full()
                            .justify_center()
                            .on_click(cx.listener(|v, _, _, cx| v.recheck_winops(cx))),
                    ),
            )
            .into_any_element()
    }

    fn stat_cards(&self, include_ps: bool, cx: &mut Context<Self>) -> Vec<AnyElement> {
        let th = cur();
        let mut v: Vec<AnyElement> = vec![];
        match &self.mon {
            None => v.push(
                Self::card(t("hosttools.overview"), IconName::Monitor, None)
                    .child(Self::muted(t("hosttools.loading")))
                    .into_any_element(),
            ),
            Some(Err(e)) => v.push(
                Self::card(t("hosttools.overview"), IconName::Monitor, None)
                    .child(self.error_block("ht-err-mon", e, cx))
                    .into_any_element(),
            ),
            Some(Ok(out)) => {
                let win_sample = hosttools::parse_win_monitor(out);
                let m = win_sample
                    .as_ref()
                    .map(|w| w.monitor.clone())
                    .unwrap_or_else(|| hosttools::parse_monitor(out));
                let used = m.mem_total_kb.saturating_sub(m.mem_avail_kb);
                let mp = if m.mem_total_kb > 0 {
                    used as f32 / m.mem_total_kb as f32
                } else {
                    0.
                };
                let lp = if let Some(cpu) = win_sample.as_ref().and_then(|w| w.cpu_pct) {
                    (cpu / 100.0).clamp(0.0, 1.0)
                } else if m.cpus > 0 {
                    m.load[0] / m.cpus as f32
                } else {
                    0.
                };
                let kv = |k: SharedString, val: String| {
                    div()
                        .flex()
                        .gap_2()
                        .text_size(px(ui::fs_small()))
                        .child(div().w(px(64.)).text_color(c(th.overlay1)).child(k))
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .overflow_hidden()
                                .text_ellipsis()
                                .text_color(c(th.text))
                                .child(val),
                        )
                };
                v.push(
                    Self::card(t("hosttools.overview"), IconName::Monitor, None)
                        .child(kv(t("hosttools.host").into(), self.label()))
                        .when(!m.uptime.is_empty(), |d| {
                            d.child(kv(
                                t("hosttools.uptime").into(),
                                m.uptime.trim_start_matches("up ").to_string(),
                            ))
                        })
                        .child(kv("CPU".into(), tf("hosttools.cores", &[("n", &m.cpus)])))
                        .child(kv(t("hosttools.mem").into(), kb(m.mem_total_kb)))
                        .into_any_element(),
                );
                let cpu_card = if let Some(cpu_pct) = win_sample.as_ref().and_then(|w| w.cpu_pct) {
                    Self::card("CPU", IconName::Cpu, Some(format!("{cpu_pct:.0}%")))
                        .child(Self::meter(
                            "CPU",
                            (cpu_pct / 100.0).clamp(0.0, 1.0),
                            format!("{cpu_pct:.0}%"),
                        ))
                        .into_any_element()
                } else {
                    Self::card(
                        "CPU",
                        IconName::Cpu,
                        Some(format!(
                            "{:.2} / {:.2} / {:.2}",
                            m.load[0], m.load[1], m.load[2]
                        )),
                    )
                    .child(Self::meter(
                        t("hosttools.load"),
                        lp,
                        format!("{:.0}%", lp * 100.),
                    ))
                    .child(Self::muted(t("hosttools.load_hint")))
                    .into_any_element()
                };
                v.push(cpu_card);
                let mem_badge = if let Some(p) = m.mem_pressure {
                    format!("{:.0}% · {}", p.frac * 100., t(p.level.label_key()))
                } else {
                    format!("{:.0}%", mp * 100.)
                };
                let mut mem = Self::card(t("hosttools.mem"), IconName::MemoryStick, Some(mem_badge));
                if let Some(p) = m.mem_pressure {
                    mem = mem.child(Self::meter_colored(
                        t("hosttools.mem_pressure"),
                        p.frac,
                        crate::theme::pressure_color(p.level),
                        format!("{:.0}% ({})", p.frac * 100., t(p.level.label_key())),
                    ));
                }
                mem = mem.child(Self::meter(
                    "RAM",
                    mp,
                    format!("{} / {}", kb(used), kb(m.mem_total_kb)),
                ));
                if m.swap_total_kb > 0 {
                    let su = m.swap_total_kb.saturating_sub(m.swap_free_kb);
                    mem = mem.child(Self::meter(
                        "Swap",
                        su as f32 / m.swap_total_kb as f32,
                        format!("{} / {}", kb(su), kb(m.swap_total_kb)),
                    ));
                }
                v.push(mem.into_any_element());
                if !m.disks.is_empty() {
                    let mut d = Self::card(t("hosttools.disk"), IconName::HardDrive, None);
                    for k in &m.disks {
                        d = d.child(Self::meter(
                            k.mount.clone(),
                            k.pct as f32 / 100.,
                            format!("{} / {}", kb(k.used_kb), kb(k.size_kb)),
                        ));
                    }
                    v.push(d.into_any_element());
                }
            }
        }
        if !self.net_rate.is_empty() {
            let mut d = Self::card(t("hosttools.network"), IconName::Network, None);
            for (name, rx, tx) in self.net_rate.iter().take(6) {
                d = d.child(
                    div()
                        .flex()
                        .items_center()
                        .gap_2()
                        .text_size(px(ui::fs_small()))
                        .text_color(c(th.text))
                        .child(
                            div()
                                .w(px(64.))
                                .overflow_hidden()
                                .text_ellipsis()
                                .text_color(c(th.subtext))
                                .child(name.clone()),
                        )
                        .child(div().flex_1().child(format!("↓ {}", rate(*rx))))
                        .child(div().flex_1().child(format!("↑ {}", rate(*tx)))),
                );
            }
            v.push(d.into_any_element());
        }
        if include_ps {
            if let Some(ps_card) = self.process_card(10, cx) {
                v.push(ps_card);
            }
        }
        v
    }

    fn process_card(&self, limit: usize, cx: &mut Context<Self>) -> Option<AnyElement> {
        let th = cur();
        let mono = ui::mono_family();
        let out = match &self.ps {
            Some(Ok(o)) => o,
            Some(Err(e)) => {
                return Some(
                    Self::card(t("hosttools.processes"), IconName::List, None)
                        .child(self.error_block("ht-err-ps", e, cx))
                        .into_any_element(),
                );
            }
            None => {
                return Some(
                    Self::card(t("hosttools.processes"), IconName::List, None)
                        .child(Self::muted(t("hosttools.loading")))
                        .into_any_element(),
                );
            }
        };
        let mut d = Self::card(t("hosttools.processes"), IconName::List, None).child(
            ui::table_header()
                .px(px(ui::SP_2))
                .gap_2()
                .child(div().w(px(52.)).child("PID"))
                .child(div().flex_1().child(t("hosttools.command")))
                .child(
                    div()
                        .w(px(40.))
                        .text_size(px(ui::fs_caption()))
                        .child("CPU%"),
                )
                .child(
                    div()
                        .w(px(40.))
                        .text_size(px(ui::fs_caption()))
                        .child("MEM%"),
                )
                .child(div().w(px(36.))),
        );
        for (i, p) in hosttools::parse_ps(out).into_iter().take(limit).enumerate() {
            let pid = p.pid;
            let gid = SharedString::from(format!("ht-ps-{i}"));
            d = d.child(
                div()
                    .id(("ht-ps-row", i))
                    .group(gid.clone())
                    .h(px(ui::H_COMPACT))
                    .px(px(4.))
                    .mx(px(-4.))
                    .rounded(px(ui::R_SM))
                    .hover(|s| s.bg(crate::theme::hover_bg()))
                    .flex()
                    .items_center()
                    .gap_2()
                    .text_size(px(ui::fs_mono()))
                    .text_color(c(th.text))
                    .font_family(mono.clone())
                    .child(
                        div()
                            .w(px(52.))
                            .text_color(c(th.subtext))
                            .child(p.pid.to_string()),
                    )
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .overflow_hidden()
                            .text_ellipsis()
                            .whitespace_nowrap()
                            .child(p.comm),
                    )
                    .child(div().w(px(40.)).child(format!("{:.1}", p.cpu)))
                    .child(div().w(px(40.)).child(format!("{:.1}", p.mem)))
                    .child(
                        div()
                            .w(px(36.))
                            .flex()
                            .justify_end()
                            .when(!(cfg!(windows) && self.target.is_none()), |d| {
                                d.child(ui::row_actions(gid).child(
                                    ui::icon_button_state(
                                        ("ht-kill", i),
                                        IconName::X,
                                        ui::IconBtn::Sm,
                                        t("hosttools.kill"),
                                        false,
                                        true,
                                    )
                                    .on_click(cx.listener(move |v, _, _, cx| {
                                        v.act(Action::Kill { pid, force: false }, cx)
                                    })),
                                ))
                            }),
                    ),
            );
        }
        Some(d.into_any_element())
    }

    fn windows_tab_label(tab: Tab) -> &'static str {
        match tab {
            Tab::Monitor => t("hosttools.tab_monitor"),
            Tab::Processes => t("hosttools.processes"),
            Tab::Services => t("hosttools.services"),
            Tab::WinEvents => t("hosttools.win_events"),
            Tab::WinTasks => t("hosttools.win_tasks"),
            Tab::WinIis => t("hosttools.win_iis"),
            Tab::Docker => "Docker",
        }
    }

    fn windows_tab_bar(&self, cx: &mut Context<Self>) -> AnyElement {
        let th = cur();
        let mut bar = div().flex().items_center().flex_wrap().gap(px(4.));
        for (i, &tab) in Tab::WINDOWS_ALL.iter().enumerate() {
            let active = self.tab == tab;
            bar = bar.child(
                div()
                    .id(("ht-wintab", i))
                    .h(px(ui::H_COMPACT))
                    .px(px(8.))
                    .rounded(px(ui::R_MD))
                    .cursor_pointer()
                    .flex()
                    .items_center()
                    .justify_center()
                    .text_size(px(ui::fs_small()))
                    .text_color(if active { c(th.accent) } else { c(th.subtext) })
                    .when(active, |d| {
                        d.bg(selected_bg()).font_weight(FontWeight::MEDIUM)
                    })
                    .when(!active, |d| d.hover(|d| d.bg(hover_bg())))
                    .on_click(cx.listener(move |v, _, _, cx| v.set_tab(tab, cx)))
                    .child(Self::windows_tab_label(tab)),
            );
        }
        crate::card_layout::sub_card()
            .flex_shrink_0()
            .p(px(6.))
            .child(bar)
            .into_any_element()
    }

    fn win_events_card(&self, cx: &mut Context<Self>) -> AnyElement {
        let th = cur();
        let mono = ui::mono_family();
        let logs = [
            ("System".to_string(), "System".to_string()),
            ("Application".to_string(), "Application".to_string()),
            ("Security".to_string(), "Security".to_string()),
        ];
        let me1 = cx.entity();
        let cur_lvl_for_log = self.event_level.clone();
        let log_seg = ui::segmented("ht-ev-log", &logs, &self.event_log, move |v, _w, cx| {
            let log = v.to_string();
            let lvl = cur_lvl_for_log.clone();
            me1.update(cx, |this, cx| this.set_event_filter(log, lvl, cx));
        });
        let levels = [
            ("all".to_string(), t("hosttools.level_all").to_string()),
            ("error".to_string(), t("hosttools.level_error").to_string()),
            (
                "warning".to_string(),
                t("hosttools.level_warning").to_string(),
            ),
        ];
        let cur_lvl_key = self.event_level.as_deref().unwrap_or("all");
        let me2 = cx.entity();
        let cur_log_for_lvl = self.event_log.clone();
        let lvl_seg = ui::segmented("ht-ev-lvl", &levels, cur_lvl_key, move |v, _w, cx| {
            let lvl = if v == "all" { None } else { Some(v.to_string()) };
            let log = cur_log_for_lvl.clone();
            me2.update(cx, |this, cx| this.set_event_filter(log, lvl, cx));
        });
        let refresh_btn: AnyElement = if self.busy {
            ui::button_sm_disabled("ht-ev-ref", t("hosttools.refresh"), 0)
                .child(ui::spinning_icon(
                    "ht-ev-spin",
                    IconName::LoaderCircle,
                    ui::IC_XS,
                    c(th.accent),
                ))
                .into_any_element()
        } else {
            ui::button_sm("ht-ev-ref", t("hosttools.refresh"), 0)
                .on_click(cx.listener(|v, _, _, cx| v.refresh(cx)))
                .into_any_element()
        };

        let mut d = Self::card(t("hosttools.win_events"), IconName::ScrollText, None)
            .child(
                div()
                    .flex()
                    .flex_col()
                    .gap(px(6.))
                    .child(
                        div()
                            .flex()
                            .flex_wrap()
                            .items_center()
                            .justify_between()
                            .gap_2()
                            .child(log_seg)
                            .child(refresh_btn),
                    )
                    .child(lvl_seg),
            );

        match &self.out {
            None => {
                d = d.child(
                    div()
                        .flex()
                        .items_center()
                        .gap_2()
                        .py_2()
                        .child(ui::spinning_icon(
                            "ht-ev-load-spin",
                            IconName::LoaderCircle,
                            ui::IC_SM,
                            c(th.accent),
                        ))
                        .child(Self::muted(t("hosttools.loading"))),
                )
            }
            Some(Err(e)) => {
                d = d.child(self.error_block("ht-err-ev", e, cx));
            }
            Some(Ok(out)) => match hosttools::parse_win_events(out) {
                None => d = d.child(Self::muted(t("hosttools.win_events_empty"))),
                Some(rows) if rows.is_empty() => {
                    d = d.child(Self::muted(t("hosttools.win_events_empty")))
                }
                Some(rows) => {
                    for (i, ev) in rows.into_iter().take(80).enumerate() {
                        let lvl_l = ev.level.to_ascii_lowercase();
                        let col = if lvl_l.contains("crit") || lvl_l.contains("err") {
                            c(th.error)
                        } else if lvl_l.contains("warn") {
                            c(th.warning)
                        } else {
                            c(th.info)
                        };
                        d = d.child(
                            div()
                                .id(("ht-ev-row", i))
                                .p(px(6.))
                                .rounded(px(ui::R_SM))
                                .bg(sub_bg())
                                .flex()
                                .flex_col()
                                .gap(px(3.))
                                .child(
                                    div()
                                        .flex()
                                        .items_center()
                                        .gap(px(6.))
                                        .flex_wrap()
                                        .child(ui::tag(ev.level, col))
                                        .child(
                                            div()
                                                .text_size(px(ui::fs_caption()))
                                                .font_family(mono.clone())
                                                .text_color(c(th.subtext))
                                                .child(format!("#{}", ev.id)),
                                        )
                                        .child(
                                            div()
                                                .flex_1()
                                                .min_w_0()
                                                .text_size(px(ui::fs_caption()))
                                                .font_weight(FontWeight::MEDIUM)
                                                .text_color(c(th.text))
                                                .overflow_hidden()
                                                .text_ellipsis()
                                                .whitespace_nowrap()
                                                .child(ev.provider),
                                        )
                                        .child(
                                            div()
                                                .text_size(px(ui::fs_caption()))
                                                .font_family(mono.clone())
                                                .text_color(c(th.overlay1))
                                                .child(ev.time),
                                        ),
                                )
                                .when(!ev.message.is_empty(), |row| {
                                    row.child(
                                        div()
                                            .text_size(px(ui::fs_small()))
                                            .text_color(c(th.subtext))
                                            .whitespace_normal()
                                            .child(ev.message),
                                    )
                                }),
                        );
                    }
                }
            },
        }
        d.into_any_element()
    }

    fn win_tasks_card(&self, cx: &mut Context<Self>) -> AnyElement {
        let th = cur();
        let mono = ui::mono_family();
        let refresh_btn: AnyElement = if self.busy {
            ui::button_sm_disabled("ht-task-ref", t("hosttools.refresh"), 0)
                .child(ui::spinning_icon(
                    "ht-task-spin",
                    IconName::LoaderCircle,
                    ui::IC_XS,
                    c(th.accent),
                ))
                .into_any_element()
        } else {
            ui::button_sm("ht-task-ref", t("hosttools.refresh"), 0)
                .on_click(cx.listener(|v, _, _, cx| v.refresh(cx)))
                .into_any_element()
        };
        let mut d = Self::card(t("hosttools.win_tasks"), IconName::Clock, None).child(
            div()
                .flex()
                .justify_end()
                .child(refresh_btn),
        );
        match &self.out {
            None => {
                d = d.child(
                    div()
                        .flex()
                        .items_center()
                        .gap_2()
                        .py_2()
                        .child(ui::spinning_icon(
                            "ht-task-load-spin",
                            IconName::LoaderCircle,
                            ui::IC_SM,
                            c(th.accent),
                        ))
                        .child(Self::muted(t("hosttools.loading"))),
                )
            }
            Some(Err(e)) => {
                d = d.child(self.error_block("ht-err-task", e, cx));
            }
            Some(Ok(out)) => match hosttools::parse_win_tasks(out) {
                None => d = d.child(Self::muted(t("hosttools.win_tasks_empty"))),
                Some(rows) if rows.is_empty() => {
                    d = d.child(Self::muted(t("hosttools.win_tasks_empty")))
                }
                Some(rows) => {
                    for (i, task) in rows.into_iter().take(100).enumerate() {
                        let st_l = task.state.to_ascii_lowercase();
                        let col = if st_l.contains("run") {
                            c(th.success)
                        } else if st_l.contains("ready") {
                            c(th.accent)
                        } else if st_l.contains("disabl") {
                            c(th.overlay1)
                        } else {
                            c(th.warning)
                        };
                        let is_disabled = st_l.contains("disabl");
                        let (p1, n1) = (task.path.clone(), task.name.clone());
                        let (p2, n2) = (task.path.clone(), task.name.clone());
                        let meta = format!(
                            "{} {}  ·  {} {}",
                            t("hosttools.task_last_run"),
                            if task.last_run.is_empty() {
                                "—"
                            } else {
                                task.last_run.as_str()
                            },
                            t("hosttools.task_next_run"),
                            if task.next_run.is_empty() {
                                "—"
                            } else {
                                task.next_run.as_str()
                            },
                        );
                        d = d.child(
                            div()
                                .id(("ht-task-row", i))
                                .p(px(6.))
                                .rounded(px(ui::R_SM))
                                .bg(sub_bg())
                                .flex()
                                .flex_col()
                                .gap(px(4.))
                                .child(
                                    div()
                                        .flex()
                                        .items_center()
                                        .gap(px(6.))
                                        .child(
                                            div()
                                                .flex_1()
                                                .min_w_0()
                                                .font_family(mono.clone())
                                                .text_size(px(ui::fs_mono()))
                                                .text_color(c(th.text))
                                                .overflow_hidden()
                                                .text_ellipsis()
                                                .whitespace_nowrap()
                                                .child(task.name),
                                        )
                                        .child(ui::tag(task.state, col)),
                                )
                                .child(
                                    div()
                                        .text_size(px(ui::fs_caption()))
                                        .text_color(c(th.overlay1))
                                        .overflow_hidden()
                                        .text_ellipsis()
                                        .whitespace_nowrap()
                                        .child(meta),
                                )
                                .child(
                                    div()
                                        .flex()
                                        .items_center()
                                        .justify_between()
                                        .gap_1()
                                        .child(
                                            div()
                                                .flex_1()
                                                .min_w_0()
                                                .font_family(mono.clone())
                                                .text_size(px(ui::fs_caption()))
                                                .text_color(c(th.overlay1))
                                                .overflow_hidden()
                                                .text_ellipsis()
                                                .whitespace_nowrap()
                                                .child(task.path),
                                        )
                                        .child(
                                            div()
                                                .flex()
                                                .items_center()
                                                .gap_1()
                                                .child(
                                                    ui::button_sm(
                                                        ("ht-tk-run", i),
                                                        t("hosttools.task_run"),
                                                        0,
                                                    )
                                                    .on_click(cx.listener(move |v, _, _, cx| {
                                                        v.act(
                                                            Action::WinTask {
                                                                verb: "run",
                                                                path: p1.clone(),
                                                                name: n1.clone(),
                                                            },
                                                            cx,
                                                        )
                                                    })),
                                                )
                                                .child(
                                                    ui::button_sm(
                                                        ("ht-tk-tog", i),
                                                        if is_disabled {
                                                            t("hosttools.task_enable")
                                                        } else {
                                                            t("hosttools.task_disable")
                                                        },
                                                        if is_disabled { 1 } else { 2 },
                                                    )
                                                    .on_click(cx.listener(move |v, _, _, cx| {
                                                        v.act(
                                                            Action::WinTask {
                                                                verb: if is_disabled {
                                                                    "enable"
                                                                } else {
                                                                    "disable"
                                                                },
                                                                path: p2.clone(),
                                                                name: n2.clone(),
                                                            },
                                                            cx,
                                                        )
                                                    })),
                                                ),
                                        ),
                                ),
                        );
                    }
                }
            },
        }
        d.into_any_element()
    }

    fn win_iis_card(&self, cx: &mut Context<Self>) -> AnyElement {
        let th = cur();
        let mono = ui::mono_family();
        let refresh_btn: AnyElement = if self.busy {
            ui::button_sm_disabled("ht-iis-ref", t("hosttools.refresh"), 0)
                .child(ui::spinning_icon(
                    "ht-iis-spin",
                    IconName::LoaderCircle,
                    ui::IC_XS,
                    c(th.accent),
                ))
                .into_any_element()
        } else {
            ui::button_sm("ht-iis-ref", t("hosttools.refresh"), 0)
                .on_click(cx.listener(|v, _, _, cx| v.refresh(cx)))
                .into_any_element()
        };
        let mut d = Self::card(t("hosttools.win_iis"), IconName::Globe, None).child(
            div()
                .flex()
                .justify_end()
                .child(refresh_btn),
        );
        match &self.out {
            None => {
                d = d.child(
                    div()
                        .flex()
                        .items_center()
                        .gap_2()
                        .py_2()
                        .child(ui::spinning_icon(
                            "ht-iis-load-spin",
                            IconName::LoaderCircle,
                            ui::IC_SM,
                            c(th.accent),
                        ))
                        .child(Self::muted(t("hosttools.loading"))),
                )
            }
            Some(Err(e)) => {
                d = d.child(self.error_block("ht-err-iis", e, cx));
            }
            Some(Ok(out)) => match hosttools::parse_win_iis(out) {
                None => d = d.child(Self::muted(t("hosttools.iis_not_installed"))),
                Some(snap) if !snap.available => {
                    d = d.child(
                        div()
                            .p_3()
                            .rounded(px(ui::R_MD))
                            .bg(sub_bg())
                            .flex()
                            .flex_col()
                            .items_center()
                            .gap_2()
                            .child(icon(IconName::Globe, ui::IC_MD, c(th.overlay1)))
                            .child(Self::muted(t("hosttools.iis_not_installed"))),
                    );
                }
                Some(snap) => {
                    d = d.child(
                        div()
                            .text_size(px(ui::fs_caption()))
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(c(th.subtext))
                            .child(t("hosttools.iis_sites")),
                    );
                    if snap.sites.is_empty() {
                        d = d.child(Self::muted(t("hosttools.iis_no_sites")));
                    }
                    for (i, site) in snap.sites.into_iter().enumerate() {
                        let started = site.state.eq_ignore_ascii_case("started");
                        let col = if started { c(th.success) } else { c(th.overlay1) };
                        let n1 = site.name.clone();
                        let n2 = site.name.clone();
                        d = d.child(
                            div()
                                .id(("ht-iis-site", i))
                                .p(px(6.))
                                .rounded(px(ui::R_SM))
                                .bg(sub_bg())
                                .flex()
                                .flex_col()
                                .gap(px(4.))
                                .child(
                                    div()
                                        .flex()
                                        .items_center()
                                        .gap(px(6.))
                                        .child(div().size(px(6.)).rounded_full().bg(col))
                                        .child(
                                            div()
                                                .flex_1()
                                                .min_w_0()
                                                .font_family(mono.clone())
                                                .text_size(px(ui::fs_mono()))
                                                .text_color(c(th.text))
                                                .overflow_hidden()
                                                .text_ellipsis()
                                                .whitespace_nowrap()
                                                .child(site.name),
                                        )
                                        .child(ui::tag(site.state, col)),
                                )
                                .when(!site.bindings.is_empty() || !site.app_pool.is_empty(), |r| {
                                    r.child(
                                        div()
                                            .text_size(px(ui::fs_caption()))
                                            .text_color(c(th.overlay1))
                                            .overflow_hidden()
                                            .text_ellipsis()
                                            .whitespace_nowrap()
                                            .child(format!("{} · {}", site.app_pool, site.bindings)),
                                    )
                                })
                                .child(
                                    div()
                                        .flex()
                                        .justify_end()
                                        .gap_1()
                                        .when(!started, |r| {
                                            r.child(
                                                ui::button_sm(
                                                    ("ht-iis-sstart", i),
                                                    t("hosttools.start"),
                                                    1,
                                                )
                                                .on_click(cx.listener(move |v, _, _, cx| {
                                                    v.act(
                                                        Action::WinIisSite {
                                                            verb: "start",
                                                            name: n1.clone(),
                                                        },
                                                        cx,
                                                    )
                                                })),
                                            )
                                        })
                                        .when(started, |r| {
                                            r.child(
                                                ui::button_sm(
                                                    ("ht-iis-sstop", i),
                                                    t("hosttools.stop"),
                                                    2,
                                                )
                                                .on_click(cx.listener(move |v, _, _, cx| {
                                                    v.act(
                                                        Action::WinIisSite {
                                                            verb: "stop",
                                                            name: n2.clone(),
                                                        },
                                                        cx,
                                                    )
                                                })),
                                            )
                                        }),
                                ),
                        );
                    }

                    d = d.child(
                        div()
                            .pt_1()
                            .text_size(px(ui::fs_caption()))
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(c(th.subtext))
                            .child(t("hosttools.iis_pools")),
                    );
                    if snap.app_pools.is_empty() {
                        d = d.child(Self::muted(t("hosttools.iis_no_pools")));
                    }
                    for (i, pool) in snap.app_pools.into_iter().enumerate() {
                        let started = pool.state.eq_ignore_ascii_case("started");
                        let col = if started { c(th.success) } else { c(th.overlay1) };
                        let (p1, p2, p3) =
                            (pool.name.clone(), pool.name.clone(), pool.name.clone());
                        d = d.child(
                            div()
                                .id(("ht-iis-pool", i))
                                .p(px(6.))
                                .rounded(px(ui::R_SM))
                                .bg(sub_bg())
                                .flex()
                                .flex_col()
                                .gap(px(4.))
                                .child(
                                    div()
                                        .flex()
                                        .items_center()
                                        .gap(px(6.))
                                        .child(div().size(px(6.)).rounded_full().bg(col))
                                        .child(
                                            div()
                                                .flex_1()
                                                .min_w_0()
                                                .font_family(mono.clone())
                                                .text_size(px(ui::fs_mono()))
                                                .text_color(c(th.text))
                                                .overflow_hidden()
                                                .text_ellipsis()
                                                .whitespace_nowrap()
                                                .child(pool.name),
                                        )
                                        .when(!pool.runtime.is_empty(), |r| {
                                            r.child(ui::tag(pool.runtime, c(th.overlay1)))
                                        })
                                        .child(ui::tag(pool.state, col)),
                                )
                                .child(
                                    div()
                                        .flex()
                                        .justify_end()
                                        .gap_1()
                                        .when(!started, |r| {
                                            r.child(
                                                ui::button_sm(
                                                    ("ht-iis-pstart", i),
                                                    t("hosttools.start"),
                                                    1,
                                                )
                                                .on_click(cx.listener(move |v, _, _, cx| {
                                                    v.act(
                                                        Action::WinIisPool {
                                                            verb: "start",
                                                            name: p1.clone(),
                                                        },
                                                        cx,
                                                    )
                                                })),
                                            )
                                        })
                                        .when(started, |r| {
                                            r.child(
                                                ui::button_sm(
                                                    ("ht-iis-precyc", i),
                                                    t("hosttools.iis_recycle"),
                                                    0,
                                                )
                                                .on_click(cx.listener(move |v, _, _, cx| {
                                                    v.act(
                                                        Action::WinIisPool {
                                                            verb: "recycle",
                                                            name: p2.clone(),
                                                        },
                                                        cx,
                                                    )
                                                })),
                                            )
                                            .child(
                                                ui::button_sm(
                                                    ("ht-iis-pstop", i),
                                                    t("hosttools.stop"),
                                                    2,
                                                )
                                                .on_click(cx.listener(move |v, _, _, cx| {
                                                    v.act(
                                                        Action::WinIisPool {
                                                            verb: "stop",
                                                            name: p3.clone(),
                                                        },
                                                        cx,
                                                    )
                                                })),
                                            )
                                        }),
                                ),
                        );
                    }
                }
            },
        }
        d.into_any_element()
    }

    /// Services / containers: loaded only when the user picks one (or rendered standalone on Windows).
    fn extra_card(&self, standalone: bool, cx: &mut Context<Self>) -> AnyElement {
        let th = cur();
        let mono = ui::mono_family();
        let mut d = if standalone {
            let (title, ic) = if self.tab == Tab::Docker {
                ("Docker", IconName::Container)
            } else {
                (t("hosttools.services"), IconName::Settings2)
            };
            let refresh_btn: AnyElement = if self.busy {
                ui::button_sm_disabled("ht-svc-ref", t("hosttools.refresh"), 0)
                    .child(ui::spinning_icon(
                        "ht-svc-spin",
                        IconName::LoaderCircle,
                        ui::IC_XS,
                        c(th.accent),
                    ))
                    .into_any_element()
            } else {
                ui::button_sm("ht-svc-ref", t("hosttools.refresh"), 0)
                    .on_click(cx.listener(|v, _, _, cx| v.refresh(cx)))
                    .into_any_element()
            };
            Self::card(title, ic, None).child(div().flex().justify_end().child(refresh_btn))
        } else {
            let tabs = [
                ("services".to_string(), t("hosttools.services").to_string()),
                ("docker".to_string(), "Docker".to_string()),
            ];
            let me = cx.entity();
            // 未选择时不高亮任何一项
            let selected = if self.out.is_none() {
                ""
            } else if self.tab == Tab::Docker {
                "docker"
            } else {
                "services"
            };
            let head = ui::segmented("ht-tab", &tabs, selected, move |v, _w, cx| {
                me.update(cx, |this, cx| {
                    this.set_tab(
                        if v == "docker" {
                            Tab::Docker
                        } else {
                            Tab::Services
                        },
                        cx,
                    )
                });
            });
            Self::card(t("hosttools.more"), IconName::Settings2, None).child(head)
        };
        let row = || {
            div()
                .flex()
                .items_center()
                .gap_2()
                .text_size(px(ui::fs_small()))
                .text_color(c(th.text))
        };
        match &self.out {
            None if self.busy => d = d.child(Self::muted(t("hosttools.loading"))),
            None => d = d.child(Self::muted(t("hosttools.pick"))),
            Some(Err(e)) => {
                d = d.child(self.error_block("ht-err-extra", e, cx));
            }
            Some(Ok(out)) => match self.tab {
                Tab::Docker => match hosttools::parse_docker(out) {
                    Err(e) => d = d.child(Self::muted(tf("hosttools.no_docker", &[("out", &e)]))),
                    Ok(cs) => {
                        if cs.is_empty() {
                            d = d.child(Self::muted(t("hosttools.no_containers")));
                        }
                        for (i, k) in cs.into_iter().enumerate() {
                            let (a, b, l) = (k.id.clone(), k.id.clone(), k.id.clone());
                            let col = if k.state == "running" {
                                c(th.success)
                            } else {
                                c(th.overlay1)
                            };
                            d = d.child(
                                row()
                                    .child(div().size(px(6.)).rounded_full().bg(col))
                                    .child(
                                        div()
                                            .flex_1()
                                            .min_w_0()
                                            .overflow_hidden()
                                            .text_ellipsis()
                                            .whitespace_nowrap()
                                            .child(k.name),
                                    )
                                    .child(
                                        ui::button_sm(("ht-dl", i), t("hosttools.logs"), 3)
                                            .on_click(cx.listener(move |v, _, _, cx| {
                                                v.act(
                                                    Action::Docker {
                                                        verb: "logs",
                                                        id: l.clone(),
                                                    },
                                                    cx,
                                                )
                                            })),
                                    )
                                    .child(
                                        ui::button_sm(("ht-dr", i), t("hosttools.restart"), 0)
                                            .on_click(cx.listener(move |v, _, _, cx| {
                                                v.act(
                                                    Action::Docker {
                                                        verb: "restart",
                                                        id: a.clone(),
                                                    },
                                                    cx,
                                                )
                                            })),
                                    )
                                    .child(
                                        ui::button_sm(("ht-ds", i), t("hosttools.stop"), 2)
                                            .on_click(cx.listener(move |v, _, _, cx| {
                                                v.act(
                                                    Action::Docker {
                                                        verb: "stop",
                                                        id: b.clone(),
                                                    },
                                                    cx,
                                                )
                                            })),
                                    ),
                            );
                        }
                    }
                },
                _ => match hosttools::parse_services(out) {
                    None => {
                        d = d.child(Self::muted(tf(
                            "hosttools.no_systemd",
                            &[("out", &out.lines().next().unwrap_or(""))],
                        )))
                    }
                    Some(svcs) => {
                        for (i, s) in svcs.into_iter().enumerate().take(60) {
                            let (u0, u1, u2) = (s.unit.clone(), s.unit.clone(), s.unit.clone());
                            let is_active = s.active == "active";
                            let col = if is_active {
                                c(th.success)
                            } else if s.active == "failed" {
                                c(th.error)
                            } else {
                                c(th.overlay1)
                            };
                            d = d.child(
                                row()
                                    .font_family(mono.clone())
                                    .text_size(px(ui::fs_mono()))
                                    .child(div().size(px(6.)).rounded_full().bg(col))
                                    .child(
                                        div()
                                            .flex_1()
                                            .min_w_0()
                                            .overflow_hidden()
                                            .text_ellipsis()
                                            .whitespace_nowrap()
                                            .child(s.unit),
                                    )
                                    .when(!is_active, |r| {
                                        r.child(
                                            ui::button_sm(("ht-sa", i), t("hosttools.start"), 1)
                                                .on_click(cx.listener(move |v, _, _, cx| {
                                                    v.act(
                                                        Action::Service {
                                                            verb: "start",
                                                            unit: u0.clone(),
                                                        },
                                                        cx,
                                                    )
                                                })),
                                        )
                                    })
                                    .child(
                                        ui::button_sm(("ht-rs", i), t("hosttools.restart"), 0)
                                            .on_click(cx.listener(move |v, _, _, cx| {
                                                v.act(
                                                    Action::Service {
                                                        verb: "restart",
                                                        unit: u1.clone(),
                                                    },
                                                    cx,
                                                )
                                            })),
                                    )
                                    .when(is_active, |r| {
                                        r.child(
                                            ui::button_sm(("ht-st", i), t("hosttools.stop"), 2)
                                                .on_click(cx.listener(move |v, _, _, cx| {
                                                    v.act(
                                                        Action::Service {
                                                            verb: "stop",
                                                            unit: u2.clone(),
                                                        },
                                                        cx,
                                                    )
                                                })),
                                        )
                                    }),
                            );
                        }
                    }
                },
            },
        }
        d.into_any_element()
    }
}

impl Render for HostToolsView {
    fn render(&mut self, _w: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        if self.winrm_primary_missing_sidecar() {
            return div()
                .id("ht-scroll")
                .size_full()
                .min_h_0()
                .overflow_y_scroll()
                .flex()
                .flex_col()
                .p_4()
                .child(self.missing_winops_card(cx));
        }
        let th = cur();
        let gap = px(crate::card_layout::CARD_PAD);
        let pending = self.pending.clone().map(|(_, cmd, why)| {
            div()
                .p_2()
                .rounded(px(crate::card_layout::SUB_RADIUS))
                .bg(c(th.warning).opacity(0.1))
                .border_1()
                .border_color(c(th.warning).opacity(0.6))
                .flex()
                .flex_col()
                .gap_2()
                .text_size(px(ui::fs_body()))
                .text_color(c(th.text))
                .child(
                    div()
                        .flex()
                        .gap_2()
                        .child(icon(IconName::ShieldCheck, ui::IC_MD, c(th.warning)))
                        .child(
                            div()
                                .flex_1()
                                .child(tf("hosttools.confirm", &[("cmd", &cmd), ("why", &why)])),
                        ),
                )
                .child(
                    div()
                        .flex()
                        .gap_2()
                        .justify_end()
                        .child(ui::button("ht-no", t("ui.deny"), 3).on_click(cx.listener(
                            |v, _, _, cx| {
                                if let Some((_, c2, _)) = v.pending.take() {
                                    let _ = crate::audit_log().append(
                                        "hosttools.approval",
                                        "user",
                                        &format!("deny command={c2:?}"),
                                    );
                                }
                                cx.notify();
                            },
                        )))
                        .child(ui::button("ht-ok", t("ui.allow"), 1).on_click(cx.listener(
                            move |v, _, _, cx| {
                                let c2 = cmd.clone();
                                let _ = crate::audit_log().append(
                                    "hosttools.approval",
                                    "user",
                                    &format!("allow command={c2:?}"),
                                );
                                v.execute(c2, "user", cx);
                            },
                        ))),
                )
        });
        let note = self.note.clone().map(|(m, err)| {
            div()
                .p_2()
                .rounded(px(crate::card_layout::SUB_RADIUS))
                .bg(sub_bg())
                .text_size(px(ui::fs_small()))
                .text_color(if err { c(th.error) } else { c(th.subtext) })
                .child(m)
        });
        if self.is_windows {
            let tab_bar = self.windows_tab_bar(cx);
            let mut body_items: Vec<AnyElement> = Vec::new();
            match self.tab {
                Tab::Monitor => body_items.extend(self.stat_cards(false, cx)),
                Tab::Processes => {
                    if let Some(p) = self.process_card(40, cx) {
                        body_items.push(p);
                    }
                }
                Tab::WinEvents => body_items.push(self.win_events_card(cx)),
                Tab::WinTasks => body_items.push(self.win_tasks_card(cx)),
                Tab::WinIis => body_items.push(self.win_iis_card(cx)),
                Tab::Services | Tab::Docker => body_items.push(self.extra_card(true, cx)),
            }
            return div()
                .id("ht-scroll")
                .size_full()
                .min_h_0()
                .overflow_y_scroll()
                .p(gap)
                .flex()
                .flex_col()
                .gap(gap)
                .child(tab_bar)
                .children(pending)
                .children(note)
                .children(body_items);
        }
        let cards = self.stat_cards(true, cx);
        let extra = self.extra_card(false, cx);
        div()
            .id("ht-scroll")
            .size_full()
            .min_h_0()
            .overflow_y_scroll()
            .p(gap)
            .flex()
            .flex_col()
            .gap(gap)
            .children(pending)
            .children(note)
            .children(cards)
            .child(extra)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn winrm_script_unwrap_and_json_roundtrip() {
        let cmd = r#"powershell.exe -NoProfile -NonInteractive -Command "Restart-Service -Name 'W3SVC' -ErrorAction Stop""#;
        assert_eq!(
            unwrap_winrm_script(cmd),
            "Restart-Service -Name 'W3SVC' -ErrorAction Stop"
        );
        let raw_ps = "Restart-Service -Name 'MSSQL$SQLEXPRESS' -ErrorAction Stop";
        let encoded = hosttools::powershell_encoded_command(raw_ps);
        assert_eq!(unwrap_winrm_script(&encoded), raw_ps);
        assert_eq!(unwrap_winrm_script("docker ps -a"), "docker ps -a");

        let sample = hosttools::WinMonitorSample {
            cpu_pct: Some(37.0),
            monitor: hosttools::Monitor {
                cpus: 8,
                mem_total_kb: 16_000_000,
                mem_avail_kb: 8_000_000,
                uptime: "up 2 days".into(),
                disks: vec![hosttools::Disk {
                    mount: "C:".into(),
                    size_kb: 100_000,
                    used_kb: 40_000,
                    pct: 40,
                }],
                ..Default::default()
            },
        };
        let json = winrm_monitor_to_json(&sample);
        let parsed = hosttools::parse_win_monitor(&json).expect("roundtrip monitor");
        assert_eq!(parsed.cpu_pct, Some(37.0));
        assert_eq!(parsed.monitor.cpus, 8);
        assert_eq!(parsed.monitor.disks.len(), 1);
    }

    #[test]
    fn winrm_primary_detection_respects_default_connect() {
        let mut winrm_host = HostEntry::default();
        winrm_host.default_connect = Some("winrm".into());
        assert!(is_winrm_primary_entry(Some(&winrm_host)));

        let mut ssh_with_winrm = HostEntry::default();
        ssh_with_winrm.winrm_port = Some(5985);
        assert!(!is_winrm_primary_entry(Some(&ssh_with_winrm)));

        let mut rdp_host = HostEntry::default();
        rdp_host.default_connect = Some("rdp".into());
        assert!(!is_winrm_primary_entry(Some(&rdp_host)));

        // Explicit entry takes precedence over fallback guessing when multiple entries share an IP.
        let chosen = Some(winrm_host.clone()).or(Some(rdp_host));
        assert!(is_winrm_primary_entry(chosen.as_ref()));

        assert!(!is_winrm_primary_entry(None));
    }
}
