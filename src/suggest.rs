//! History-based autosuggestions (fish / zsh-autosuggestions style), implemented from scratch.
//!
//! Pieces:
//! - [`History`]: per-host command list, newest last, deduplicated, with a sensitive-command filter.
//! - [`InputTracker`]: figures out "what the user has typed on the prompt line" either from an
//!   OSC 133;B prompt mark (shell integration) or from a keystroke buffer that is cross-checked
//!   against the screen (works over SSH with no remote install, and naturally skips unechoed
//!   password input).

/// Maximum entries kept per history.
pub const MAX_HISTORY: usize = 5000;

/// One recorded command. `ts` is unix seconds; missing on lines written before timestamps existed.
/// `cwd` is the working directory where the command was executed (when known).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HistItem {
    pub cmd: String,
    pub ts: Option<i64>,
    pub cwd: Option<String>,
}

#[derive(Default, Debug, Clone)]
pub struct History {
    entries: Vec<HistItem>,
    /// Our own history file (append-only, one command per line, mode 0600). None = memory only.
    path: Option<std::path::PathBuf>,
}

/// File name stem for a history key. `@.-_` are kept so `user@host:22` stays readable.
pub fn history_stem(key: &str) -> String {
    key.chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || "@.-_".contains(c) {
                c
            } else {
                '_'
            }
        })
        .collect()
}

/// `{data_dir}/history/{sanitized key}.txt`.
pub fn history_path(dir: &std::path::Path, key: &str) -> std::path::PathBuf {
    dir.join("history")
        .join(format!("{}.txt", history_stem(key)))
}

fn escape_cwd(cwd: &str) -> String {
    let mut out = String::with_capacity(cwd.len());
    for b in cwd.bytes() {
        match b {
            b'%' => out.push_str("%25"),
            b'\t' => out.push_str("%09"),
            b'\n' => out.push_str("%0A"),
            b'\r' => out.push_str("%0D"),
            _ => out.push(b as char),
        }
    }
    out
}

fn unescape_cwd(s: &str) -> String {
    let b = s.as_bytes();
    let mut out = Vec::with_capacity(b.len());
    let mut i = 0;
    while i < b.len() {
        if b[i] == b'%' && i + 2 < b.len() {
            if let Ok(v) = u8::from_str_radix(&s[i + 1..i + 3], 16) {
                out.push(v);
                i += 3;
                continue;
            }
        }
        out.push(b[i]);
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

pub fn normalize_cwd(raw: &str) -> Option<String> {
    let s = raw.trim();
    if s.is_empty() {
        return None;
    }
    let mut s = s.to_string();
    while s.len() > 1 && (s.ends_with('/') || s.ends_with('\\')) {
        if s.len() == 3 && s.as_bytes()[1] == b':' && (s.ends_with(":/") || s.ends_with(":\\")) {
            break;
        }
        s.pop();
    }
    Some(s)
}

fn strip_home_prefix<'a>(path: &'a str, home: Option<&str>) -> Option<&'a str> {
    if let Some(rest) = path.strip_prefix("~/") {
        return Some(rest);
    }
    if path == "~" {
        return Some("");
    }
    if let Some(h) = home.and_then(normalize_cwd) {
        if path == h {
            return Some("");
        }
        if let Some(rest) = path.strip_prefix(&h) {
            if let Some(rest) = rest.strip_prefix(['/', '\\']) {
                return Some(rest);
            }
        }
    }
    None
}

fn plausible_home_tail(path: &str) -> Option<&str> {
    if let Some(rest) = path.strip_prefix("~/") {
        return Some(rest);
    }
    if path == "~" {
        return Some("");
    }
    for prefix in ["/home/", "/Users/"] {
        if let Some(after) = path.strip_prefix(prefix) {
            return match after.split_once('/') {
                Some((_, tail)) => Some(tail),
                None => Some(""),
            };
        }
    }
    if let Some(tail) = path.strip_prefix("/root/") {
        return Some(tail);
    }
    if path == "/root" {
        return Some("");
    }
    None
}

pub fn cwd_matches(a: Option<&str>, b: Option<&str>, home: Option<&str>) -> bool {
    let (Some(a), Some(b)) = (a.and_then(normalize_cwd), b.and_then(normalize_cwd)) else {
        return false;
    };
    if a == b {
        return true;
    }
    if let (Some(ta), Some(tb)) = (strip_home_prefix(&a, home), strip_home_prefix(&b, home)) {
        return ta == tb;
    }
    // When home isn't explicitly known (e.g. SSH prompt ~/k8s vs OSC 7 /home/user/k8s),
    // match `~/tail` against `/home/<user>/tail`, `/Users/<user>/tail`, or `/root/tail`.
    if (a.starts_with('~') ^ b.starts_with('~'))
        && plausible_home_tail(&a).is_some()
        && plausible_home_tail(&a) == plausible_home_tail(&b)
    {
        return true;
    }
    false
}

/// `1700000000\tcmd` or `1700000000\t@cwd=<escaped>\tcmd`.
pub fn parse_hist_line_cwd(line: &str) -> (Option<i64>, Option<String>, &str) {
    if let Some((a, b)) = line.split_once('\t') {
        if let Ok(n) = a.parse::<i64>() {
            if (1_000_000_000..10_000_000_000).contains(&n) {
                if let Some((mid, cmd)) = b.split_once('\t') {
                    if let Some(raw_cwd) = mid.strip_prefix("@cwd=") {
                        return (Some(n), normalize_cwd(&unescape_cwd(raw_cwd)), cmd);
                    }
                }
                return (Some(n), None, b);
            }
        }
    }
    (None, None, line)
}

/// `1700000000\tcmd` is a timestamped line. Anything else, including a command that happens to
/// contain a tab, stays a legacy command — unless the prefix is a plausible unix second.
pub fn parse_hist_line(line: &str) -> (Option<i64>, &str) {
    let (ts, _, cmd) = parse_hist_line_cwd(line);
    (ts, cmd)
}

fn now_ts() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0)
}

/// Strip zsh EXTENDED_HISTORY prefix ": <epoch>:<duration>;".
fn strip_zsh_prefix(line: &str) -> &str {
    if let Some(rest) = line.strip_prefix(": ") {
        if let Some(i) = rest.find(';') {
            let meta = &rest[..i];
            if meta
                .split(':')
                .all(|p| !p.is_empty() && p.bytes().all(|b| b.is_ascii_digit()))
            {
                return &rest[i + 1..];
            }
        }
    }
    line
}

impl History {
    pub fn new() -> Self {
        Self::default()
    }

