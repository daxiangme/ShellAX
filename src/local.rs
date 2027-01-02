use std::io::{Read, Write};
use std::sync::{Arc, Mutex};

use anyhow::Result;
use portable_pty::{native_pty_system, CommandBuilder, PtySize};

use crate::term::{BackendMsg, Session, Size};

/// bash shell-integration snippet: emits OSC 133;A before the prompt, ;B at the end of the prompt
/// (input start) and ;C when a command starts executing.
pub const BASH_INTEGRATION: &str = r#"
[ -f ~/.bashrc ] && . ~/.bashrc
__as_ps1_done=${__as_ps1_done:-0}
if [ "$__as_ps1_done" = 0 ]; then
  PS1='\[\e]133;D;$?\a\e]7;file://${HOSTNAME}${PWD}\a\e]133;A\a\]'"$PS1"'\[\e]133;B\a\]'
  PS0='\e]133;C\a'"$PS0"
  __as_ps1_done=1
fi
"#;

/// zsh integration via a temporary ZDOTDIR: sources the user's real .zshenv/.zshrc, then adds
/// precmd/preexec hooks. 133;B is (re)appended in precmd because prompt themes rebuild PS1 there.
pub const ZSH_ZSHENV: &str = r#"
__as_orig="${SHELLAX_ORIG_ZDOTDIR:-$HOME}"
[ -f "$__as_orig/.zshenv" ] && . "$__as_orig/.zshenv"
"#;
pub const ZSH_ZSHRC: &str = r#"
__as_orig="${SHELLAX_ORIG_ZDOTDIR:-$HOME}"
ZDOTDIR="$__as_orig"
[ -f "$__as_orig/.zshrc" ] && . "$__as_orig/.zshrc"
: ${HISTFILE:=$__as_orig/.zsh_history}
__as_precmd() {
  print -n "\e]133;D;$?\a"
  print -n "\e]7;file://${HOST}${PWD}\a"
  print -n '\e]133;A\a'
  [[ "$PS1" == *'133;B'* ]] || PS1="$PS1"$'%{\e]133;B\a%}'
}
__as_preexec() { print -n '\e]133;C\a' }
autoload -Uz add-zsh-hook
add-zsh-hook precmd __as_precmd
add-zsh-hook preexec __as_preexec
"#;

/// PowerShell 集成：包一层 `prompt`，每次出提示符前输出 OSC 9;9（Windows Terminal / ConPTY 约定）和 OSC 7，
/// 让路径栏知道当前目录（PowerShell 的 `Set-Location` 不会改变进程自身的工作目录，只靠进程探测会一直停在起始目录）。
/// 先加载用户的 profile 再包装，所以 oh-my-posh / starship 等提示符主题照常生效。
pub const PWSH_INTEGRATION: &str = concat!(
    "$global:__as_p=$function:prompt; ",
    "function global:prompt { $e=[char]27; $l=Get-Location; $o=if($global:__as_p){ & $global:__as_p } else { 'PS> ' }; ",
    "if($l.Provider.Name -eq 'FileSystem'){ $d=$l.ProviderPath; ",
    "($e+']9;9;'+$d+$e+'\\')+($e+']7;file://localhost/'+($d -replace '\\\\','/')+$e+'\\')+$o } else { $o } }"
);

/// cmd.exe 集成：`PROMPT` 里用 `$E]9;9;$P$E\` 输出 OSC 9;9，后面保留用户原来的提示符（默认 `$P$G`）。
pub fn cmd_prompt(existing: Option<&str>) -> String {
    crate::prompt::cmd_prompt(existing, true, crate::prompt::PromptStyle::System)
}

