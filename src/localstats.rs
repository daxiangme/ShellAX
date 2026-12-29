//! 本机的系统概览 / 进程 / 网络数据（Windows 与 Mac 没有 `/proc`，也没有 `sh`）。
//! 采集用 sysinfo，再整理成与 Linux 命令输出相同的文本，由 `hosttools` 的解析函数统一处理。
use std::fmt::Write as _;
use std::sync::{LazyLock, Mutex};

use sysinfo::{Disks, Networks, ProcessesToUpdate, System};

use crate::hosttools::MemPressure;
#[cfg(target_os = "macos")]
use crate::hosttools::MemPressureLevel;

#[derive(Debug, Clone, Default, PartialEq)]
pub struct Snapshot {
    pub cpus: usize,
    /// 全部核心的平均占用，0–100。
    pub cpu_pct: f32,
    pub mem_total: u64,
    pub mem_avail: u64,
    pub mem_pressure: Option<MemPressure>,
    pub swap_total: u64,
    pub swap_free: u64,
    pub uptime_secs: u64,
    /// (名称, 总容量, 可用, 挂载点) 单位字节。
    pub disks: Vec<(String, u64, u64, String)>,
    /// (pid, 名称, cpu%, 内存字节)
    pub procs: Vec<(u32, String, f32, u64)>,
    /// (接口, 收到字节, 发出字节)
    pub nets: Vec<(String, u64, u64)>,
    /// 1 / 5 / 15 分钟负载；Windows 没有这个概念，全为 0。
    pub load: [f64; 3],
}

fn uptime_text(secs: u64) -> String {
    let (d, h, m) = (secs / 86400, secs / 3600 % 24, secs / 60 % 60);
    let mut parts = vec![];
    if d > 0 {
        parts.push(format!("{d} day{}", if d == 1 { "" } else { "s" }));
    }
    if h > 0 {
        parts.push(format!("{h} hour{}", if h == 1 { "" } else { "s" }));
    }
    parts.push(format!("{m} minute{}", if m == 1 { "" } else { "s" }));
    format!("up {}", parts.join(", "))
}

/// 与 `Tab::Monitor.read_command()` 输出同样的格式。
/// 负载一栏放“核心平均占用 × 核数”，界面按 负载 / 核数 显示成占用百分比。
pub fn monitor_text(s: &Snapshot) -> String {
    let load = s.cpu_pct / 100.0 * s.cpus as f32;
    let mut o = String::new();
    let _ = write!(o, "{load:.2} {load:.2} {load:.2} 1/1 1\n---\n");
    let _ = write!(
        o,
        "MemTotal: {} kB\nMemAvailable: {} kB\nSwapTotal: {} kB\nSwapFree: {} kB\n",
        s.mem_total / 1024,
        s.mem_avail / 1024,
        s.swap_total / 1024,
        s.swap_free / 1024
    );
    if let Some(p) = s.mem_pressure {
        let pct = (p.frac * 100.0).round().clamp(0.0, 100.0) as u64;
        let _ = writeln!(
            o,
            "MemPressure: {pct}\nMemPressureLevel: {}",
            p.level.raw()
        );
    }
    o.push_str("---\n");
    o.push_str("Filesystem 1024-blocks Used Available Capacity Mounted on\n");
    for (name, total, avail, mount) in &s.disks {
        if *total == 0 {
            continue;
        }
        let used = total.saturating_sub(*avail);
        let pct = (used as f64 / *total as f64 * 100.0).round() as u64;
        let _ = writeln!(
            o,
            "{} {} {} {} {}% {}",
            name.replace(char::is_whitespace, "_"),
            total / 1024,
            used / 1024,
            avail / 1024,
            pct,
            mount
        );
    }
    let _ = write!(o, "---\n{}\n{}\n", s.cpus, uptime_text(s.uptime_secs));
    o
}

/// 与 `ps -eo pid=,user=,pcpu=,pmem=,rss=,comm=` 同样的格式（按 CPU 降序，前 40 个）。
pub fn ps_text(s: &Snapshot) -> String {
    let mut p = s.procs.clone();
    p.sort_by(|a, b| {
        b.2.partial_cmp(&a.2)
            .unwrap_or(std::cmp::Ordering::Equal)
            .then(b.3.cmp(&a.3))
    });
    let mut o = String::new();
    for (pid, name, cpu, mem) in p.into_iter().take(40) {
        let pm = if s.mem_total > 0 {
            mem as f64 / s.mem_total as f64 * 100.0
        } else {
            0.0
        };
        let _ = writeln!(o, "{pid} - {cpu:.1} {pm:.1} {} {}", mem / 1024, name.trim());
    }
    o
}

