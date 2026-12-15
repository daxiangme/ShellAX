//! Command-line launch resolution for directory opening, Explorer address-bar launches,
//! and Windows PATH registration helpers.

use std::path::{Path, PathBuf};

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LaunchAction {
    RegisterPath(Option<String>),
    UnregisterPath(Option<String>),
    Run {
        links: Vec<String>,
        open_dir: Option<String>,
    },
}

/// Normalize a CLI path argument:
/// - Trim surrounding whitespace.
/// - Fix Windows Explorer `"%V"` drive-root quoting bug (`C:"` from `"C:\"` → `C:\`).
/// - Strip matching surrounding quotes.
/// - Strip Windows verbatim prefixes (`\\?\UNC\server\share` → `\\server\share`, `\\?\C:\foo` → `C:\foo`).
pub fn normalize_cli_path(raw: &str) -> String {
    let s = raw.trim();
    let s = if !s.starts_with('"') && s.ends_with('"') && s.len() >= 2 {
        format!("{}\\", &s[..s.len() - 1])
    } else if s.len() >= 2 && s.starts_with('"') && s.ends_with('"') {
        s[1..s.len() - 1].trim().to_string()
    } else {
        s.to_string()
    };
    strip_verbatim_prefix(&s)
}

fn strip_verbatim_prefix(s: &str) -> String {
    if let Some(rest) = s.strip_prefix(r"\\?\UNC\") {
        format!(r"\\{rest}")
    } else if let Some(rest) = s.strip_prefix(r"\\?\unc\") {
        format!(r"\\{rest}")
    } else if let Some(rest) = s.strip_prefix(r"\\?\") {
        rest.to_string()
    } else {
        s.to_string()
    }
}

fn normalize_win_compare_key(p: &str) -> String {
    let mut s = strip_verbatim_prefix(p.trim()).replace('/', "\\");
    while s.len() > 1 && s.ends_with('\\') {
        let bytes = s.as_bytes();
        if s.len() == 3 && bytes[0].is_ascii_alphabetic() && bytes[1] == b':' && bytes[2] == b'\\' {
            break;
        }
        s.pop();
    }
    s.to_ascii_lowercase()
}

fn is_link_arg(arg: &str) -> bool {
    let l = arg.to_ascii_lowercase();
    l.starts_with("ssh://")
        || l.starts_with("sftp://")
        || l.starts_with("scp://")
        || l.starts_with("shellax://")
}

fn should_ignore_implicit_cwd(
    cwd: &Path,
    exe_dir: Option<&Path>,
    ignored_sys_dirs: &[PathBuf],
) -> bool {
    let cwd_key = normalize_win_compare_key(&cwd.to_string_lossy());
    if let Some(ed) = exe_dir {
        if normalize_win_compare_key(&ed.to_string_lossy()) == cwd_key {
            return true;
        }
    }
    ignored_sys_dirs
        .iter()
        .any(|d| normalize_win_compare_key(&d.to_string_lossy()) == cwd_key)
}