    /// Open (or create) a persistent history file and load it.
    pub fn open(path: impl Into<std::path::PathBuf>) -> Self {
        let path = path.into();
        let mut h = Self::default();
        h.path = Some(path.clone());
        if let Ok(body) = std::fs::read_to_string(&path) {
            for l in body.lines() {
                let (ts, cwd, cmd) = parse_hist_line_cwd(l);
                h.insert_item_in(cmd, ts, cwd);
            }
            // compact when the file grew far past the cap
            if body.lines().count() > MAX_HISTORY * 2 {
                h.rewrite();
            }
        }
        h
    }

    /// Load from a bash- or zsh-style history file body (`#<epoch>` lines skipped, zsh
    /// `: ts:0;cmd` prefixes stripped, zsh multi-line continuations dropped). Not persisted.
    /// Imported commands stay older than any timestamped entries already recorded in ShellAX.
    pub fn extend_from_bash_history(&mut self, body: &str) {
        let mut seeded = History::new();
        let mut cont = false;
        for line in body.lines() {
            let was_cont = cont;
            cont = line.ends_with('\\');
            if was_cont || cont || line.starts_with('#') {
                continue;
            }
            seeded.insert(strip_zsh_prefix(line));
        }
        if seeded.entries.is_empty() {
            return;
        }
        let mut ts_cmds: std::collections::HashSet<String> = std::collections::HashSet::new();
        let mut legacy = Vec::new();
        let mut timestamped = Vec::new();
        for item in self.entries.drain(..) {
            if item.ts.is_some() {
                ts_cmds.insert(item.cmd.clone());
                timestamped.push(item);
            } else {
                legacy.push(item);
            }
        }
        let seed_cmds: std::collections::HashSet<String> =
            seeded.entries.iter().map(|e| e.cmd.clone()).collect();
        legacy.retain(|e| !seed_cmds.contains(&e.cmd) && !ts_cmds.contains(&e.cmd));
        let imported = seeded
            .entries
            .into_iter()
            .filter(|e| !ts_cmds.contains(&e.cmd));
        self.entries = legacy.into_iter().chain(imported).chain(timestamped).collect();
        if self.entries.len() > MAX_HISTORY {
            let drop_n = self.entries.len() - MAX_HISTORY;
            self.entries.drain(..drop_n);
        }
    }

    /// Record a command typed in this app (persisted when a file is attached). Returns false if filtered out.
    pub fn add(&mut self, cmd: &str) -> bool {
        self.add_in(cmd, None)
    }

    /// Record a command with the working directory it ran in.
    pub fn add_in(&mut self, cmd: &str, cwd: Option<&str>) -> bool {
        let ts = now_ts();
        let cwd = cwd.and_then(normalize_cwd);
        let ok = self.insert_item_in(cmd, Some(ts), cwd.clone());
        if ok {
            if let Some(p) = &self.path {
                use std::io::Write;
                let mut o = std::fs::OpenOptions::new();
                o.create(true).append(true);
                #[cfg(unix)]
                {
                    use std::os::unix::fs::OpenOptionsExt;
                    o.mode(0o600);
                }
                if let Some(dir) = p.parent() {
                    let _ = std::fs::create_dir_all(dir);
                }
                if let Ok(mut f) = o.open(p) {
                    let stored = self.entries.last().map(|e| e.cmd.as_str()).unwrap_or("");
                    if let Some(c) = &cwd {
                        let _ = writeln!(f, "{ts}\t@cwd={}\t{stored}", escape_cwd(c));
                    } else {
                        let _ = writeln!(f, "{ts}\t{stored}");
                    }
                }
            }
        }
        ok
    }

    fn insert_item_in(&mut self, cmd: &str, ts: Option<i64>, cwd: Option<String>) -> bool {
        // Leading space = user asked not to record (bash HISTCONTROL=ignorespace convention).
        if cmd.starts_with(' ') {
            return false;
        }
        let cmd = cmd.trim_end();
        if cmd.trim().is_empty() || cmd.len() > 1000 || is_sensitive(cmd) {
            return false;
        }
        let cwd = cwd.and_then(|c| normalize_cwd(&c));
        self.entries.retain(|e| {
            if e.cmd != cmd {
                return true;
            }
            match (&e.cwd, &cwd) {
                // Keep separate records for different known directories; upgrade cwd=None if we now know cwd.
                (Some(a), Some(b)) => a != b,
                (None, Some(_)) => false,
                (Some(_), None) => true,
                (None, None) => false,
            }
        });
        self.entries.push(HistItem {
            cmd: cmd.to_string(),
            ts,
            cwd,
        });
        if self.entries.len() > MAX_HISTORY {
            self.entries.remove(0);
        }
        true
    }

    fn insert(&mut self, cmd: &str) -> bool {
        self.insert_item_in(cmd, None, None)
    }

    fn serialized(&self) -> String {
        let mut s = String::new();
        for e in &self.entries {
            if let Some(ts) = e.ts {
                s.push_str(&ts.to_string());
                s.push('\t');
                if let Some(c) = &e.cwd {
                    s.push_str("@cwd=");
                    s.push_str(&escape_cwd(c));
                    s.push('\t');
                }
            }
            s.push_str(&e.cmd);
            s.push('\n');
        }
        s
    }

    fn rewrite(&self) {
        let Some(p) = &self.path else { return };
        if let Some(dir) = p.parent() {
            let _ = std::fs::create_dir_all(dir);
        }
        let _ = std::fs::write(p, self.serialized());
    }

    /// Drop one command and rewrite the file.
    pub fn remove(&mut self, cmd: &str) -> bool {
        let n = self.entries.len();
        self.entries.retain(|e| e.cmd != cmd);
        let changed = self.entries.len() != n;
        if changed {
            self.rewrite();
        }
        changed
    }

    pub fn items(&self) -> &[HistItem] {
        &self.entries
    }

    /// Forget everything (and truncate the persisted file).
    pub fn clear(&mut self) {
        self.entries.clear();
        if let Some(p) = &self.path {
            let _ = std::fs::write(p, "");
        }
    }

    pub fn len(&self) -> usize {
        self.entries.len()
    }
    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    /// Dropdown candidates for `input`: prefix matches first, then substring, then fuzzy
    /// (in-order characters); newest first inside each group, deduplicated, sensitive commands
    /// and the input itself excluded. Each item carries the matched char ranges for highlighting.
    pub fn matches(&self, input: &str, max: usize) -> Vec<Match> {
        rank_matches(
            self.entries.iter().rev().map(|e| e.cmd.as_str()),
            input,
            max,
        )
    }

