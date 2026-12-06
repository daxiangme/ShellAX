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
    pub count: u32,
    pub imported: bool,
    pub prev_cmd: Option<String>,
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

fn escape_meta(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    for b in raw.bytes() {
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

fn unescape_meta(s: &str) -> String {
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

fn normalize_prev_cmd(raw: &str) -> Option<String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() || is_sensitive(trimmed) {
        return None;
    }
    let clean: String = trimmed
        .chars()
        .filter(|&c| c != '\n' && c != '\r')
        .take(120)
        .collect();
    let clean = clean.trim_end().to_string();
    (!clean.is_empty()).then_some(clean)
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

fn canonical_path_segments(path: &str, home: Option<&str>, use_plausible_home: bool) -> Vec<String> {
    if let Some(tail) = strip_home_prefix(path, home) {
        let mut segs = vec!["~".to_string()];
        segs.extend(
            tail.split(['/', '\\'])
                .filter(|s| !s.is_empty())
                .map(|s| s.to_string()),
        );
        return segs;
    }
    if use_plausible_home {
        if let Some(tail) = plausible_home_tail(path) {
            let mut segs = vec!["~".to_string()];
            segs.extend(
                tail.split(['/', '\\'])
                    .filter(|s| !s.is_empty())
                    .map(|s| s.to_string()),
            );
            return segs;
        }
    }
    path.split(['/', '\\'])
        .filter(|s| !s.is_empty())
        .enumerate()
        .map(|(i, s)| {
            if i == 0 && s.len() == 2 && s.as_bytes()[1] == b':' {
                s.to_ascii_lowercase()
            } else {
                s.to_string()
            }
        })
        .collect()
}

/// Returns `true` when `a` and `b` represent a strict ancestor/descendant directory pair
/// inside the same project tree (shared prefix depth >= 2 segments, excluding `/` or `~` alone).
pub fn project_cwd_related(a: Option<&str>, b: Option<&str>, home: Option<&str>) -> bool {
    let (Some(a), Some(b)) = (a.and_then(normalize_cwd), b.and_then(normalize_cwd)) else {
        return false;
    };
    if cwd_matches(Some(&a), Some(&b), home) {
        return false;
    }
    let use_plausible = a.starts_with('~') ^ b.starts_with('~');
    let sa = canonical_path_segments(&a, home, use_plausible);
    let sb = canonical_path_segments(&b, home, use_plausible);
    let (shorter, longer, shorter_raw) = if sa.len() < sb.len() {
        (&sa, &sb, a.as_str())
    } else if sb.len() < sa.len() {
        (&sb, &sa, b.as_str())
    } else {
        return false;
    };
    // Shared prefix depth must be >= 2 segments, and must not be `/` or a home root alone.
    if shorter.len() < 2 {
        return false;
    }
    if !use_plausible && plausible_home_tail(shorter_raw) == Some("") {
        return false;
    }
    longer.starts_with(shorter)
}

/// Parsed fields from one history file line.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ParsedHistLine<'a> {
    pub ts: Option<i64>,
    pub cwd: Option<String>,
    pub count: u32,
    pub explicit_count: bool,
    pub prev_cmd: Option<String>,
    pub cmd: &'a str,
}

/// Parse `{ts}\t[@cwd=...|@cnt=...|@prev=...]\tcmd` (tags in any order) or legacy `{ts}\tcmd` / bare `cmd`.
pub fn parse_hist_line_rich(line: &str) -> ParsedHistLine<'_> {
    if let Some((a, b)) = line.split_once('\t') {
        if let Ok(n) = a.parse::<i64>() {
            if (1_000_000_000..10_000_000_000).contains(&n) {
                let mut rest = b;
                let mut cwd = None;
                let mut count = 1u32;
                let mut explicit_count = false;
                let mut prev_cmd = None;
                while let Some((seg, tail)) = rest.split_once('\t') {
                    if let Some(raw_cwd) = seg.strip_prefix("@cwd=") {
                        cwd = normalize_cwd(&unescape_meta(raw_cwd));
                        rest = tail;
                    } else if let Some(raw_cnt) = seg.strip_prefix("@cnt=") {
                        if let Ok(c) = raw_cnt.parse::<u32>() {
                            count = c.max(1);
                            explicit_count = true;
                        }
                        rest = tail;
                    } else if let Some(raw_prev) = seg.strip_prefix("@prev=") {
                        prev_cmd = normalize_prev_cmd(&unescape_meta(raw_prev));
                        rest = tail;
                    } else {
                        break;
                    }
                }
                return ParsedHistLine {
                    ts: Some(n),
                    cwd,
                    count,
                    explicit_count,
                    prev_cmd,
                    cmd: rest,
                };
            }
        }
    }
    ParsedHistLine {
        ts: None,
        cwd: None,
        count: 1,
        explicit_count: false,
        prev_cmd: None,
        cmd: line,
    }
}

/// `1700000000\tcmd` or `1700000000\t@cwd=<escaped>\tcmd` (plus optional `@cnt=`/`@prev=` tags).
pub fn parse_hist_line_cwd(line: &str) -> (Option<i64>, Option<String>, &str) {
    let p = parse_hist_line_rich(line);
    (p.ts, p.cwd, p.cmd)
}

/// `1700000000\tcmd` is a timestamped line. Anything else, including a command that happens to
/// contain a tab, stays a legacy command — unless the prefix is a plausible unix second.
pub fn parse_hist_line(line: &str) -> (Option<i64>, &str) {
    let (ts, _, cmd) = parse_hist_line_cwd(line);
    (ts, cmd)
}

fn format_hist_line(item: &HistItem) -> String {
    let mut s = String::new();
    if let Some(ts) = item.ts {
        s.push_str(&ts.to_string());
        s.push('\t');
        if let Some(c) = &item.cwd {
            s.push_str("@cwd=");
            s.push_str(&escape_meta(c));
            s.push('\t');
        }
        if item.count > 1 {
            s.push_str("@cnt=");
            s.push_str(&item.count.to_string());
            s.push('\t');
        }
        if let Some(p) = &item.prev_cmd {
            s.push_str("@prev=");
            s.push_str(&escape_meta(p));
            s.push('\t');
        }
    }
    s.push_str(&item.cmd);
    s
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
                let p = parse_hist_line_rich(l);
                h.insert_item_rich(
                    p.cmd,
                    p.ts,
                    p.cwd,
                    p.count,
                    p.explicit_count,
                    false,
                    p.prev_cmd,
                );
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
            seeded.insert_imported(strip_zsh_prefix(line));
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
        self.add_with_prev(cmd, cwd, None)
    }

    /// Record a command with working directory and optional previous successful command (bigram context).
    pub fn add_with_prev(&mut self, cmd: &str, cwd: Option<&str>, prev_cmd: Option<&str>) -> bool {
        let ts = now_ts();
        let cwd = cwd.and_then(normalize_cwd);
        let prev = prev_cmd.and_then(normalize_prev_cmd);
        let ok = self.insert_item_rich(cmd, Some(ts), cwd, 1, false, false, prev);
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
                    if let Some(last) = self.entries.last() {
                        let _ = writeln!(f, "{}", format_hist_line(last));
                    }
                }
            }
        }
        ok
    }

    /// Evict weak/imported history entries when a command fails with a hard shell error
    /// (`126` not executable, `127` command not found, `2` syntax/usage error).
    pub fn penalize_or_evict_failed(&mut self, cmd: &str, exit_code: i32) -> bool {
        if !matches!(exit_code, 126 | 127 | 2) {
            return false;
        }
        let target = cmd.trim_end();
        if target.trim().is_empty() {
            return false;
        }
        let before = self.entries.len();
        self.entries
            .retain(|e| !(e.cmd == target && (e.imported || e.count <= 1)));
        let changed = self.entries.len() != before;
        if changed {
            self.rewrite();
        }
        changed
    }

    #[allow(clippy::too_many_arguments)]
    fn insert_item_rich(
        &mut self,
        cmd: &str,
        ts: Option<i64>,
        cwd: Option<String>,
        incoming_count: u32,
        explicit_count: bool,
        imported: bool,
        prev_cmd: Option<String>,
    ) -> bool {
        // Leading space = user asked not to record (bash HISTCONTROL=ignorespace convention).
        if cmd.starts_with(' ') {
            return false;
        }
        let cmd = cmd.trim_end();
        if cmd.trim().is_empty() || cmd.len() > 1000 || is_sensitive(cmd) {
            return false;
        }
        let cwd = cwd.and_then(|c| normalize_cwd(&c));
        let mut matched_count: u32 = 0;
        let mut matched_prev: Option<String> = None;
        let mut found_match = false;
        self.entries.retain(|e| {
            if e.cmd != cmd {
                return true;
            }
            let keep = match (&e.cwd, &cwd) {
                // Keep separate records for different known directories; upgrade cwd=None if we now know cwd.
                (Some(a), Some(b)) => a != b,
                (None, Some(_)) => false,
                (Some(_), None) => true,
                (None, None) => false,
            };
            if !keep {
                found_match = true;
                matched_count = matched_count.saturating_add(e.count.max(1));
                if e.prev_cmd.is_some() {
                    matched_prev = e.prev_cmd.clone();
                }
            }
            keep
        });
        let count = if explicit_count {
            incoming_count.max(1)
        } else if found_match {
            matched_count.saturating_add(incoming_count.max(1))
        } else {
            incoming_count.max(1)
        };
        let prev_cmd = prev_cmd.or(matched_prev);
        self.entries.push(HistItem {
            cmd: cmd.to_string(),
            ts,
            cwd,
            count,
            imported,
            prev_cmd,
        });
        if self.entries.len() > MAX_HISTORY {
            self.entries.remove(0);
        }
        true
    }

    fn insert_imported(&mut self, cmd: &str) -> bool {
        self.insert_item_rich(cmd, None, None, 1, true, true, None)
    }

    fn serialized(&self) -> String {
        let mut s = String::new();
        for e in &self.entries {
            s.push_str(&format_hist_line(e));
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

    /// Context-aware dropdown candidates (delegates to [`Self::matches_rich`]).
    pub fn matches_in(&self, input: &str, ctx: &SuggestCtx<'_>, max: usize) -> Vec<Match> {
        self.matches_rich(
            input,
            &SuggestOptions {
                base: *ctx,
                ..Default::default()
            },
            max,
        )
    }

    /// Rich context-, frecency-, bigram-, and snippet-aware dropdown candidates.
    pub fn matches_rich(
        &self,
        input: &str,
        opts: &SuggestOptions<'_>,
        max: usize,
    ) -> Vec<Match> {
        let q = input.trim_start();
        if max == 0 || q.trim().is_empty() {
            return vec![];
        }
        let ql = q.to_lowercase();
        let qn = q.chars().count();
        let q_tokens: Vec<&str> = ql.split_whitespace().collect();
        let now = opts.now_ts.unwrap_or_else(now_ts);
        let ctx = &opts.base;
        let dir_active = ctx.dir_aware && ctx.cwd.is_some();

        struct ScoredCand {
            m: Match,
            kind: MatchKind,
            score: f64,
        }

        let mut by_cmd: std::collections::HashMap<String, ScoredCand> =
            std::collections::HashMap::new();

        let mut consider = |cand: ScoredCand| {
            match by_cmd.get(&cand.m.cmd) {
                Some(existing) if existing.score >= cand.score => {}
                _ => {
                    by_cmd.insert(cand.m.cmd.clone(), cand);
                }
            }
        };

        // 1. History entries
        for (idx, e) in self.entries.iter().enumerate() {
            if e.cmd == q
                || e.cmd.trim().is_empty()
                || is_sensitive(&e.cmd)
                || is_trivial_noise_cmd(&e.cmd)
            {
                continue;
            }
            let (source, ctx_boost) = if dir_active {
                if cwd_matches(e.cwd.as_deref(), ctx.cwd, ctx.home) {
                    (MatchSource::DirHistory, 42.0)
                } else if let Some(target) = is_dir_bound_cmd(&e.cmd) {
                    // Suppress relative scripts from other directories; for legacy/imported entries
                    // without cwd, only allow if that target actually exists in the current directory.
                    if e.cwd.is_none() && dir_has_target(ctx.dir_files, &target) {
                        (MatchSource::GlobalHistory, 0.0)
                    } else {
                        continue;
                    }
                } else if project_cwd_related(e.cwd.as_deref(), ctx.cwd, ctx.home) {
                    (MatchSource::ProjectHistory, 18.0)
                } else {
                    (MatchSource::GlobalHistory, 0.0)
                }
            } else {
                (MatchSource::GlobalHistory, 0.0)
            };

            let Some(tm) = match_text(&e.cmd, q, &ql, qn, &q_tokens) else {
                continue;
            };
            let score = tm.base_score
                + frecency_score(e, now)
                + ctx_boost
                + bigram_boost(e.prev_cmd.as_deref(), opts.prev_cmd)
                - ephemeral_penalty(e, now)
                + recency_tiebreak(e, idx, now);
            let meta = (e.count >= 3).then(|| format!("×{}", e.count));
            consider(ScoredCand {
                m: Match {
                    cmd: e.cmd.clone(),
                    hl: tm.hl,
                    source,
                    meta,
                },
                kind: tm.kind,
                score,
            });
        }

        // 2. Local directory scripts / executables
        if ctx.include_dir_files {
            for (idx, dm) in dir_file_candidates(input, ctx.dir_files, max)
                .into_iter()
                .enumerate()
            {
                let kind = if dm.cmd.starts_with(q) {
                    MatchKind::ExactPrefix
                } else {
                    MatchKind::CiPrefix
                };
                let base = if kind == MatchKind::ExactPrefix {
                    100.0
                } else {
                    88.0
                };
                let score = base + 36.0 + (0.5 - (idx as f64) * 0.005).max(0.0);
                consider(ScoredCand {
                    m: dm,
                    kind,
                    score,
                });
            }
        }

        // 3. Saved command snippets
        if opts.include_snippets {
            for (idx, sn) in opts.snippets.iter().enumerate() {
                let cmd = sn.cmd.trim_end();
                if cmd == q || cmd.trim().is_empty() || is_sensitive(cmd) {
                    continue;
                }
                let matched = if let Some(tm) = match_text(cmd, q, &ql, qn, &q_tokens) {
                    Some((tm.kind, tm.base_score + 22.0, tm.hl))
                } else if !sn.name.trim().is_empty() {
                    match_text(&sn.name, q, &ql, qn, &q_tokens)
                        .map(|tm| (tm.kind, tm.base_score + 16.0, vec![]))
                } else {
                    None
                };
                let Some((kind, base, hl)) = matched else {
                    continue;
                };
                let meta = (!sn.name.trim().is_empty()).then(|| sn.name.clone());
                consider(ScoredCand {
                    m: Match {
                        cmd: cmd.to_string(),
                        hl,
                        source: MatchSource::Snippet,
                        meta,
                    },
                    kind,
                    score: base + (0.1 - (idx as f64) * 0.0005).max(0.0),
                });
            }
        }

        let mut cands: Vec<ScoredCand> = by_cmd.into_values().collect();
        let has_non_fuzzy = cands.iter().any(|c| c.kind != MatchKind::Fuzzy);
        if has_non_fuzzy {
            cands.retain(|c| c.kind != MatchKind::Fuzzy);
        }
        let prefix_count = cands
            .iter()
            .filter(|c| matches!(c.kind, MatchKind::ExactPrefix | MatchKind::CiPrefix))
            .count();
        if prefix_count >= 3 {
            cands.retain(|c| c.kind != MatchKind::Substring);
        }

        cands.sort_by(|a, b| {
            b.score
                .total_cmp(&a.score)
                .then_with(|| a.m.cmd.cmp(&b.m.cmd))
        });
        cands.truncate(max);
        cands.into_iter().map(|c| c.m).collect()
    }

    /// Remaining text to suggest for `input`, newest matching entry wins.
    pub fn suggest(&self, input: &str) -> Option<String> {
        if input.trim().is_empty() {
            return None;
        }
        self.entries
            .iter()
            .rev()
            .find(|e| {
                e.cmd.len() > input.len()
                    && e.cmd.starts_with(input)
                    && !is_trivial_noise_cmd(&e.cmd)
            })
            .map(|e| e.cmd[input.len()..].to_string())
    }

    /// Context-aware inline ghost suggestion (delegates to [`Self::suggest_rich`]).
    pub fn suggest_in(&self, input: &str, ctx: &SuggestCtx<'_>) -> Option<String> {
        self.suggest_rich(
            input,
            &SuggestOptions {
                base: *ctx,
                ..Default::default()
            },
        )
    }

    /// High-confidence prefix-only inline ghost suggestion scored by frecency, context, bigram, and
    /// ephemeral penalty, falling back to `dir_file_candidates` when no history prefix matches.
    pub fn suggest_rich(&self, input: &str, opts: &SuggestOptions<'_>) -> Option<String> {
        if input.trim().is_empty() {
            return None;
        }
        let now = opts.now_ts.unwrap_or_else(now_ts);
        let ctx = &opts.base;
        let dir_active = ctx.dir_aware && ctx.cwd.is_some();

        let mut best: Option<(f64, &str)> = None;
        for (idx, e) in self.entries.iter().enumerate() {
            if e.cmd.len() <= input.len()
                || !e.cmd.starts_with(input)
                || is_trivial_noise_cmd(&e.cmd)
                || is_sensitive(&e.cmd)
            {
                continue;
            }
            let ctx_boost = if dir_active {
                if cwd_matches(e.cwd.as_deref(), ctx.cwd, ctx.home) {
                    42.0
                } else if let Some(target) = is_dir_bound_cmd(&e.cmd) {
                    if e.cwd.is_none() && dir_has_target(ctx.dir_files, &target) {
                        0.0
                    } else {
                        continue;
                    }
                } else if project_cwd_related(e.cwd.as_deref(), ctx.cwd, ctx.home) {
                    18.0
                } else {
                    0.0
                }
            } else {
                0.0
            };

            let score = frecency_score(e, now)
                + ctx_boost
                + bigram_boost(e.prev_cmd.as_deref(), opts.prev_cmd)
                - ephemeral_penalty(e, now)
                + recency_tiebreak(e, idx, now);
            if best.is_none_or(|(bs, _)| score > bs) {
                best = Some((score, e.cmd.as_str()));
            }
        }
        if let Some((_, cmd)) = best {
            return Some(cmd[input.len()..].to_string());
        }
        if ctx.include_dir_files {
            if let Some(m) = dir_file_candidates(input, ctx.dir_files, 1)
                .into_iter()
                .find(|m| m.cmd.len() > input.len() && m.cmd.starts_with(input))
            {
                return Some(m.cmd[input.len()..].to_string());
            }
        }
        None
    }
}

/// Saved snippet candidate fused into [`History::matches_rich`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SnippetCandidate {
    pub cmd: String,
    pub name: String,
}

