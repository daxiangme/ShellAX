//! Per-OS directory conventions.
//! Linux/macOS: `~/.config/shellax` and `$XDG_DATA_HOME|~/.local/share/shellax`.
//! Windows: config in `%APPDATA%\ShellAX`, data in `%LOCALAPPDATA%\shellax`.
use std::path::PathBuf;

/// Call first thing in `main`. On Windows, fills in `HOME` from `%USERPROFILE%`
/// (the code uses `HOME` for `~` expansion, ~/.ssh and the file panes) and points
/// `XDG_DATA_HOME` at `%LOCALAPPDATA%`, so the shared data_dir logic lands there.
pub fn init_env() {
    #[cfg(windows)]
    {
        if std::env::var_os("HOME").is_none() {
            if let Some(p) = std::env::var_os("USERPROFILE") {
                std::env::set_var("HOME", p);
            }
        }
        if std::env::var_os("XDG_DATA_HOME").is_none() {
            if let Some(p) = std::env::var_os("LOCALAPPDATA") {
                std::env::set_var("XDG_DATA_HOME", p);
            }
        }
    }
    // 从 Finder/Dock 启动的应用没有 LANG/LC_*，子进程（shell、pbpaste/pbcopy、Claude CLI 等）会退回
    // 非 UTF-8 编码，中文在复制粘贴时被按 MacRoman 解码成乱码。启动时补上 UTF-8 locale，所有子进程继承。
    #[cfg(not(windows))]
    {
        let get = |k: &str| std::env::var(k).ok();
        for (k, v) in utf8_locale_fixes(
            get("LC_ALL"),
            get("LC_CTYPE"),
            get("LANG"),
            cfg!(target_os = "macos"),
        ) {
            std::env::set_var(k, v);
        }
    }
    migrate_legacy();
}

fn is_utf8_locale(v: &str) -> bool {
    let l = v.to_ascii_lowercase();
    l.contains("utf-8") || l.contains("utf8")
}

/// 需要设置的环境变量，使字符类型 locale 为 UTF-8。已是 UTF-8 时返回空。
pub fn utf8_locale_fixes(
    lc_all: Option<String>,
    lc_ctype: Option<String>,
    lang: Option<String>,
    macos: bool,
) -> Vec<(&'static str, String)> {
    let nonempty = |v: Option<String>| v.filter(|s| !s.trim().is_empty());
    let (lc_all, lc_ctype, lang) = (nonempty(lc_all), nonempty(lc_ctype), nonempty(lang));
    // POSIX 优先级：LC_ALL > LC_CTYPE > LANG
    let effective = lc_all.clone().or(lc_ctype.clone()).or(lang.clone());
    if effective.as_deref().is_some_and(is_utf8_locale) {
        return vec![];
    }
    let fallback = if macos { "en_US.UTF-8" } else { "C.UTF-8" };
    let mut out = vec![];
    if lang.as_deref().is_none_or(|l| !is_utf8_locale(l)) {
        // 保留语言部分，例如 zh_CN → zh_CN.UTF-8
        let base = lang
            .as_deref()
            .map(|l| l.split(['.', '@']).next().unwrap_or(""))
            .filter(|b| b.contains('_'))
            .map(|b| format!("{b}.UTF-8"));
        out.push(("LANG", base.unwrap_or_else(|| fallback.to_string())));
    }
    let target = out
        .first()
        .map(|x| x.1.clone())
        .or(lang)
        .unwrap_or_else(|| fallback.to_string());
    out.push(("LC_CTYPE", target));
    if lc_all.is_some() {
        out.push(("LC_ALL", out[0].1.clone()));
    }
    out
}

/// One-time move of the pre-rename directories (AgentShell → coossh → ShellAX): config and data dirs are
/// renamed in place when the new one does not exist yet. Explicit overrides (SHELLAX_CONFIG) are
/// left alone. Errors are ignored (the app then simply starts with fresh settings).
pub fn migrate_legacy() {
    let home = PathBuf::from(std::env::var("HOME").unwrap_or_default());
    let data = std::env::var_os("XDG_DATA_HOME")
        .map(PathBuf::from)
        .unwrap_or_else(|| home.join(".local/share"));
    // newest name first: coossh, then AgentShell; the first one found is moved, later ones are kept
    let mut pairs = vec![
        (data.join("coossh"), data.join("shellax")),
        (data.join("agentshell"), data.join("shellax")),
    ];
    if std::env::var_os("SHELLAX_CONFIG").is_none() {
        #[cfg(windows)]
        if let Some(p) = std::env::var_os("APPDATA") {
            let p = PathBuf::from(p);
            pairs.push((p.join("coossh"), p.join("ShellAX")));
            pairs.push((p.join("AgentShell"), p.join("ShellAX")));
        }
        pairs.push((home.join(".config/coossh"), home.join(".config/shellax")));
        pairs.push((
            home.join(".config/agentshell"),
            home.join(".config/shellax"),
        ));
    }
    for (old, new) in pairs {
        migrate_dir(&old, &new);
    }
}

/// Rename `old` to `new` unless `new` already exists. Returns true when moved.
pub fn migrate_dir(old: &std::path::Path, new: &std::path::Path) -> bool {
    if new.exists() || !old.is_dir() {
        return false;
    }
    // different names, so a plain rename also works on case-insensitive file systems
    std::fs::rename(old, new).is_ok()
}