    /// Context-aware dropdown candidates:
    /// P1: commands executed in `ctx.cwd` (newest first)
    /// P2: matching scripts/executables in `ctx.dir_files` (deduped against P1)
    /// P3: global commands from other/unknown directories (cross-dir relative scripts excluded)
    pub fn matches_in(&self, input: &str, ctx: &SuggestCtx<'_>, max: usize) -> Vec<Match> {
        if max == 0 || input.trim().is_empty() {
            return vec![];
        }
        let dir_hits = if ctx.include_dir_files {
            dir_file_candidates(input, ctx.dir_files, max)
        } else {
            vec![]
        };
        if !ctx.dir_aware || ctx.cwd.is_none() {
            let mut seen = std::collections::HashSet::new();
            let mut out = Vec::new();
            for m in self.matches(input, max) {
                if seen.insert(m.cmd.clone()) {
                    out.push(m);
                }
            }
            for m in dir_hits {
                if out.len() >= max {
                    break;
                }
                if seen.insert(m.cmd.clone()) {
                    out.push(m);
                }
            }
            out.truncate(max);
            return out;
        }

        let mut p1_cmds: Vec<&str> = Vec::new();
        let mut p3_cmds: Vec<&str> = Vec::new();
        for e in self.entries.iter().rev() {
            if cwd_matches(e.cwd.as_deref(), ctx.cwd, ctx.home) {
                p1_cmds.push(e.cmd.as_str());
            } else if let Some(target) = is_dir_bound_cmd(&e.cmd) {
                // Suppress relative scripts from other directories; for legacy/imported entries
                // without cwd, only allow if that target actually exists in the current directory.
                if e.cwd.is_none() && dir_has_target(ctx.dir_files, &target) {
                    p3_cmds.push(e.cmd.as_str());
                }
            } else {
                p3_cmds.push(e.cmd.as_str());
            }
        }

        let mut p1 = rank_matches(p1_cmds.into_iter(), input, max);
        for m in &mut p1 {
            m.source = MatchSource::DirHistory;
        }
        let p3 = rank_matches(p3_cmds.into_iter(), input, max);

        let q = input.trim_start();
        let ql = q.to_lowercase();
        let has_local_prefix = p1
            .iter()
            .chain(dir_hits.iter())
            .any(|m| m.cmd.to_lowercase().starts_with(&ql));

        let mut seen = std::collections::HashSet::new();
        let mut out = Vec::new();
        for m in p1.into_iter().chain(dir_hits.into_iter()) {
            if out.len() >= max {
                break;
            }
            if seen.insert(m.cmd.clone()) {
                out.push(m);
            }
        }
        for m in p3 {
            if out.len() >= max {
                break;
            }
            if has_local_prefix && !m.cmd.to_lowercase().starts_with(&ql) {
                continue;
            }
            if seen.insert(m.cmd.clone()) {
                out.push(m);
            }
        }
        out
    }

    /// Remaining text to suggest for `input`, newest matching entry wins.
    pub fn suggest(&self, input: &str) -> Option<String> {
        if input.trim().is_empty() {
            return None;
        }
        self.entries
            .iter()
            .rev()
            .find(|e| e.cmd.len() > input.len() && e.cmd.starts_with(input))
            .map(|e| e.cmd[input.len()..].to_string())
    }

    /// Context-aware inline ghost suggestion: P1 (same-dir history) -> P2 (dir files) -> P3 (global history).
    pub fn suggest_in(&self, input: &str, ctx: &SuggestCtx<'_>) -> Option<String> {
        if input.trim().is_empty() {
            return None;
        }
        if !ctx.dir_aware || ctx.cwd.is_none() {
            if let Some(s) = self.suggest(input) {
                return Some(s);
            }
            if ctx.include_dir_files {
                return dir_file_candidates(input, ctx.dir_files, 1)
                    .into_iter()
                    .find(|m| m.cmd.len() > input.len() && m.cmd.starts_with(input))
                    .map(|m| m.cmd[input.len()..].to_string());
            }
            return None;
        }
        // P1: same-directory history
        if let Some(hit) = self
            .entries
            .iter()
            .rev()
            .filter(|e| cwd_matches(e.cwd.as_deref(), ctx.cwd, ctx.home))
            .find(|e| e.cmd.len() > input.len() && e.cmd.starts_with(input))
        {
            return Some(hit.cmd[input.len()..].to_string());
        }
        // P2: matching script/executable in current directory
        if ctx.include_dir_files {
            if let Some(m) = dir_file_candidates(input, ctx.dir_files, 1)
                .into_iter()
                .find(|m| m.cmd.len() > input.len() && m.cmd.starts_with(input))
            {
                return Some(m.cmd[input.len()..].to_string());
            }
        }
        // P3: global history (cross-dir relative scripts excluded)
        self.entries
            .iter()
            .rev()
            .filter(|e| {
                !cwd_matches(e.cwd.as_deref(), ctx.cwd, ctx.home)
                    && match is_dir_bound_cmd(&e.cmd) {
                        Some(target) => e.cwd.is_none() && dir_has_target(ctx.dir_files, &target),
                        None => true,
                    }
            })
            .find(|e| e.cmd.len() > input.len() && e.cmd.starts_with(input))
            .map(|e| e.cmd[input.len()..].to_string())
    }
}

/// Origin of a suggestion item for ranking and UI badges/icons.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum MatchSource {
    DirHistory,
    DirFile,
    #[default]
    GlobalHistory,
}

/// Entry from the current directory used for script/executable suggestions.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DirFile {
    pub name: String,
    pub is_exec: bool,
    pub is_dir: bool,
}

/// Context passed into [`History::matches_in`] and [`History::suggest_in`].
#[derive(Debug, Clone, Copy, Default)]
pub struct SuggestCtx<'a> {
    pub cwd: Option<&'a str>,
    pub home: Option<&'a str>,
    pub dir_files: &'a [DirFile],
    pub dir_aware: bool,
    pub include_dir_files: bool,
}

/// One dropdown candidate; `hl` are char-index ranges `[start, end)` of the matched text.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Match {
    pub cmd: String,
    pub hl: Vec<(usize, usize)>,
    pub source: MatchSource,
}

fn dir_has_target(files: &[DirFile], target: &str) -> bool {
    let head = target.split(['/', '\\']).next().unwrap_or(target);
    !head.is_empty() && files.iter().any(|f| f.name == head)
}

fn is_runner(cmd: &str) -> bool {
    matches!(
        cmd,
        "bash"
            | "sh"
            | "zsh"
            | "dash"
            | "fish"
            | "source"
            | "."
            | "python"
            | "python3"
            | "node"
            | "ruby"
            | "perl"
    )
}

fn is_file_tool(cmd: &str) -> bool {
    is_runner(cmd)
        || matches!(
            cmd,
            "chmod" | "cat" | "bat" | "less" | "head" | "tail" | "vim" | "nvim" | "nano" | "rm"
                | "mv" | "cp"
        )
}

