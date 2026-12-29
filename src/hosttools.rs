//! Host-side tools (PRD 3.8 P2): monitor, processes, services and Docker on the focused host.
//! Reads run fixed, read-only commands; every write (kill, service / container actions) is
//! built from validated arguments and goes through the permission engine before it runs.

use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Tab {
    Monitor,
    Processes,
    Services,
    Docker,
    WinEvents,
    WinTasks,
    WinIis,
}

/// Encode a PowerShell script as UTF-16LE standard Base64 (for `-EncodedCommand`).
pub fn encode_powershell_script(script: &str) -> String {
    use base64::Engine as _;
    let bytes: Vec<u8> = script
        .encode_utf16()
        .flat_map(u16::to_le_bytes)
        .collect();
    base64::engine::general_purpose::STANDARD.encode(bytes)
}

/// Wrap a PowerShell script in a shell-safe `-EncodedCommand` invocation that runs identically
/// whether Windows OpenSSH uses `cmd.exe`, `powershell.exe`, or `pwsh.exe` as its default shell.
pub fn powershell_encoded_command(script: &str) -> String {
    format!(
        "powershell.exe -NoProfile -NonInteractive -ExecutionPolicy Bypass -EncodedCommand {}",
        encode_powershell_script(script)
    )
}

const WIN_MONITOR_SCRIPT: &str = r#"$os=Get-CimInstance Win32_OperatingSystem;$cs=Get-CimInstance Win32_ComputerSystem;$cpu=(Get-CimInstance Win32_Processor|Measure-Object -Property LoadPercentage -Average).Average;$up=[int][math]::Max(0,((Get-Date)-$os.LastBootUpTime).TotalSeconds);$st=[uint64][math]::Max(0,[int64]$os.TotalVirtualMemorySize-[int64]$os.TotalVisibleMemorySize);$sf=[uint64][math]::Max(0,[int64]$os.FreeVirtualMemory-[int64]$os.FreePhysicalMemory);$disks=@(Get-CimInstance Win32_LogicalDisk -Filter 'DriveType=3'|ForEach-Object{$sz=[uint64][math]::Floor($_.Size/1024);$fr=[uint64][math]::Floor($_.FreeSpace/1024);$u=$sz-$fr;@{mount=$_.DeviceID;size_kb=$sz;used_kb=$u;pct=$(if($sz -gt 0){[int][math]::Round($u*100/$sz)}else{0})}});@{cpu=$cpu;cpus=[int]$cs.NumberOfLogicalProcessors;mem_total_kb=[uint64]$os.TotalVisibleMemorySize;mem_avail_kb=[uint64]$os.FreePhysicalMemory;swap_total_kb=$st;swap_free_kb=$sf;uptime_secs=$up;disks=$disks}|ConvertTo-Json -Compress -Depth 4"#;

const WIN_PROCESSES_SCRIPT: &str = r#"$mem=(Get-CimInstance Win32_OperatingSystem).TotalVisibleMemorySize;@(Get-Process|Sort-Object -Property CPU -Descending|Select-Object -First 40|ForEach-Object{$rss=[uint64][math]::Floor($_.WorkingSet64/1024);$mp=if($mem -gt 0){[math]::Round($rss*100/$mem,1)}else{0};@{pid=[uint32]$_.Id;user='-';cpu=[math]::Round([double]($_.CPU),1);mem=$mp;rss_kb=$rss;comm=$_.ProcessName}})|ConvertTo-Json -Compress"#;

const WIN_SERVICES_SCRIPT: &str = r#"@(Get-Service|Select-Object -First 200|ForEach-Object{$st=$_.Status.ToString().ToLower();@{unit=$_.Name;load=$_.StartType.ToString().ToLower();active=$(if($st -eq 'running'){'active'}else{'inactive'});sub=$st;desc=$_.DisplayName}})|ConvertTo-Json -Compress"#;

const WIN_NET_SCRIPT: &str = r#"@(Get-NetAdapterStatistics|ForEach-Object{@{name=$_.Name;rx=[uint64]$_.ReceivedBytes;tx=[uint64]$_.SentBytes}})|ConvertTo-Json -Compress"#;

const WIN_TASKS_SCRIPT: &str = r#"@(Get-ScheduledTask -ErrorAction SilentlyContinue|Select-Object -First 150|ForEach-Object{$i=$null;try{$i=Get-ScheduledTaskInfo -TaskName $_.TaskName -TaskPath $_.TaskPath -ErrorAction SilentlyContinue}catch{};@{name=$_.TaskName;path=$_.TaskPath;state=$_.State.ToString();last_run=$(if($i -and $i.LastRunTime -and $i.LastRunTime.Year -gt 1900){$i.LastRunTime.ToString('s')}else{''});next_run=$(if($i -and $i.NextRunTime -and $i.NextRunTime.Year -gt 1900){$i.NextRunTime.ToString('s')}else{''});last_result=$(if($i){[int64]$i.LastTaskResult}else{0})}})|ConvertTo-Json -Compress"#;

const WIN_IIS_SCRIPT: &str = r#"if(-not(Get-Module -ListAvailable -Name WebAdministration)){@{available=$false;sites=@();app_pools=@()}|ConvertTo-Json -Compress}else{Import-Module WebAdministration -ErrorAction SilentlyContinue;$sites=@(Get-Website -ErrorAction SilentlyContinue|ForEach-Object{$b=@($_.Bindings.Collection|ForEach-Object{"$($_.protocol):$($_.bindingInformation)"}) -join ', ';@{name=$_.Name;id=[uint64]$_.ID;state=$_.State.ToString();bindings=$b;app_pool=$_.applicationPool}});$pools=@(Get-ChildItem IIS:\AppPools -ErrorAction SilentlyContinue|ForEach-Object{@{name=$_.Name;state=$_.State.ToString();runtime=[string]$_.managedRuntimeVersion}});@{available=$true;sites=$sites;app_pools=$pools}|ConvertTo-Json -Compress -Depth 4}"#;

/// PowerShell-over-SSH command emitting compact JSON for Windows CPU/RAM/Disk/Uptime.
pub fn win_monitor_command() -> String {
    powershell_encoded_command(WIN_MONITOR_SCRIPT)
}

/// PowerShell-over-SSH command emitting compact JSON for top Windows processes.
pub fn win_processes_command() -> String {
    powershell_encoded_command(WIN_PROCESSES_SCRIPT)
}

/// PowerShell-over-SSH command emitting compact JSON for Windows services.
pub fn win_services_command() -> String {
    powershell_encoded_command(WIN_SERVICES_SCRIPT)
}

/// PowerShell-over-SSH command emitting compact JSON for Windows network interface counters.
pub fn win_net_command() -> String {
    powershell_encoded_command(WIN_NET_SCRIPT)
}

fn safe_win_event_log_name(s: &str) -> bool {
    let t = s.trim();
    !t.is_empty()
        && t.len() <= 128
        && !t.starts_with('-')
        && t.chars()
            .all(|c| c.is_ascii_alphanumeric() || " _-/.".contains(c))
}