/// 本地 shell 进程的当前工作目录：使用 `proc_info::process_cwd`（Linux `/proc`、Mac `proc_pidinfo`、Windows `sysinfo`），
/// 非 Linux 下缓存约一秒，因为路径栏会高频读取。
fn process_cwd_probe(pid: u32) -> crate::term::FgProbe {
    let cache: std::sync::Arc<Mutex<Option<(std::time::Instant, Option<String>)>>> =
        std::sync::Arc::new(Mutex::new(None));
    let busy = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
    Box::new(move || {
        if cfg!(unix) {
            return crate::proc_info::process_cwd(pid)
                .map(|p| p.display().to_string())
                .filter(|s| !s.is_empty());
        }
        if let Ok(g) = cache.lock() {
            if let Some((at, ref v)) = *g {
                let out = v.clone();
                if at.elapsed() >= std::time::Duration::from_millis(2000)
                    && !busy.swap(true, std::sync::atomic::Ordering::AcqRel)
                {
                    let cache_bg = cache.clone();
                    let busy_bg = busy.clone();
                    std::thread::spawn(move || {
                        let fresh = crate::proc_info::process_cwd(pid)
                            .map(|p| p.display().to_string())
                            .filter(|s| !s.is_empty());
                        if let Ok(mut w) = cache_bg.lock() {
                            *w = Some((std::time::Instant::now(), fresh));
                        }
                        busy_bg.store(false, std::sync::atomic::Ordering::Release);
                    });
                }
                return out;
            }
        }
        let v = crate::proc_info::process_cwd(pid)
            .map(|p| p.display().to_string())
            .filter(|s| !s.is_empty());
        if let Ok(mut g) = cache.lock() {
            *g = Some((std::time::Instant::now(), v.clone()));
        }
        v
    })
}

/// Shell started for a local pane without an explicit shell: $SHELL, else the platform default.
pub fn default_shell_path() -> String {
    std::env::var("SHELL")
        .ok()
        .filter(|s| !s.is_empty())
        .unwrap_or_else(default_shell)
}

/// Switches this process's console to UTF-8 for the duration of a spawn, then restores it.
///
/// `CreateProcess` copies the parent's input and output code pages into the child, and Windows
/// PowerShell 5.1 snapshots `[Console]::OutputEncoding` from that page before it prints anything.
/// Restoring matters: the GUI process keeps using this console afterwards.
#[cfg(windows)]
fn utf8_console() -> ConsolePages {
    use windows_sys::Win32::System::Console::{
        GetConsoleCP, GetConsoleOutputCP, SetConsoleCP, SetConsoleOutputCP,
    };
    let saved = ConsolePages {
        input: unsafe { GetConsoleCP() },
        output: unsafe { GetConsoleOutputCP() },
    };
    const UTF8: u32 = 65001;
    unsafe {
        SetConsoleOutputCP(UTF8);
        SetConsoleCP(UTF8);
    }
    saved
}

#[cfg(windows)]
struct ConsolePages {
    input: u32,
    output: u32,
}

#[cfg(windows)]
impl Drop for ConsolePages {
    fn drop(&mut self) {
        use windows_sys::Win32::System::Console::{SetConsoleCP, SetConsoleOutputCP};
        unsafe {
            SetConsoleOutputCP(self.output);
            SetConsoleCP(self.input);
        }
    }
}

/// Login shell when $SHELL is unset. Windows: PowerShell 7 (pwsh) if on PATH, else
/// Windows PowerShell, else %COMSPEC% (cmd.exe).
fn default_shell() -> String {
    #[cfg(windows)]
    {
        let on_path = |exe: &str| {
            std::env::var_os("PATH")
                .is_some_and(|p| std::env::split_paths(&p).any(|d| d.join(exe).is_file()))
        };
        if on_path("pwsh.exe") {
            return "pwsh.exe".into();
        }
        if on_path("powershell.exe") {
            return "powershell.exe".into();
        }
        std::env::var("COMSPEC").unwrap_or_else(|_| "cmd.exe".into())
    }
    #[cfg(not(windows))]
    {
        "/bin/bash".into()
    }
}

fn home() -> Option<std::path::PathBuf> {
    std::env::var_os("HOME")
        .or_else(|| std::env::var_os("USERPROFILE"))
        .map(std::path::PathBuf::from)
        .filter(|p| p.is_dir())
}

/// Spawn the user's shell in a local PTY and wire it to a new Session.
/// Shell integration (OSC 133 hooks for bash/zsh): 0 = off, 1 = only for the default $SHELL, 2 = always.
pub static INTEGRATE: std::sync::atomic::AtomicU8 = std::sync::atomic::AtomicU8::new(1);

/// Color aliases appended to a local bash/zsh startup file. Session only.
const COLOR_ALIASES: &str = r#"
if command -v dircolors >/dev/null 2>&1; then eval "$(dircolors -b 2>/dev/null)"; fi
alias ls='ls --color=auto'
alias ll='ls -alF --color=auto'
alias grep='grep --color=auto'
alias egrep='egrep --color=auto'
alias fgrep='fgrep --color=auto'
"#;

/// `shell`: explicit shell path; None = $SHELL (bash/zsh get OSC 133 integration).
pub fn spawn_local(size: Size, shell: Option<&str>) -> Result<Arc<Session>> {
    spawn_local_in(size, shell, None)
}