/// If `cmd` references a relative script or local file in the working directory, returns that
/// relative target (e.g. `bash install.sh` -> `Some("install.sh")`, `./run.sh` -> `Some("run.sh")`).
pub fn is_dir_bound_cmd(cmd: &str) -> Option<String> {
    let mut it = cmd.split_whitespace().peekable();
    let mut first = it.next()?;
    if first == "sudo" {
        while let Some(&tok) = it.peek() {
            if tok.starts_with('-') {
                let takes_val = matches!(tok, "-u" | "-g" | "-C" | "-p" | "-h");
                it.next();
                if takes_val {
                    it.next();
                }
                continue;
            }
            break;
        }
        first = it.next()?;
    }
    if let Some(rel) = first.strip_prefix("./") {
        let clean = rel.trim_start_matches("./");
        return (!clean.is_empty()).then(|| clean.to_string());
    }
    if first.starts_with("../") {
        return Some(first.to_string());
    }
    if !is_file_tool(first) {
        return None;
    }
    for tok in it {
        if matches!(tok, "-c" | "-e" | "-m") && is_runner(first) {
            return None;
        }
        if tok.starts_with('-') || (first == "chmod" && tok.starts_with('+')) {
            continue;
        }
        if tok.starts_with(['/', '~', '$', '<', '>', '|', '&', ';'])
            || tok.starts_with("http://")
            || tok.starts_with("https://")
        {
            return None;
        }
        let clean = tok.strip_prefix("./").unwrap_or(tok);
        return (!clean.is_empty()).then(|| clean.to_string());
    }
    None
}

fn preferred_ext(runner: &str, name: &str) -> bool {
    let l = name.to_ascii_lowercase();
    match runner {
        "bash" | "sh" | "dash" => l.ends_with(".sh") || l.ends_with(".bash"),
        "zsh" | "source" | "." => l.ends_with(".zsh") || l.ends_with(".sh"),
        "python" | "python3" => l.ends_with(".py"),
        "node" => l.ends_with(".js") || l.ends_with(".mjs") || l.ends_with(".ts"),
        "ruby" => l.ends_with(".rb"),
        "perl" => l.ends_with(".pl"),
        _ => false,
    }
}

fn is_script_ext(name: &str) -> bool {
    let l = name.to_ascii_lowercase();
    [".sh", ".bash", ".zsh", ".py", ".rb", ".pl", ".js", ".ts"]
        .iter()
        .any(|ext| l.ends_with(ext))
}

/// Suggest matching scripts / executables in `files` when `input` is `./...` or `<runner> ...`.
pub fn dir_file_candidates(input: &str, files: &[DirFile], max: usize) -> Vec<Match> {
    if max == 0 || files.is_empty() {
        return vec![];
    }
    let trimmed = input.trim_start();
    if trimmed.is_empty() {
        return vec![];
    }
    let lead_ws = &input[..input.len() - trimmed.len()];
    if let Some(arg) = trimmed.strip_prefix("./") {
        if arg.chars().any(char::is_whitespace) || arg.contains('/') {
            return vec![];
        }
        let show_hidden = arg.starts_with('.');
        let ql = arg.to_lowercase();
        let qn = input.chars().count();
        let mut exact = Vec::new();
        let mut ci = Vec::new();
        for f in files {
            if f.is_dir || (!show_hidden && f.name.starts_with('.')) {
                continue;
            }
            if !(f.is_exec || is_script_ext(&f.name)) {
                continue;
            }
            let cmd = format!("{lead_ws}./{}", f.name);
            if cmd == input {
                continue;
            }
            if f.name.starts_with(arg) {
                exact.push(Match {
                    cmd,
                    hl: vec![(0, qn)],
                    source: MatchSource::DirFile,
                });
            } else if f.name.to_lowercase().starts_with(&ql) {
                ci.push(Match {
                    cmd,
                    hl: vec![(0, qn)],
                    source: MatchSource::DirFile,
                });
            }
        }
        return exact.into_iter().chain(ci).take(max).collect();
    }

    let trailing_ws = trimmed.ends_with(char::is_whitespace);
    let (base_part, arg) = if trailing_ws {
        (input, "")
    } else if let Some(idx) = trimmed.rfind(char::is_whitespace) {
        let split_at = lead_ws.len() + idx + 1;
        (&input[..split_at], &input[split_at..])
    } else {
        return vec![];
    };
    if arg.starts_with(['/', '~', '-', '$']) || arg.contains('/') {
        return vec![];
    }
    let tokens: Vec<&str> = base_part.split_whitespace().collect();
    let Some(&runner) = tokens.first() else {
        return vec![];
    };
    if !is_runner(runner) {
        return vec![];
    }
    // Only complete the first non-flag argument after the runner.
    for &t in &tokens[1..] {
        if matches!(t, "-c" | "-e" | "-m") || !t.starts_with('-') {
            return vec![];
        }
    }

    let show_hidden = arg.starts_with('.');
    let ql = arg.to_lowercase();
    let qn = input.chars().count();
    let (mut pref_exact, mut pref_ci, mut other_exact, mut other_ci) =
        (vec![], vec![], vec![], vec![]);
    for f in files {
        if f.is_dir || (!show_hidden && f.name.starts_with('.')) {
            continue;
        }
        let cmd = format!("{base_part}{}", f.name);
        if cmd == input {
            continue;
        }
        let pref = preferred_ext(runner, &f.name) || f.is_exec;
        if f.name.starts_with(arg) {
            let m = Match {
                cmd,
                hl: vec![(0, qn)],
                source: MatchSource::DirFile,
            };
            if pref {
                pref_exact.push(m);
            } else {
                other_exact.push(m);
            }
        } else if f.name.to_lowercase().starts_with(&ql) {
            let m = Match {
                cmd,
                hl: vec![(0, qn)],
                source: MatchSource::DirFile,
            };
            if pref {
                pref_ci.push(m);
            } else {
                other_ci.push(m);
            }
        }
    }
    if arg.is_empty() && !pref_exact.is_empty() {
        return pref_exact.into_iter().take(max).collect();
    }
    pref_exact
        .into_iter()
        .chain(pref_ci)
        .chain(other_exact)
        .chain(other_ci)
        .take(max)
        .collect()
}

fn is_token_boundary(s: &str, byte_idx: usize) -> bool {
    if byte_idx == 0 {
        return true;
    }
    s[..byte_idx]
        .chars()
        .next_back()
        .is_some_and(|c| c.is_whitespace() || matches!(c, '|' | '&' | ';' | '/' | '('))
}