/// 与 `/proc/net/dev` 同样的格式。
pub fn net_text(s: &Snapshot) -> String {
    let mut o = String::from("Inter-|   Receive |  Transmit\n face |bytes packets errs drop fifo frame compressed multicast|bytes packets errs drop fifo colls carrier compressed\n");
    for (name, rx, tx) in &s.nets {
        let _ = writeln!(
            o,
            "{}: {rx} 0 0 0 0 0 0 0 {tx} 0 0 0 0 0 0 0",
            name.replace([':', ' '], "_")
        );
    }
    o
}

struct Sampler {
    sys: System,
    nets: Networks,
    #[cfg(target_os = "macos")]
    mac_host_port: libc::mach_port_t,
    #[cfg(target_os = "macos")]
    page_size: u64,
}
static SAMPLER: LazyLock<Mutex<Sampler>> = LazyLock::new(|| {
    Mutex::new(Sampler {
        sys: System::new(),
        nets: Networks::new(),
        #[cfg(target_os = "macos")]
        mac_host_port: {
            #[allow(deprecated)]
            unsafe {
                libc::mach_host_self()
            }
        },
        #[cfg(target_os = "macos")]
        page_size: unsafe { libc::sysconf(libc::_SC_PAGESIZE) }.max(4096) as u64,
    })
});

#[cfg(target_os = "macos")]
fn sysctl_i32(name: &[u8]) -> Option<i32> {
    debug_assert!(name.ends_with(b"\0"));
    let mut val: libc::c_int = 0;
    let mut size = std::mem::size_of::<libc::c_int>();
    let rc = unsafe {
        libc::sysctlbyname(
            name.as_ptr() as *const libc::c_char,
            &mut val as *mut libc::c_int as *mut libc::c_void,
            &mut size,
            std::ptr::null_mut(),
            0,
        )
    };
    (rc == 0 && size == std::mem::size_of::<libc::c_int>()).then_some(val as i32)
}

#[cfg(target_os = "macos")]
fn macos_mem_pressure() -> Option<MemPressure> {
    // `kern.memorystatus_level` reports remaining free percentage (0–100); pressure is its complement.
    let free_pct = sysctl_i32(b"kern.memorystatus_level\0")?.clamp(0, 100);
    let frac = (100 - free_pct) as f32 / 100.0;
    let raw_level = sysctl_i32(b"kern.memorystatus_vm_pressure_level\0").unwrap_or(0);
    Some(MemPressure {
        frac,
        level: MemPressureLevel::from_raw(raw_level, frac),
    })
}

/// Activity Monitor style available memory (`mem_total - (app + wired + compressed)`).
/// Avoids `sysinfo 0.31`'s formula on macOS which subtracts `compressor_page_count` from `inactive_count`.
#[cfg(target_os = "macos")]
fn macos_mem_available(port: libc::mach_port_t, page_size: u64, mem_total: u64) -> Option<u64> {
    let mut count: libc::mach_msg_type_number_t = libc::HOST_VM_INFO64_COUNT as _;
    let mut stat: libc::vm_statistics64 = unsafe { std::mem::zeroed() };
    let rc = unsafe {
        libc::host_statistics64(
            port,
            libc::HOST_VM_INFO64,
            &mut stat as *mut libc::vm_statistics64 as *mut _,
            &mut count,
        )
    };
    if rc != libc::KERN_SUCCESS {
        return None;
    }
    let app_pages = u64::from(stat.internal_page_count).saturating_sub(u64::from(stat.purgeable_count));
    let used_pages = app_pages
        .saturating_add(u64::from(stat.wire_count))
        .saturating_add(u64::from(stat.compressor_page_count));
    Some(mem_total.saturating_sub(used_pages.saturating_mul(page_size)))
}

fn mem_metrics(sampler: &Sampler) -> (u64, u64, Option<MemPressure>) {
    let total = sampler.sys.total_memory();
    #[cfg(target_os = "macos")]
    {
        let avail = macos_mem_available(sampler.mac_host_port, sampler.page_size, total)
            .unwrap_or_else(|| sampler.sys.available_memory());
        return (total, avail, macos_mem_pressure());
    }
    #[cfg(not(target_os = "macos"))]
    {
        (total, sampler.sys.available_memory(), None)
    }
}