/// Build the raw PowerShell script querying Windows Event Logs as compact JSON.
/// Reusable by both SSH (`win_events_command`) and WinRM.
pub fn win_events_script(log_name: &str, level: Option<&str>, max_events: u32) -> String {
    let log = if safe_win_event_log_name(log_name) {
        log_name.trim()
    } else {
        "System"
    };
    let max_n = max_events.clamp(1, 500);
    let level_filter = match level
        .map(str::trim)
        .map(str::to_ascii_lowercase)
        .as_deref()
    {
        Some("critical") | Some("1") => ";Level=1",
        Some("error") | Some("2") => ";Level=2",
        Some("warning") | Some("warn") | Some("3") => ";Level=3",
        Some("info") | Some("information") | Some("4") => ";Level=4",
        Some("error_warning") | Some("errors_and_warnings") => ";Level=@(1,2,3)",
        _ => "",
    };
    format!(
        "@(Get-WinEvent -FilterHashtable @{{LogName='{log}'{level_filter}}} -MaxEvents {max_n} -ErrorAction SilentlyContinue|ForEach-Object{{$m=([string]$_.Message -replace '[\\r\\n]+',' ').Trim();if($m.Length -gt 300){{$m=$m.Substring(0,300)}};@{{time=$(if($_.TimeCreated){{$_.TimeCreated.ToString('s')}}else{{''}});level=$(if($_.LevelDisplayName){{[string]$_.LevelDisplayName}}else{{[string]$_.Level}});provider=[string]$_.ProviderName;id=[uint32]$_.Id;message=$m}}}})|ConvertTo-Json -Compress"
    )
}

/// PowerShell-over-SSH command emitting compact JSON for Windows Event Logs.
pub fn win_events_command(log_name: &str, level: Option<&str>, max_events: u32) -> String {
    powershell_encoded_command(&win_events_script(log_name, level, max_events))
}

/// Raw PowerShell script listing Windows Scheduled Tasks as compact JSON.
pub fn win_tasks_script() -> &'static str {
    WIN_TASKS_SCRIPT
}

/// PowerShell-over-SSH command emitting compact JSON for Windows Scheduled Tasks.
pub fn win_tasks_command() -> String {
    powershell_encoded_command(WIN_TASKS_SCRIPT)
}

/// Raw PowerShell script listing IIS Websites & Application Pools as compact JSON.
pub fn win_iis_script() -> &'static str {
    WIN_IIS_SCRIPT
}

/// PowerShell-over-SSH command emitting compact JSON for Windows IIS Sites & AppPools.
pub fn win_iis_command() -> String {
    powershell_encoded_command(WIN_IIS_SCRIPT)
}

/// OS-aware network counter command.
pub fn net_command_for_os(is_windows: bool) -> String {
    if is_windows {
        win_net_command()
    } else {
        NET_COMMAND.to_string()
    }
}