/// Rank `cmds` (newest first) against `input`. See [`History::matches`].
pub fn rank_matches<'a>(
    cmds: impl Iterator<Item = &'a str>,
    input: &str,
    max: usize,
) -> Vec<Match> {
    let q = input.trim_start();
    if q.trim().is_empty() || max == 0 {
        return vec![];
    }
    let ql = q.to_lowercase();
    let qn = q.chars().count();
    let has_space = q.chars().any(char::is_whitespace);
    let mut seen = std::collections::HashSet::new();
    let (mut pre, mut pre_ci, mut tok, mut sub, mut fuz) = (vec![], vec![], vec![], vec![], vec![]);
    for cmd in cmds {
        if cmd == q || cmd.trim().is_empty() || !seen.insert(cmd) || is_sensitive(cmd) {
            continue;
        }
        if cmd.starts_with(q) {
            if pre.len() < max {
                pre.push(Match {
                    cmd: cmd.into(),
                    hl: vec![(0, qn)],
                    source: MatchSource::GlobalHistory,
                });
            }
            if pre.len() >= max {
                break;
            }
            continue;
        }
        let lower = cmd.to_lowercase();
        // char-index search on the lowercased text (same char count for ASCII and most scripts)
        if lower.chars().count() == cmd.chars().count() {
            if lower.starts_with(&ql) {
                if pre.len() + pre_ci.len() < max {
                    pre_ci.push(Match {
                        cmd: cmd.into(),
                        hl: vec![(0, qn)],
                        source: MatchSource::GlobalHistory,
                    });
                }
                continue;
            }
            // Search all occurrences for a word/command-token boundary match before falling back to substring.
            let mut matched_tok = None;
            let mut first_sub = None;
            let mut off = 0;
            while let Some(rel) = lower[off..].find(&ql) {
                let b = off + rel;
                if first_sub.is_none() {
                    first_sub = Some(b);
                }
                if is_token_boundary(&lower, b) {
                    matched_tok = Some(b);
                    break;
                }
                let step = lower[b..].chars().next().map_or(1, char::len_utf8);
                off = b + step;
            }
            if let Some(b) = matched_tok {
                if tok.len() < max {
                    let st = lower[..b].chars().count();
                    tok.push(Match {
                        cmd: cmd.into(),
                        hl: vec![(st, st + qn)],
                        source: MatchSource::GlobalHistory,
                    });
                }
                continue;
            }
            if let Some(b) = first_sub {
                if sub.len() < max {
                    let st = lower[..b].chars().count();
                    sub.push(Match {
                        cmd: cmd.into(),
                        hl: vec![(st, st + qn)],
                        source: MatchSource::GlobalHistory,
                    });
                }
                continue;
            }
            if fuz.len() < max && qn >= 2 {
                // fuzzy hits stay in the list only as last-resort fallback; highlight 2+ contiguous chars
                if let Some(hl) = fuzzy_ranges(&lower, &ql) {
                    fuz.push(Match {
                        cmd: cmd.into(),
                        hl: hl.into_iter().filter(|(a, b)| b - a >= 2).collect(),
                        source: MatchSource::GlobalHistory,
                    });
                }
            }
        }
    }
    let prefix_count = pre.len() + pre_ci.len();
    let mut out: Vec<Match> = pre.into_iter().chain(pre_ci).collect();
    // Avoid flooding clean prefix hits (e.g. `bash ...`) with unrelated commands containing `bash`
    // as an argument, or random `.bashrc` / scattered fuzzy hits.
    if prefix_count == 0 {
        out.extend(tok);
        if out.is_empty() {
            out.extend(sub);
        }
        if out.is_empty() {
            out.extend(fuz);
        }
    } else if prefix_count < 3 && !has_space {
        out.extend(tok.into_iter().take(3 - prefix_count));
    }
    out.truncate(max);
    out
}

/// In-order character match of `q` in `s` (both lowercased); merged char ranges.
fn fuzzy_ranges(s: &str, q: &str) -> Option<Vec<(usize, usize)>> {
    let mut want = q.chars().filter(|c| !c.is_whitespace()).peekable();
    let mut out: Vec<(usize, usize)> = vec![];
    for (i, ch) in s.chars().enumerate() {
        let Some(&w) = want.peek() else { break };
        if ch == w {
            want.next();
            match out.last_mut() {
                Some(r) if r.1 == i => r.1 = i + 1,
                _ => out.push((i, i + 1)),
            }
        }
    }
    want.peek().is_none().then_some(out)
}

/// Heuristic filter for commands that likely contain secrets. Such commands are neither stored
/// nor suggested.
/// Extra user regexes (settings: suggest.filter_patterns), checked in addition to the built-ins.
pub static EXTRA_FILTERS: std::sync::RwLock<Vec<regex::Regex>> = std::sync::RwLock::new(Vec::new());

pub fn set_extra_filters(patterns: &[String]) -> Vec<String> {
    let mut bad = vec![];
    let v = patterns
        .iter()
        .filter_map(|p| regex::Regex::new(p).map_err(|_| bad.push(p.clone())).ok())
        .collect();
    *EXTRA_FILTERS.write().unwrap() = v;
    bad
}

pub fn is_sensitive(cmd: &str) -> bool {
    if EXTRA_FILTERS
        .read()
        .unwrap()
        .iter()
        .any(|r| r.is_match(cmd))
    {
        return true;
    }
    let l = cmd.to_ascii_lowercase();
    const WORDS: &[&str] = &[
        "password",
        "passwd=",
        "pwd=",
        "secret",
        "token",
        "api_key",
        "apikey",
        "access_key",
        "private_key",
        "authorization:",
        "bearer ",
        "sshpass",
        "aws_secret",
    ];
    if WORDS.iter().any(|w| l.contains(w)) {
        return true;
    }
    // mysql -pSECRET / mysql --password=...
    if (l.starts_with("mysql") || l.contains(" mysql "))
        && l.split_whitespace()
            .any(|t| t.starts_with("-p") && t.len() > 2)
    {
        return true;
    }
    // curl -u user:pass, URLs with inline credentials
    if l.split_whitespace()
        .collect::<Vec<_>>()
        .windows(2)
        .any(|w| (w[0] == "-u" || w[0] == "--user") && w[1].contains(':'))
    {
        return true;
    }
    if l.contains("://")
        && l.split("://").nth(1).is_some_and(|r| {
            r.split('/')
                .next()
                .is_some_and(|h| h.contains(':') && h.contains('@'))
        })
    {
        return true;
    }
    // export FOO_KEY=... style assignments
    l.split_whitespace().any(|t| {
        t.contains('=') && {
            let k = t.split('=').next().unwrap_or("");
            k.ends_with("_key") || k.ends_with("_pass") || k.ends_with("_pw")
        }
    })
}

/// How we currently know the input line.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Source {
    Osc133,
    Keystrokes,
}

/// Tracks the user's in-progress command line for one terminal pane.
#[derive(Debug, Default, Clone)]
pub struct InputTracker {
    buf: String,
    /// false once the user did something we can't model (history nav, Ctrl-R, Tab completion, cursor moves…)
    valid: bool,
    /// Verified prompt prefix on the current cursor line (captured from echoed keystrokes or an
    /// unambiguous shell prompt), allowing us to keep tracking commands across Tab completion,
    /// cursor edits, and paste over SSH where OSC 133 is unavailable.
    anchor: Option<String>,
}