/// 采一次样。CPU 占用靠两次采样之间的差值，所以第一次返回 0。
pub fn snapshot() -> Snapshot {
    let mut g = SAMPLER.lock().unwrap_or_else(|e| e.into_inner());
    let Sampler { sys, nets, .. } = &mut *g;
    sys.refresh_cpu_usage();
    sys.refresh_memory();
    sys.refresh_processes(ProcessesToUpdate::All);
    nets.refresh_list();
    nets.refresh();
    let disks = Disks::new_with_refreshed_list();
    let cpus = sys.cpus().len().max(1);
    let cpu_pct = sys.global_cpu_usage();
    let swap_total = sys.total_swap();
    let swap_free = sys.free_swap();
    let procs = sys
        .processes()
        .iter()
        .map(|(pid, p)| {
            (
                pid.as_u32(),
                p.name().to_string_lossy().into_owned(),
                p.cpu_usage() / cpus as f32,
                p.memory(),
            )
        })
        .collect();
    let nets_vec = nets
        .iter()
        .map(|(n, d)| (n.clone(), d.total_received(), d.total_transmitted()))
        .collect();
    let (mem_total, mem_avail, mem_pressure) = mem_metrics(&*g);
    Snapshot {
        cpus,
        cpu_pct,
        mem_total,
        mem_avail,
        mem_pressure,
        swap_total,
        swap_free,
        uptime_secs: System::uptime(),
        disks: disks
            .iter()
            .map(|d| {
                (
                    d.name().to_string_lossy().into_owned(),
                    d.total_space(),
                    d.available_space(),
                    d.mount_point().display().to_string(),
                )
            })
            .collect(),
        procs,
        nets: nets_vec,
        load: load_avg(),
    }
}

fn load_avg() -> [f64; 3] {
    if cfg!(windows) {
        return [0.0; 3];
    }
    let l = System::load_average();
    [l.one, l.five, l.fifteen]
}

/// 只采 CPU、内存、磁盘（路径栏每几秒一次，不扫进程和网卡）。与 `snapshot` 共用同一份 CPU 基线。
pub fn snapshot_light() -> Snapshot {
    let mut g = SAMPLER.lock().unwrap_or_else(|e| e.into_inner());
    let Sampler { sys, .. } = &mut *g;
    sys.refresh_cpu_usage();
    sys.refresh_memory();
    let disks = Disks::new_with_refreshed_list();
    let cpus = sys.cpus().len().max(1);
    let cpu_pct = sys.global_cpu_usage();
    let swap_total = sys.total_swap();
    let swap_free = sys.free_swap();
    let (mem_total, mem_avail, mem_pressure) = mem_metrics(&*g);
    Snapshot {
        cpus,
        cpu_pct,
        mem_total,
        mem_avail,
        mem_pressure,
        swap_total,
        swap_free,
        uptime_secs: System::uptime(),
        disks: disks
            .iter()
            .map(|d| {
                (
                    d.name().to_string_lossy().into_owned(),
                    d.total_space(),
                    d.available_space(),
                    d.mount_point().display().to_string(),
                )
            })
            .collect(),
        load: load_avg(),
        ..Default::default()
    }
}

/// 系统盘 / 根卷：(挂载点, 总容量, 已用)，单位字节。Windows 取系统盘，Mac 优先数据卷，其余取 `/`。
pub fn root_disk(s: &Snapshot) -> Option<(String, u64, u64)> {
    let want: Vec<String> = if cfg!(windows) {
        vec![
            format!(
                "{}\\",
                std::env::var("SystemDrive").unwrap_or_else(|_| "C:".into())
            ),
            "C:\\".into(),
        ]
    } else if cfg!(target_os = "macos") {
        vec!["/System/Volumes/Data".into(), "/".into()]
    } else {
        vec!["/".into()]
    };
    let pick = want.iter().find_map(|m| {
        s.disks
            .iter()
            .find(|d| d.3.eq_ignore_ascii_case(m) && d.1 > 0)
    });
    let d = pick.or_else(|| s.disks.iter().filter(|d| d.1 > 0).max_by_key(|d| d.1))?;
    Some((d.3.clone(), d.1, d.1.saturating_sub(d.2)))
}

static LAST: Mutex<Option<(std::time::Instant, Snapshot)>> = Mutex::new(None);