/// Like `spawn_local`, starting in `cwd` (layout restore) when it exists.
pub fn spawn_local_in(
    size: Size,
    shell: Option<&str>,
    cwd: Option<&std::path::Path>,
) -> Result<Arc<Session>> {
    spawn_local_with_pane(size, shell, cwd, None)
}

/// Spawn a local PTY with an optional stable `pane_id` injected as `SHELLAX_PANE`
/// (plus `SHELLAX_URL` / `SHELLAX_TOKEN` when the local policy server is running).
pub fn spawn_local_with_pane(
    size: Size,
    shell: Option<&str>,
    cwd: Option<&std::path::Path>,
    pane_id: Option<&str>,
) -> Result<Arc<Session>> {
    spawn_local_with_pane_env(size, shell, cwd, pane_id, &[])
}

/// Spawn a local PTY with an optional stable `pane_id` and additional environment overrides.
pub fn spawn_local_with_pane_env(
    size: Size,
    shell: Option<&str>,
    cwd: Option<&std::path::Path>,
    pane_id: Option<&str>,
    extra_env: &[(String, String)],
) -> Result<Arc<Session>> {
    let (session, out_tx, from_ui) = Session::new(size);
    let pty = native_pty_system();
    let pair = pty.openpty(PtySize {
        rows: size.rows as u16,
        cols: size.cols as u16,
        pixel_width: 0,
        pixel_height: 0,
    })?;
    let sh = shell
        .map(str::to_string)
        .unwrap_or_else(|| std::env::var("SHELL").unwrap_or_else(|_| default_shell()));
    let integrate = match INTEGRATE.load(std::sync::atomic::Ordering::Relaxed) {
        0 => false,
        2 => true,
        _ => shell.is_none() || std::env::var("SHELLAX_INTEGRATE").is_ok(),
    };
    let style = crate::ssh::STYLE.load(std::sync::atomic::Ordering::Relaxed);
    let prompt_style = crate::prompt::resolve_effective_style(&sh);
    let mut cmd = CommandBuilder::new(&sh);
    let mut hist_file = ".bash_history";
    if (integrate || style || prompt_style != crate::prompt::PromptStyle::System)
        && sh.ends_with("bash")
    {
        let body = crate::prompt::bash_rc(integrate, style, prompt_style, COLOR_ALIASES);
        // one file per variant: sessions starting at the same time must not overwrite each other's rc
        let rc = std::env::temp_dir().join(format!(
            "shellax-bash-{}{}-{}.sh",
            if integrate { "i" } else { "n" },
            if style { "s" } else { "p" },
            prompt_style.as_str(),
        ));
        let _ = std::fs::write(&rc, body);
        cmd.args(["--rcfile", rc.to_str().unwrap_or_default()]);
    } else if (integrate || style || prompt_style != crate::prompt::PromptStyle::System)
        && sh.ends_with("zsh")
    {
        let dir = std::env::temp_dir().join(format!(
            "shellax-zsh-{}{}-{}",
            if integrate { "i" } else { "n" },
            if style { "s" } else { "p" },
            prompt_style.as_str(),
        ));
        let _ = std::fs::create_dir_all(&dir);
        let zshenv = if integrate {
            ZSH_ZSHENV.to_string()
        } else {
            "[ -f \"$HOME/.zshenv\" ] && . \"$HOME/.zshenv\"\n".into()
        };
        let zshrc = crate::prompt::zsh_zshrc(integrate, style, prompt_style, COLOR_ALIASES);
        let _ = std::fs::write(dir.join(".zshenv"), zshenv);
        let _ = std::fs::write(dir.join(".zshrc"), zshrc);
        if let Ok(z) = std::env::var("ZDOTDIR") {
            cmd.env("SHELLAX_ORIG_ZDOTDIR", z);
        }
        cmd.env("ZDOTDIR", dir.as_os_str());
        hist_file = ".zsh_history";
    }
    let stem = std::path::Path::new(&sh)
        .file_stem()
        .map(|s| s.to_string_lossy().to_ascii_lowercase())
        .unwrap_or_default();
    if stem == "pwsh" || stem == "powershell" {
        if let Some(script) = crate::prompt::pwsh_script(integrate, prompt_style) {
            cmd.args(["-NoLogo", "-NoExit", "-Command", &script]);
        }
    } else if (integrate || prompt_style != crate::prompt::PromptStyle::System) && stem == "cmd" {
        cmd.env(
            "PROMPT",
            crate::prompt::cmd_prompt(
                std::env::var("PROMPT").ok().as_deref(),
                integrate,
                prompt_style,
            ),
        );
    }
    if sh.ends_with("zsh") {
        hist_file = ".zsh_history";
    }
    // Strip inherited parent-session / nested-agent pollution variables before starting a fresh
    // shell so launching ShellAX from inside another coding agent or non-color wrapper never leaks
    // stale session flags into new terminals.
    for key in INHERITED_ENV_STRIP_EXACT {
        cmd.env_remove(key);
    }
    for (k, _) in std::env::vars() {
        if should_strip_inherited_env(&k) {
            cmd.env_remove(&k);
        }
    }
    cmd.env("TERM", "xterm-256color");
    cmd.env("COLORTERM", "truecolor");
    if let Some(pid) = pane_id.filter(|s| !s.is_empty()) {
        cmd.env("SHELLAX_PANE", pid);
        if let Some((port, token)) = crate::ssh::POLICY_ENDPOINT.lock().unwrap().clone() {
            cmd.env("SHELLAX_URL", format!("http://127.0.0.1:{port}"));
            cmd.env("SHELLAX_TOKEN", token);
        }
    }
    for (k, v) in extra_env {
        if !k.is_empty() {
            cmd.env(k, v);
        }
    }
    // Windows PowerShell 5.1 reads the console code page once, at startup, and then encodes
    // everything it writes with it. A machine whose OEM code page is not 65001 therefore emits
    // GBK (or another legacy page) into a terminal that decodes UTF-8, which is exactly the
    // spaced-out banner. The code page is inherited from the spawning process, and a ConPTY child
    // has no console of its own for `chcp` to change afterwards, so it has to be set here — and
    // put back, because this also moves the GUI process's own console.
    #[cfg(windows)]
    let _code_page = utf8_console();
    match cwd.filter(|c| c.is_dir()) {
        Some(c) => cmd.cwd(c),
        None => {
            if let Some(h) = home() {
                cmd.cwd(h);
            }
        }
    }
    let mut child = pair.slave.spawn_command(cmd)?;
    if let Some(pid) = child.process_id() {
        *session.cwd_probe.lock().unwrap() = Some(process_cwd_probe(pid));
        *session.pid_probe.lock().unwrap() = Some(Box::new(move || Some(pid)));
    }
    if let Some(h) = home() {
        if let Ok(body) = std::fs::read(h.join(hist_file)) {
            *session.history_seed.lock().unwrap() =
                Some(String::from_utf8_lossy(&body).into_owned());
        }
    }
    drop(pair.slave);
    session
        .connected
        .store(true, std::sync::atomic::Ordering::Release);
    let mut reader = pair.master.try_clone_reader()?;
    let mut writer = pair.master.take_writer()?;
    let master = Arc::new(Mutex::new(pair.master));
    // Windows/ConPTY has no tcgetpgrp: no foreground probe (agent auto-detection off there)
    #[cfg(unix)]
    {
        // foreground process of the pty (tcgetpgrp) -> proc_info (Linux /proc, macOS proc_pidinfo+KERN_PROCARGS2)
        let m = master.clone();
        *session.fg_probe.lock().unwrap() = Some(Box::new(move || {
            let pgid = m.lock().ok()?.process_group_leader()?;
            crate::proc_info::fg_group_command(pgid)
        }));
    }

    std::thread::Builder::new()
        .name("pty-reader".into())
        .spawn(move || {
            let mut buf = vec![0u8; 64 * 1024];
            loop {
                match reader.read(&mut buf) {
                    Ok(0) | Err(_) => break,
                    Ok(n) => {
                        if out_tx.send(buf[..n].to_vec()).is_err() {
                            break;
                        }
                    }
                }
            }
        })?;
    std::thread::Builder::new()
        .name("pty-writer".into())
        .spawn(move || {
            while let Ok(msg) = from_ui.recv() {
                match msg {
                    BackendMsg::Close => break,
                    BackendMsg::Input(b) => {
                        // ConPTY 以 win32-input-mode 启动。裸 0x03（Ctrl+C）不会触发 CTRL_C_EVENT，
                        // 裸 0x1b（Esc）也会让 ConPTY 的 VT 输入状态机停在 Escape 状态等待后续字节；
                        // 需改写为 win32-input-mode 按键记录（结尾必须是 `_`，写成 `u` 会被丢掉）。
                        #[cfg(windows)]
                        let b = conpty_input(b);
                        let _ = writer.write_all(&b);
                        let _ = writer.flush();
                    }
                    BackendMsg::Resize { cols, rows } => {
                        let _ = master.lock().unwrap().resize(PtySize {
                            rows,
                            cols,
                            pixel_width: 0,
                            pixel_height: 0,
                        });
                    }
                }
            }
            let _ = child.kill();
        })?;
    Ok(session)
}