/// Origin of a suggestion item for ranking and UI badges/icons.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum MatchSource {
    DirHistory,
    ProjectHistory,
    Snippet,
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

/// Extended options passed into [`History::matches_rich`] and [`History::suggest_rich`].
#[derive(Debug, Clone, Copy, Default)]
pub struct SuggestOptions<'a> {
    pub base: SuggestCtx<'a>,
    pub prev_cmd: Option<&'a str>,
    pub snippets: &'a [SnippetCandidate],
    pub include_snippets: bool,
    pub now_ts: Option<i64>,
}

/// One dropdown candidate; `hl` are char-index ranges `[start, end)` of the matched text.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Match {
    pub cmd: String,
    pub hl: Vec<(usize, usize)>,
    pub source: MatchSource,
    pub meta: Option<String>,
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
                    meta: None,
                });
            } else if f.name.to_lowercase().starts_with(&ql) {
                ci.push(Match {
                    cmd,
                    hl: vec![(0, qn)],
                    source: MatchSource::DirFile,
                    meta: None,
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
                meta: None,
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
                meta: None,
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

fn is_token_boundary_multi(s: &str, byte_idx: usize) -> bool {
    if byte_idx == 0 {
        return true;
    }
    s[..byte_idx].chars().next_back().is_some_and(|c| {
        c.is_whitespace() || matches!(c, '|' | '&' | ';' | '/' | '(' | '-' | '_' | '=' | ':' | '\'' | '"')
    })
}

fn is_trivial_noise_cmd(cmd: &str) -> bool {
    let t = cmd.trim();
    if t.len() > 5 || t.chars().any(char::is_whitespace) {
        return false;
    }
    matches!(
        t,
        "ls" | "ll" | "la" | "cd" | "pwd" | "clear" | "cls" | "exit" | "q"
    )
}

fn frecency_decay(age_secs: Option<i64>) -> f64 {
    match age_secs {
        None => 0.45,
        Some(age) if age <= 3_600 => 4.0,
        Some(age) if age <= 86_400 => 2.5,
        Some(age) if age <= 604_800 => 1.5,
        Some(age) if age <= 2_592_000 => 1.0,
        Some(_) => 0.55,
    }
}

fn frecency_score(item: &HistItem, now: i64) -> f64 {
    let freq = 1.0 + (item.count.max(1) as f64).ln() * 1.4;
    let age = item.ts.map(|ts| (now - ts).max(0));
    let decay = frecency_decay(age);
    let import_factor = if item.imported { 0.45 } else { 1.0 };
    freq * decay * import_factor * 6.0
}

fn recency_tiebreak(item: &HistItem, idx: usize, now: i64) -> f64 {
    let ts_nudge = match item.ts {
        Some(ts) => {
            let age = (now - ts).max(0) as f64;
            (1.0 - (age / 3_000_000.0).min(1.0)) * 0.5
        }
        None => 0.0,
    };
    ts_nudge + (idx as f64) * 1e-5
}

fn bigram_boost(item_prev: Option<&str>, current_prev: Option<&str>) -> f64 {
    let (Some(ip), Some(cp)) = (item_prev.map(str::trim), current_prev.map(str::trim)) else {
        return 0.0;
    };
    if ip.is_empty() || cp.is_empty() {
        return 0.0;
    }
    if ip == cp {
        return 24.0;
    }
    let t1 = ip.split_whitespace().next();
    let t2 = cp.split_whitespace().next();
    if t1.is_some() && t1 == t2 {
        return 10.0;
    }
    0.0
}

fn is_uuid_token(t: &str) -> bool {
    let b = t.as_bytes();
    if b.len() != 36 {
        return false;
    }
    for (i, &ch) in b.iter().enumerate() {
        if matches!(i, 8 | 13 | 18 | 23) {
            if ch != b'-' {
                return false;
            }
        } else if !ch.is_ascii_hexdigit() {
            return false;
        }
    }
    true
}

fn is_hex_id_token(t: &str) -> bool {
    if !(7..=40).contains(&t.len()) {
        return false;
    }
    let mut has_digit = false;
    let mut has_alpha = false;
    for b in t.bytes() {
        if b.is_ascii_digit() {
            has_digit = true;
        } else if matches!(b, b'a'..=b'f' | b'A'..=b'F') {
            has_alpha = true;
        } else {
            return false;
        }
    }
    has_digit && has_alpha
}

fn is_long_numeric_id(t: &str) -> bool {
    t.len() >= 9 && t.bytes().all(|b| b.is_ascii_digit())
}

/// Returns `true` when `cmd` contains a likely one-shot identifier (git SHA, Docker ID, UUID, or
/// >= 9-digit numeric ID).
pub fn is_ephemeral_cmd(cmd: &str) -> bool {
    for raw_tok in cmd.split_whitespace() {
        for piece in raw_tok.split(['=', ':', '/', '@', ',']) {
            let clean = piece.trim_matches(|c: char| {
                matches!(c, '\'' | '"' | '(' | ')' | '[' | ']' | '{' | '}' | ';')
            });
            if is_uuid_token(clean) || is_hex_id_token(clean) || is_long_numeric_id(clean) {
                return true;
            }
        }
    }
    false
}

fn ephemeral_penalty(item: &HistItem, now: i64) -> f64 {
    if item.count > 1 || !is_ephemeral_cmd(&item.cmd) {
        return 0.0;
    }
    let older_than_10m = match item.ts {
        Some(ts) => (now - ts) > 600,
        None => true,
    };
    if older_than_10m {
        18.0
    } else {
        0.0
    }
}

fn is_env_assignment(tok: &str) -> bool {
    let Some((k, _)) = tok.split_once('=') else {
        return false;
    };
    !k.is_empty()
        && !k.starts_with(|c: char| c.is_ascii_digit())
        && k.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_')
}

fn last_command_segment(cmd: &str) -> &str {
    let trimmed = cmd.trim_end_matches(|c: char| c.is_whitespace() || c == ';');
    let bytes = trimmed.as_bytes();
    let mut in_single = false;
    let mut in_double = false;
    let mut escaped = false;
    let mut last_start: usize = 0;
    let mut i = 0;
    while i < bytes.len() {
        let b = bytes[i];
        if escaped {
            escaped = false;
            i += 1;
            continue;
        }
        if b == b'\\' && !in_single {
            escaped = true;
            i += 1;
            continue;
        }
        if b == b'\'' && !in_double {
            in_single = !in_single;
            i += 1;
            continue;
        }
        if b == b'"' && !in_single {
            in_double = !in_double;
            i += 1;
            continue;
        }
        if !in_single && !in_double {
            if b == b'|' {
                let next = if i + 1 < bytes.len() && bytes[i + 1] == b'|' {
                    i + 2
                } else {
                    i + 1
                };
                if !trimmed[next..].trim().is_empty() {
                    last_start = next;
                }
                i = next;
                continue;
            }
            if b == b'&' && i + 1 < bytes.len() && bytes[i + 1] == b'&' {
                let next = i + 2;
                if !trimmed[next..].trim().is_empty() {
                    last_start = next;
                }
                i = next;
                continue;
            }
            if b == b';' {
                let next = i + 1;
                if !trimmed[next..].trim().is_empty() {
                    last_start = next;
                }
                i = next;
                continue;
            }
        }
        i += 1;
    }
    &trimmed[last_start..]
}

fn effective_base_cmd(cmd: &str) -> Option<&str> {
    let seg = last_command_segment(cmd);
    let mut it = seg.split_whitespace().peekable();
    while let Some(&tok) = it.peek() {
        if is_env_assignment(tok) {
            it.next();
            continue;
        }
        if tok == "sudo" {
            it.next();
            while let Some(&arg) = it.peek() {
                if arg.starts_with('-') {
                    let takes_val = matches!(arg, "-u" | "-g" | "-C" | "-p" | "-h");
                    it.next();
                    if takes_val {
                        it.next();
                    }
                    continue;
                }
                break;
            }
            continue;
        }
        if matches!(tok, "env" | "command" | "nohup" | "time") {
            let saved = tok;
            it.next();
            while let Some(&arg) = it.peek() {
                if arg.starts_with('-') {
                    it.next();
                    continue;
                }
                break;
            }
            if it.peek().is_none() {
                return Some(saved);
            }
            continue;
        }
        break;
    }
    let raw = it.next()?;
    let base = raw.rsplit(['/', '\\']).next().unwrap_or(raw);
    (!base.is_empty()).then_some(base)
}

/// Decide whether a finished command with `exit_code` and `elapsed_ms` should be recorded in
/// command history.
pub fn should_record_exit(cmd: &str, exit_code: i32, elapsed_ms: u64) -> bool {
    match exit_code {
        0 => true,
        130 => elapsed_ms >= 2_000,
        1 => effective_base_cmd(cmd).is_some_and(|base| {
            matches!(
                base,
                "grep"
                    | "egrep"
                    | "fgrep"
                    | "rg"
                    | "ag"
                    | "ack"
                    | "diff"
                    | "cmp"
                    | "test"
                    | "["
                    | "pgrep"
                    | "pidof"
            )
        }),
        _ => false,
    }
}

fn is_shell_not_found_line(lower: &str) -> bool {
    if !lower.ends_with(": not found") {
        return false;
    }
    let Some((head, _)) = lower.split_once(':') else {
        return false;
    };
    let head = head.trim().trim_start_matches('-');
    let shell = head.rsplit(['/', '\\']).next().unwrap_or(head);
    matches!(
        shell,
        "sh" | "bash" | "zsh" | "ash" | "dash" | "ksh" | "csh" | "tcsh" | "fish" | "busybox"
    )
}

/// Heuristic fallback for SSH sessions without OSC 133;D exit codes: inspects the tail
/// (up to last 12 non-empty concise lines <= 260 chars) for high-confidence shell/CLI errors.
pub fn output_looks_failed(lines: &[String]) -> bool {
    const PATTERNS: &[&str] = &[
        "command not found",
        "not recognized as an internal or external command",
        "not recognized as the name of a cmdlet",
        "not recognized as a name of a cmdlet",
        "no such file or directory",
        "cannot access '",
        "unknown flag",
        "unknown shorthand flag",
        "unknown option",
        "unrecognized option",
        "invalid option",
        "unknown command",
        "is not a git command",
        "is not a docker command",
        "syntax error near unexpected token",
        "parse error near",
        "permission denied",
        "bad substitution",
        "zsh: no matches found",
        "unexpected eof while looking for",
    ];
    for raw in lines
        .iter()
        .rev()
        .map(|l| l.trim())
        .filter(|l| !l.is_empty())
        .take(12)
    {
        if raw.chars().count() > 260 {
            continue;
        }
        let lower = raw.to_ascii_lowercase();
        if PATTERNS.iter().any(|p| lower.contains(p)) || is_shell_not_found_line(&lower) {
            return true;
        }
    }
    false
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum MatchKind {
    ExactPrefix,
    CiPrefix,
    TokenBoundary,
    MultiTokenBoundary,
    MultiTokenSub,
    Substring,
    Fuzzy,
}

struct TextMatch {
    kind: MatchKind,
    base_score: f64,
    hl: Vec<(usize, usize)>,
}

fn push_range(out: &mut Vec<(usize, usize)>, start: usize, end: usize) {
    if start >= end {
        return;
    }
    if let Some(last) = out.last_mut() {
        if last.1 >= start {
            last.1 = last.1.max(end);
            return;
        }
    }
    out.push((start, end));
}

fn match_token_abbrev(
    lower: &str,
    chars: &[(usize, char)],
    start_ci: usize,
    tok: &str,
) -> Option<(Vec<(usize, usize)>, usize)> {
    let want: Vec<char> = tok.chars().collect();
    if want.len() < 2 {
        return None;
    }
    // 1. Single-word boundary-anchored subsequence (e.g. "dk" in "docker")
    for ci in start_ci..chars.len() {
        let (b, ch) = chars[ci];
        if ch != want[0] || !is_token_boundary_multi(lower, b) {
            continue;
        }
        let mut ranges = vec![(ci, ci + 1)];
        let mut wi = 1;
        for j in (ci + 1)..chars.len() {
            let c = chars[j].1;
            if c.is_whitespace() || matches!(c, '|' | '&' | ';' | '(') {
                break;
            }
            if c == want[wi] {
                push_range(&mut ranges, j, j + 1);
                wi += 1;
                if wi == want.len() {
                    return Some((ranges, j + 1));
                }
            }
        }
    }
    // 2. Multi-word boundary acronym subsequence (e.g. "gc" in "git commit")
    for ci in start_ci..chars.len() {
        let (b, ch) = chars[ci];
        if ch != want[0] || !is_token_boundary_multi(lower, b) {
            continue;
        }
        let mut ranges = vec![(ci, ci + 1)];
        let mut wi = 1;
        let limit = (ci + 32).min(chars.len());
        for j in (ci + 1)..limit {
            let (jb, jc) = chars[j];
            if jc == want[wi] && is_token_boundary_multi(lower, jb) {
                push_range(&mut ranges, j, j + 1);
                wi += 1;
                if wi == want.len() {
                    return Some((ranges, j + 1));
                }
            }
        }
    }
    None
}

fn match_multi_token(lower: &str, q_tokens: &[&str]) -> Option<TextMatch> {
    if q_tokens.len() < 2 {
        return None;
    }
    let chars: Vec<(usize, char)> = lower.char_indices().collect();
    let mut cursor_ci = 0usize;
    let mut hl: Vec<(usize, usize)> = Vec::new();
    let mut all_boundary = true;
    let mut all_contiguous = true;

    for &tok in q_tokens {
        if cursor_ci >= chars.len() {
            return None;
        }
        let cursor_byte = chars[cursor_ci].0;
        let tok_chars = tok.chars().count();

        let mut matched_boundary: Option<usize> = None;
        let mut first_sub: Option<usize> = None;
        let mut off = cursor_byte;
        while let Some(rel) = lower[off..].find(tok) {
            let b = off + rel;
            if first_sub.is_none() {
                first_sub = Some(b);
            }
            if is_token_boundary_multi(lower, b) {
                matched_boundary = Some(b);
                break;
            }
            let step = lower[b..].chars().next().map_or(1, char::len_utf8);
            off = b + step;
        }

        if let Some(b) = matched_boundary {
            let st = lower[..b].chars().count();
            push_range(&mut hl, st, st + tok_chars);
            cursor_ci = st + tok_chars;
        } else if let Some(b) = first_sub {
            all_boundary = false;
            let st = lower[..b].chars().count();
            push_range(&mut hl, st, st + tok_chars);
            cursor_ci = st + tok_chars;
        } else if let Some((ranges, next_ci)) = match_token_abbrev(lower, &chars, cursor_ci, tok) {
            all_contiguous = false;
            for (a, b) in ranges {
                push_range(&mut hl, a, b);
            }
            cursor_ci = next_ci;
        } else {
            return None;
        }
    }

    let (kind, base_score) = if all_boundary {
        let bonus = if all_contiguous { 4.0 } else { 0.0 };
        (MatchKind::MultiTokenBoundary, 58.0 + bonus)
    } else {
        (MatchKind::MultiTokenSub, 44.0)
    };
    Some(TextMatch {
        kind,
        base_score,
        hl,
    })
}

fn match_text(
    cmd: &str,
    q: &str,
    ql: &str,
    qn: usize,
    q_tokens: &[&str],
) -> Option<TextMatch> {
    if cmd.starts_with(q) {
        return Some(TextMatch {
            kind: MatchKind::ExactPrefix,
            base_score: 100.0,
            hl: vec![(0, qn)],
        });
    }
    let lower = cmd.to_lowercase();
    if lower.chars().count() != cmd.chars().count() {
        return None;
    }
    if lower.starts_with(ql) {
        return Some(TextMatch {
            kind: MatchKind::CiPrefix,
            base_score: 88.0,
            hl: vec![(0, qn)],
        });
    }
    let mut matched_tok = None;
    let mut first_sub = None;
    let mut off = 0;
    while let Some(rel) = lower[off..].find(ql) {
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
        let st = lower[..b].chars().count();
        return Some(TextMatch {
            kind: MatchKind::TokenBoundary,
            base_score: 65.0,
            hl: vec![(st, st + qn)],
        });
    }
    if q_tokens.len() >= 2 {
        if let Some(mt) = match_multi_token(&lower, q_tokens) {
            return Some(mt);
        }
    }
    if let Some(b) = first_sub {
        let st = lower[..b].chars().count();
        return Some(TextMatch {
            kind: MatchKind::Substring,
            base_score: 35.0,
            hl: vec![(st, st + qn)],
        });
    }
    let has_space = q.chars().any(char::is_whitespace);
    if !has_space && (2..=12).contains(&qn) {
        if let Some(hl) = fuzzy_ranges(&lower, ql) {
            let clean_hl: Vec<(usize, usize)> =
                hl.into_iter().filter(|(a, b)| b - a >= 2).collect();
            return Some(TextMatch {
                kind: MatchKind::Fuzzy,
                base_score: 15.0,
                hl: clean_hl,
            });
        }
    }
    None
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
                    meta: None,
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
                        meta: None,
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
                        meta: None,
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
                        meta: None,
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
                        meta: None,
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

    #[test]
    fn should_record_exit_classifies_exit_codes_and_tools() {
        assert!(should_record_exit("git status", 0, 50));
        assert!(!should_record_exit("gti status", 127, 10));
        assert!(!should_record_exit("./noexec.sh", 126, 10));
        assert!(!should_record_exit("ls --bad-flag", 2, 10));
        assert!(!should_record_exit("cargo build", 101, 500));

        // SIGINT (130): quick abort rejected, long-running accepted
        assert!(!should_record_exit("tail -f app.log", 130, 500));
        assert!(!should_record_exit("ping 1.1.1.1", 130, 1_999));
        assert!(should_record_exit("tail -f app.log", 130, 2_000));
        assert!(should_record_exit("npm run dev", 130, 15_000));

        // Exit 1: legitimate no-match / diff tools accepted (including sudo, ENV=val, pipeline)
        assert!(should_record_exit("grep needle hay.txt", 1, 20));
        assert!(should_record_exit("sudo -u root LC_ALL=C rg TODO src/", 1, 20));
        assert!(should_record_exit("diff a.txt b.txt", 1, 15));
        assert!(should_record_exit("cmp file1 file2", 1, 15));
        assert!(should_record_exit("test -f missing", 1, 5));
        assert!(should_record_exit("[ -d /nope ]", 1, 5));
        assert!(should_record_exit("pgrep nginx", 1, 10));
        assert!(should_record_exit("pidof redis-server", 1, 10));
        // Exit 1: compound commands (`&&`, `||`, `;`, `|`) resolve the last command segment
        assert!(should_record_exit("ps aux | grep nginx", 1, 25));
        assert!(should_record_exit("cd /app && grep foo bar", 1, 25));
        assert!(should_record_exit("echo hi; rg TODO src/", 1, 25));
        assert!(should_record_exit("test -f a || diff a b", 1, 25));
        assert!(should_record_exit("grep 'a&&b;c|d' file.txt;", 1, 25));
        assert!(!should_record_exit("grep foo bar && git checkout bad", 1, 25));
        assert!(!should_record_exit("rg foo; docker ps", 1, 25));

        // Exit 1: normal failing tools rejected
        assert!(!should_record_exit("git checkout nonexistent", 1, 30));
        assert!(!should_record_exit("ls /does/not/exist", 1, 10));
        assert!(!should_record_exit("sudo docker ps", 1, 40));
    }

    #[test]
    fn output_looks_failed_detects_shell_errors_without_false_positives() {
        assert!(!output_looks_failed(&[]));
        assert!(!output_looks_failed(&[
            "On branch main".into(),
            "nothing to commit, working tree clean".into(),
        ]));
        assert!(output_looks_failed(&[
            "bash: gti: command not found".into(),
        ]));
        assert!(output_looks_failed(&[
            "zsh: command not found: kubectll".into(),
        ]));
        assert!(output_looks_failed(&[
            "sh: 1: foobar: not found".into(),
        ]));
        assert!(output_looks_failed(&[
            "git: 'staus' is not a git command. See 'git --help'.".into(),
        ]));
        assert!(output_looks_failed(&[
            "docker: 'pss' is not a docker command.".into(),
        ]));
        assert!(output_looks_failed(&[
            "gti : The term 'gti' is not recognized as the name of a cmdlet, function, script file, or operable program.".into(),
        ]));
        assert!(output_looks_failed(&[
            "gti: The term 'gti' is not recognized as a name of a cmdlet, function, script file, or executable program.".into(),
        ]));
        assert!(output_looks_failed(&[
            "Error: unknown flag: --bogus".into(),
        ]));
        assert!(output_looks_failed(&[
            "ls: cannot access 'nope': No such file or directory".into(),
        ]));
        assert!(output_looks_failed(&[
            "zsh: no matches found: *.nonexistent".into(),
        ]));
        assert!(output_looks_failed(&[
            "bash: syntax error near unexpected token `)'".into(),
        ]));
        assert!(output_looks_failed(&[
            "'foo' is not recognized as an internal or external command,".into(),
        ]));

        // Overlong JSON/log line (> 260 chars) is ignored to prevent false positives
        let long_json = format!("{{\"msg\":\"{}\",\"note\":\"command not found\"}}", "a".repeat(260));
        assert!(!output_looks_failed(&[long_json]));
    }

    #[test]
    fn frecency_and_ephemeral_penalty_beats_one_off_commit_hash() {
        let now = 1_750_000_000i64;
        let mut h = History::new();
        // Recurring command run 5 times, 1 day ago
        h.insert_item_rich(
            "git checkout main",
            Some(now - 50_000),
            None,
            5,
            true,
            false,
            None,
        );
        // One-off commit hash run 20 minutes ago (count=1, age > 600s -> -18 penalty)
        h.insert_item_rich(
            "git checkout a1b2c3d4e5f6",
            Some(now - 1_200),
            None,
            1,
            true,
            false,
            None,
        );
        // One-off UUID command
        assert!(is_ephemeral_cmd(
            "curl https://api.example.com/jobs/550e8400-e29b-41d4-a716-446655440000"
        ));
        // One-off long numeric ID
        assert!(is_ephemeral_cmd("kill-job 1234567890"));
        assert!(!is_ephemeral_cmd("git checkout main"));
        assert!(!is_ephemeral_cmd("docker logs -f web"));

        let opts = SuggestOptions {
            now_ts: Some(now),
            ..Default::default()
        };
        let hits = h.matches_rich("git checkout ", &opts, 5);
        assert_eq!(hits[0].cmd, "git checkout main");
        assert_eq!(hits[0].meta.as_deref(), Some("×5"));
        assert_eq!(hits[1].cmd, "git checkout a1b2c3d4e5f6");
        assert_eq!(hits[1].meta, None);
        assert_eq!(
            h.suggest_rich("git checkout ", &opts).as_deref(),
            Some("main")
        );
    }

    #[test]
    fn project_ancestor_cwd_boost_and_dir_bound_isolation() {
        let now = 1_750_000_000i64;
        assert!(project_cwd_related(
            Some("/home/alice/work/app"),
            Some("/home/alice/work/app/crates/api"),
            Some("/home/alice")
        ));
        assert!(project_cwd_related(
            Some("~/work/app/src"),
            Some("/home/alice/work/app"),
            Some("/home/alice")
        ));
        // Exact match is DirHistory, not strict ancestor/descendant
        assert!(!project_cwd_related(
            Some("/home/alice/work/app"),
            Some("~/work/app"),
            Some("/home/alice")
        ));
        // `/` and `~` alone must never trigger project relation
        assert!(!project_cwd_related(
            Some("/"),
            Some("/home/alice/work/app"),
            Some("/home/alice")
        ));
        assert!(!project_cwd_related(
            Some("~"),
            Some("~/work/app"),
            Some("/home/alice")
        ));
        assert!(!project_cwd_related(
            Some("/home/alice"),
            Some("/home/alice/work/app"),
            Some("/home/alice")
        ));
        assert!(!project_cwd_related(
            Some("/srv"),
            Some("/srv/app"),
            None
        ));

        let mut h = History::new();
        // Global command from unrelated project
        h.insert_item_rich(
            "cargo test --workspace",
            Some(now - 60),
            Some("/home/alice/other/repo".into()),
            1,
            true,
            false,
            None,
        );
        // Project ancestor command (non-dir-bound)
        h.insert_item_rich(
            "cargo test --lib suggest",
            Some(now - 120),
            Some("/home/alice/work/app".into()),
            1,
            true,
            false,
            None,
        );
        // Dir-bound relative script from ancestor directory must NOT leak into child dir!
        h.insert_item_rich(
            "./deploy.sh --prod",
            Some(now - 30),
            Some("/home/alice/work/app".into()),
            1,
            true,
            false,
            None,
        );

        let ctx = SuggestCtx {
            cwd: Some("/home/alice/work/app/crates/api"),
            home: Some("/home/alice"),
            dir_files: &[],
            dir_aware: true,
            include_dir_files: false,
        };
        let opts = SuggestOptions {
            base: ctx,
            now_ts: Some(now),
            ..Default::default()
        };

        let hits = h.matches_rich("cargo test", &opts, 5);
        assert_eq!(hits[0].cmd, "cargo test --lib suggest");
        assert_eq!(hits[0].source, MatchSource::ProjectHistory);
        assert_eq!(hits[1].cmd, "cargo test --workspace");
        assert_eq!(hits[1].source, MatchSource::GlobalHistory);

        // Relative script from ancestor directory is isolated
        assert!(h.matches_rich("./deploy", &opts, 5).is_empty());
        assert!(h.suggest_rich("./deploy", &opts).is_none());
    }

    #[test]
    fn bigram_prev_cmd_transition_boost() {
        let now = 1_750_000_000i64;
        let mut h = History::new();
        h.insert_item_rich(
            "git commit -m 'wip'",
            Some(now - 100),
            None,
            1,
            true,
            false,
            Some("git add .".into()),
        );
        h.insert_item_rich(
            "git checkout develop",
            Some(now - 10),
            None,
            1,
            true,
            false,
            Some("git fetch".into()),
        );

        let opts = SuggestOptions {
            prev_cmd: Some("git add ."),
            now_ts: Some(now),
            ..Default::default()
        };
        let hits = h.matches_rich("git c", &opts, 5);
        assert_eq!(hits[0].cmd, "git commit -m 'wip'");
        assert_eq!(
            h.suggest_rich("git c", &opts).as_deref(),
            Some("ommit -m 'wip'")
        );
    }

    #[test]
    fn multi_token_ordered_matching_and_highlights() {
        let now = 1_750_000_000i64;
        let mut h = History::new();
        h.insert_item_rich("docker compose logs -f", Some(now - 10), None, 2, true, false, None);
        h.insert_item_rich("git commit -m 'fix bug'", Some(now - 20), None, 2, true, false, None);
        h.insert_item_rich("ls", Some(now - 5), None, 5, true, false, None);

        let opts = SuggestOptions {
            now_ts: Some(now),
            ..Default::default()
        };

        // Abbreviation + token prefix: "dk log" -> "docker compose logs -f"
        let dk = h.matches_rich("dk log", &opts, 5);
        assert_eq!(dk.len(), 1);
        assert_eq!(dk[0].cmd, "docker compose logs -f");
        assert_eq!(dk[0].hl, vec![(0, 1), (3, 4), (15, 18)]);

        // Acronym + flag token: "gc m" -> "git commit -m 'fix bug'"
        let gc = h.matches_rich("gc m", &opts, 5);
        assert_eq!(gc.len(), 1);
        assert_eq!(gc[0].cmd, "git commit -m 'fix bug'");
        assert_eq!(gc[0].hl, vec![(0, 1), (4, 5), (12, 13)]);

        // Trivial single-token noise command ("ls") is suppressed
        assert!(h.matches_rich("l", &opts, 5).iter().all(|m| m.cmd != "ls"));
        assert!(h.suggest_rich("l", &opts).is_none());
    }

    #[test]
    fn snippets_fusion_in_matches_rich() {
        let now = 1_750_000_000i64;
        let mut h = History::new();
        h.insert_item_rich("kubectl get pods", Some(now - 300), None, 1, true, false, None);

        let snippets = [
            SnippetCandidate {
                cmd: "kubectl get pods -A -o wide".into(),
                name: "K8s All Pods".into(),
            },
            SnippetCandidate {
                cmd: "docker system prune -af".into(),
                name: "Clean Docker Disk".into(),
            },
        ];

        let opts = SuggestOptions {
            snippets: &snippets,
            include_snippets: true,
            now_ts: Some(now),
            ..Default::default()
        };

        // Direct command prefix match surfaces snippet with name metadata
        let hits = h.matches_rich("kubectl get", &opts, 5);
        assert!(hits.iter().any(|m| {
            m.cmd == "kubectl get pods -A -o wide"
                && m.source == MatchSource::Snippet
                && m.meta.as_deref() == Some("K8s All Pods")
        }));

        // Matching by snippet name when cmd doesn't match
        let by_name = h.matches_rich("clean docker", &opts, 5);
        assert_eq!(by_name.len(), 1);
        assert_eq!(by_name[0].cmd, "docker system prune -af");
        assert_eq!(by_name[0].source, MatchSource::Snippet);
        assert_eq!(by_name[0].meta.as_deref(), Some("Clean Docker Disk"));
        assert!(by_name[0].hl.is_empty());

        // Disabled when include_snippets is false
        let opts_off = SuggestOptions {
            snippets: &snippets,
            include_snippets: false,
            now_ts: Some(now),
            ..Default::default()
        };
        assert!(h.matches_rich("clean docker", &opts_off, 5).is_empty());
    }

    #[test]
    fn penalize_or_evict_failed_heals_imported_history() {
        let p = std::env::temp_dir().join(format!("as-hist-evict-{}.txt", std::process::id()));
        let _ = std::fs::remove_file(&p);
        let mut h = History::open(&p);
        h.extend_from_bash_history("gti status\nbad-script.sh\n");
        assert!(h.items().iter().all(|e| e.imported));
        // Native command run once (count=1) vs twice (count=2)
        assert!(h.add("typo-once"));
        assert!(h.add("good-twice"));
        assert!(h.add("good-twice"));

        // Exit 1 does not evict
        assert!(!h.penalize_or_evict_failed("gti status", 1));
        assert!(h.items().iter().any(|e| e.cmd == "gti status"));

        // Exit 127 evicts imported entry and count<=1 native entry
        assert!(h.penalize_or_evict_failed("gti status", 127));
        assert!(!h.items().iter().any(|e| e.cmd == "gti status"));
        assert!(h.penalize_or_evict_failed("typo-once", 127));
        assert!(!h.items().iter().any(|e| e.cmd == "typo-once"));

        // Exit 126 / 2 also evict imported entries
        assert!(h.penalize_or_evict_failed("bad-script.sh", 126));
        assert!(!h.items().iter().any(|e| e.cmd == "bad-script.sh"));

        // Native command with count >= 2 is preserved even on exit 2/127
        assert!(!h.penalize_or_evict_failed("good-twice", 2));
        assert!(h.items().iter().any(|e| e.cmd == "good-twice" && e.count == 2));

        // Reopen verifies disk rewrite
        let h2 = History::open(&p);
        assert_eq!(h2.len(), 1);
        assert_eq!(h2.items()[0].cmd, "good-twice");
        assert_eq!(h2.items()[0].count, 2);
        let _ = std::fs::remove_file(&p);
    }

    #[test]
    fn history_file_roundtrip_preserves_cnt_cwd_prev() {
        let p = std::env::temp_dir().join(format!("as-hist-rich-{}.txt", std::process::id()));
        let _ = std::fs::remove_file(&p);
        {
            let mut h = History::open(&p);
            assert!(h.add_with_prev("cargo test", Some("/srv/app"), Some("git pull")));
            assert!(h.add_with_prev("cargo test", Some("/srv/app"), Some("git status")));
            assert!(h.add_with_prev("cargo test", Some("/srv/app"), None));
            let item = h.items().iter().find(|e| e.cmd == "cargo test").unwrap();
            assert_eq!(item.count, 3);
            assert_eq!(item.cwd.as_deref(), Some("/srv/app"));
            assert_eq!(item.prev_cmd.as_deref(), Some("git status"));
            assert!(!item.imported);

            // Long prev_cmd is truncated to <= 120 chars; sensitive prev_cmd is dropped
            let long_prev = format!("echo {}", "x".repeat(200));
            assert!(h.add_with_prev("echo done", None, Some(&long_prev)));
            let done_item = h.items().iter().find(|e| e.cmd == "echo done").unwrap();
            assert_eq!(done_item.prev_cmd.as_ref().unwrap().chars().count(), 120);

            assert!(h.add_with_prev("echo safe", None, Some("export API_KEY=secret")));
            let safe_item = h.items().iter().find(|e| e.cmd == "echo safe").unwrap();
            assert_eq!(safe_item.prev_cmd, None);
        }

        // Reopen and verify exact persistence of count, cwd, prev_cmd
        let h2 = History::open(&p);
        let item = h2.items().iter().find(|e| e.cmd == "cargo test").unwrap();
        assert_eq!(item.count, 3);
        assert_eq!(item.cwd.as_deref(), Some("/srv/app"));
        assert_eq!(item.prev_cmd.as_deref(), Some("git status"));
        let done_item = h2.items().iter().find(|e| e.cmd == "echo done").unwrap();
        assert_eq!(done_item.prev_cmd.as_ref().unwrap().chars().count(), 120);

        // Parser supports arbitrary tag ordering and backward-compatible legacy lines
        let parsed_any_order =
            parse_hist_line_rich("1700000000\t@prev=git pull\t@cnt=7\t@cwd=/opt/my%09dir\tcargo run");
        assert_eq!(parsed_any_order.ts, Some(1_700_000_000));
        assert_eq!(parsed_any_order.cwd.as_deref(), Some("/opt/my\tdir"));
        assert_eq!(parsed_any_order.count, 7);
        assert_eq!(parsed_any_order.prev_cmd.as_deref(), Some("git pull"));
        assert_eq!(parsed_any_order.cmd, "cargo run");

        assert_eq!(
            parse_hist_line_cwd("1700000000\t@cnt=4\t@cwd=/srv/app\tgit status"),
            (Some(1_700_000_000), Some("/srv/app".into()), "git status")
        );
        assert_eq!(
            parse_hist_line("1700000000\t@cwd=/srv/app\tgit status"),
            (Some(1_700_000_000), "git status")
        );
        assert_eq!(parse_hist_line("bare cmd"), (None, "bare cmd"));

        let _ = std::fs::remove_file(&p);
    }
}