impl Tab {
    pub const ALL: [Tab; 4] = [Tab::Monitor, Tab::Processes, Tab::Services, Tab::Docker];
    pub const WINDOWS_ALL: [Tab; 7] = [
        Tab::Monitor,
        Tab::Processes,
        Tab::Services,
        Tab::WinEvents,
        Tab::WinTasks,
        Tab::WinIis,
        Tab::Docker,
    ];
    pub const WINDOWS_EXTRA: [Tab; 4] = [
        Tab::Services,
        Tab::WinEvents,
        Tab::WinTasks,
        Tab::WinIis,
    ];
    /// Read-only command producing this tab's data (Linux / POSIX default).
    pub fn read_command(self) -> &'static str {
        match self {
            Tab::Monitor => "cat /proc/loadavg; echo ---; cat /proc/meminfo; echo ---; df -P -k -x tmpfs -x devtmpfs -x overlay 2>/dev/null || df -P -k; echo ---; nproc 2>/dev/null; uptime -p 2>/dev/null || true",
            Tab::Processes => "ps -eo pid=,user=,pcpu=,pmem=,rss=,comm= --sort=-pcpu 2>/dev/null | head -n 40",
            Tab::Services => "systemctl list-units --type=service --all --no-pager --no-legend --plain 2>&1 | head -n 200",
            Tab::Docker => "docker ps -a --format '{{.ID}}\\t{{.Names}}\\t{{.Image}}\\t{{.State}}\\t{{.Status}}' 2>&1",
            Tab::WinEvents | Tab::WinTasks | Tab::WinIis => "echo 'Windows-only tab'",
        }
    }
    /// OS-aware read-only command for this tab (PowerShell-over-SSH JSON on Windows, Linux CLI otherwise).
    pub fn read_command_for_os(self, is_windows: bool) -> String {
        if !is_windows {
            return self.read_command().to_string();
        }
        match self {
            Tab::Monitor => win_monitor_command(),
            Tab::Processes => win_processes_command(),
            Tab::Services => win_services_command(),
            Tab::Docker => self.read_command().to_string(),
            Tab::WinEvents => win_events_command("System", None, 50),
            Tab::WinTasks => win_tasks_command(),
            Tab::WinIis => win_iis_command(),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MemPressureLevel {
    Normal,
    Warning,
    Critical,
}

impl MemPressureLevel {
    pub fn from_raw(raw: i32, frac: f32) -> Self {
        match raw {
            1 => Self::Normal,
            2 => Self::Warning,
            4 => Self::Critical,
            _ if frac > 0.9 => Self::Critical,
            _ if frac > 0.7 => Self::Warning,
            _ => Self::Normal,
        }
    }

    pub fn raw(self) -> i32 {
        match self {
            Self::Normal => 1,
            Self::Warning => 2,
            Self::Critical => 4,
        }
    }

    pub fn label_key(self) -> &'static str {
        match self {
            Self::Normal => "hoststats.pressure_normal",
            Self::Warning => "hoststats.pressure_warning",
            Self::Critical => "hoststats.pressure_critical",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct MemPressure {
    /// 0.0–1.0 pressure share (on macOS, derived from `100 - kern.memorystatus_level`).
    pub frac: f32,
    pub level: MemPressureLevel,
}

#[derive(Debug, Clone, PartialEq, Default)]
pub struct Monitor {
    pub load: [f32; 3],
    pub cpus: u32,
    pub mem_total_kb: u64,
    pub mem_avail_kb: u64,
    pub mem_pressure: Option<MemPressure>,
    pub swap_total_kb: u64,
    pub swap_free_kb: u64,
    pub disks: Vec<Disk>,
    pub uptime: String,
}
#[derive(Debug, Clone, PartialEq)]
pub struct Disk {
    pub mount: String,
    pub size_kb: u64,
    pub used_kb: u64,
    pub pct: u8,
}

/// Parsed Windows PowerShell monitor sample (includes CPU% alongside [`Monitor`]).
#[derive(Debug, Clone, PartialEq, Default)]
pub struct WinMonitorSample {
    pub cpu_pct: Option<f32>,
    pub monitor: Monitor,
}

fn format_uptime(secs: u64) -> String {
    let days = secs / 86_400;
    let hours = (secs % 86_400) / 3600;
    let mins = (secs % 3600) / 60;
    let mut parts = Vec::new();
    if days > 0 {
        parts.push(if days == 1 {
            "1 day".to_string()
        } else {
            format!("{days} days")
        });
    }
    if hours > 0 {
        parts.push(if hours == 1 {
            "1 hour".to_string()
        } else {
            format!("{hours} hours")
        });
    }
    if mins > 0 || parts.is_empty() {
        parts.push(if mins == 1 {
            "1 minute".to_string()
        } else {
            format!("{mins} minutes")
        });
    }
    format!("up {}", parts.join(", "))
}

/// Extract the first JSON object or array payload from command output (tolerating preamble lines).
fn find_json_payload(out: &str) -> Option<&str> {
    let t = out.trim().trim_start_matches('\u{feff}');
    if t.starts_with('{') || t.starts_with('[') {
        return Some(t);
    }
    for line in t.lines() {
        let l = line.trim();
        if l.starts_with('{') || l.starts_with('[') {
            return Some(l);
        }
    }
    None
}

fn deserialize_one_or_many<'de, D, T>(deserializer: D) -> Result<Vec<T>, D::Error>
where
    D: serde::Deserializer<'de>,
    T: Deserialize<'de>,
{
    #[derive(Deserialize)]
    #[serde(untagged)]
    enum OneOrMany<T> {
        Many(Vec<T>),
        One(T),
        Null,
    }
    match Option::<OneOrMany<T>>::deserialize(deserializer)? {
        Some(OneOrMany::Many(v)) => Ok(v),
        Some(OneOrMany::One(x)) => Ok(vec![x]),
        Some(OneOrMany::Null) | None => Ok(Vec::new()),
    }
}

#[derive(Deserialize)]
struct WinDiskJson {
    #[serde(alias = "DeviceID")]
    mount: String,
    #[serde(default)]
    size_kb: u64,
    #[serde(default)]
    used_kb: Option<u64>,
    #[serde(default)]
    free_kb: Option<u64>,
    #[serde(default)]
    pct: Option<u8>,
}

#[derive(Deserialize)]
struct WinMonitorJson {
    #[serde(default)]
    cpu: Option<f32>,
    #[serde(default)]
    cpus: u32,
    #[serde(default)]
    mem_total_kb: u64,
    #[serde(default)]
    mem_avail_kb: u64,
    #[serde(default)]
    swap_total_kb: u64,
    #[serde(default)]
    swap_free_kb: u64,
    #[serde(default)]
    uptime_secs: Option<u64>,
    #[serde(default)]
    uptime: Option<String>,
    #[serde(default, deserialize_with = "deserialize_one_or_many")]
    disks: Vec<WinDiskJson>,
}

/// Parse Windows PowerShell JSON monitor output into [`WinMonitorSample`].
pub fn parse_win_monitor(out: &str) -> Option<WinMonitorSample> {
    let json = find_json_payload(out)?;
    if !json.starts_with('{') {
        return None;
    }
    let w: WinMonitorJson = serde_json::from_str(json).ok()?;
    if w.mem_total_kb == 0 && w.cpus == 0 && w.disks.is_empty() && w.cpu.is_none() {
        return None;
    }
    let disks = w
        .disks
        .into_iter()
        .map(|d| {
            let used = d
                .used_kb
                .unwrap_or_else(|| d.size_kb.saturating_sub(d.free_kb.unwrap_or(0)));
            let pct = d.pct.unwrap_or_else(|| {
                if d.size_kb > 0 {
                    ((used as f64 * 100.0 / d.size_kb as f64).round()).min(100.0) as u8
                } else {
                    0
                }
            });
            Disk {
                mount: d.mount,
                size_kb: d.size_kb,
                used_kb: used,
                pct,
            }
        })
        .collect();
    let uptime = w
        .uptime
        .filter(|s| !s.trim().is_empty())
        .or_else(|| w.uptime_secs.map(format_uptime))
        .unwrap_or_default();
    Some(WinMonitorSample {
        cpu_pct: w.cpu.map(|v| v.clamp(0.0, 100.0)),
        monitor: Monitor {
            load: [0.0; 3],
            cpus: w.cpus,
            mem_total_kb: w.mem_total_kb,
            mem_avail_kb: w.mem_avail_kb,
            mem_pressure: None,
            swap_total_kb: w.swap_total_kb,
            swap_free_kb: w.swap_free_kb,
            disks,
            uptime,
        },
    })
}

pub fn parse_monitor(out: &str) -> Monitor {
    if let Some(w) = parse_win_monitor(out) {
        return w.monitor;
    }
    let mut parts = out.split("---\n");
    let mut m = Monitor::default();
    if let Some(l) = parts.next() {
        for (i, v) in l.split_whitespace().take(3).enumerate() {
            m.load[i] = v.parse().unwrap_or(0.0);
        }
    }
    if let Some(mi) = parts.next() {
        let mut pressure_pct: Option<u64> = None;
        let mut pressure_raw: Option<i32> = None;
        for line in mi.lines() {
            let mut it = line.split_whitespace();
            let (k, v) = (
                it.next().unwrap_or(""),
                it.next().and_then(|v| v.parse::<u64>().ok()).unwrap_or(0),
            );
            match k {
                "MemTotal:" => m.mem_total_kb = v,
                "MemAvailable:" => m.mem_avail_kb = v,
                "MemPressure:" => pressure_pct = Some(v.min(100)),
                "MemPressureLevel:" => pressure_raw = Some(v as i32),
                "SwapTotal:" => m.swap_total_kb = v,
                "SwapFree:" => m.swap_free_kb = v,
                _ => {}
            }
        }
        if let Some(pct) = pressure_pct {
            let frac = (pct as f32 / 100.0).clamp(0.0, 1.0);
            m.mem_pressure = Some(MemPressure {
                frac,
                level: MemPressureLevel::from_raw(pressure_raw.unwrap_or(0), frac),
            });
        }
    }
    if let Some(df) = parts.next() {
        for line in df.lines().skip(1) {
            let f: Vec<&str> = line.split_whitespace().collect();
            if f.len() >= 6 {
                if let (Ok(size), Ok(used)) = (f[1].parse(), f[2].parse()) {
                    m.disks.push(Disk {
                        mount: f[5..].join(" "),
                        size_kb: size,
                        used_kb: used,
                        pct: f[4].trim_end_matches('%').parse().unwrap_or(0),
                    });
                }
            }
        }
    }
    if let Some(rest) = parts.next() {
        let mut l = rest.lines();
        m.cpus = l.next().and_then(|x| x.trim().parse().ok()).unwrap_or(0);
        m.uptime = l.next().unwrap_or("").trim().to_string();
    }
    m
}

#[derive(Debug, Clone, PartialEq)]
pub struct Proc {
    pub pid: u32,
    pub user: String,
    pub cpu: f32,
    pub mem: f32,
    pub rss_kb: u64,
    pub comm: String,
}
#[derive(Deserialize)]
struct WinProcJson {
    #[serde(alias = "Id")]
    pid: u32,
    #[serde(default)]
    user: String,
    #[serde(default, alias = "CPU")]
    cpu: Option<f32>,
    #[serde(default)]
    mem: Option<f32>,
    #[serde(default)]
    rss_kb: u64,
    #[serde(alias = "ProcessName")]
    comm: String,
}

/// Parse Windows PowerShell JSON process list (`Get-Process | ... | ConvertTo-Json`).
pub fn parse_win_ps(out: &str) -> Option<Vec<Proc>> {
    let json = find_json_payload(out)?;
    let rows: Vec<WinProcJson> = if json.starts_with('[') {
        serde_json::from_str(json).ok()?
    } else if json.starts_with('{') {
        vec![serde_json::from_str(json).ok()?]
    } else {
        return None;
    };
    Some(
        rows.into_iter()
            .map(|r| Proc {
                pid: r.pid,
                user: if r.user.trim().is_empty() {
                    "-".into()
                } else {
                    r.user
                },
                cpu: r.cpu.unwrap_or(0.0),
                mem: r.mem.unwrap_or(0.0),
                rss_kb: r.rss_kb,
                comm: r.comm,
            })
            .collect(),
    )
}

pub fn parse_ps(out: &str) -> Vec<Proc> {
    if let Some(v) = parse_win_ps(out) {
        return v;
    }
    out.lines()
        .filter_map(|l| {
            let f: Vec<&str> = l.split_whitespace().collect();
            if f.len() < 6 {
                return None;
            }
            Some(Proc {
                pid: f[0].parse().ok()?,
                user: f[1].into(),
                cpu: f[2].parse().unwrap_or(0.0),
                mem: f[3].parse().unwrap_or(0.0),
                rss_kb: f[4].parse().unwrap_or(0),
                comm: f[5..].join(" "),
            })
        })
        .collect()
}

#[derive(Debug, Clone, PartialEq)]
pub struct Service {
    pub unit: String,
    pub load: String,
    pub active: String,
    pub sub: String,
    pub desc: String,
}
#[derive(Deserialize)]
#[serde(untagged)]
enum StrOrInt {
    Str(String),
    Int(i64),
}

impl StrOrInt {
    fn as_service_status(&self) -> String {
        match self {
            StrOrInt::Str(s) => s.trim().to_ascii_lowercase(),
            StrOrInt::Int(n) => match n {
                1 => "stopped",
                2 => "startpending",
                3 => "stoppending",
                4 => "running",
                5 => "continuepending",
                6 => "pausepending",
                7 => "paused",
                _ => "unknown",
            }
            .into(),
        }
    }
    fn as_start_type(&self) -> String {
        match self {
            StrOrInt::Str(s) => s.trim().to_ascii_lowercase(),
            StrOrInt::Int(n) => match n {
                0 => "boot",
                1 => "system",
                2 => "automatic",
                3 => "manual",
                4 => "disabled",
                _ => "unknown",
            }
            .into(),
        }
    }
}

#[derive(Deserialize)]
struct WinServiceJson {
    #[serde(alias = "Name")]
    unit: String,
    #[serde(default, alias = "StartType")]
    load: Option<StrOrInt>,
    #[serde(default)]
    active: Option<String>,
    #[serde(default, alias = "Status")]
    sub: Option<StrOrInt>,
    #[serde(default, alias = "DisplayName")]
    desc: String,
}

/// Parse Windows PowerShell JSON services (`Get-Service | ... | ConvertTo-Json`).
pub fn parse_win_services(out: &str) -> Option<Vec<Service>> {
    let json = find_json_payload(out)?;
    let rows: Vec<WinServiceJson> = if json.starts_with('[') {
        serde_json::from_str(json).ok()?
    } else if json.starts_with('{') {
        vec![serde_json::from_str(json).ok()?]
    } else {
        return None;
    };
    Some(
        rows.into_iter()
            .map(|r| {
                let sub = r
                    .sub
                    .as_ref()
                    .map(StrOrInt::as_service_status)
                    .unwrap_or_else(|| "unknown".into());
                let active = r.active.unwrap_or_else(|| {
                    if sub == "running" {
                        "active".into()
                    } else {
                        "inactive".into()
                    }
                });
                let load = r
                    .load
                    .as_ref()
                    .map(StrOrInt::as_start_type)
                    .unwrap_or_else(|| "loaded".into());
                Service {
                    unit: r.unit,
                    load,
                    active,
                    sub,
                    desc: r.desc,
                }
            })
            .collect(),
    )
}

/// `systemctl … --plain --no-legend` or Windows `Get-Service` JSON; `None` when unavailable.
pub fn parse_services(out: &str) -> Option<Vec<Service>> {
    if let Some(v) = parse_win_services(out) {
        return Some(v);
    }
    if out.contains("System has not been booted with systemd")
        || out.contains("command not found")
        || out.contains("Failed to connect to bus")
    {
        return None;
    }
    Some(
        out.lines()
            .filter_map(|l| {
                let f: Vec<&str> = l.split_whitespace().collect();
                (f.len() >= 4 && f[0].ends_with(".service")).then(|| Service {
                    unit: f[0].into(),
                    load: f[1].into(),
                    active: f[2].into(),
                    sub: f[3].into(),
                    desc: f[4..].join(" "),
                })
            })
            .collect(),
    )
}

#[derive(Debug, Clone, PartialEq)]
pub struct Container {
    pub id: String,
    pub name: String,
    pub image: String,
    pub state: String,
    pub status: String,
}
/// `None` when Docker is not installed / not reachable (the error text is shown instead).
pub fn parse_docker(out: &str) -> Result<Vec<Container>, String> {
    let t = out.trim();
    if t.contains("command not found")
        || t.contains("Cannot connect to the Docker daemon")
        || t.contains("permission denied")
    {
        return Err(t.lines().next().unwrap_or("").to_string());
    }
    Ok(t.lines()
        .filter_map(|l| {
            let f: Vec<&str> = l.split('\t').collect();
            (f.len() >= 5).then(|| Container {
                id: f[0].into(),
                name: f[1].into(),
                image: f[2].into(),
                state: f[3].into(),
                status: f[4].into(),
            })
        })
        .collect())
}

/// Windows Event Log row (parsed from PowerShell `Get-WinEvent` JSON or WinRM RPC).
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct WinEventRow {
    #[serde(default)]
    pub time: String,
    #[serde(default)]
    pub level: String,
    #[serde(default)]
    pub provider: String,
    #[serde(default)]
    pub id: u32,
    #[serde(default)]
    pub message: String,
}

#[derive(Deserialize)]
struct WinEventJson {
    #[serde(default, alias = "TimeCreated")]
    time: String,
    #[serde(default, alias = "LevelDisplayName", alias = "Level")]
    level: Option<StrOrInt>,
    #[serde(default, alias = "ProviderName")]
    provider: String,
    #[serde(default, alias = "Id")]
    id: u32,
    #[serde(default, alias = "Message")]
    message: String,
}

#[derive(Deserialize)]
struct WinEventEnvelope {
    #[serde(default, deserialize_with = "deserialize_one_or_many")]
    events: Vec<WinEventJson>,
}

fn format_event_level(v: Option<&StrOrInt>) -> String {
    match v {
        Some(StrOrInt::Str(s)) => {
            let t = s.trim();
            if t.is_empty() {
                "Information".into()
            } else {
                t.to_string()
            }
        }
        Some(StrOrInt::Int(n)) => match *n {
            1 => "Critical",
            2 => "Error",
            3 => "Warning",
            4 => "Information",
            5 => "Verbose",
            _ => "LogAlways",
        }
        .into(),
        None => "Information".into(),
    }
}

/// Parse Windows Event Logs JSON (`Get-WinEvent | ... | ConvertTo-Json` or `winrm.events`).
pub fn parse_win_events(out: &str) -> Option<Vec<WinEventRow>> {
    let json = find_json_payload(out)?;
    let rows: Vec<WinEventJson> = if json.starts_with('[') {
        serde_json::from_str(json).ok()?
    } else if json.starts_with('{') {
        if let Ok(env) = serde_json::from_str::<WinEventEnvelope>(json) {
            if !env.events.is_empty() || json.contains("\"events\"") {
                env.events
            } else {
                vec![serde_json::from_str(json).ok()?]
            }
        } else {
            vec![serde_json::from_str(json).ok()?]
        }
    } else {
        return None;
    };
    Some(
        rows.into_iter()
            .map(|r| WinEventRow {
                time: r.time,
                level: format_event_level(r.level.as_ref()),
                provider: r.provider,
                id: r.id,
                message: r.message,
            })
            .collect(),
    )
}

/// Windows Scheduled Task row (parsed from PowerShell `Get-ScheduledTask` JSON or WinRM RPC).
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct WinTaskRow {
    #[serde(default)]
    pub name: String,
    #[serde(default)]
    pub path: String,
    #[serde(default)]
    pub state: String,
    #[serde(default)]
    pub last_run: String,
    #[serde(default)]
    pub next_run: String,
    #[serde(default)]
    pub last_result: i64,
}

#[derive(Deserialize)]
struct WinTaskJson {
    #[serde(alias = "TaskName")]
    name: String,
    #[serde(default, alias = "TaskPath")]
    path: String,
    #[serde(default, alias = "State")]
    state: Option<StrOrInt>,
    #[serde(default, alias = "LastRunTime")]
    last_run: String,
    #[serde(default, alias = "NextRunTime")]
    next_run: String,
    #[serde(default, alias = "LastTaskResult")]
    last_result: i64,
}

#[derive(Deserialize)]
struct WinTaskEnvelope {
    #[serde(default, deserialize_with = "deserialize_one_or_many")]
    tasks: Vec<WinTaskJson>,
}

fn format_task_state(v: Option<&StrOrInt>) -> String {
    match v {
        Some(StrOrInt::Str(s)) => {
            let t = s.trim();
            if t.is_empty() {
                "Unknown".into()
            } else {
                t.to_string()
            }
        }
        Some(StrOrInt::Int(n)) => match *n {
            1 => "Disabled",
            2 => "Queued",
            3 => "Ready",
            4 => "Running",
            _ => "Unknown",
        }
        .into(),
        None => "Unknown".into(),
    }
}

/// Parse Windows Scheduled Tasks JSON (`Get-ScheduledTask | ... | ConvertTo-Json` or `winrm.tasks`).
pub fn parse_win_tasks(out: &str) -> Option<Vec<WinTaskRow>> {
    let json = find_json_payload(out)?;
    let rows: Vec<WinTaskJson> = if json.starts_with('[') {
        serde_json::from_str(json).ok()?
    } else if json.starts_with('{') {
        if let Ok(env) = serde_json::from_str::<WinTaskEnvelope>(json) {
            if !env.tasks.is_empty() || json.contains("\"tasks\"") {
                env.tasks
            } else {
                vec![serde_json::from_str(json).ok()?]
            }
        } else {
            vec![serde_json::from_str(json).ok()?]
        }
    } else {
        return None;
    };
    Some(
        rows.into_iter()
            .map(|r| WinTaskRow {
                name: r.name,
                path: if r.path.is_empty() {
                    "\\".into()
                } else {
                    r.path
                },
                state: format_task_state(r.state.as_ref()),
                last_run: r.last_run,
                next_run: r.next_run,
                last_result: r.last_result,
            })
            .collect(),
    )
}

/// Windows IIS Website row.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct WinIisSite {
    #[serde(default, alias = "Name")]
    pub name: String,
    #[serde(default, alias = "ID", alias = "Id")]
    pub id: u64,
    #[serde(default, alias = "State")]
    pub state: String,
    #[serde(default, alias = "Bindings")]
    pub bindings: String,
    #[serde(default, alias = "applicationPool", alias = "AppPool")]
    pub app_pool: String,
}

/// Windows IIS Application Pool row.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct WinIisPool {
    #[serde(default, alias = "Name")]
    pub name: String,
    #[serde(default, alias = "State")]
    pub state: String,
    #[serde(default, alias = "managedRuntimeVersion", alias = "Runtime")]
    pub runtime: String,
}

/// Combined IIS Sites & Application Pools snapshot (`available == false` when IIS is not installed).
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct WinIisSnapshot {
    #[serde(default)]
    pub available: bool,
    #[serde(default, deserialize_with = "deserialize_one_or_many")]
    pub sites: Vec<WinIisSite>,
    #[serde(
        default,
        alias = "pools",
        alias = "appPools",
        deserialize_with = "deserialize_one_or_many"
    )]
    pub app_pools: Vec<WinIisPool>,
}

