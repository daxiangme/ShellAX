//! Sidebar host outline (PRD 3.1 主机管理): arbitrarily nested groups written as `a/b/c`,
//! moving a host into a group by drag-and-drop, and OS badges from a one-shot probe.
//! Pure functions so the tree logic is unit-tested without a window.

/// One group header row: full path (`a/b`), its last segment, and its nesting depth (0 = top level).
#[derive(Clone, Debug, PartialEq)]
pub struct GroupRow {
    pub path: String,
    pub name: String,
    pub depth: usize,
}

/// Normalise a user-entered group path: trim segments, drop empty ones (`" a// b "` → `a/b`).
pub fn normalize(path: &str) -> String {
    path.split('/')
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .collect::<Vec<_>>()
        .join("/")
}

/// Header rows for the given group paths in first-appearance order, inserting implicit ancestors
/// (a host in `prod/web/eu` creates `prod`, `prod/web`, `prod/web/eu`) and keeping children
/// directly below their parent.
pub fn rows(paths: &[String]) -> Vec<GroupRow> {
    // build an ordered tree of segments
    #[derive(Default)]
    struct T {
        kids: Vec<(String, T)>,
    }
    let mut root = T::default();
    for p in paths {
        let mut n = &mut root;
        for seg in p.split('/').filter(|s| !s.is_empty()) {
            let i = match n.kids.iter().position(|(k, _)| k == seg) {
                Some(i) => i,
                None => {
                    n.kids.push((seg.to_string(), T::default()));
                    n.kids.len() - 1
                }
            };
            n = &mut n.kids[i].1;
        }
    }
    fn walk(t: &T, prefix: &str, depth: usize, out: &mut Vec<GroupRow>) {
        for (k, c) in &t.kids {
            let path = if prefix.is_empty() {
                k.clone()
            } else {
                format!("{prefix}/{k}")
            };
            out.push(GroupRow {
                path: path.clone(),
                name: k.clone(),
                depth,
            });
            walk(c, &path, depth + 1, out);
        }
    }
    let mut out = vec![];
    walk(&root, "", 0, &mut out);
    out
}

/// Hidden when any ancestor (or the group itself) is collapsed.
pub fn hidden_by(path: &str, collapsed: &dyn Fn(&str) -> bool) -> bool {
    let mut acc = String::new();
    for seg in path.split('/') {
        if !acc.is_empty() {
            acc.push('/');
        }
        acc.push_str(seg);
        if collapsed(&acc) {
            return true;
        }
    }
    false
}

/// Number of hosts in `path` and all its sub-groups.
pub fn count_under(path: &str, host_groups: &[String]) -> usize {
    host_groups
        .iter()
        .filter(|g| *g == path || g.starts_with(&format!("{path}/")))
        .count()
}

/// Read-only cross-shell OS probe run once per connected host.
///
/// Works cleanly across POSIX shells (`sh`/`bash`/`zsh`/`ash`/`fish`), Windows `cmd.exe`,
/// Windows PowerShell 5.1, and PowerShell 7 (`pwsh`) without using redirections or `&&`/`||`
/// operators that break `cmd.exe` or PowerShell 5.1:
/// - `cmd.exe` expands `%OS%` to `Windows_NT` inside `echo` and exits 0 immediately.
/// - PowerShell splits on `;` and expands `$env:OS` to `Windows_NT`.
/// - POSIX shells print literal `%OS%`/`:OS`, then run `uname -s` and `cat /etc/os-release`.
pub const PROBE: &str =
    r#"echo "SHELLAX_OS=%OS%" "SHELLAX_PS=$env:OS"; uname -s; cat /etc/os-release"#;

fn valid_distro_id(s: &str) -> bool {
    !s.is_empty()
        && s.chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_')
}

/// OS id from the probe output: distro id for Linux when known, else the kernel family.
/// Tolerates merged stderr lines before or after the real output.
pub fn os_from_probe(out: &str) -> Option<String> {
    let lines: Vec<&str> = out
        .lines()
        .map(str::trim)
        .filter(|l| !l.is_empty())
        .collect();
    if lines.is_empty() {
        return None;
    }
    // Check Windows markers across all lines (handles merged stderr, cmd.exe, PowerShell, MSYS/Cygwin).
    for line in &lines {
        let lower = line.to_ascii_lowercase();
        if lower.contains("shellax_os=windows_nt")
            || lower.contains("shellax_ps=windows_nt")
            || lower.contains("microsoft windows")
            || lower == "windows_nt"
            || lower.starts_with("mingw")
            || lower.starts_with("msys")
            || lower.starts_with("cygwin")
        {
            return Some("windows".into());
        }
    }
    for (idx, line) in lines.iter().enumerate() {
        let lower = line.to_ascii_lowercase();
        match lower.as_str() {
            "linux" => {
                // Prefer `ID=...` from `/etc/os-release`
                for rest in &lines[idx + 1..] {
                    if let Some(val) = rest.strip_prefix("ID=") {
                        let id = val.trim().trim_matches(['"', '\'']).to_ascii_lowercase();
                        if valid_distro_id(&id) {
                            return Some(id);
                        }
                    }
                }
                // Legacy two-line format (`Linux\nubuntu\n`)
                if let Some(next) = lines.get(idx + 1) {
                    let id = next.to_ascii_lowercase();
                    if valid_distro_id(&id) {
                        return Some(id);
                    }
                }
                return Some("linux".into());
            }
            "darwin" => return Some("macos".into()),
            "freebsd" | "openbsd" | "netbsd" => return Some(lower),
            _ => {}
        }
    }
    None
}