/// Windows GUI builds have no console: point stderr (eprintln!, panics) at
/// `<data_dir>/logs/shellax.log` (previous run kept as shellax.old.log).
/// No-op elsewhere or when SHELLAX_NO_LOGFILE is set.
pub fn init_log_file(data_dir: &std::path::Path) -> Option<PathBuf> {
    #[cfg(windows)]
    {
        use std::os::windows::io::IntoRawHandle;
        if std::env::var_os("SHELLAX_NO_LOGFILE").is_some() {
            return None;
        }
        let dir = data_dir.join("logs");
        std::fs::create_dir_all(&dir).ok()?;
        let p = dir.join("shellax.log");
        let _ = std::fs::rename(&p, dir.join("shellax.old.log"));
        let f = std::fs::File::create(&p).ok()?;
        let h = f.into_raw_handle();
        // SAFETY: h is a valid, owned file handle that we intentionally leak for the process lifetime.
        unsafe {
            windows_sys::Win32::System::Console::SetStdHandle(
                windows_sys::Win32::System::Console::STD_ERROR_HANDLE,
                h as _,
            );
        }
        eprintln!(
            "ShellAX {} started {}",
            env!("CARGO_PKG_VERSION"),
            chrono::Local::now().format("%Y-%m-%d %H:%M:%S %z")
        );
        Some(p)
    }
    #[cfg(not(windows))]
    {
        let _ = data_dir;
        None
    }
}

/// Directory holding config.toml, themes/ and context_menu.toml.
pub fn config_dir() -> PathBuf {
    #[cfg(windows)]
    if let Some(p) = std::env::var_os("APPDATA") {
        return PathBuf::from(p).join("ShellAX");
    }
    PathBuf::from(std::env::var("HOME").unwrap_or_default()).join(".config/shellax")
}

#[derive(Debug, Clone, PartialEq, Default)]
pub struct DetectedTerminalFont {
    pub family: String,
    pub size: Option<f32>,
    pub source: String,
}

/// Matches a target font name (e.g. from Windows Terminal or VS Code) against installed fonts.
/// Supports Nerd Font aliases (e.g. "JetBrainsMono Nerd Font Mono" -> "JetBrainsMono NFM").
pub fn match_installed_font(target: &str, installed: &[String]) -> Option<String> {
    let target = target.trim();
    if target.is_empty() {
        return None;
    }
    if let Some(f) = installed.iter().find(|i| i.eq_ignore_ascii_case(target)) {
        return Some(f.clone());
    }
    let lower = target.to_lowercase();
    let mut aliases = Vec::new();
    if lower.contains("nerd font mono") {
        aliases.push(target.replace("Nerd Font Mono", "NFM"));
        aliases.push(target.replace(" Nerd Font Mono", " NFM"));
        aliases.push(target.replace("Nerd Font Mono", "NF"));
        aliases.push(target.replace(" Nerd Font Mono", " NF"));
    } else if lower.contains("nerd font") {
        aliases.push(target.replace("Nerd Font", "NF"));
        aliases.push(target.replace(" Nerd Font", " NF"));
        aliases.push(target.replace("Nerd Font", "NFM"));
        aliases.push(target.replace(" Nerd Font", " NFM"));
    }
    for a in &aliases {
        if let Some(f) = installed.iter().find(|i| i.eq_ignore_ascii_case(a.trim())) {
            return Some(f.clone());
        }
    }
    let clean = |s: &str| {
        s.chars()
            .filter(|c| c.is_alphanumeric())
            .flat_map(char::to_lowercase)
            .collect::<String>()
    };
    let clean_target = clean(target);
    if !clean_target.is_empty() {
        if let Some(f) = installed.iter().find(|i| clean(i) == clean_target) {
            return Some(f.clone());
        }
        if let Some(f) = installed.iter().find(|i| {
            let ci = clean(i);
            !ci.is_empty() && (ci.starts_with(&clean_target) || clean_target.starts_with(&ci))
        }) {
            return Some(f.clone());
        }
    }
    None
}

#[allow(dead_code)]
fn strip_json_comments(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for line in s.lines() {
        let trimmed = line.trim_start();
        if trimmed.starts_with("//") {
            continue;
        }
        out.push_str(line);
        out.push('\n');
    }
    out
}

/// A font that only carries icons. The app bundles Symbols Nerd Font Mono and registers it at
/// startup, so it shows up in the installed list, but it has no letters: using it as the terminal
/// font falls every glyph back to a proportional face and the grid falls apart.
fn icon_only_font(name: &str) -> bool {
    name.to_lowercase().contains("symbols")
}

/// Detects the terminal font configured in the system (e.g. Windows Terminal, VS Code)
/// or any installed Nerd Font on the machine.
pub fn detect_system_terminal_font(installed: &[String]) -> Option<DetectedTerminalFont> {
    #[cfg(windows)]
    {
        if let Some(df) = detect_windows_terminal_font(installed) {
            return Some(df);
        }
        if let Some(df) = detect_vscode_terminal_font(installed) {
            return Some(df);
        }
    }
    detect_installed_nerd_font(installed)
}

