use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::OnceLock;
use std::time::Duration;

/// Discovered interactive shell profile on the host machine.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ShellProfile {
    pub id: String,
    pub label: String,
    pub program: String,
    pub args: Vec<String>,
}

static LOGIN_ENV_CACHE: OnceLock<HashMap<String, String>> = OnceLock::new();

/// Captures the user's login-shell environment variables (cached once per process).
///
/// On macOS GUI launches, Finder starts apps with a stripped PATH lacking `nvm`, `brew`,
/// `conda`, `claude`, `codex`, etc. This runs `$SHELL -l -c 'env -0'` with a 3-second timeout
/// and falls back cleanly to `std::env::vars()` on failure or non-Unix platforms.
pub fn capture_login_env() -> HashMap<String, String> {
    LOGIN_ENV_CACHE.get_or_init(compute_login_env).clone()
}

fn compute_login_env() -> HashMap<String, String> {
    let mut base: HashMap<String, String> = std::env::vars().collect();

    #[cfg(target_os = "macos")]
    {
        if let Some(login) = probe_unix_login_env(Duration::from_secs(3)) {
            for (k, v) in login {
                base.insert(k, v);
            }
        }
    }

    #[cfg(all(unix, not(target_os = "macos")))]
    {
        // Only run login probe when PATH looks minimal (e.g. systemd / desktop launch).
        let path_len = base.get("PATH").map(|s| s.len()).unwrap_or(0);
        if path_len < 40 {
            if let Some(login) = probe_unix_login_env(Duration::from_secs(2)) {
                for (k, v) in login {
                    base.insert(k, v);
                }
            }
        }
    }

    base
}

#[cfg(unix)]
fn probe_unix_login_env(timeout: Duration) -> Option<HashMap<String, String>> {
    use std::io::Read;
    use std::process::{Command, Stdio};

    let shell = std::env::var("SHELL")
        .ok()
        .filter(|s| !s.is_empty() && Path::new(s).exists())
        .unwrap_or_else(|| {
            if Path::new("/bin/zsh").exists() {
                "/bin/zsh".into()
            } else {
                "/bin/sh".into()
            }
        });

    let mut child = Command::new(&shell)
        .args(["-l", "-c", "env -0"])
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .ok()?;

    let mut stdout = child.stdout.take()?;
    let (tx, rx) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        let mut buf = Vec::new();
        let _ = stdout.read_to_end(&mut buf);
        let _ = tx.send(buf);
    });

    let deadline = std::time::Instant::now() + timeout;
    loop {
        if let Ok(Some(status)) = child.try_wait() {
            if !status.success() {
                return None;
            }
            let buf = rx.recv_timeout(Duration::from_millis(200)).ok()?;
            return Some(parse_null_delimited_env(&buf));
        }
        if std::time::Instant::now() >= deadline {
            let _ = child.kill();
            let _ = child.wait();
            return None;
        }
        std::thread::sleep(Duration::from_millis(25));
    }
}

#[cfg(unix)]
fn parse_null_delimited_env(buf: &[u8]) -> HashMap<String, String> {
    let mut out = HashMap::new();
    for entry in buf.split(|&b| b == 0) {
        if entry.is_empty() {
            continue;
        }
        let s = String::from_utf8_lossy(entry);
        if let Some((k, v)) = s.split_once('=') {
            if !k.is_empty() {
                out.insert(k.to_string(), v.to_string());
            }
        }
    }
    out
}