fn looks_like_shell_prompt(before_cursor: &str) -> bool {
    let trimmed_end = before_cursor;
    let has_sigil = ["$ ", "# ", "% ", "> ", "❯ ", "➜ "]
        .iter()
        .any(|s| trimmed_end.ends_with(s));
    if !has_sigil {
        return false;
    }
    let lower = before_cursor.to_ascii_lowercase();
    !["password", "passphrase", "passwd", "pin:", "otp", "token"]
        .iter()
        .any(|w| lower.contains(w))
}

pub enum Key<'a> {
    Text(&'a str),
    Backspace,
    Enter,
    Interrupt,
    KillLine,
    Other,
}

impl InputTracker {
    pub fn new() -> Self {
        Self {
            buf: String::new(),
            valid: true,
            anchor: None,
        }
    }

    /// Feed a key the user typed. Returns the submitted command on Enter (if we knew it).
    pub fn key(&mut self, k: Key) -> Option<String> {
        match k {
            Key::Text(t) => {
                if t.chars().any(|c| c.is_control()) {
                    self.valid = false
                } else {
                    self.buf.push_str(t)
                }
                None
            }
            Key::Backspace => {
                self.buf.pop();
                None
            }
            Key::KillLine | Key::Interrupt => {
                self.reset();
                None
            }
            Key::Enter => {
                let out = self.valid.then(|| self.buf.clone());
                self.reset();
                out
            }
            Key::Other => {
                self.valid = false;
                None
            }
        }
    }
    pub fn reset(&mut self) {
        self.buf.clear();
        self.valid = true;
        self.anchor = None;
    }
    pub fn buffer(&self) -> Option<&str> {
        self.valid.then_some(self.buf.as_str())
    }

    /// Record the prompt prefix once echoed keystrokes confirm we are on a normal echoing line.
    pub fn observe_screen(&mut self, before_cursor: &str) {
        if self.valid && !self.buf.is_empty() && self.anchor.is_none() {
            if let Some(prefix) = before_cursor.strip_suffix(&self.buf) {
                self.anchor = Some(prefix.to_string());
            }
        }
    }

    /// Capture the prompt prefix before an untrackable key (Tab, arrows, paste) so we can still
    /// read the completed/edited command from the screen when Enter is pressed.
    pub fn anchor_prompt_hint(&mut self, before_cursor: &str) {
        self.observe_screen(before_cursor);
        if self.anchor.is_none()
            && self.valid
            && self.buf.is_empty()
            && looks_like_shell_prompt(before_cursor)
        {
            self.anchor = Some(before_cursor.to_string());
        }
    }

    /// Decide the current input given the screen text left of the cursor on the cursor row.
    /// `prompt_col` is the OSC 133;B column on this row, if shell integration reported one.
    /// Returns None when we are not confident (e.g. typed text is not echoed => password prompt).
    pub fn current_input(
        &self,
        before_cursor: &str,
        prompt_col: Option<usize>,
    ) -> Option<(String, Source)> {
        if let Some(col) = prompt_col {
            let s: String = before_cursor.chars().skip(col).collect();
            return Some((s, Source::Osc133));
        }
        if let Some(b) = self.buffer() {
            if !b.is_empty() && before_cursor.ends_with(b) {
                return Some((b.to_string(), Source::Keystrokes));
            }
            return None;
        }
        if let Some(anchor) = &self.anchor {
            if let Some(rest) = before_cursor.strip_prefix(anchor.as_str()) {
                if !rest.is_empty() {
                    return Some((rest.to_string(), Source::Keystrokes));
                }
            }
        }
        None
    }
}