/// Pure, testable launch resolver.
pub fn resolve_launch_action_with<F>(
    args: &[String],
    cwd: Option<&Path>,
    exe_dir: Option<&Path>,
    is_windows: bool,
    no_open_cwd: bool,
    ignored_sys_dirs: &[PathBuf],
    resolve_existing: F,
) -> LaunchAction
where
    F: Fn(&Path, Option<&Path>) -> Option<String>,
{
    let mut from_shortcut = false;
    let mut explicit_raw: Option<String> = None;

    let mut it = args.iter().skip(1).peekable();
    while let Some(a) = it.next() {
        if a == "--register-path" {
            let dir = it
                .peek()
                .filter(|next| !next.starts_with('-'))
                .map(|next| normalize_cli_path(next));
            return LaunchAction::RegisterPath(dir);
        }
        if a == "--unregister-path" {
            let dir = it
                .peek()
                .filter(|next| !next.starts_with('-'))
                .map(|next| normalize_cli_path(next));
            return LaunchAction::UnregisterPath(dir);
        }
        if a == "--from-shortcut" {
            from_shortcut = true;
            continue;
        }
        if a == "-url" || a == "--url" {
            let _ = it.next();
            continue;
        }
        if a == "--cwd" || a == "--dir" || a == "-d" {
            if let Some(val) = it.next() {
                explicit_raw = Some(val.clone());
            }
            continue;
        }
        if let Some(val) = a
            .strip_prefix("--cwd=")
            .or_else(|| a.strip_prefix("--dir="))
        {
            explicit_raw = Some(val.to_string());
            continue;
        }
        if a.starts_with('-') || is_link_arg(a) {
            continue;
        }
        if explicit_raw.is_none() {
            explicit_raw = Some(a.clone());
        }
    }

    let links = crate::link::from_args(args);
    if let Some(raw) = explicit_raw {
        let norm = normalize_cli_path(&raw);
        let open_dir = if norm.is_empty() {
            None
        } else {
            resolve_existing(Path::new(&norm), cwd)
        };
        return LaunchAction::Run { links, open_dir };
    }

    if is_windows && !from_shortcut && !no_open_cwd && links.is_empty() {
        if let Some(c) = cwd {
            if !should_ignore_implicit_cwd(c, exe_dir, ignored_sys_dirs) {
                let open_dir = resolve_existing(c, None);
                return LaunchAction::Run { links, open_dir };
            }
        }
    }

    LaunchAction::Run {
        links,
        open_dir: None,
    }
}

fn resolve_existing_fs(target: &Path, cwd: Option<&Path>) -> Option<String> {
    let joined = if target.is_absolute() {
        target.to_path_buf()
    } else if let Some(base) = cwd {
        base.join(target)
    } else {
        target.to_path_buf()
    };
    let dir = if joined.is_dir() {
        joined
    } else if joined.is_file() {
        joined.parent()?.to_path_buf()
    } else {
        return None;
    };
    let final_path = std::fs::canonicalize(&dir).unwrap_or(dir);
    Some(normalize_cli_path(&final_path.to_string_lossy()))
}

fn windows_ignored_sys_dirs() -> Vec<PathBuf> {
    let mut out = Vec::new();
    let win_root = std::env::var_os("SystemRoot")
        .or_else(|| std::env::var_os("WINDIR"))
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from(r"C:\Windows"));
    out.push(win_root.join("System32"));
    out.push(win_root.join("SysWOW64"));
    out.push(win_root);
    for key in ["TEMP", "TMP"] {
        if let Some(p) = std::env::var_os(key) {
            out.push(PathBuf::from(p));
        }
    }
    out
}