#[cfg(windows)]
fn detect_windows_terminal_font(installed: &[String]) -> Option<DetectedTerminalFont> {
    let local = std::env::var_os("LOCALAPPDATA").map(PathBuf::from)?;
    let candidates = [
        local.join(r"Packages\Microsoft.WindowsTerminal_8wekyb3d8bbwe\LocalState\settings.json"),
        local.join(
            r"Packages\Microsoft.WindowsTerminalPreview_8wekyb3d8bbwe\LocalState\settings.json",
        ),
        local.join(r"Microsoft\Windows Terminal\settings.json"),
    ];
    for p in candidates {
        if !p.exists() {
            continue;
        }
        let Ok(text) = std::fs::read_to_string(&p) else {
            continue;
        };
        let stripped = strip_json_comments(&text);
        let Ok(json): Result<serde_json::Value, _> = serde_json::from_str(&stripped) else {
            continue;
        };

        let mut found_face = None;
        let mut found_size = None;
        if let Some(list) = json
            .get("profiles")
            .and_then(|pr| pr.get("list"))
            .and_then(|l| l.as_array())
        {
            for prof in list {
                let name = prof
                    .get("name")
                    .and_then(|n| n.as_str())
                    .unwrap_or_default()
                    .to_lowercase();
                if name.contains("powershell")
                    || name.contains("pwsh")
                    || name.contains("cmd")
                    || name.contains("命令提示符")
                {
                    if let Some(face) = prof
                        .get("font")
                        .and_then(|f| f.get("face"))
                        .and_then(|f| f.as_str())
                        .or_else(|| prof.get("fontFace").and_then(|f| f.as_str()))
                    {
                        if !face.trim().is_empty() {
                            found_face = Some(face.trim().to_string());
                            found_size = prof
                                .get("font")
                                .and_then(|f| f.get("size"))
                                .and_then(|s| s.as_f64())
                                .or_else(|| prof.get("fontSize").and_then(|s| s.as_f64()))
                                .map(|s| s as f32);
                            break;
                        }
                    }
                }
            }
        }

        if found_face.is_none() {
            if let Some(defaults) = json.get("profiles").and_then(|pr| pr.get("defaults")) {
                if let Some(face) = defaults
                    .get("font")
                    .and_then(|f| f.get("face"))
                    .and_then(|f| f.as_str())
                    .or_else(|| defaults.get("fontFace").and_then(|f| f.as_str()))
                {
                    if !face.trim().is_empty() {
                        found_face = Some(face.trim().to_string());
                        found_size = defaults
                            .get("font")
                            .and_then(|f| f.get("size"))
                            .and_then(|s| s.as_f64())
                            .or_else(|| defaults.get("fontSize").and_then(|s| s.as_f64()))
                            .map(|s| s as f32);
                    }
                }
            }
        }

        if let Some(raw_face) = found_face {
            // Only adopt a face that is actually installed here. The settings file may have been
            // copied from another machine (or name a font the user removed); returning the raw
            // name would persist an unresolvable family, and GPUI then silently substitutes a
            // proportional UI font, which tears the terminal grid apart.
            if let Some(matched) = match_installed_font(&raw_face, installed) {
                return Some(DetectedTerminalFont {
                    family: matched,
                    size: found_size,
                    source: "Windows Terminal".into(),
                });
            }
        }
    }
    None
}

#[cfg(windows)]
fn detect_vscode_terminal_font(installed: &[String]) -> Option<DetectedTerminalFont> {
    let appdata = std::env::var_os("APPDATA").map(PathBuf::from)?;
    let p = appdata.join(r"Code\User\settings.json");
    if !p.exists() {
        return None;
    }
    let text = std::fs::read_to_string(&p).ok()?;
    let stripped = strip_json_comments(&text);
    let json: serde_json::Value = serde_json::from_str(&stripped).ok()?;
    let face = json
        .get("terminal.integrated.fontFamily")
        .and_then(|f| f.as_str())?;
    let face = face.trim().trim_matches('\'').trim_matches('"');
    if face.is_empty() {
        return None;
    }
    let size = json
        .get("terminal.integrated.fontSize")
        .and_then(|s| s.as_f64())
        .map(|s| s as f32);
    // Same rule as the Windows Terminal probe: an uninstalled face is not a detection result.
    let matched = match_installed_font(face, installed)?;
    Some(DetectedTerminalFont {
        family: matched,
        size,
        source: "VS Code".into(),
    })
}

pub fn detect_installed_nerd_font(installed: &[String]) -> Option<DetectedTerminalFont> {
    const PREFERRED: &[&str] = &[
        "JetBrainsMono NFM",
        "JetBrainsMono NF",
        "CaskaydiaCove Nerd Font Mono",
        "CaskaydiaCove Nerd Font",
        "CaskaydiaCove NF",
        "MesloLGS NF",
        "FiraCode Nerd Font Mono",
        "FiraCode Nerd Font",
        "Hack Nerd Font Mono",
        "Hack Nerd Font",
        "UbuntuMono Nerd Font",
    ];
    for pref in PREFERRED {
        if let Some(f) = installed
            .iter()
            .find(|i| i.eq_ignore_ascii_case(pref) && !icon_only_font(i))
        {
            return Some(DetectedTerminalFont {
                family: f.clone(),
                size: None,
                source: "Nerd Font".into(),
            });
        }
    }
    for f in installed {
        let l = f.to_lowercase();
        if icon_only_font(f) {
            continue;
        }
        if l.contains("nerd font") || l.ends_with(" nfm") || l.ends_with(" nf") {
            return Some(DetectedTerminalFont {
                family: f.clone(),
                size: None,
                source: "Nerd Font".into(),
            });
        }
    }
    None
}