impl InputTracker {
    /// Like [`current_input`](Self::current_input) but for the moment Enter is pressed: the echo of
    /// the last few keystrokes may still be in flight (fast typing over SSH), so accept the buffer if
    /// the screen already shows at least half of it (and at least one char). Unechoed input
    /// (passwords) shows nothing and is therefore never recorded.
    pub fn submitted_input(
        &self,
        before_cursor: &str,
        prompt_col: Option<usize>,
    ) -> Option<String> {
        if let Some((s, Source::Osc133)) = self.current_input(before_cursor, prompt_col) {
            // with OSC 133 the screen is authoritative, but pending echo may truncate it: prefer the
            // keystroke buffer when it extends what is on screen
            if let Some(b) = self.buffer() {
                if b.starts_with(s.as_str()) && !b.is_empty() {
                    return Some(b.to_string());
                }
            }
            return Some(s);
        }
        if let Some(b) = self.buffer() {
            let n = b.chars().count();
            let shown = (1..=n).rev().find(|&k| {
                let pre: String = b.chars().take(k).collect();
                before_cursor.ends_with(&pre)
            })?;
            return (shown * 2 >= n).then(|| b.to_string());
        }
        if let Some(anchor) = &self.anchor {
            let rest = before_cursor.strip_prefix(anchor.as_str())?.trim_end();
            if !rest.is_empty() {
                return Some(rest.to_string());
            }
        }
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn zsh_history_and_persistence() {
        let mut h = History::new();
        h.extend_from_bash_history(
            ": 1700000000:0;git status\n: 1700000001:0;echo a \\\nb\nls -la\n",
        );
        assert_eq!(h.suggest("git s").as_deref(), Some("tatus"));
        assert_eq!(h.suggest("ls -").as_deref(), Some("la"));
        assert!(h.suggest("b").is_none());
        let p = std::env::temp_dir().join(format!("as-hist-{}.txt", std::process::id()));
        let _ = std::fs::remove_file(&p);
        let mut a = History::open(&p);
        assert!(a.add("cargo build --release"));
        assert!(!a.add("export TOKEN=abc"));
        let b = History::open(&p);
        assert_eq!(b.suggest("cargo b").as_deref(), Some("uild --release"));
        assert_eq!(b.len(), 1);
        let _ = std::fs::remove_file(&p);
    }
    #[test]
    fn submitted_tolerates_pending_echo_but_not_passwords() {
        let mut t = InputTracker::new();
        for ch in ["l", "s", " ", "-", "l", "a"] {
            t.key(Key::Text(ch));
        }
        assert_eq!(
            t.submitted_input("$ ls -l", None).as_deref(),
            Some("ls -la")
        );
        assert_eq!(t.submitted_input("$ l", None), None, "too little echoed");
        assert_eq!(t.submitted_input("Password: ", None), None);
    }

    #[test]
    fn dropdown_ranking() {
        let cmds = [
            "git status",
            "ls -la",
            "git stash pop",
            "cat .gitignore",
            "grep it x",
            "git status",
            "export API_KEY=1",
        ];
        let m = rank_matches(cmds.iter().copied(), "git", 10);
        let names: Vec<&str> = m.iter().map(|x| x.cmd.as_str()).collect();
        // prefix (newest first, deduped); substring inside `.gitignore` and scattered fuzzy `grep it x`
        // do not pollute prefix results
        assert_eq!(names, ["git status", "git stash pop"]);
        assert_eq!(m[0].hl, vec![(0, 3)]);
        // token-boundary match when no prefix match exists
        assert_eq!(
            rank_matches(["Make build"].iter().copied(), "build", 10)[0].hl,
            vec![(5, 10)]
        );
        // exact input excluded, sensitive dropped, max respected, blank input empty
        assert!(rank_matches(["ls"].iter().copied(), "ls", 10).is_empty());
        assert!(rank_matches(cmds.iter().copied(), "api", 10)
            .iter()
            .all(|x| !x.cmd.contains("API_KEY")));
        assert_eq!(rank_matches(cmds.iter().copied(), "s", 2).len(), 2);
        assert!(rank_matches(cmds.iter().copied(), "  ", 10).is_empty());
        // fuzzy fallback still works when prefix/token/substring have zero hits
        let fuz = rank_matches(["git stash pop"].iter().copied(), "gsp", 10);
        assert_eq!(fuz.len(), 1);
        assert_eq!(fuz[0].cmd, "git stash pop");
    }

    #[test]
    fn bash_prefix_does_not_flood_with_bashrc_or_exec_noise() {
        let cmds = [
            "bash install.sh",
            "bash -x a.sh",
            "bash pclong_updata.sh",
            "k exec -it runner -- bash",
            "source ~/.bashrc",
            "curl -fsSL https://bun.sh/install | bash",
        ];
        let m = rank_matches(cmds.iter().copied(), "bash", 10);
        let names: Vec<&str> = m.iter().map(|x| x.cmd.as_str()).collect();
        assert_eq!(
            names,
            ["bash install.sh", "bash -x a.sh", "bash pclong_updata.sh"]
        );
        // typing the script name still finds it via token boundary
        let script = rank_matches(cmds.iter().copied(), "pclong", 10);
        assert_eq!(script.len(), 1);
        assert_eq!(script[0].cmd, "bash pclong_updata.sh");
        // typing `bashrc` still finds `source ~/.bashrc` via substring fallback
        let rc = rank_matches(cmds.iter().copied(), "bashrc", 10);
        assert_eq!(rc.len(), 1);
        assert_eq!(rc[0].cmd, "source ~/.bashrc");
    }

    #[test]
    fn remote_bash_history_does_not_outrank_timestamped_entries() {
        let mut h = History::new();
        assert!(h.add("bash pclong_updata.sh"));
        h.extend_from_bash_history("bash install.sh\nbash old.sh\nbash pclong_updata.sh\n");
        let m = h.matches("bash", 10);
        assert_eq!(m[0].cmd, "bash pclong_updata.sh");
        assert_eq!(h.suggest("bash "), Some("pclong_updata.sh".to_string()));
    }

    #[test]
    fn suggests_newest_prefix_match() {
        let mut h = History::new();
        h.add("git status");
        h.add("git stash pop");
        h.add("ls -la");
        assert_eq!(h.suggest("git st").as_deref(), Some("ash pop"));
        h.add("git status");
        assert_eq!(h.suggest("git st").as_deref(), Some("atus"));
        assert_eq!(h.suggest("ls -la"), None, "exact match has nothing left");
        assert_eq!(h.suggest(""), None);
        assert_eq!(h.suggest("   "), None);
        assert_eq!(h.len(), 3, "dedup");
    }

    #[test]
    fn filters_sensitive_and_ignorespace() {
        let mut h = History::new();
        assert!(!h.add(" rm -rf secret-dir"));
        assert!(!h.add("export GITHUB_TOKEN=abc"));
        assert!(!h.add("mysql -uroot -phunter2"));
        assert!(!h.add("curl -u bob:pw https://x"));
        assert!(!h.add("git clone https://bob:pw@example.com/r.git"));
        assert!(!h.add("export DB_PASS=x"));
        assert!(h.add("mysql -uroot -p"));
        assert!(h.add("curl https://example.com"));
        assert_eq!(h.len(), 2);
    }

    #[test]
    fn bash_history_import_skips_timestamps() {
        let mut h = History::new();
        h.extend_from_bash_history("#1700000000\nls\ncd /tmp\n");
        assert_eq!(h.len(), 2);
        assert_eq!(h.suggest("cd").as_deref(), Some(" /tmp"));
    }

    #[test]
    fn timestamped_lines_round_trip_and_do_not_leak_into_suggestions() {
        let p = std::env::temp_dir().join(format!("as-hist-ts-{}.txt", std::process::id()));
        let _ = std::fs::remove_file(&p);
        std::fs::write(&p, "git status\n1700000000\tls -la\n").unwrap();
        let h = History::open(&p);
        assert_eq!(h.len(), 2);
        assert!(h
            .items()
            .iter()
            .any(|e| e.cmd == "git status" && e.ts.is_none()));
        assert!(h
            .items()
            .iter()
            .any(|e| e.cmd == "ls -la" && e.ts == Some(1_700_000_000)));
        assert_eq!(h.suggest("ls").as_deref(), Some(" -la"));
        assert!(
            h.suggest("170").is_none(),
            "the timestamp is not part of the command"
        );
        let mut w = History::open(&p);
        assert!(w.add("pwd"));
        let body = std::fs::read_to_string(&p).unwrap();
        assert!(body
            .lines()
            .any(|l| l.ends_with("\tpwd") || l.contains("\tpwd")));
        assert!(w.remove("pwd"));
        assert!(!std::fs::read_to_string(&p).unwrap().contains("pwd"));
        let _ = std::fs::remove_file(&p);
    }

    #[test]
    fn tracker_keystrokes_and_echo_check() {
        let mut t = InputTracker::new();
        t.key(Key::Text("g"));
        t.key(Key::Text("ix"));
        t.key(Key::Backspace);
        t.key(Key::Text("t"));
        assert_eq!(t.buffer(), Some("git"));
        // echoed on screen after a prompt
        assert_eq!(
            t.current_input("user@h:~$ git", None)
                .map(|x| x.0)
                .as_deref(),
            Some("git")
        );
        // not echoed (password prompt) => no suggestion
        assert_eq!(t.current_input("[sudo] password for user: ", None), None);
        assert_eq!(t.key(Key::Enter).as_deref(), Some("git"));
        assert_eq!(t.buffer(), Some(""));
    }

    #[test]
    fn tracker_invalidated_by_unknown_keys() {
        let mut t = InputTracker::new();
        t.key(Key::Text("ls"));
        t.key(Key::Other); // e.g. Up arrow recalled history
        assert_eq!(t.buffer(), None);
        assert_eq!(t.current_input("$ cargo build", None), None);
        assert_eq!(
            t.key(Key::Enter),
            None,
            "unknown command line is not recorded"
        );
        assert_eq!(t.buffer(), Some(""), "valid again after Enter");
    }

    #[test]
    fn tracker_keeps_command_across_tab_completion_and_paste_when_anchored() {
        let mut t = InputTracker::new();
        for ch in ["b", "a", "s", "h", " ", "p", "c", "l"] {
            t.key(Key::Text(ch));
        }
        // user hits Tab for remote shell completion before/after echo settles
        t.anchor_prompt_hint("user@pclong-dev:~/k8s$ bash pcl");
        t.key(Key::Other);
        assert_eq!(t.buffer(), None);
        // shell completes `pclong_updata.sh` on screen
        assert_eq!(
            t.current_input("user@pclong-dev:~/k8s$ bash pclong_updata.sh", None)
                .map(|x| x.0)
                .as_deref(),
            Some("bash pclong_updata.sh")
        );
        assert_eq!(
            t.submitted_input("user@pclong-dev:~/k8s$ bash pclong_updata.sh", None)
                .as_deref(),
            Some("bash pclong_updata.sh")
        );
        t.key(Key::Enter);

        // paste at an empty shell prompt also anchors and records, while Password prompt does not
        t.anchor_prompt_hint("user@pclong-dev:~/k8s$ ");
        t.key(Key::Other);
        assert_eq!(
            t.submitted_input("user@pclong-dev:~/k8s$ ls -la", None)
                .as_deref(),
            Some("ls -la")
        );
        t.key(Key::Enter);

        t.anchor_prompt_hint("[sudo] password for user: ");
        t.key(Key::Other);
        assert_eq!(t.submitted_input("[sudo] password for user: ", None), None);
    }

    #[test]
    fn cwd_aware_prioritizes_current_dir_and_suppresses_other_dir_scripts() {
        let mut h = History::new();
        // Remote bash history brings an old `bash install.sh` from another folder
        h.extend_from_bash_history("bash install.sh\ngit status\ndocker ps\n");
        // Ran `bash old_deploy.sh` in ~/other
        assert!(h.add_in("bash old_deploy.sh", Some("~/other")));
        // Ran `bash pclong_updata.sh --fast` in /home/alice/k8s
        assert!(h.add_in("bash pclong_updata.sh --fast", Some("/home/alice/k8s")));

        let files = [
            DirFile {
                name: "install_docker.sh".into(),
                is_exec: true,
                is_dir: false,
            },
            DirFile {
                name: "pclong_updata.sh".into(),
                is_exec: true,
                is_dir: false,
            },
            DirFile {
                name: "notes.txt".into(),
                is_exec: false,
                is_dir: false,
            },
        ];
        let ctx = SuggestCtx {
            cwd: Some("~/k8s"),
            home: Some("/home/alice"),
            dir_files: &files,
            dir_aware: true,
            include_dir_files: true,
        };

        // Typing `bash install_` must NOT suggest `bash install.sh` (from another dir / global history);
        // instead it suggests `install_docker.sh` from the current directory!
        assert_eq!(
            h.suggest_in("bash install_", &ctx).as_deref(),
            Some("docker.sh")
        );
        let m_ins = h.matches_in("bash install_", &ctx, 10);
        assert_eq!(m_ins.len(), 1);
        assert_eq!(m_ins[0].cmd, "bash install_docker.sh");
        assert_eq!(m_ins[0].source, MatchSource::DirFile);

        // Typing `bash ` shows P1 (`bash pclong_updata.sh --fast`) first, then P2 (`bash install_docker.sh`, `bash pclong_updata.sh`),
        // and suppresses `bash old_deploy.sh` & `bash install.sh`!
        let m_bash = h.matches_in("bash ", &ctx, 10);
        let cmds: Vec<&str> = m_bash.iter().map(|x| x.cmd.as_str()).collect();
        assert_eq!(
            cmds,
            [
                "bash pclong_updata.sh --fast",
                "bash install_docker.sh",
                "bash pclong_updata.sh",
            ]
        );
        assert_eq!(m_bash[0].source, MatchSource::DirHistory);
        assert_eq!(m_bash[1].source, MatchSource::DirFile);

        // Typing `./` suggests executable/script files in current dir
        let dot = h.matches_in("./", &ctx, 10);
        let dot_cmds: Vec<&str> = dot.iter().map(|x| x.cmd.as_str()).collect();
        assert_eq!(dot_cmds, ["./install_docker.sh", "./pclong_updata.sh"]);

        // Global commands like `git status` still work across directories!
        assert_eq!(h.suggest_in("git ", &ctx).as_deref(), Some("status"));
    }

    #[test]
    fn cwd_persists_across_reopen_and_dedups_per_directory() {
        let p = std::env::temp_dir().join(format!("as-hist-cwd-{}.txt", std::process::id()));
        let _ = std::fs::remove_file(&p);
        {
            let mut h = History::open(&p);
            assert!(h.add_in("bash deploy.sh", Some("/srv/app-a")));
            assert!(h.add_in("bash deploy.sh", Some("/srv/app-b")));
            assert_eq!(h.len(), 2);
        }
        let h2 = History::open(&p);
        assert_eq!(h2.len(), 2);
        assert_eq!(h2.items()[0].cwd.as_deref(), Some("/srv/app-a"));
        assert_eq!(h2.items()[1].cwd.as_deref(), Some("/srv/app-b"));
        let _ = std::fs::remove_file(&p);
    }

    #[test]
    fn is_dir_bound_cmd_distinguishes_relative_scripts_from_global_commands() {
        assert_eq!(is_dir_bound_cmd("./run.sh").as_deref(), Some("run.sh"));
        assert_eq!(
            is_dir_bound_cmd("bash -x install.sh").as_deref(),
            Some("install.sh")
        );
        assert_eq!(
            is_dir_bound_cmd("sudo python3 migrate.py").as_deref(),
            Some("migrate.py")
        );
        assert_eq!(is_dir_bound_cmd("bash /opt/bin/start.sh"), None);
        assert_eq!(is_dir_bound_cmd("bash -c 'echo hi'"), None);
        assert_eq!(is_dir_bound_cmd("git status"), None);
        assert_eq!(is_dir_bound_cmd("docker ps"), None);
    }

    #[test]
    fn osc133_mark_wins() {
        let t = InputTracker::new();
        let (s, src) = t.current_input("$ cargo bu", Some(2)).unwrap();
        assert_eq!((s.as_str(), src), ("cargo bu", Source::Osc133));
    }
}