pub fn resolve_launch_action_from_env() -> LaunchAction {
    let args: Vec<String> = std::env::args().collect();
    let cwd = std::env::current_dir().ok();
    let exe_dir = std::env::current_exe()
        .ok()
        .and_then(|p| p.parent().map(Path::to_path_buf));
    let ignored = if cfg!(windows) {
        windows_ignored_sys_dirs()
    } else {
        Vec::new()
    };
    resolve_launch_action_with(
        &args,
        cwd.as_deref(),
        exe_dir.as_deref(),
        cfg!(windows),
        std::env::var_os("SHELLAX_NO_OPEN_CWD").is_some(),
        &ignored,
        resolve_existing_fs,
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    fn s(items: &[&str]) -> Vec<String> {
        items.iter().map(|x| x.to_string()).collect()
    }

    fn sys_dirs() -> Vec<PathBuf> {
        vec![
            PathBuf::from(r"C:\Windows\System32"),
            PathBuf::from(r"C:\Windows\SysWOW64"),
            PathBuf::from(r"C:\Windows"),
            PathBuf::from(r"C:\Users\alice\AppData\Local\Temp"),
        ]
    }

    fn mock_resolve(target: &Path, cwd: Option<&Path>) -> Option<String> {
        let norm = normalize_cli_path(&target.to_string_lossy());
        let joined = if norm == "." {
            cwd?.to_string_lossy().into_owned()
        } else if norm == "sub" {
            let base = cwd?.to_string_lossy();
            format!("{}\\{}", base.trim_end_matches(['\\', '/']), norm)
        } else {
            norm
        };
        if joined == r"D:\work\proj\README.md" {
            return Some(r"D:\work\proj".into());
        }
        if joined.contains("missing") {
            return None;
        }
        Some(joined)
    }

    #[test]
    fn windows_explorer_address_bar_uses_cwd_and_root() {
        let exe_dir = Path::new(r"C:\Users\alice\AppData\Local\Programs\ShellAX");
        let res = resolve_launch_action_with(
            &s(&["shellax.exe"]),
            Some(Path::new(r"D:\work\proj")),
            Some(exe_dir),
            true,
            false,
            &sys_dirs(),
            mock_resolve,
        );
        assert_eq!(
            res,
            LaunchAction::Run {
                links: vec![],
                open_dir: Some(r"D:\work\proj".into()),
            }
        );

        let root_res = resolve_launch_action_with(
            &s(&["shellax.exe"]),
            Some(Path::new(r"C:\")),
            Some(exe_dir),
            true,
            false,
            &sys_dirs(),
            mock_resolve,
        );
        assert_eq!(
            root_res,
            LaunchAction::Run {
                links: vec![],
                open_dir: Some(r"C:\".into()),
            }
        );
    }

    #[test]
    fn shortcut_no_open_cwd_and_ignored_dirs_skip_implicit_cwd() {
        let exe_dir = Path::new(r"C:\Users\alice\AppData\Local\Programs\ShellAX");
        // --from-shortcut suppresses implicit cwd
        assert_eq!(
            resolve_launch_action_with(
                &s(&["shellax.exe", "--from-shortcut"]),
                Some(Path::new(r"D:\work\proj")),
                Some(exe_dir),
                true,
                false,
                &sys_dirs(),
                mock_resolve,
            ),
            LaunchAction::Run {
                links: vec![],
                open_dir: None,
            }
        );

        // SHELLAX_NO_OPEN_CWD suppresses implicit cwd
        assert_eq!(
            resolve_launch_action_with(
                &s(&["shellax.exe"]),
                Some(Path::new(r"D:\work\proj")),
                Some(exe_dir),
                true,
                true,
                &sys_dirs(),
                mock_resolve,
            ),
            LaunchAction::Run {
                links: vec![],
                open_dir: None,
            }
        );

        // exe_dir and system dirs (case-insensitive & trailing slash variants) are ignored
        for ignored_cwd in [
            r"c:\users\alice\appdata\local\programs\shellax\",
            r"c:\windows\system32",
            r"C:\WINDOWS\SysWOW64\",
            r"C:\Windows",
            r"C:\Users\alice\AppData\Local\Temp\",
        ] {
            assert_eq!(
                resolve_launch_action_with(
                    &s(&["shellax.exe"]),
                    Some(Path::new(ignored_cwd)),
                    Some(exe_dir),
                    true,
                    false,
                    &sys_dirs(),
                    mock_resolve,
                ),
                LaunchAction::Run {
                    links: vec![],
                    open_dir: None,
                },
                "expected {ignored_cwd} to be ignored"
            );
        }
    }

    #[test]
    fn non_windows_skips_implicit_cwd_but_accepts_explicit() {
        assert_eq!(
            resolve_launch_action_with(
                &s(&["shellax"]),
                Some(Path::new("/tmp/proj")),
                Some(Path::new("/usr/bin")),
                false,
                false,
                &[],
                mock_resolve,
            ),
            LaunchAction::Run {
                links: vec![],
                open_dir: None,
            }
        );

        assert_eq!(
            resolve_launch_action_with(
                &s(&["shellax", "."]),
                Some(Path::new("/tmp/proj")),
                Some(Path::new("/usr/bin")),
                false,
                false,
                &[],
                mock_resolve,
            ),
            LaunchAction::Run {
                links: vec![],
                open_dir: Some("/tmp/proj".into()),
            }
        );
    }

    #[test]
    fn explicit_flags_positional_and_explorer_drive_root_quote_fix() {
        let exe_dir = Path::new(r"C:\ShellAX");
        // Explorer %V bug on drive root: `"C:\"` passes `C:"`
        assert_eq!(
            resolve_launch_action_with(
                &s(&["shellax.exe", "--cwd", r#"C:""#]),
                Some(Path::new(r"C:\Windows\System32")),
                Some(exe_dir),
                true,
                false,
                &sys_dirs(),
                mock_resolve,
            ),
            LaunchAction::Run {
                links: vec![],
                open_dir: Some(r"C:\".into()),
            }
        );

        // --dir=... and -d
        assert_eq!(
            resolve_launch_action_with(
                &s(&["shellax.exe", r"--dir=D:\work\proj"]),
                None,
                Some(exe_dir),
                true,
                false,
                &sys_dirs(),
                mock_resolve,
            ),
            LaunchAction::Run {
                links: vec![],
                open_dir: Some(r"D:\work\proj".into()),
            }
        );
        assert_eq!(
            resolve_launch_action_with(
                &s(&["shellax.exe", "-d", "sub"]),
                Some(Path::new(r"D:\work")),
                Some(exe_dir),
                true,
                false,
                &sys_dirs(),
                mock_resolve,
            ),
            LaunchAction::Run {
                links: vec![],
                open_dir: Some(r"D:\work\sub".into()),
            }
        );

        // Existing file resolves to parent directory
        assert_eq!(
            resolve_launch_action_with(
                &s(&["shellax.exe", r"D:\work\proj\README.md"]),
                None,
                Some(exe_dir),
                true,
                false,
                &sys_dirs(),
                mock_resolve,
            ),
            LaunchAction::Run {
                links: vec![],
                open_dir: Some(r"D:\work\proj".into()),
            }
        );

        // Verbatim prefix stripped
        assert_eq!(normalize_cli_path(r"\\?\D:\work\proj"), r"D:\work\proj");
        assert_eq!(
            normalize_cli_path(r"\\?\UNC\nas\share"),
            r"\\nas\share"
        );
    }

    #[test]
    fn links_and_register_path_flags() {
        let exe_dir = Path::new(r"C:\ShellAX");
        assert_eq!(
            resolve_launch_action_with(
                &s(&["shellax.exe", "-url", "ssh://ops@host:22"]),
                Some(Path::new(r"D:\work\proj")),
                Some(exe_dir),
                true,
                false,
                &sys_dirs(),
                mock_resolve,
            ),
            LaunchAction::Run {
                links: vec!["ssh://ops@host:22".into()],
                open_dir: None,
            }
        );
        assert_eq!(
            resolve_launch_action_with(
                &s(&["shellax.exe", "shellax://v1/1.2.3.4:443?k=abc"]),
                Some(Path::new(r"D:\work\proj")),
                Some(exe_dir),
                true,
                false,
                &sys_dirs(),
                mock_resolve,
            ),
            LaunchAction::Run {
                links: vec!["shellax://v1/1.2.3.4:443?k=abc".into()],
                open_dir: None,
            }
        );
        assert_eq!(
            resolve_launch_action_with(
                &s(&["shellax.exe", "--register-path"]),
                None,
                Some(exe_dir),
                true,
                false,
                &sys_dirs(),
                mock_resolve,
            ),
            LaunchAction::RegisterPath(None)
        );
        assert_eq!(
            resolve_launch_action_with(
                &s(&["shellax.exe", "--unregister-path", r#"D:\Apps\ShellAX""#]),
                None,
                Some(exe_dir),
                true,
                false,
                &sys_dirs(),
                mock_resolve,
            ),
            LaunchAction::UnregisterPath(Some(r"D:\Apps\ShellAX\".into()))
        );
    }
}