#[cfg(test)]
mod tests {
    #[test]
    fn migrates_once() {
        let d = std::env::temp_dir().join(format!("shellax-mig-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(d.join("agentshell")).unwrap();
        std::fs::write(d.join("agentshell/config.toml"), "x").unwrap();
        assert!(super::migrate_dir(
            &d.join("agentshell"),
            &d.join("shellax")
        ));
        assert_eq!(
            std::fs::read_to_string(d.join("shellax/config.toml")).unwrap(),
            "x"
        );
        std::fs::create_dir_all(d.join("agentshell")).unwrap();
        assert!(
            !super::migrate_dir(&d.join("agentshell"), &d.join("shellax")),
            "new dir exists: keep it"
        );
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn matches_nerd_font_aliases() {
        let installed = vec![
            "Cascadia Mono".into(),
            "Consolas".into(),
            "JetBrainsMono NFM".into(),
            "JetBrainsMono NF".into(),
        ];
        assert_eq!(
            super::match_installed_font("JetBrainsMono Nerd Font Mono", &installed),
            Some("JetBrainsMono NFM".into())
        );
        assert_eq!(
            super::match_installed_font("JetBrainsMono Nerd Font", &installed),
            Some("JetBrainsMono NF".into())
        );
        assert_eq!(
            super::match_installed_font("cascadia mono", &installed),
            Some("Cascadia Mono".into())
        );
        assert_eq!(super::match_installed_font("NonExistent", &installed), None);
    }

    #[test]
    fn detects_installed_nerd_font_fallback() {
        let installed = vec![
            "Arial".into(),
            "Segoe UI".into(),
            "JetBrainsMono NFM".into(),
        ];
        let det = super::detect_installed_nerd_font(&installed).unwrap();
        assert_eq!(det.family, "JetBrainsMono NFM");
        assert_eq!(det.source, "Nerd Font");
    }

    #[test]
    fn skips_the_bundled_icon_font() {
        // Symbols Nerd Font Mono is registered by the app itself and contains no letters, so a
        // machine whose Windows Terminal and VS Code name no font must not be offered it.
        let installed = vec![
            "Segoe UI".into(),
            "Symbols Nerd Font Mono".into(),
            "Consolas".into(),
        ];
        assert_eq!(super::detect_installed_nerd_font(&installed), None);
        assert_eq!(super::detect_system_terminal_font(&installed), None);
    }

    #[cfg(windows)]
    #[test]
    fn detects_windows_terminal_font_live() {
        let installed = vec!["JetBrainsMono NFM".into(), "JetBrainsMono NF".into()];
        if let Some(det) = super::detect_system_terminal_font(&installed) {
            assert!(!det.family.is_empty());
        }
    }
}

#[cfg(test)]
mod locale_tests {
    use super::utf8_locale_fixes as f;
    #[test]
    fn locale() {
        assert!(f(None, None, Some("zh_CN.UTF-8".into()), true).is_empty());
        assert_eq!(
            f(None, None, None, true),
            vec![
                ("LANG", "en_US.UTF-8".to_string()),
                ("LC_CTYPE", "en_US.UTF-8".to_string())
            ]
        );
        assert_eq!(
            f(None, None, Some("zh_CN".into()), true)[0].1,
            "zh_CN.UTF-8"
        );
        assert_eq!(
            f(Some("C".into()), None, Some("en_US.UTF-8".into()), true),
            vec![
                ("LC_CTYPE", "en_US.UTF-8".to_string()),
                ("LC_ALL", "en_US.UTF-8".to_string())
            ]
        );
        assert_eq!(f(None, None, None, false)[0].1, "C.UTF-8");
    }
}

fn win_path_norm_key(s: &str) -> String {
    let mut k = crate::launch::normalize_cli_path(s).replace('/', "\\");
    while k.len() > 1 && k.ends_with('\\') {
        let b = k.as_bytes();
        if k.len() == 3 && b[0].is_ascii_alphabetic() && b[1] == b':' && b[2] == b'\\' {
            break;
        }
        k.pop();
    }
    k.to_ascii_lowercase()
}

/// Append `dir` to a semicolon-separated Windows `PATH` string if not already present
/// (case-insensitive, slash/trailing-backslash normalized). Returns `None` if no change is needed.
pub fn add_dir_to_win_path(existing: &str, dir: &str) -> Option<String> {
    let dir = dir.trim();
    if dir.is_empty() {
        return None;
    }
    let target_key = win_path_norm_key(dir);
    let mut parts: Vec<&str> = existing
        .split(';')
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .collect();
    if parts.iter().any(|p| win_path_norm_key(p) == target_key) {
        return None;
    }
    parts.push(dir);
    Some(parts.join(";"))
}

/// Remove entries matching `dir` from a semicolon-separated Windows `PATH` string.
/// Returns `None` if no matching entry was present.
pub fn remove_dir_from_win_path(existing: &str, dir: &str) -> Option<String> {
    let dir = dir.trim();
    if dir.is_empty() {
        return None;
    }
    let target_key = win_path_norm_key(dir);
    let mut removed = false;
    let kept: Vec<&str> = existing
        .split(';')
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .filter(|p| {
            if win_path_norm_key(p) == target_key {
                removed = true;
                false
            } else {
                true
            }
        })
        .collect();
    if !removed {
        return None;
    }
    Some(kept.join(";"))
}

/// Add `dir` (defaulting to the current executable's directory) to `HKCU\Environment\Path`
/// and broadcast `WM_SETTINGCHANGE` so Explorer, Win+R, and newly launched terminals pick it up.
pub fn register_user_path(dir: Option<&str>) -> anyhow::Result<bool> {
    #[cfg(not(windows))]
    {
        let _ = dir;
        Ok(false)
    }
    #[cfg(windows)]
    {
        update_user_path_reg(dir, add_dir_to_win_path)
    }
}

/// Remove `dir` (defaulting to the current executable's directory) from `HKCU\Environment\Path`
/// and broadcast `WM_SETTINGCHANGE`.
pub fn unregister_user_path(dir: Option<&str>) -> anyhow::Result<bool> {
    #[cfg(not(windows))]
    {
        let _ = dir;
        Ok(false)
    }
    #[cfg(windows)]
    {
        update_user_path_reg(dir, remove_dir_from_win_path)
    }
}

#[cfg(windows)]
fn update_user_path_reg(
    dir: Option<&str>,
    transform: fn(&str, &str) -> Option<String>,
) -> anyhow::Result<bool> {
    use windows_sys::Win32::Foundation::{ERROR_FILE_NOT_FOUND, ERROR_SUCCESS};
    use windows_sys::Win32::System::Registry::{
        RegCloseKey, RegOpenKeyExW, RegQueryValueExW, RegSetValueExW, HKEY, HKEY_CURRENT_USER,
        KEY_READ, KEY_WRITE, REG_EXPAND_SZ, REG_SZ, REG_VALUE_TYPE,
    };
    use windows_sys::Win32::UI::WindowsAndMessaging::{
        SendMessageTimeoutW, HWND_BROADCAST, SMTO_ABORTIFHUNG, WM_SETTINGCHANGE,
    };

    struct RegKeyGuard(HKEY);
    impl Drop for RegKeyGuard {
        fn drop(&mut self) {
            unsafe {
                RegCloseKey(self.0);
            }
        }
    }

    let target_dir = match dir {
        Some(d) => crate::launch::normalize_cli_path(d),
        None => {
            let exe = std::env::current_exe()?;
            let parent = exe
                .parent()
                .ok_or_else(|| anyhow::anyhow!("executable has no parent directory"))?;
            crate::launch::normalize_cli_path(&parent.to_string_lossy())
        }
    };
    if target_dir.is_empty() {
        return Ok(false);
    }

    let sub_w: Vec<u16> = "Environment\0".encode_utf16().collect();
    let name_w: Vec<u16> = "Path\0".encode_utf16().collect();
    let mut hkey: HKEY = std::ptr::null_mut();
    let status = unsafe {
        RegOpenKeyExW(
            HKEY_CURRENT_USER,
            sub_w.as_ptr(),
            0,
            KEY_READ | KEY_WRITE,
            &mut hkey,
        )
    };
    if status != ERROR_SUCCESS {
        anyhow::bail!("RegOpenKeyExW(HKCU\\Environment) failed with code {status}");
    }
    let _guard = RegKeyGuard(hkey);

    let mut reg_type: REG_VALUE_TYPE = REG_EXPAND_SZ;
    let mut byte_len: u32 = 0;
    let q1 = unsafe {
        RegQueryValueExW(
            hkey,
            name_w.as_ptr(),
            std::ptr::null(),
            &mut reg_type,
            std::ptr::null_mut(),
            &mut byte_len,
        )
    };
    let existing = if q1 == ERROR_FILE_NOT_FOUND {
        reg_type = REG_EXPAND_SZ;
        String::new()
    } else if q1 != ERROR_SUCCESS {
        anyhow::bail!("RegQueryValueExW(Path size) failed with code {q1}");
    } else if byte_len == 0 {
        String::new()
    } else {
        let mut buf = vec![0u8; byte_len as usize];
        let q2 = unsafe {
            RegQueryValueExW(
                hkey,
                name_w.as_ptr(),
                std::ptr::null(),
                &mut reg_type,
                buf.as_mut_ptr(),
                &mut byte_len,
            )
        };
        if q2 != ERROR_SUCCESS {
            anyhow::bail!("RegQueryValueExW(Path data) failed with code {q2}");
        }
        let u16_count = (byte_len as usize) / 2;
        let words: Vec<u16> = buf[..u16_count * 2]
            .chunks_exact(2)
            .map(|c| u16::from_le_bytes([c[0], c[1]]))
            .collect();
        let trimmed = match words.iter().rposition(|&w| w != 0) {
            Some(last) => &words[..=last],
            None => &[],
        };
        String::from_utf16_lossy(trimmed)
    };

    let Some(updated) = transform(&existing, &target_dir) else {
        return Ok(false);
    };

    let write_type = if reg_type == REG_SZ || reg_type == REG_EXPAND_SZ {
        reg_type
    } else {
        REG_EXPAND_SZ
    };
    let wide: Vec<u16> = updated.encode_utf16().chain(std::iter::once(0)).collect();
    let byte_slice_len = (wide.len() * 2) as u32;
    let s_status = unsafe {
        RegSetValueExW(
            hkey,
            name_w.as_ptr(),
            0,
            write_type,
            wide.as_ptr() as *const u8,
            byte_slice_len,
        )
    };
    if s_status != ERROR_SUCCESS {
        anyhow::bail!("RegSetValueExW(Path) failed with code {s_status}");
    }

    let env_w: Vec<u16> = "Environment\0".encode_utf16().collect();
    let mut msg_res: usize = 0;
    unsafe {
        SendMessageTimeoutW(
            HWND_BROADCAST,
            WM_SETTINGCHANGE,
            0,
            env_w.as_ptr() as isize,
            SMTO_ABORTIFHUNG,
            2000,
            &mut msg_res,
        );
    }
    Ok(true)
}

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct WinShellIntegration {
    pub current_exe: String,
    pub path_has_current: bool,
    pub app_paths_exe: Option<String>,
    pub app_paths_matches_current: bool,
    pub ctx_menu_cmd: Option<String>,
    pub ctx_menu_matches_current: bool,
}

impl WinShellIntegration {
    pub fn cli_enabled(&self) -> bool {
        self.app_paths_exe.is_some() || self.path_has_current
    }

    pub fn cli_needs_update(&self) -> bool {
        self.cli_enabled() && (!self.app_paths_matches_current || !self.path_has_current)
    }

    pub fn ctx_menu_enabled(&self) -> bool {
        self.ctx_menu_cmd.is_some()
    }

    pub fn ctx_menu_needs_update(&self) -> bool {
        self.ctx_menu_enabled() && !self.ctx_menu_matches_current
    }
}

pub fn win_paths_equal(a: &str, b: &str) -> bool {
    let ka = win_path_norm_key(a);
    let kb = win_path_norm_key(b);
    !ka.is_empty() && ka == kb
}

pub fn extract_exe_from_shell_cmd(cmd: &str) -> String {
    let s = cmd.trim();
    let exe = if let Some(rest) = s.strip_prefix('"') {
        rest.split_once('"').map_or(rest, |(head, _)| head)
    } else {
        s.split_whitespace().next().unwrap_or("")
    };
    crate::launch::normalize_cli_path(exe)
}

pub fn win_path_contains_dir(existing: &str, dir: &str) -> bool {
    let target_key = win_path_norm_key(dir);
    if target_key.is_empty() {
        return false;
    }
    existing
        .split(';')
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .any(|p| win_path_norm_key(p) == target_key)
}

#[cfg(windows)]
const WIN_APP_REG_KEY: &str = r"Software\ShellAX";
#[cfg(windows)]
const WIN_APP_PATHS_KEY: &str = r"Software\Microsoft\Windows\CurrentVersion\App Paths\shellax.exe";
#[cfg(windows)]
const WIN_CTX_BG_KEY: &str = r"Software\Classes\Directory\Background\shell\ShellAX";
#[cfg(windows)]
const WIN_CTX_DIR_KEY: &str = r"Software\Classes\Directory\shell\ShellAX";
#[cfg(windows)]
const WIN_OPT_OUT_PATH: &str = "OptOutPath";
#[cfg(windows)]
const WIN_OPT_OUT_CTX: &str = "OptOutCtxMenu";

#[cfg(windows)]
fn to_wide_z(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}

#[cfg(windows)]
fn read_hkcu_reg_string(subkey: &str, value_name: &str) -> Option<String> {
    use windows_sys::Win32::Foundation::ERROR_SUCCESS;
    use windows_sys::Win32::System::Registry::{
        RegCloseKey, RegOpenKeyExW, RegQueryValueExW, HKEY, HKEY_CURRENT_USER, KEY_READ,
        REG_EXPAND_SZ, REG_SZ, REG_VALUE_TYPE,
    };

    let sub_w = to_wide_z(subkey);
    let name_w = to_wide_z(value_name);
    let mut hkey: HKEY = std::ptr::null_mut();
    let st = unsafe {
        RegOpenKeyExW(
            HKEY_CURRENT_USER,
            sub_w.as_ptr(),
            0,
            KEY_READ,
            &mut hkey,
        )
    };
    if st != ERROR_SUCCESS {
        return None;
    }
    struct Guard(HKEY);
    impl Drop for Guard {
        fn drop(&mut self) {
            unsafe {
                RegCloseKey(self.0);
            }
        }
    }
    let _g = Guard(hkey);

    let mut reg_type: REG_VALUE_TYPE = 0;
    let mut byte_len: u32 = 0;
    let q1 = unsafe {
        RegQueryValueExW(
            hkey,
            name_w.as_ptr(),
            std::ptr::null(),
            &mut reg_type,
            std::ptr::null_mut(),
            &mut byte_len,
        )
    };
    if q1 != ERROR_SUCCESS || (reg_type != REG_SZ && reg_type != REG_EXPAND_SZ) {
        return None;
    }
    if byte_len == 0 {
        return Some(String::new());
    }
    let mut buf = vec![0u8; byte_len as usize];
    let q2 = unsafe {
        RegQueryValueExW(
            hkey,
            name_w.as_ptr(),
            std::ptr::null(),
            &mut reg_type,
            buf.as_mut_ptr(),
            &mut byte_len,
        )
    };
    if q2 != ERROR_SUCCESS {
        return None;
    }
    let u16_count = (byte_len as usize) / 2;
    let words: Vec<u16> = buf[..u16_count * 2]
        .chunks_exact(2)
        .map(|c| u16::from_le_bytes([c[0], c[1]]))
        .collect();
    let trimmed = match words.iter().rposition(|&w| w != 0) {
        Some(last) => &words[..=last],
        None => &[],
    };
    Some(String::from_utf16_lossy(trimmed))
}

#[cfg(windows)]
fn write_hkcu_reg_sz(subkey: &str, value_name: &str, value: &str) -> anyhow::Result<()> {
    use windows_sys::Win32::Foundation::ERROR_SUCCESS;
    use windows_sys::Win32::System::Registry::{
        RegCloseKey, RegCreateKeyW, RegSetValueExW, HKEY, HKEY_CURRENT_USER, REG_SZ,
    };

    let sub_w = to_wide_z(subkey);
    let name_w = to_wide_z(value_name);
    let mut hkey: HKEY = std::ptr::null_mut();
    let st = unsafe { RegCreateKeyW(HKEY_CURRENT_USER, sub_w.as_ptr(), &mut hkey) };
    if st != ERROR_SUCCESS {
        anyhow::bail!("RegCreateKeyW({subkey}) failed with code {st}");
    }
    struct Guard(HKEY);
    impl Drop for Guard {
        fn drop(&mut self) {
            unsafe {
                RegCloseKey(self.0);
            }
        }
    }
    let _g = Guard(hkey);

    let wide = to_wide_z(value);
    let s_st = unsafe {
        RegSetValueExW(
            hkey,
            name_w.as_ptr(),
            0,
            REG_SZ,
            wide.as_ptr() as *const u8,
            (wide.len() * 2) as u32,
        )
    };
    if s_st != ERROR_SUCCESS {
        anyhow::bail!("RegSetValueExW({subkey}\\{value_name}) failed with code {s_st}");
    }
    Ok(())
}

#[cfg(windows)]
fn write_hkcu_reg_dword(subkey: &str, value_name: &str, value: u32) -> anyhow::Result<()> {
    use windows_sys::Win32::Foundation::ERROR_SUCCESS;
    use windows_sys::Win32::System::Registry::{
        RegCloseKey, RegCreateKeyW, RegSetValueExW, HKEY, HKEY_CURRENT_USER, REG_DWORD,
    };

    let sub_w = to_wide_z(subkey);
    let name_w = to_wide_z(value_name);
    let mut hkey: HKEY = std::ptr::null_mut();
    let st = unsafe { RegCreateKeyW(HKEY_CURRENT_USER, sub_w.as_ptr(), &mut hkey) };
    if st != ERROR_SUCCESS {
        anyhow::bail!("RegCreateKeyW({subkey}) failed with code {st}");
    }
    struct Guard(HKEY);
    impl Drop for Guard {
        fn drop(&mut self) {
            unsafe {
                RegCloseKey(self.0);
            }
        }
    }
    let _g = Guard(hkey);

    let bytes = value.to_le_bytes();
    let s_st = unsafe {
        RegSetValueExW(
            hkey,
            name_w.as_ptr(),
            0,
            REG_DWORD,
            bytes.as_ptr(),
            bytes.len() as u32,
        )
    };
    if s_st != ERROR_SUCCESS {
        anyhow::bail!("RegSetValueExW({subkey}\\{value_name}) failed with code {s_st}");
    }
    Ok(())
}

#[cfg(windows)]
fn delete_hkcu_reg_value(subkey: &str, value_name: &str) -> anyhow::Result<()> {
    use windows_sys::Win32::Foundation::{
        ERROR_FILE_NOT_FOUND, ERROR_PATH_NOT_FOUND, ERROR_SUCCESS,
    };
    use windows_sys::Win32::System::Registry::{
        RegCloseKey, RegDeleteValueW, RegOpenKeyExW, HKEY, HKEY_CURRENT_USER, KEY_WRITE,
    };

    let sub_w = to_wide_z(subkey);
    let name_w = to_wide_z(value_name);
    let mut hkey: HKEY = std::ptr::null_mut();
    let st = unsafe {
        RegOpenKeyExW(
            HKEY_CURRENT_USER,
            sub_w.as_ptr(),
            0,
            KEY_WRITE,
            &mut hkey,
        )
    };
    if st == ERROR_FILE_NOT_FOUND || st == ERROR_PATH_NOT_FOUND {
        return Ok(());
    }
    if st != ERROR_SUCCESS {
        anyhow::bail!("RegOpenKeyExW({subkey}) failed with code {st}");
    }
    struct Guard(HKEY);
    impl Drop for Guard {
        fn drop(&mut self) {
            unsafe {
                RegCloseKey(self.0);
            }
        }
    }
    let _g = Guard(hkey);

    let d_st = unsafe { RegDeleteValueW(hkey, name_w.as_ptr()) };
    if d_st != ERROR_SUCCESS && d_st != ERROR_FILE_NOT_FOUND && d_st != ERROR_PATH_NOT_FOUND {
        anyhow::bail!("RegDeleteValueW({subkey}\\{value_name}) failed with code {d_st}");
    }
    Ok(())
}

#[cfg(windows)]
fn delete_hkcu_reg_tree(subkey: &str) -> anyhow::Result<()> {
    use windows_sys::Win32::Foundation::{
        ERROR_FILE_NOT_FOUND, ERROR_PATH_NOT_FOUND, ERROR_SUCCESS,
    };
    use windows_sys::Win32::System::Registry::{RegDeleteTreeW, HKEY_CURRENT_USER};

    let sub_w = to_wide_z(subkey);
    let st = unsafe { RegDeleteTreeW(HKEY_CURRENT_USER, sub_w.as_ptr()) };
    if st != ERROR_SUCCESS && st != ERROR_FILE_NOT_FOUND && st != ERROR_PATH_NOT_FOUND {
        anyhow::bail!("RegDeleteTreeW({subkey}) failed with code {st}");
    }
    Ok(())
}

#[cfg(windows)]
fn current_exe_and_dir() -> anyhow::Result<(String, String)> {
    let exe = std::env::current_exe()?;
    let exe_str = crate::launch::normalize_cli_path(&exe.to_string_lossy());
    let dir = exe
        .parent()
        .ok_or_else(|| anyhow::anyhow!("executable has no parent directory"))?;
    let dir_str = crate::launch::normalize_cli_path(&dir.to_string_lossy());
    Ok((exe_str, dir_str))
}

pub fn query_win_shell_integration() -> WinShellIntegration {
    #[cfg(not(windows))]
    {
        WinShellIntegration::default()
    }
    #[cfg(windows)]
    {
        let Ok((current_exe, current_dir)) = current_exe_and_dir() else {
            return WinShellIntegration::default();
        };
        let path_val = read_hkcu_reg_string("Environment", "Path").unwrap_or_default();
        let path_has_current = win_path_contains_dir(&path_val, &current_dir);
        let app_paths_exe = read_hkcu_reg_string(WIN_APP_PATHS_KEY, "")
            .map(|s| crate::launch::normalize_cli_path(&s))
            .filter(|s| !s.is_empty());
        let app_paths_matches_current = app_paths_exe
            .as_deref()
            .is_some_and(|p| win_paths_equal(p, &current_exe));
        let ctx_cmd_key = format!(r"{WIN_CTX_BG_KEY}\command");
        let ctx_menu_cmd = read_hkcu_reg_string(&ctx_cmd_key, "")
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty());
        let ctx_menu_matches_current = ctx_menu_cmd
            .as_deref()
            .is_some_and(|c| win_paths_equal(&extract_exe_from_shell_cmd(c), &current_exe));
        WinShellIntegration {
            current_exe,
            path_has_current,
            app_paths_exe,
            app_paths_matches_current,
            ctx_menu_cmd,
            ctx_menu_matches_current,
        }
    }
}

pub fn set_win_cli_integration(enabled: bool) -> anyhow::Result<()> {
    #[cfg(not(windows))]
    {
        let _ = enabled;
        Ok(())
    }
    #[cfg(windows)]
    {
        if enabled {
            let (current_exe, current_dir) = current_exe_and_dir()?;
            write_hkcu_reg_sz(WIN_APP_PATHS_KEY, "", &current_exe)?;
            write_hkcu_reg_sz(WIN_APP_PATHS_KEY, "Path", &current_dir)?;
            register_user_path(Some(&current_dir))?;
            delete_hkcu_reg_value(WIN_APP_REG_KEY, WIN_OPT_OUT_PATH)?;
        } else {
            let old_app_dir = read_hkcu_reg_string(WIN_APP_PATHS_KEY, "")
                .and_then(|s| {
                    let norm = crate::launch::normalize_cli_path(&s);
                    std::path::Path::new(&norm)
                        .parent()
                        .map(|p| crate::launch::normalize_cli_path(&p.to_string_lossy()))
                })
                .filter(|s| !s.is_empty());
            delete_hkcu_reg_tree(WIN_APP_PATHS_KEY)?;
            unregister_user_path(None)?;
            if let Some(old_dir) = old_app_dir {
                let _ = unregister_user_path(Some(&old_dir));
            }
            write_hkcu_reg_dword(WIN_APP_REG_KEY, WIN_OPT_OUT_PATH, 1)?;
        }
        Ok(())
    }
}

pub fn set_win_ctx_menu_integration(enabled: bool) -> anyhow::Result<()> {
    #[cfg(not(windows))]
    {
        let _ = enabled;
        Ok(())
    }
    #[cfg(windows)]
    {
        if enabled {
            let (current_exe, _) = current_exe_and_dir()?;
            let icon = format!("{current_exe},0");
            let cmd = format!("\"{current_exe}\" --cwd \"%V\"");
            for key in [WIN_CTX_BG_KEY, WIN_CTX_DIR_KEY] {
                write_hkcu_reg_sz(key, "", "Open in ShellAX")?;
                write_hkcu_reg_sz(key, "Icon", &icon)?;
                let cmd_key = format!(r"{key}\command");
                write_hkcu_reg_sz(&cmd_key, "", &cmd)?;
            }
            delete_hkcu_reg_value(WIN_APP_REG_KEY, WIN_OPT_OUT_CTX)?;
        } else {
            delete_hkcu_reg_tree(WIN_CTX_BG_KEY)?;
            delete_hkcu_reg_tree(WIN_CTX_DIR_KEY)?;
            write_hkcu_reg_dword(WIN_APP_REG_KEY, WIN_OPT_OUT_CTX, 1)?;
        }
        Ok(())
    }
}

#[cfg(test)]
mod win_path_tests {
    use super::{
        add_dir_to_win_path, extract_exe_from_shell_cmd, remove_dir_from_win_path,
        win_path_contains_dir, win_paths_equal, WinShellIntegration,
    };

    #[test]
    fn add_dir_appends_dedupes_and_preserves_env_vars() {
        let dir = r"C:\Users\alice\AppData\Local\Programs\ShellAX";
        assert_eq!(add_dir_to_win_path("", dir).as_deref(), Some(dir));
        assert_eq!(
            add_dir_to_win_path(r"%USERPROFILE%\bin;;C:\Tools;", dir).as_deref(),
            Some(r"%USERPROFILE%\bin;C:\Tools;C:\Users\alice\AppData\Local\Programs\ShellAX")
        );
        // Case-insensitive and trailing slash deduplication
        assert_eq!(
            add_dir_to_win_path(
                r"c:\users\alice\appdata\local\programs\shellax\;C:\Tools",
                dir
            ),
            None
        );
    }

    #[test]
    fn remove_dir_strips_matching_entries_only() {
        let dir = r"C:\Users\alice\AppData\Local\Programs\ShellAX";
        assert_eq!(
            remove_dir_from_win_path(
                r"%USERPROFILE%\bin;c:\users\alice\appdata\local\programs\shellax\;C:\Tools",
                dir
            )
            .as_deref(),
            Some(r"%USERPROFILE%\bin;C:\Tools")
        );
        assert_eq!(remove_dir_from_win_path(dir, dir).as_deref(), Some(""));
        assert_eq!(remove_dir_from_win_path(r"C:\Tools", dir), None);
    }

    #[test]
    fn shell_integration_helpers_extract_and_compare_paths() {
        assert_eq!(
            extract_exe_from_shell_cmd(r#""C:\Program Files\ShellAX\shellax.exe" --cwd "%V""#),
            r"C:\Program Files\ShellAX\shellax.exe"
        );
        assert_eq!(
            extract_exe_from_shell_cmd(r"\\?\D:\Apps\ShellAX\shellax.exe --cwd %V"),
            r"D:\Apps\ShellAX\shellax.exe"
        );
        assert!(win_paths_equal(
            r"c:\apps\shellax\shellax.exe",
            r"C:/Apps/ShellAX/shellax.exe"
        ));
        assert!(win_path_contains_dir(
            r"C:\Tools;c:\apps\shellax\",
            r"C:\Apps\ShellAX"
        ));
        assert!(!win_path_contains_dir(r"C:\Tools", r"C:\Apps\ShellAX"));
    }

    #[test]
    fn shell_integration_state_tracks_enabled_and_outdated() {
        let off = WinShellIntegration::default();
        assert!(!off.cli_enabled());
        assert!(!off.cli_needs_update());
        assert!(!off.ctx_menu_enabled());
        assert!(!off.ctx_menu_needs_update());

        let current = WinShellIntegration {
            current_exe: r"C:\Apps\ShellAX\shellax.exe".into(),
            path_has_current: true,
            app_paths_exe: Some(r"C:\Apps\ShellAX\shellax.exe".into()),
            app_paths_matches_current: true,
            ctx_menu_cmd: Some(r#""C:\Apps\ShellAX\shellax.exe" --cwd "%V""#.into()),
            ctx_menu_matches_current: true,
        };
        assert!(current.cli_enabled() && !current.cli_needs_update());
        assert!(current.ctx_menu_enabled() && !current.ctx_menu_needs_update());

        let outdated = WinShellIntegration {
            current_exe: r"D:\Portable\ShellAX\shellax.exe".into(),
            path_has_current: false,
            app_paths_exe: Some(r"C:\Old\shellax.exe".into()),
            app_paths_matches_current: false,
            ctx_menu_cmd: Some(r#""C:\Old\shellax.exe" --cwd "%V""#.into()),
            ctx_menu_matches_current: false,
        };
        assert!(outdated.cli_enabled() && outdated.cli_needs_update());
        assert!(outdated.ctx_menu_enabled() && outdated.ctx_menu_needs_update());
    }
}