/// Parse Windows IIS Sites & AppPools JSON (`win_iis_command` or `winrm.iis`).
pub fn parse_win_iis(out: &str) -> Option<WinIisSnapshot> {
    let json = find_json_payload(out)?;
    if !json.starts_with('{') {
        return None;
    }
    let mut snap: WinIisSnapshot = serde_json::from_str(json).ok()?;
    if !snap.available && (!snap.sites.is_empty() || !snap.app_pools.is_empty()) {
        snap.available = true;
    }
    Some(snap)
}

/// Write actions. Arguments are validated so the command line cannot be extended.
#[derive(Debug, Clone, PartialEq)]
pub enum Action {
    Kill { pid: u32, force: bool },
    Service { verb: &'static str, unit: String },
    Docker { verb: &'static str, id: String },
    /// Windows Scheduled Task actions (`verb`: `"run"` | `"enable"` | `"disable"`).
    WinTask {
        verb: &'static str,
        path: String,
        name: String,
    },
    /// Windows IIS Website actions (`verb`: `"start"` | `"stop"`).
    WinIisSite { verb: &'static str, name: String },
    /// Windows IIS Application Pool actions (`verb`: `"start"` | `"stop"` | `"recycle"`).
    WinIisPool { verb: &'static str, name: String },
}

fn safe_name(s: &str) -> bool {
    !s.is_empty()
        && s.len() <= 256
        && s.chars()
            .all(|c| c.is_ascii_alphanumeric() || "@._:-".contains(c))
        && !s.starts_with('-')
}

fn safe_win_service_name(s: &str) -> bool {
    !s.is_empty()
        && s.len() <= 256
        && s.chars()
            .all(|c| c.is_ascii_alphanumeric() || "@._-:$".contains(c))
        && !s.starts_with('-')
}

fn safe_win_task_name(s: &str) -> bool {
    let t = s.trim();
    !t.is_empty()
        && t.len() <= 256
        && !t.starts_with('-')
        && !t.contains("..")
        && t.chars()
            .all(|c| c.is_ascii_alphanumeric() || " ._:-()".contains(c))
}

fn safe_win_task_path(s: &str) -> bool {
    let t = s.trim();
    !t.is_empty()
        && t.len() <= 256
        && t.starts_with('\\')
        && !t.contains("..")
        && t.chars()
            .all(|c| c.is_ascii_alphanumeric() || "\\ ._:-()".contains(c))
}

fn safe_win_iis_name(s: &str) -> bool {
    let t = s.trim();
    !t.is_empty()
        && t.len() <= 256
        && !t.starts_with('-')
        && !t.contains("..")
        && t.chars()
            .all(|c| c.is_ascii_alphanumeric() || " ._:-()".contains(c))
}

impl Action {
    pub fn command(&self) -> Result<String, String> {
        self.command_for_os(false)
    }

    /// Build the OS-specific write/read command for this action.
    /// On Windows, uses UTF-16LE Base64 `-EncodedCommand` with strictly validated arguments so
    /// `$` in service names (e.g. `MSSQL$SQLEXPRESS`) or special chars can never expand or inject.
    pub fn command_for_os(&self, is_windows: bool) -> Result<String, String> {
        if is_windows {
            return match self {
                Action::Kill { pid, force } if *pid > 1 && *pid != 4 => {
                    let f = if *force { " -Force" } else { "" };
                    let script = format!("Stop-Process -Id {pid}{f} -ErrorAction Stop");
                    Ok(powershell_encoded_command(&script))
                }
                Action::Kill { .. } => Err("refusing to terminate system pid 0/1/4".into()),
                Action::Service { verb, unit } if safe_win_service_name(unit) => {
                    let cmdlet = match *verb {
                        "start" => "Start-Service",
                        "stop" => "Stop-Service",
                        "restart" => "Restart-Service",
                        "reload" => return Err("reload is not supported for Windows services".into()),
                        _ => return Err("invalid action".into()),
                    };
                    let safe_unit = unit.replace('\'', "''");
                    let script = format!("{cmdlet} -Name '{safe_unit}' -ErrorAction Stop");
                    Ok(powershell_encoded_command(&script))
                }
                Action::Docker { verb, id }
                    if ["start", "stop", "restart", "rm"].contains(verb) && safe_name(id) =>
                {
                    Ok(format!("docker {verb} {id}"))
                }
                Action::Docker { verb: "logs", id } if safe_name(id) => {
                    Ok(format!("docker logs --tail 200 {id}"))
                }
                Action::WinTask { verb, path, name }
                    if safe_win_task_name(name) && (path.trim().is_empty() || safe_win_task_path(path)) =>
                {
                    let cmdlet = match *verb {
                        "run" => "Start-ScheduledTask",
                        "enable" => "Enable-ScheduledTask",
                        "disable" => "Disable-ScheduledTask",
                        _ => return Err("invalid scheduled task action".into()),
                    };
                    let task_path = if path.trim().is_empty() {
                        "\\".to_string()
                    } else {
                        path.trim().replace('\'', "''")
                    };
                    let task_name = name.trim().replace('\'', "''");
                    let script = format!(
                        "{cmdlet} -TaskPath '{task_path}' -TaskName '{task_name}' -ErrorAction Stop"
                    );
                    Ok(powershell_encoded_command(&script))
                }
                Action::WinIisSite { verb, name } if safe_win_iis_name(name) => {
                    let cmdlet = match *verb {
                        "start" => "Start-Website",
                        "stop" => "Stop-Website",
                        _ => return Err("invalid IIS site action".into()),
                    };
                    let site = name.trim().replace('\'', "''");
                    let script = format!(
                        "Import-Module WebAdministration -ErrorAction Stop; {cmdlet} -Name '{site}' -ErrorAction Stop"
                    );
                    Ok(powershell_encoded_command(&script))
                }
                Action::WinIisPool { verb, name } if safe_win_iis_name(name) => {
                    let cmdlet = match *verb {
                        "start" => "Start-WebAppPool",
                        "stop" => "Stop-WebAppPool",
                        "recycle" => "Restart-WebAppPool",
                        _ => return Err("invalid IIS app pool action".into()),
                    };
                    let pool = name.trim().replace('\'', "''");
                    let script = format!(
                        "Import-Module WebAdministration -ErrorAction Stop; {cmdlet} -Name '{pool}' -ErrorAction Stop"
                    );
                    Ok(powershell_encoded_command(&script))
                }
                _ => Err("invalid action".into()),
            };
        }
        match self {
            Action::Kill { pid, force } if *pid > 1 => {
                Ok(format!("kill {}{pid}", if *force { "-9 " } else { "" }))
            }
            Action::Kill { .. } => Err("refusing to signal pid 0/1".into()),
            Action::Service { verb, unit }
                if ["start", "stop", "restart", "reload"].contains(verb) && safe_name(unit) =>
            {
                Ok(format!("sudo -n systemctl {verb} {unit}"))
            }
            Action::Docker { verb, id }
                if ["start", "stop", "restart", "rm"].contains(verb) && safe_name(id) =>
            {
                Ok(format!("docker {verb} {id}"))
            }
            Action::Docker { verb: "logs", id } if safe_name(id) => {
                Ok(format!("docker logs --tail 200 {id}"))
            }
            Action::WinTask { .. } | Action::WinIisSite { .. } | Action::WinIisPool { .. } => {
                Err("Windows-only action".into())
            }
            _ => Err("invalid action".into()),
        }
    }
    /// Reads (docker logs) are R0 and do not need approval.
    pub fn is_write(&self) -> bool {
        !matches!(self, Action::Docker { verb: "logs", .. })
    }
}

/// Read-only network counters (Linux `/proc/net/dev`).
pub const NET_COMMAND: &str = "cat /proc/net/dev 2>/dev/null";
#[derive(Debug, Clone, PartialEq)]
pub struct NetIf {
    pub name: String,
    pub rx: u64,
    pub tx: u64,
}
#[derive(Deserialize)]
struct WinNetJson {
    #[serde(alias = "Name")]
    name: String,
    #[serde(default, alias = "ReceivedBytes")]
    rx: u64,
    #[serde(default, alias = "SentBytes")]
    tx: u64,
}

/// Parse Windows PowerShell JSON network counters (`Get-NetAdapterStatistics | ... | ConvertTo-Json`).
pub fn parse_win_netdev(out: &str) -> Option<Vec<NetIf>> {
    let json = find_json_payload(out)?;
    let rows: Vec<WinNetJson> = if json.starts_with('[') {
        serde_json::from_str(json).ok()?
    } else if json.starts_with('{') {
        vec![serde_json::from_str(json).ok()?]
    } else {
        return None;
    };
    Some(
        rows.into_iter()
            .filter(|r| !r.name.trim().is_empty())
            .map(|r| NetIf {
                name: r.name,
                rx: r.rx,
                tx: r.tx,
            })
            .collect(),
    )
}

/// Interfaces with their byte counters, loopback skipped. Supports Linux `/proc/net/dev` and Windows JSON.
pub fn parse_netdev(out: &str) -> Vec<NetIf> {
    if let Some(v) = parse_win_netdev(out) {
        return v;
    }
    out.lines()
        .filter_map(|l| {
            let (name, rest) = l.split_once(':')?;
            let name = name.trim();
            if name.is_empty() || name == "lo" || name.contains('|') {
                return None;
            }
            let f: Vec<u64> = rest
                .split_whitespace()
                .filter_map(|x| x.parse().ok())
                .collect();
            if f.len() < 9 {
                return None;
            }
            Some(NetIf {
                name: name.into(),
                rx: f[0],
                tx: f[8],
            })
        })
        .collect()
}

#[cfg(test)]
mod tests {
    #[test]
    fn netdev_counters() {
        let out = "Inter-|   Receive                                                |  Transmit\n face |bytes    packets errs drop fifo frame compressed multicast|bytes    packets errs drop fifo colls carrier compressed\n    lo: 100 1 0 0 0 0 0 0 100 1 0 0 0 0 0 0\n  eth0: 123456 10 0 0 0 0 0 0 654321 9 0 0 0 0 0 0\n";
        assert_eq!(
            super::parse_netdev(out),
            vec![super::NetIf {
                name: "eth0".into(),
                rx: 123456,
                tx: 654321
            }]
        );
    }

    use super::*;
    #[test]
    fn parsers_and_actions() {
        let m = parse_monitor("0.52 0.40 0.31 1/234 999\n---\nMemTotal:       16000000 kB\nMemAvailable:    8000000 kB\nSwapTotal: 0 kB\nSwapFree: 0 kB\n---\nFilesystem 1024-blocks Used Available Capacity Mounted on\n/dev/sda1 1000 430 570 43% /\n/dev/sdb1 2000 1000 1000 50% /data disk\n---\n8\nup 3 days\n");
        assert_eq!(m.load, [0.52, 0.40, 0.31]);
        assert_eq!(
            (m.mem_total_kb, m.mem_avail_kb, m.cpus),
            (16000000, 8000000, 8)
        );
        assert_eq!(m.disks.len(), 2);
        assert_eq!(m.disks[1].mount, "/data disk");
        assert_eq!(m.uptime, "up 3 days");
        let p = parse_ps("  101 root  12.5  1.0 20480 nginx: worker\n bad line\n");
        assert_eq!(p.len(), 1);
        assert_eq!((p[0].pid, p[0].comm.as_str()), (101, "nginx: worker"));
        let s = parse_services("ssh.service loaded active running OpenBSD Secure Shell server\ncron.service loaded inactive dead Regular background program\n").unwrap();
        assert_eq!(s.len(), 2);
        assert_eq!(s[1].active, "inactive");
        assert!(parse_services(
            "System has not been booted with systemd as init system (PID 1). Can't operate."
        )
        .is_none());
        let d = parse_docker("abc\tweb\tnginx:1\trunning\tUp 2 hours\n").unwrap();
        assert_eq!(d[0].name, "web");
        assert!(parse_docker("bash: docker: command not found").is_err());
        assert_eq!(
            Action::Kill {
                pid: 4242,
                force: false
            }
            .command()
            .unwrap(),
            "kill 4242"
        );
        assert!(Action::Kill {
            pid: 1,
            force: true
        }
        .command()
        .is_err());
        assert_eq!(
            Action::Service {
                verb: "restart",
                unit: "nginx.service".into()
            }
            .command()
            .unwrap(),
            "sudo -n systemctl restart nginx.service"
        );
        assert!(Action::Service {
            verb: "restart",
            unit: "x; rm -rf /".into()
        }
        .command()
        .is_err());
        assert!(Action::Docker {
            verb: "exec",
            id: "abc".into()
        }
        .command()
        .is_err());
        assert!(!Action::Docker {
            verb: "logs",
            id: "abc".into()
        }
        .is_write());
        // writes are classified as risky by the permission engine (so they ask / are denied in Plan)
        for a in [
            Action::Kill {
                pid: 4242,
                force: false,
            },
            Action::Service {
                verb: "restart",
                unit: "nginx.service".into(),
            },
            Action::Docker {
                verb: "rm",
                id: "abc".into(),
            },
        ] {
            assert!(
                crate::policy::classify(&a.command().unwrap()) >= crate::policy::Risk::R2,
                "{a:?}"
            );
        }
        assert_eq!(
            crate::policy::classify(
                &Action::Docker {
                    verb: "logs",
                    id: "abc".into()
                }
                .command()
                .unwrap()
            ),
            crate::policy::Risk::R0
        );
    }

    #[test]
    fn powershell_encoded_command_roundtrips_utf16le() {
        use base64::Engine as _;
        let script = "Get-Service | ConvertTo-Json -Compress";
        let cmd = powershell_encoded_command(script);
        assert!(cmd.starts_with("powershell.exe -NoProfile -NonInteractive -ExecutionPolicy Bypass -EncodedCommand "));
        let b64 = cmd.rsplit(' ').next().unwrap();
        let bytes = base64::engine::general_purpose::STANDARD.decode(b64).unwrap();
        let units: Vec<u16> = bytes
            .chunks_exact(2)
            .map(|c| u16::from_le_bytes([c[0], c[1]]))
            .collect();
        assert_eq!(String::from_utf16(&units).unwrap(), script);
    }

    fn decode_encoded_ps(cmd: &str) -> String {
        use base64::Engine as _;
        assert!(
            cmd.starts_with(
                "powershell.exe -NoProfile -NonInteractive -ExecutionPolicy Bypass -EncodedCommand "
            ),
            "expected -EncodedCommand invocation, got: {cmd}"
        );
        assert!(
            !cmd.contains("-Command \""),
            "Windows action must not interpolate into -Command double quotes: {cmd}"
        );
        let b64 = cmd.rsplit(' ').next().unwrap();
        let bytes = base64::engine::general_purpose::STANDARD
            .decode(b64)
            .unwrap();
        let units: Vec<u16> = bytes
            .chunks_exact(2)
            .map(|c| u16::from_le_bytes([c[0], c[1]]))
            .collect();
        String::from_utf16(&units).unwrap()
    }

    #[test]
    fn windows_powershell_json_parsers_and_actions() {
        // Monitor JSON (including single-object `disks` quirk from PowerShell ConvertTo-Json)
        let mon_json = r#"{"cpu":23.5,"cpus":8,"mem_total_kb":16777216,"mem_avail_kb":6291456,"swap_total_kb":4194304,"swap_free_kb":2097152,"uptime_secs":90061,"disks":{"mount":"C:","size_kb":104857600,"used_kb":52428800,"pct":50}}"#;
        let sample = parse_win_monitor(mon_json).unwrap();
        assert_eq!(sample.cpu_pct, Some(23.5));
        assert_eq!(sample.monitor.cpus, 8);
        assert_eq!(sample.monitor.mem_total_kb, 16777216);
        assert_eq!(sample.monitor.mem_avail_kb, 6291456);
        assert_eq!(sample.monitor.disks.len(), 1);
        assert_eq!(sample.monitor.disks[0].mount, "C:");
        assert_eq!(sample.monitor.disks[0].pct, 50);
        assert_eq!(sample.monitor.uptime, "up 1 day, 1 hour, 1 minute");
        // parse_monitor auto-detects Windows JSON as well
        assert_eq!(parse_monitor(mon_json), sample.monitor);

        // Processes JSON
        let ps_json = r#"[{"pid":4120,"user":"-","cpu":12.4,"mem":3.2,"rss_kb":524288,"comm":"w3wp"},{"pid":888,"user":"SYSTEM","cpu":1.5,"mem":0.5,"rss_kb":81920,"comm":"svchost"}]"#;
        let procs = parse_ps(ps_json);
        assert_eq!(procs.len(), 2);
        assert_eq!((procs[0].pid, procs[0].comm.as_str(), procs[0].rss_kb), (4120, "w3wp", 524288));
        assert_eq!(procs[1].user, "SYSTEM");

        // Services JSON (both formatted and raw PowerShell Get-Service integer enum status)
        let svc_json = r#"[{"unit":"W3SVC","load":"automatic","active":"active","sub":"running","desc":"World Wide Web Publishing Service"},{"Name":"MSSQL$SQLEXPRESS","Status":1,"StartType":3,"DisplayName":"SQL Server"}]"#;
        let svcs = parse_services(svc_json).unwrap();
        assert_eq!(svcs.len(), 2);
        assert_eq!((svcs[0].unit.as_str(), svcs[0].active.as_str()), ("W3SVC", "active"));
        assert_eq!(
            (
                svcs[1].unit.as_str(),
                svcs[1].active.as_str(),
                svcs[1].sub.as_str(),
                svcs[1].load.as_str()
            ),
            ("MSSQL$SQLEXPRESS", "inactive", "stopped", "manual")
        );

        // Netdev JSON
        let net_json = r#"[{"name":"Ethernet0","rx":102400,"tx":204800}]"#;
        assert_eq!(
            parse_netdev(net_json),
            vec![NetIf {
                name: "Ethernet0".into(),
                rx: 102400,
                tx: 204800
            }]
        );

        // Windows write actions + validation (all via -EncodedCommand so `$` never expands)
        let kill_cmd = Action::Kill {
            pid: 4120,
            force: true,
        }
        .command_for_os(true)
        .unwrap();
        assert_eq!(
            decode_encoded_ps(&kill_cmd),
            "Stop-Process -Id 4120 -Force -ErrorAction Stop"
        );
        assert!(Action::Kill {
            pid: 4,
            force: true
        }
        .command_for_os(true)
        .is_err());

        let svc_cmd = Action::Service {
            verb: "restart",
            unit: "W3SVC".into(),
        }
        .command_for_os(true)
        .unwrap();
        assert_eq!(
            decode_encoded_ps(&svc_cmd),
            "Restart-Service -Name 'W3SVC' -ErrorAction Stop"
        );
        let sql_cmd = Action::Service {
            verb: "stop",
            unit: "MSSQL$SQLEXPRESS".into(),
        }
        .command_for_os(true)
        .unwrap();
        assert!(
            !sql_cmd.contains('$'),
            "outer command line must not expose raw `$` for shell expansion"
        );
        assert_eq!(
            decode_encoded_ps(&sql_cmd),
            "Stop-Service -Name 'MSSQL$SQLEXPRESS' -ErrorAction Stop"
        );
        assert!(Action::Service {
            verb: "stop",
            unit: "W3SVC'; Stop-Computer".into(),
        }
        .command_for_os(true)
        .is_err());
        assert!(Action::Service {
            verb: "reload",
            unit: "W3SVC".into(),
        }
        .command_for_os(true)
        .is_err());
    }

    #[test]
    fn windows_events_tasks_and_iis_parsers_and_actions() {
        // 1. Event Logs: script builder (with injection fallback) + JSON parser
        let ev_script = win_events_script("Application", Some("error"), 25);
        assert!(ev_script.contains("LogName='Application'"));
        assert!(ev_script.contains("Level=2"));
        assert!(ev_script.contains("-MaxEvents 25"));
        let bad_log_script = win_events_script("System'; Remove-Item C:\\", None, 10);
        assert!(bad_log_script.contains("LogName='System'"));
        assert!(win_events_command("System", None, 50).contains("-EncodedCommand"));

        let ev_json = r#"[{"time":"2026-12-05T12:00:00","level":"Error","provider":"W3SVC","id":5002,"message":"App pool crashed"},{"TimeCreated":"2026-12-05T12:01:00","Level":3,"ProviderName":"Disk","Id":51,"Message":"Paging warning"}]"#;
        let evs = parse_win_events(ev_json).unwrap();
        assert_eq!(evs.len(), 2);
        assert_eq!((evs[0].id, evs[0].level.as_str(), evs[0].provider.as_str()), (5002, "Error", "W3SVC"));
        assert_eq!((evs[1].id, evs[1].level.as_str(), evs[1].provider.as_str()), (51, "Warning", "Disk"));

        // Single-object PowerShell ConvertTo-Json quirk
        let single_ev = r#"{"time":"2026-12-05T12:05:00","level":"Critical","provider":"Kernel-Power","id":41,"message":"Reboot"}"#;
        assert_eq!(parse_win_events(single_ev).unwrap().len(), 1);

        // 2. Scheduled Tasks: JSON parser + Run/Enable/Disable actions
        let tasks_json = r#"[{"name":"NightlyBackup","path":"\\Ops\\","state":"Ready","last_run":"2026-12-05T02:00:00","next_run":"2026-12-06T02:00:00","last_result":0},{"TaskName":"HealthProbe","TaskPath":"","State":1,"LastTaskResult":267009}]"#;
        let tasks = parse_win_tasks(tasks_json).unwrap();
        assert_eq!(tasks.len(), 2);
        assert_eq!((tasks[0].name.as_str(), tasks[0].path.as_str(), tasks[0].state.as_str()), ("NightlyBackup", "\\Ops\\", "Ready"));
        assert_eq!((tasks[1].name.as_str(), tasks[1].path.as_str(), tasks[1].state.as_str(), tasks[1].last_result), ("HealthProbe", "\\", "Disabled", 267009));

        let run_task = Action::WinTask {
            verb: "run",
            path: "\\Ops\\".into(),
            name: "NightlyBackup".into(),
        }
        .command_for_os(true)
        .unwrap();
        assert_eq!(
            decode_encoded_ps(&run_task),
            "Start-ScheduledTask -TaskPath '\\Ops\\' -TaskName 'NightlyBackup' -ErrorAction Stop"
        );
        let enable_task = Action::WinTask {
            verb: "enable",
            path: "\\".into(),
            name: "NightlyBackup".into(),
        }
        .command_for_os(true)
        .unwrap();
        assert!(decode_encoded_ps(&enable_task).contains("Enable-ScheduledTask"));
        let disable_task = Action::WinTask {
            verb: "disable",
            path: "\\".into(),
            name: "NightlyBackup".into(),
        }
        .command_for_os(true)
        .unwrap();
        assert!(decode_encoded_ps(&disable_task).contains("Disable-ScheduledTask"));
        assert!(Action::WinTask {
            verb: "run",
            path: "\\".into(),
            name: "bad'; Stop-Computer".into(),
        }
        .command_for_os(true)
        .is_err());
        assert!(Action::WinTask {
            verb: "run",
            path: "\\".into(),
            name: "NightlyBackup".into(),
        }
        .command_for_os(false)
        .is_err());

        // 3. IIS Sites & App Pools: unavailable & available JSON + Start/Stop/Recycle actions
        let no_iis = parse_win_iis(r#"{"available":false,"sites":[],"app_pools":[]}"#).unwrap();
        assert!(!no_iis.available);
        assert!(no_iis.sites.is_empty());

        let iis_json = r#"{"available":true,"sites":{"name":"Default Web Site","id":1,"state":"Started","bindings":"http:*:80:","app_pool":"DefaultAppPool"},"app_pools":[{"name":"DefaultAppPool","state":"Started","runtime":"v4.0"}]}"#;
        let iis = parse_win_iis(iis_json).unwrap();
        assert!(iis.available);
        assert_eq!(iis.sites.len(), 1);
        assert_eq!(iis.sites[0].name, "Default Web Site");
        assert_eq!(iis.sites[0].app_pool, "DefaultAppPool");
        assert_eq!(iis.app_pools.len(), 1);
        assert_eq!(iis.app_pools[0].runtime, "v4.0");

        let start_site = Action::WinIisSite {
            verb: "start",
            name: "Default Web Site".into(),
        }
        .command_for_os(true)
        .unwrap();
        assert!(decode_encoded_ps(&start_site).contains("Start-Website -Name 'Default Web Site'"));
        let recycle_pool = Action::WinIisPool {
            verb: "recycle",
            name: "DefaultAppPool".into(),
        }
        .command_for_os(true)
        .unwrap();
        assert!(decode_encoded_ps(&recycle_pool).contains("Restart-WebAppPool -Name 'DefaultAppPool'"));
        assert!(Action::WinIisPool {
            verb: "recycle",
            name: "bad'; iisreset".into(),
        }
        .command_for_os(true)
        .is_err());

        // 4. Tab commands on Windows
        assert!(Tab::WinEvents.read_command_for_os(true).contains("-EncodedCommand"));
        assert!(Tab::WinTasks.read_command_for_os(true).contains("-EncodedCommand"));
        assert!(Tab::WinIis.read_command_for_os(true).contains("-EncodedCommand"));
    }
}