/// Infer the remote default shell family (`"cmd"`, `"powershell"`, or `"posix"`) from [`PROBE`] output.
pub fn shell_from_probe(out: &str) -> Option<&'static str> {
    let lower = out.to_ascii_lowercase();
    if lower.contains("shellax_os=windows_nt") {
        return Some("cmd");
    }
    if lower.contains("shellax_ps=windows_nt") {
        return Some("powershell");
    }
    match os_from_probe(out).as_deref() {
        Some("windows") => None,
        Some(_) => Some("posix"),
        None => None,
    }
}

/// Short badge text and display name for an OS id.
pub fn badge(os: &str) -> (&'static str, &'static str) {
    match os {
        "ubuntu" => ("Ub", "Ubuntu"),
        "debian" => ("Db", "Debian"),
        "fedora" => ("Fd", "Fedora"),
        "centos" => ("Ce", "CentOS"),
        "rhel" => ("RH", "RHEL"),
        "rocky" => ("Ro", "Rocky"),
        "almalinux" => ("Al", "AlmaLinux"),
        "alpine" => ("Ap", "Alpine"),
        "arch" => ("Ar", "Arch"),
        "opensuse-leap" | "opensuse-tumbleweed" | "sles" => ("Su", "SUSE"),
        "amzn" => ("Am", "Amazon Linux"),
        "macos" => ("Ma", "Mac"),
        "windows" => ("Wi", "Windows"),
        "freebsd" => ("Fb", "FreeBSD"),
        "openbsd" => ("Ob", "OpenBSD"),
        "netbsd" => ("Nb", "NetBSD"),
        _ => ("Lx", "Linux"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn nested_rows_and_collapse() {
        let g = vec![
            "prod/web/eu".to_string(),
            "dev".into(),
            "prod/db".into(),
            "prod/web".into(),
        ];
        let r: Vec<(String, usize)> = rows(&g).into_iter().map(|r| (r.path, r.depth)).collect();
        assert_eq!(
            r,
            vec![
                ("prod".into(), 0),
                ("prod/web".into(), 1),
                ("prod/web/eu".into(), 2),
                ("prod/db".into(), 1),
                ("dev".into(), 0)
            ]
        );
        assert!(hidden_by("prod/web/eu", &|p| p == "prod"));
        assert!(!hidden_by("prod/db", &|p| p == "prod/web"));
        assert_eq!(count_under("prod", &g), 3);
        assert_eq!(count_under("prod/web", &g), 2);
        assert_eq!(normalize(" a// b /"), "a/b");
    }
    #[test]
    fn os_probe() {
        assert_eq!(os_from_probe("Linux\nubuntu\n").as_deref(), Some("ubuntu"));
        assert_eq!(os_from_probe("Linux\n").as_deref(), Some("linux"));
        assert_eq!(os_from_probe("Darwin\n").as_deref(), Some("macos"));
        assert_eq!(
            os_from_probe("\nMicrosoft Windows [Version 10.0]\n").as_deref(),
            Some("windows")
        );
        assert_eq!(
            os_from_probe("Linux\n$(rm -rf)\n").as_deref(),
            Some("linux")
        );
        assert_eq!(os_from_probe(""), None);
        assert_eq!(badge("ubuntu").0, "Ub");
        assert_eq!(badge("weird").1, "Linux");
    }
    #[test]
    fn os_probe_windows_cmd_powershell_and_merged_stderr() {
        // Windows OpenSSH with default cmd.exe
        let cmd_out =
            "\"SHELLAX_OS=Windows_NT\" \"SHELLAX_PS=$env:OS\"; uname -s; cat /etc/os-release\r\n";
        assert_eq!(os_from_probe(cmd_out).as_deref(), Some("windows"));
        assert_eq!(shell_from_probe(cmd_out), Some("cmd"));

        // Windows OpenSSH with PowerShell 5.1 / 7 + merged stderr errors from uname/cat
        let ps_out = "SHELLAX_OS=%OS%\r\nSHELLAX_PS=Windows_NT\r\nuname : The term 'uname' is not recognized as the name of a cmdlet.\r\ncat : Cannot find path 'C:\\etc\\os-release'.\r\n";
        assert_eq!(os_from_probe(ps_out).as_deref(), Some("windows"));
        assert_eq!(shell_from_probe(ps_out), Some("powershell"));

        // Merged stderr before `ver` output (zh-CN Windows Server)
        let ver_stderr =
            "系统找不到指定的路径。\r\n\r\nMicrosoft Windows [版本 10.0.20348.2527]\r\n";
        assert_eq!(os_from_probe(ver_stderr).as_deref(), Some("windows"));

        // Linux with full /etc/os-release output
        let linux_out = "SHELLAX_OS=%OS% SHELLAX_PS=:OS\nLinux\nNAME=\"Rocky Linux\"\nVERSION=\"9.3\"\nID=\"rocky\"\nID_LIKE=\"rhel centos fedora\"\n";
        assert_eq!(os_from_probe(linux_out).as_deref(), Some("rocky"));
        assert_eq!(shell_from_probe(linux_out), Some("posix"));

        // macOS with merged stderr from cat /etc/os-release
        let mac_out =
            "SHELLAX_OS=%OS% SHELLAX_PS=:OS\nDarwin\ncat: /etc/os-release: No such file or directory\n";
        assert_eq!(os_from_probe(mac_out).as_deref(), Some("macos"));
        assert_eq!(shell_from_probe(mac_out), Some("posix"));

        // Git Bash / MSYS2 on Windows
        let msys_out = "SHELLAX_OS=%OS% SHELLAX_PS=:OS\nMINGW64_NT-10.0-20348\n";
        assert_eq!(os_from_probe(msys_out).as_deref(), Some("windows"));
    }
}