/// ConPTY（win32-input-mode）特殊控制键的按键记录：按下再松开。
/// Exact inherited environment variables stripped before launching a fresh local shell/agent
/// so nested agent sessions or non-color callers never pollute new terminals.
const INHERITED_ENV_STRIP_EXACT: &[&str] = &[
    "CLAUDECODE",
    "NO_COLOR",
    "SHELLAX_PANE",
    "SHELLAX_URL",
    "SHELLAX_TOKEN",
];

fn should_strip_inherited_env(key: &str) -> bool {
    if key.starts_with("CLAUDE_CODE_")
        && !key.ends_with("_API_KEY")
        && !key.ends_with("_BASE_URL")
        && !key.ends_with("_MODEL")
    {
        return true;
    }
    false
}

/// - Ctrl+C (`0x03`): VK_C=67，扫描码=46，Unicode=ETX(3)，LEFT_CTRL_PRESSED=8。
/// - Esc (`0x1b`): VK_ESCAPE=27，扫描码=1，Unicode=ESC(27)，无修饰键=0。
///   裸 0x1b 会让 ConPTY 的 VT 输入状态机停在 Escape 状态等待后续序列，导致 Claude Code `/config` 等无法用 Esc 关闭。
/// 结束符必须是 `_`。同样的内容以 `u` 结尾时，ConPTY 会整段丢掉。
#[cfg(any(windows, test))]
fn conpty_input(bytes: Vec<u8>) -> Vec<u8> {
    match bytes.as_slice() {
        [0x03] => b"\x1b[67;46;3;1;8;1_\x1b[67;46;3;0;8;1_".to_vec(),
        [0x1b] => b"\x1b[27;1;27;1;0;1_\x1b[27;1;27;0;0;1_".to_vec(),
        _ => bytes,
    }
}