/// Returns available shells on this host platform.
pub fn available_shells() -> Vec<ShellProfile> {
    let mut out = Vec::new();

    #[cfg(unix)]
    {
        let mut seen = HashSet::new();
        let candidates = [
            std::env::var("SHELL").ok(),
            Some("/bin/zsh".to_string()),
            Some("/bin/bash".to_string()),
            Some("/bin/sh".to_string()),
        ];
        for cand in candidates.into_iter().flatten() {
            if cand.is_empty() || !seen.insert(cand.clone()) {
                continue;
            }
            let p = Path::new(&cand);
            if !p.exists() {
                continue;
            }
            let name = p
                .file_name()
                .and_then(|s| s.to_str())
                .unwrap_or("sh")
                .to_string();
            let args = if name == "zsh" || name == "bash" {
                vec!["-l".to_string()]
            } else {
                Vec::new()
            };
            out.push(ShellProfile {
                id: name.clone(),
                label: name,
                program: cand,
                args,
            });
        }
    }

    #[cfg(windows)]
    {
        if which_in_path("pwsh.exe").is_some() {
            out.push(ShellProfile {
                id: "pwsh".into(),
                label: "PowerShell 7".into(),
                program: "pwsh.exe".into(),
                args: vec!["-NoLogo".into()],
            });
        }
        out.push(ShellProfile {
            id: "powershell".into(),
            label: "Windows PowerShell".into(),
            program: "powershell.exe".into(),
            args: vec!["-NoLogo".into()],
        });
        out.push(ShellProfile {
            id: "cmd".into(),
            label: "Command Prompt".into(),
            program: "cmd.exe".into(),
            args: Vec::new(),
        });
        let git_bash = Path::new(r"C:\Program Files\Git\bin\bash.exe");
        if git_bash.exists() {
            out.push(ShellProfile {
                id: "git-bash".into(),
                label: "Git Bash".into(),
                program: git_bash.display().to_string(),
                args: vec!["--login".into(), "-i".into()],
            });
        }
        if let Some(wsl) = which_in_path("wsl.exe") {
            let _ = wsl;
            out.push(ShellProfile {
                id: "wsl".into(),
                label: "WSL".into(),
                program: "wsl.exe".into(),
                args: Vec::new(),
            });
        }
    }

    out
}

pub fn default_shell() -> ShellProfile {
    available_shells().into_iter().next().unwrap_or_else(|| {
        #[cfg(windows)]
        {
            ShellProfile {
                id: "powershell".into(),
                label: "PowerShell".into(),
                program: "powershell.exe".into(),
                args: vec!["-NoLogo".into()],
            }
        }
        #[cfg(not(windows))]
        {
            ShellProfile {
                id: "sh".into(),
                label: "sh".into(),
                program: "/bin/sh".into(),
                args: Vec::new(),
            }
        }
    })
}

pub fn default_home_dir() -> PathBuf {
    #[cfg(windows)]
    {
        std::env::var_os("USERPROFILE")
            .or_else(|| std::env::var_os("HOME"))
            .map(PathBuf::from)
            .unwrap_or_else(|| PathBuf::from(r"C:\"))
    }
    #[cfg(not(windows))]
    {
        std::env::var_os("HOME")
            .map(PathBuf::from)
            .unwrap_or_else(|| PathBuf::from("/"))
    }
}

/// Checks `PATH` for common AI coding agent CLIs and returns only generic tag names.
pub fn detect_installed_agent_clis(env: &HashMap<String, String>) -> Vec<String> {
    let candidates = ["claude", "codex", "gemini", "opencode", "aider"];
    let Some(path_var) = env.get("PATH") else {
        return Vec::new();
    };
    let mut found = Vec::new();
    for cli in candidates {
        if find_binary_in_path(cli, path_var).is_some() {
            found.push(cli.to_string());
        }
    }
    found
}

fn find_binary_in_path(name: &str, path_var: &str) -> Option<PathBuf> {
    for dir in std::env::split_paths(path_var) {
        #[cfg(windows)]
        {
            for ext in ["", ".exe", ".cmd", ".bat"] {
                let p = dir.join(format!("{name}{ext}"));
                if p.is_file() {
                    return Some(p);
                }
            }
        }
        #[cfg(not(windows))]
        {
            let p = dir.join(name);
            if p.is_file() {
                return Some(p);
            }
        }
    }
    None
}

#[cfg(windows)]
fn which_in_path(name: &str) -> Option<PathBuf> {
    let path_var = std::env::var("PATH").ok()?;
    find_binary_in_path(name, &path_var)
}

pub fn shell_names_only() -> Vec<String> {
    let mut seen = HashSet::new();
    available_shells()
        .into_iter()
        .filter_map(|s| seen.insert(s.id.clone()).then_some(s.id))
        .collect()
}
