//! Pure logic behind SFTP "follow terminal cwd": mapping a terminal cwd to an absolute
//! directory and deciding when the SFTP pane should navigate.

/// Map a terminal cwd (OSC 7 / OSC 9;9 path or prompt text, maybe `~`-relative) to an absolute
/// SFTP directory. Supports both POSIX paths (`/var/log`) and Windows drive paths (`C:\Users\a`,
/// `C:/Users/a`, `/C:/Users/a` → canonical Win32-OpenSSH SFTP `/C:/Users/a` or `/C:/`).
pub fn follow_target(cwd: &str, home: &str) -> Option<String> {
    let c = cwd.trim();
    if c.is_empty() {
        return None;
    }
    if c == "~" {
        if let Some(w) = crate::sftp::normalize_win_sftp_path(home) {
            return Some(w);
        }
        if home.is_empty() || !home.starts_with('/') {
            return None;
        }
        let n = crate::ctxmenu::normalize(home);
        return Some(if n.is_empty() { "/".into() } else { n });
    }
    if let Some(r) = c.strip_prefix("~/").or_else(|| c.strip_prefix("~\\")) {
        if home.is_empty() {
            return None;
        }
        if let Some(wh) = crate::sftp::normalize_win_sftp_path(home) {
            let joined = format!("{}/{}", wh.trim_end_matches('/'), r.replace('\\', "/"));
            return crate::sftp::normalize_win_sftp_path(&joined);
        }
        if !home.starts_with('/') {
            return None;
        }
        let joined = format!("{}/{}", home.trim_end_matches('/'), r.replace('\\', "/"));
        let n = crate::ctxmenu::normalize(&joined);
        return Some(if n.is_empty() { "/".into() } else { n });
    }
    if let Some(w) = crate::sftp::normalize_win_sftp_path(c) {
        return Some(w);
    }
    if !c.starts_with('/') {
        return None;
    }
    let n = crate::ctxmenu::normalize(c);
    Some(if n.is_empty() { "/".into() } else { n })
}

/// Follow state: navigates only when the *terminal's* cwd changes, so the user can still browse
/// elsewhere in the SFTP pane until the shell moves again.
#[derive(Default, Debug, Clone)]
pub struct Follow {
    pub on: bool,
    pub last: Option<String>,
}
impl Follow {
    pub fn new(on: bool) -> Self {
        Self { on, last: None }
    }
    /// Returns the directory to navigate to, if any.
    pub fn step(&mut self, term_cwd: Option<&str>, home: &str, current: &str) -> Option<String> {
        if !self.on {
            return None;
        }
        let d = follow_target(term_cwd?, home)?;
        if self.last.as_deref() == Some(d.as_str()) {
            return None;
        }
        self.last = Some(d.clone());
        (d != current).then_some(d)
    }
    pub fn set(&mut self, on: bool) {
        self.on = on;
        self.last = None;
    }
}

/// Window title / tab title for an SFTP view.
pub fn title(host_label: &str) -> String {
    format!("SFTP · {host_label}")
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn follow_target_paths() {
        assert_eq!(follow_target("~", "/home/u").as_deref(), Some("/home/u"));
        assert_eq!(
            follow_target("~/a b/../c", "/home/u/").as_deref(),
            Some("/home/u/c")
        );
        assert_eq!(
            follow_target("/var/log/./nginx", "").as_deref(),
            Some("/var/log/nginx")
        );
        assert_eq!(follow_target("/", "").as_deref(), Some("/"));
        assert_eq!(follow_target("rel/dir", "/h"), None);
        assert_eq!(follow_target("~/x", ""), None);
        assert_eq!(follow_target("  ", "/h"), None);
        assert_eq!(
            follow_target("/数据/日志", "").as_deref(),
            Some("/数据/日志")
        );
    }
    #[test]
    fn follow_target_windows_osc9_and_osc7() {
        // OSC 9;9 emits C:\Users\Admin, OSC 7 parse_osc7 converts /C:/... to C:\...
        assert_eq!(
            follow_target(r"C:\Users\Administrator\Documents", "").as_deref(),
            Some("/C:/Users/Administrator/Documents")
        );
        assert_eq!(follow_target(r"C:\", "").as_deref(), Some("/C:/"));
        assert_eq!(follow_target("d:", "").as_deref(), Some("/D:/"));
        assert_eq!(
            follow_target("/c:/Program Files/OpenSSH/../Logs", "").as_deref(),
            Some("/C:/Program Files/Logs")
        );
        assert_eq!(
            follow_target("~", "/C:/Users/Admin").as_deref(),
            Some("/C:/Users/Admin")
        );
        assert_eq!(
            follow_target(r"~\Desktop\ops", "/C:/Users/Admin").as_deref(),
            Some("/C:/Users/Admin/Desktop/ops")
        );
        let mut f = Follow::new(true);
        assert_eq!(
            f.step(Some(r"C:\Windows\System32"), "/C:/Users/Admin", "/C:/Users/Admin")
                .as_deref(),
            Some("/C:/Windows/System32")
        );
        assert_eq!(
            f.step(Some(r"C:\Windows\System32\"), "/C:/Users/Admin", "/C:/Windows/System32"),
            None
        );
    }
    #[test]
    fn follow_only_on_terminal_change() {
        let mut f = Follow::new(true);
        assert_eq!(f.step(Some("/tmp"), "/h", "/h").as_deref(), Some("/tmp"));
        // user browsed elsewhere; same terminal cwd -> no jump back
        assert_eq!(f.step(Some("/tmp"), "/h", "/etc"), None);
        assert_eq!(
            f.step(Some("~/src"), "/h", "/etc").as_deref(),
            Some("/h/src")
        );
        // already there -> remembered, no navigation
        assert_eq!(f.step(Some("/etc"), "/h", "/etc"), None);
        assert_eq!(f.step(None, "/h", "/etc"), None);
        f.set(false);
        assert_eq!(f.step(Some("/var"), "/h", "/etc"), None);
        f.set(true);
        assert_eq!(f.step(Some("/var"), "/h", "/etc").as_deref(), Some("/var"));
    }
}