#[cfg(test)]
mod cwd_tests {
    use super::*;
    #[test]
    fn cmd_prompt_emits_osc9_9_and_keeps_the_users_prompt() {
        assert_eq!(cmd_prompt(None), "$E]9;9;$P$E\\$P$G");
        assert_eq!(cmd_prompt(Some("$T$G")), "$E]9;9;$P$E\\$T$G");
        assert_eq!(cmd_prompt(Some("")), "$E]9;9;$P$E\\$P$G");
    }
    #[test]
    fn conpty_encodes_ctrl_c_and_escape_as_win32_key_records() {
        assert_eq!(
            super::conpty_input(vec![0x03]),
            b"\x1b[67;46;3;1;8;1_\x1b[67;46;3;0;8;1_"
        );
        assert_eq!(
            super::conpty_input(vec![0x1b]),
            b"\x1b[27;1;27;1;0;1_\x1b[27;1;27;0;0;1_"
        );
        // Multi-byte VT escape sequences and regular input pass through unchanged.
        assert_eq!(super::conpty_input(b"\x1b[A".to_vec()), b"\x1b[A");
        assert_eq!(super::conpty_input(b"ls\r".to_vec()), b"ls\r");
    }
    #[test]
    fn pwsh_script_has_no_double_quotes() {
        // 作为一个命令行参数传给 powershell，避免被转义规则破坏
        assert!(!PWSH_INTEGRATION.contains('"'));
        assert!(PWSH_INTEGRATION.contains("9;9;"));
    }

    #[test]
    fn inherited_env_filter_strips_nested_agent_vars_but_keeps_api_keys() {
        assert!(should_strip_inherited_env("CLAUDE_CODE_ENTRYPOINT"));
        assert!(should_strip_inherited_env("CLAUDE_CODE_SSE_PORT"));
        assert!(!should_strip_inherited_env("CLAUDE_CODE_API_KEY"));
        assert!(!should_strip_inherited_env("ANTHROPIC_API_KEY"));
        assert!(!should_strip_inherited_env("PATH"));
    }
    #[test]
    fn probe_reports_a_process_cwd() {
        let here = std::env::current_dir().unwrap();
        let got = process_cwd_probe(std::process::id())().expect("cwd of own process");
        assert_eq!(
            std::fs::canonicalize(&got).unwrap(),
            std::fs::canonicalize(here).unwrap()
        );
    }
}