/// 概览、进程、网络三次读取共用一次采样（两秒内复用），避免间隔过短导致 CPU 占用恒为 0。
pub fn snapshot_cached() -> Snapshot {
    let mut g = LAST.lock().unwrap_or_else(|e| e.into_inner());
    if let Some((t, s)) = g.as_ref() {
        if t.elapsed() < std::time::Duration::from_secs(2) {
            return s.clone();
        }
    }
    let s = snapshot();
    *g = Some((std::time::Instant::now(), s.clone()));
    s
}

/// 本机读取命令对应的原生实现；不是概览 / 进程 / 网络时返回 None。
pub fn native_output(cmd: &str) -> Option<String> {
    use crate::hosttools::{Tab, NET_COMMAND};
    if cmd == Tab::Monitor.read_command() {
        Some(monitor_text(&snapshot_cached()))
    } else if cmd == Tab::Processes.read_command() {
        Some(ps_text(&snapshot_cached()))
    } else if cmd == NET_COMMAND {
        Some(net_text(&snapshot_cached()))
    } else {
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::hosttools::{parse_monitor, parse_netdev, parse_ps};

    fn sample() -> Snapshot {
        Snapshot {
            cpus: 8,
            cpu_pct: 25.0,
            mem_total: 16 << 30,
            mem_avail: 6 << 30,
            mem_pressure: None,
            swap_total: 2 << 30,
            swap_free: 1 << 30,
            uptime_secs: 90_000,
            disks: vec![
                ("Local Disk".into(), 500 << 30, 100 << 30, "C:\\".into()),
                ("empty".into(), 0, 0, "Z:\\".into()),
            ],
            procs: vec![
                (4, "System".into(), 0.5, 1 << 20),
                (900, "Code Helper.exe".into(), 12.0, 800 << 20),
            ],
            nets: vec![("Wi-Fi".into(), 1000, 2000)],
            load: [0.0; 3],
        }
    }
    #[test]
    fn text_round_trips_through_the_linux_parsers() {
        let s = sample();
        let m = parse_monitor(&monitor_text(&s));
        assert_eq!(
            (m.cpus, m.mem_total_kb, m.mem_avail_kb, m.swap_total_kb),
            (8, 16 << 20, 6 << 20, 2 << 20)
        );
        assert!((m.load[0] - 2.0).abs() < 0.01);
        assert_eq!(m.disks.len(), 1);
        assert_eq!((m.disks[0].mount.as_str(), m.disks[0].pct), ("C:\\", 80));
        assert_eq!(m.uptime, "up 1 day, 1 hour, 0 minutes");
        let p = parse_ps(&ps_text(&s));
        assert_eq!((p[0].pid, p[0].comm.as_str()), (900, "Code Helper.exe"));
        assert_eq!(p.len(), 2);
        let n = parse_netdev(&net_text(&s));
        assert_eq!(
            (n[0].name.as_str(), n[0].rx, n[0].tx),
            ("Wi-Fi", 1000, 2000)
        );
    }
    #[test]
    fn root_disk_prefers_the_system_volume() {
        let mut s = sample();
        s.disks = vec![
            ("data".into(), 900 << 30, 800 << 30, "/data".into()),
            (
                "root".into(),
                100 << 30,
                40 << 30,
                if cfg!(windows) {
                    "C:\\".into()
                } else {
                    "/".into()
                },
            ),
        ];
        let (_, total, used) = root_disk(&s).unwrap();
        if !cfg!(target_os = "macos") {
            assert_eq!((total, used), (100 << 30, 60 << 30));
        }
        s.disks.clear();
        assert!(root_disk(&s).is_none());
    }
    #[test]
    fn live_snapshot_has_something() {
        let s = snapshot();
        assert!(s.cpus >= 1 && s.mem_total > 0);
        if cfg!(target_os = "macos") {
            let p = s.mem_pressure.expect("macOS should report memory pressure");
            assert!((0.0..=1.0).contains(&p.frac));
        }
    }
    #[test]
    fn monitor_text_round_trips_mem_pressure() {
        let mut s = sample();
        s.mem_pressure = Some(MemPressure {
            frac: 0.34,
            level: crate::hosttools::MemPressureLevel::Normal,
        });
        let m = parse_monitor(&monitor_text(&s));
        let p = m.mem_pressure.expect("pressure should round-trip");
        assert!((p.frac - 0.34).abs() < 0.01);
        assert_eq!(p.level, crate::hosttools::MemPressureLevel::Normal);
    }
}
