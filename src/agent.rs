//! Agent state detection from terminal screen text + OSC title/progress, driven by TOML manifests.
//!
//! Portions (marked [3p]) Copyright (c) herdr contributors, Apache License 2.0; modified by ShellAX.
//! See THIRD_PARTY_NOTICES.md.

use crate::i18n::t;
use regex::Regex;
use serde::Deserialize;

#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AgentState {
    Idle,
    Working,
    Blocked,
    Done,
    Unknown,
}

impl AgentState {
    pub fn label(self) -> &'static str {
        match self {
            Self::Idle => t("agent.idle"),
            Self::Working => t("agent.working"),
            Self::Blocked => t("agent.blocked"),
            Self::Done => t("agent.done"),
            Self::Unknown => t("agent.unknown"),
        }
    }

    pub fn parse_word(s: &str) -> Option<Self> {
        match s.trim().to_ascii_lowercase().as_str() {
            "idle" => Some(Self::Idle),
            "working" => Some(Self::Working),
            "blocked" => Some(Self::Blocked),
            "done" => Some(Self::Done),
            "unknown" => Some(Self::Unknown),
            _ => None,
        }
    }
}

pub const MANIFEST_ENGINE_VERSION: u32 = 3;
pub const DEFAULT_MANIFEST_CATALOG_URL: &str = "https://herdr.dev/agent-detection/index.toml";

/// Screen snapshot plus OSC-derived strings. [3p]
#[derive(Debug, Clone, Copy)]
pub struct DetectionInput<'a> {
    pub screen: &'a str,
    pub osc_title: &'a str,
    pub osc_progress: &'a str,
}

#[derive(Debug, Deserialize, Clone)]
struct AgentManifest {
    id: String,
    #[serde(default)]
    aliases: Vec<String>,
    #[allow(dead_code)]
    version: Option<String>,
    #[allow(dead_code)]
    min_engine_version: Option<u32>,
    #[allow(dead_code)]
    updated_at: Option<String>,
    rules: Vec<ManifestRule>,
}

// [3p] manifest rule / gate schema
#[derive(Debug, Deserialize, Clone)]
#[serde(deny_unknown_fields)]
struct ManifestRule {
    #[allow(dead_code)]
    id: String,
    state: Option<ManifestState>,
    #[serde(default)]
    priority: i32,
    #[serde(default = "default_region")]
    region: String,
    #[serde(default)]
    visible_idle: bool,
    #[serde(default)]
    visible_blocker: bool,
    #[serde(default)]
    visible_working: bool,
    #[serde(default)]
    skip_state_update: bool,
    #[serde(default)]
    all: Vec<ManifestGate>,
    #[serde(default)]
    any: Vec<ManifestGate>,
    #[serde(default, rename = "not")]
    not_gate: Vec<ManifestGate>,
    #[serde(default)]
    contains: Vec<String>,
    #[serde(default)]
    regex: Vec<String>,
    #[serde(default)]
    line_regex: Vec<String>,
}

#[derive(Debug, Deserialize, Clone)]
#[serde(deny_unknown_fields)]
struct ManifestGate {
    #[serde(default)]
    all: Vec<ManifestGate>,
    #[serde(default)]
    any: Vec<ManifestGate>,
    #[serde(default, rename = "not")]
    not_gate: Vec<ManifestGate>,
    #[serde(default)]
    contains: Vec<String>,
    #[serde(default)]
    regex: Vec<String>,
    #[serde(default)]
    line_regex: Vec<String>,
}

#[derive(Debug, Clone)]
struct CompiledGate {
    all: Vec<CompiledGate>,
    any: Vec<CompiledGate>,
    not_gate: Vec<CompiledGate>,
    contains: Vec<String>,
    regex: Vec<Regex>,
    line_regex: Vec<Regex>,
}

#[derive(Debug, Deserialize, Clone, Copy, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
enum ManifestState {
    Idle,
    Working,
    Blocked,
    Unknown,
}

impl From<ManifestState> for AgentState {
    fn from(v: ManifestState) -> Self {
        match v {
            ManifestState::Idle => Self::Idle,
            ManifestState::Working => Self::Working,
            ManifestState::Blocked => Self::Blocked,
            ManifestState::Unknown => Self::Unknown,
        }
    }
}

fn default_region() -> String {
    "whole_recent".to_string()
}

/// A loaded, compiled manifest.
#[derive(Clone)]
pub struct Manifest {
    pub id: String,
    pub aliases: Vec<String>,
    pub version: Option<String>,
    rules: Vec<(ManifestRule, CompiledGate)>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Detection {
    pub state: AgentState,
    pub rule: Option<String>,
    pub skip_state_update: bool,
    pub visible: bool,
}

impl Manifest {
    pub fn parse(src: &str) -> Result<Self, String> {
        let m: AgentManifest = toml::from_str(src).map_err(|e| e.to_string())?;
        if let Some(min_v) = m.min_engine_version {
            if min_v > MANIFEST_ENGINE_VERSION {
                return Err(format!(
                    "manifest {} requires engine {min_v}, current is {MANIFEST_ENGINE_VERSION}",
                    m.id
                ));
            }
        }
        let rules = m
            .rules
            .into_iter()
            .map(|r| {
                let g =
                    compile_gate(&gate_from_rule(&r)).map_err(|e| format!("rule {}: {e}", r.id))?;
                Ok((r, g))
            })
            .collect::<Result<Vec<_>, String>>()?;
        Ok(Self {
            id: m.id,
            aliases: m.aliases,
            version: m.version,
            rules,
        })
    }

    /// Highest-priority matching rule wins (first one on ties). [3p]
    pub fn detect(&self, input: DetectionInput<'_>) -> Detection {
        let mut best: Option<&ManifestRule> = None;
        for (rule, gate) in &self.rules {
            let text = region(input, &rule.region);
            if !gate_matches(gate, text, &text.to_lowercase()) {
                continue;
            }
            match best {
                Some(p) if p.priority >= rule.priority => {}
                _ => best = Some(rule),
            }
        }
        match best {
            None => Detection {
                state: AgentState::Unknown,
                rule: None,
                skip_state_update: false,
                visible: false,
            },
            Some(r) => {
                let state = r.state.map(AgentState::from).unwrap_or(AgentState::Unknown);
                let visible = match state {
                    AgentState::Idle => r.visible_idle,
                    AgentState::Working => r.visible_working,
                    AgentState::Blocked => r.visible_blocker,
                    _ => false,
                };
                Detection {
                    state,
                    rule: Some(r.id.clone()),
                    skip_state_update: r.skip_state_update,
                    visible,
                }
            }
        }
    }

    fn names(&self) -> impl Iterator<Item = &str> {
        std::iter::once(self.id.as_str()).chain(self.aliases.iter().map(String::as_str))
    }
}

/// Bundled manifests (see agents/*.toml).
pub fn bundled() -> Vec<Manifest> {
    [
        include_str!("../agents/claude.toml"),
        include_str!("../agents/codex.toml"),
        include_str!("../agents/grok.toml"),
        include_str!("../agents/amp.toml"),
        include_str!("../agents/antigravity.toml"),
        include_str!("../agents/cline.toml"),
        include_str!("../agents/cursor.toml"),
        include_str!("../agents/devin.toml"),
        include_str!("../agents/droid.toml"),
        include_str!("../agents/gemini.toml"),
        include_str!("../agents/github-copilot.toml"),
        include_str!("../agents/goose.toml"),
        include_str!("../agents/hermes.toml"),
        include_str!("../agents/kilo.toml"),
        include_str!("../agents/kimi.toml"),
        include_str!("../agents/kiro.toml"),
        include_str!("../agents/letta.toml"),
        include_str!("../agents/maki.toml"),
        include_str!("../agents/muse.toml"),
        include_str!("../agents/omp.toml"),
        include_str!("../agents/opencode.toml"),
        include_str!("../agents/pi.toml"),
        include_str!("../agents/qodercli.toml"),
        include_str!("../agents/qwen.toml"),
    ]
    .iter()
    .filter_map(|s| {
        Manifest::parse(s)
            .map_err(|e| eprintln!("agent manifest: {e}"))
            .ok()
    })
    .collect()
}

/// Load bundled manifests and overlay downloaded (`<data_dir>/agent-detection/*.toml`) and
/// user-supplied (`<data_dir>/agents/*.toml`) rules when their dotted version is newer.
pub fn load_manifests(data_dir: &std::path::Path) -> Vec<Manifest> {
    let mut out = bundled();
    for (dir, user_override) in [
        (data_dir.join("agent-detection"), false),
        (data_dir.join("agents"), true),
    ] {
        let Ok(rd) = std::fs::read_dir(dir) else {
            continue;
        };
        for ent in rd.flatten() {
            let p = ent.path();
            if p.extension().and_then(|e| e.to_str()) != Some("toml") {
                continue;
            }
            let Ok(src) = std::fs::read_to_string(&p) else {
                continue;
            };
            let Ok(m) = Manifest::parse(&src) else {
                continue;
            };
            if let Some(existing) = out.iter_mut().find(|x| x.id == m.id) {
                if user_override
                    || version_newer(m.version.as_deref(), existing.version.as_deref())
                {
                    *existing = m;
                }
            } else {
                out.push(m);
            }
        }
    }
    out
}

fn version_newer(candidate: Option<&str>, current: Option<&str>) -> bool {
    let Some(cand) = candidate else { return false };
    let Some(cur) = current else { return true };
    let parse = |s: &str| -> Vec<u64> {
        s.trim()
            .split('.')
            .map(|seg| seg.parse::<u64>().unwrap_or(0))
            .collect()
    };
    let (a, b) = (parse(cand), parse(cur));
    let n = a.len().max(b.len());
    for i in 0..n {
        let av = a.get(i).copied().unwrap_or(0);
        let bv = b.get(i).copied().unwrap_or(0);
        if av != bv {
            return av > bv;
        }
    }
    false
}

/// Fetch updated detection manifests from `catalog_url` (defaults to herdr catalog) into
/// `<data_dir>/agent-detection/`. Never panics; network errors return `Err`.
pub fn refresh_remote_manifests(
    data_dir: &std::path::Path,
    catalog_url: Option<&str>,
) -> Result<usize, String> {
    #[derive(Deserialize)]
    struct Catalog {
        #[allow(dead_code)]
        schema_version: Option<u32>,
        #[serde(default)]
        agents: Vec<CatalogEntry>,
    }
    #[derive(Deserialize)]
    struct CatalogEntry {
        id: String,
        path: String,
        #[serde(default)]
        sha256: Option<String>,
    }

    let url = catalog_url
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or(DEFAULT_MANIFEST_CATALOG_URL);
    let agent = crate::proxy::ureq_builder(
        url,
        ureq::AgentBuilder::new().timeout(std::time::Duration::from_secs(10)),
    )
    .map_err(|e| e.to_string())?
    .build();
    let index_body = agent
        .get(url)
        .call()
        .map_err(|e| e.to_string())?
        .into_string()
        .map_err(|e| e.to_string())?;
    let cat: Catalog = toml::from_str(&index_body).map_err(|e| e.to_string())?;
    let base = url.rsplit_once('/').map(|(b, _)| b).unwrap_or(url);
    let dest = data_dir.join("agent-detection");
    std::fs::create_dir_all(&dest).map_err(|e| e.to_string())?;
    let current = load_manifests(data_dir);
    let mut updated = 0usize;

    for item in cat.agents {
        if item.id.is_empty()
            || !item
                .id
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_')
        {
            continue;
        }
        let rel = item.path.trim_start_matches('/');
        if rel.contains("..") {
            continue;
        }
        let item_url = if item.path.starts_with("http://") || item.path.starts_with("https://") {
            item.path.clone()
        } else {
            format!("{base}/{rel}")
        };
        let Ok(resp) = agent.get(&item_url).call() else {
            continue;
        };
        let Ok(body) = resp.into_string() else {
            continue;
        };
        if body.len() > 256 * 1024 {
            continue;
        }
        if let Some(expected_hex) = item.sha256.as_deref().filter(|s| !s.is_empty()) {
            use sha2::Digest;
            let actual = hex::encode(sha2::Sha256::digest(body.as_bytes()));
            if !actual.eq_ignore_ascii_case(expected_hex.trim()) {
                continue;
            }
        }
        let Ok(parsed) = Manifest::parse(&body) else {
            continue;
        };
        if parsed.id != item.id {
            continue;
        }
        let cur_ver = current
            .iter()
            .find(|m| m.id == parsed.id)
            .and_then(|m| m.version.as_deref());
        if !version_newer(parsed.version.as_deref(), cur_ver) {
            continue;
        }
        let target = dest.join(format!("{}.toml", parsed.id));
        let tmp = dest.join(format!("{}.toml.tmp", parsed.id));
        if std::fs::write(&tmp, body.as_bytes()).is_ok() && std::fs::rename(&tmp, &target).is_ok() {
            updated += 1;
        }
    }
    Ok(updated)
}

pub fn display_name(id: &str) -> &str {
    match id {
        "claude" => "Claude Code",
        "codex" => "Codex",
        "grok" => "Grok",
        "amp" => "Amp",
        "antigravity" | "agy" => "Antigravity",
        "cline" => "Cline",
        "cursor" => "Cursor Agent",
        "devin" => "Devin",
        "droid" => "Droid",
        "gemini" => "Gemini CLI",
        "github-copilot" | "copilot" => "Copilot CLI",
        "goose" | "goose-cli" => "Goose",
        "hermes" => "Hermes",
        "kilo" => "Kilo",
        "kimi" => "Kimi",
        "kiro" => "Kiro",
        "letta" => "Letta",
        "maki" => "Maki",
        "muse" => "Muse",
        "omp" | "oh-my-pi" => "Oh My Pi",
        "opencode" => "OpenCode",
        "pi" => "Pi",
        "qodercli" => "Qoder",
        "qwen" => "Qwen Code",
        other => other,
    }
}

/// Default CLI binary command for launching `id`.
pub fn default_cli_command(id: &str) -> &str {
    match id {
        "claude" => "claude",
        "codex" => "codex",
        "grok" => "grok",
        "amp" => "amp",
        "antigravity" | "agy" => "agy",
        "cline" => "cline",
        "cursor" => "cursor-agent",
        "devin" => "devin",
        "droid" => "droid",
        "gemini" => "gemini",
        "github-copilot" | "copilot" => "copilot",
        "goose" | "goose-cli" => "goose",
        "hermes" => "hermes",
        "kilo" => "kilo",
        "kimi" => "kimi",
        "kiro" => "kiro-cli",
        "letta" => "letta",
        "maki" => "maki",
        "muse" => "muse",
        "omp" | "oh-my-pi" => "omp",
        "opencode" => "opencode",
        "pi" => "pi",
        "qodercli" => "qodercli",
        "qwen" => "qwen",
        other => other,
    }
}

/// Normalize alias agent IDs (`"antigravity"` -> `"agy"`, `"claude-code"` -> `"claude"`).
pub fn normalize_id(agent_id: &str) -> String {
    match agent_id.trim().to_ascii_lowercase().as_str() {
        "antigravity" | "antigravity-cli" => "agy".into(),
        "claude-code" => "claude".into(),
        "github-copilot" => "copilot".into(),
        "cursor-agent" => "cursor".into(),
        "goose-cli" => "goose".into(),
        "oh-my-pi" => "omp".into(),
        other => other.into(),
    }
}

/// Prepare a fresh CLI launch command, injecting `--session-id <uuid>` for plain `claude`
/// launches so live panes deterministically bind to their on-disk JSONL session from turn 0.
pub fn prepare_fresh_launch(agent_id: &str, cmd: &str) -> (String, Option<String>) {
    let trimmed = cmd.trim();
    if trimmed.is_empty() {
        return (String::new(), None);
    }
    if normalize_id(agent_id) != "claude" {
        return (trimmed.to_string(), None);
    }
    let mut parts = trimmed.split_whitespace();
    let Some(first) = parts.next() else {
        return (trimmed.to_string(), None);
    };
    let stem = first
        .rsplit(['/', '\\'])
        .next()
        .unwrap_or(first)
        .to_ascii_lowercase();
    let stem = stem
        .strip_suffix(".exe")
        .or_else(|| stem.strip_suffix(".cmd"))
        .or_else(|| stem.strip_suffix(".bat"))
        .unwrap_or(&stem);
    if stem != "claude" {
        return (trimmed.to_string(), None);
    }
    let already_bound = parts.any(|t| {
        t == "--session-id"
            || t.starts_with("--session-id=")
            || matches!(
                t,
                "--resume" | "-r" | "--continue" | "-c" | "--print" | "-p" | "attach"
            )
    });
    if already_bound {
        return (trimmed.to_string(), None);
    }
    let sid = uuid::Uuid::new_v4().to_string();
    (format!("{trimmed} --session-id {sid}"), Some(sid))
}

/// Inject `--settings <path>` into an interactive `agy` launch or resume command so Antigravity
/// CLI sends `title` telemetry JSON (account email, plan tier, model & effort) without mutating
/// the user's global `~/.gemini/antigravity-cli/settings.json`.
pub fn inject_agy_session_settings(cmd: &str, settings_path: &std::path::Path) -> String {
    let trimmed = cmd.trim();
    if trimmed.is_empty() {
        return String::new();
    }
    let mut parts = trimmed.split_whitespace();
    let Some(first) = parts.next() else {
        return trimmed.to_string();
    };
    let stem = first
        .rsplit(['/', '\\'])
        .next()
        .unwrap_or(first)
        .to_ascii_lowercase();
    let stem = stem
        .strip_suffix(".exe")
        .or_else(|| stem.strip_suffix(".cmd"))
        .or_else(|| stem.strip_suffix(".bat"))
        .unwrap_or(&stem);
    if stem != "agy" && stem != "antigravity" {
        return trimmed.to_string();
    }
    let tokens: Vec<&str> = parts.collect();
    let skip = tokens.iter().any(|t| {
        *t == "--settings"
            || t.starts_with("--settings=")
            || matches!(
                *t,
                "-p" | "--print"
                    | "--prompt"
                    | "-h"
                    | "--help"
                    | "usage"
                    | "models"
                    | "help"
                    | "update"
                    | "mcp"
                    | "plugin"
                    | "plugins"
                    | "conversations"
                    | "changelog"
                    | "install"
                    | "acp"
                    | "remote-control"
            )
    });
    if skip {
        return trimmed.to_string();
    }
    let raw_p = settings_path.to_string_lossy();
    if raw_p.chars().any(char::is_control) || raw_p.contains('\'') {
        return trimmed.to_string();
    }
    let quoted = if raw_p
        .bytes()
        .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-' | b'.' | b'/' | b'\\' | b':'))
        && !raw_p.is_empty()
    {
        raw_p.into_owned()
    } else {
        format!("'{raw_p}'")
    };
    format!("{trimmed} --settings {quoted}")
}

/// Build an inline `OPENCODE_CLI_CONFIG_CONTENT` JSON value that disables OpenCode's built-in
/// multi-session tab strip (`{"tabs":{"mode":"off"}}`) inside ShellAX Agent Workbench panes,
/// merging over any existing JSON object in the environment while respecting an explicit
/// `tabs.mode` / `tabs.enabled` override already present in `existing`.
pub fn opencode_cli_config_disable_tabs(existing: Option<&str>) -> String {
    let mut root = existing
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .and_then(|s| serde_json::from_str::<serde_json::Value>(s).ok())
        .and_then(|v| v.as_object().cloned())
        .unwrap_or_default();
    let tabs_val = root
        .entry("tabs".to_string())
        .or_insert_with(|| serde_json::json!({}));
    if !tabs_val.is_object() {
        *tabs_val = serde_json::json!({});
    }
    if let Some(tabs_obj) = tabs_val.as_object_mut() {
        if !tabs_obj.contains_key("mode") && !tabs_obj.contains_key("enabled") {
            tabs_obj.insert("mode".to_string(), serde_json::Value::String("off".into()));
        }
    }
    serde_json::Value::Object(root).to_string()
}

/// Known external coding-agent CLIs: `(agent_id, display_label, executable_name)`.
pub const KNOWN_AGENT_CLIS: &[(&str, &str, &str)] = &[
    ("claude", "Claude Code", "claude"),
    ("codex", "Codex", "codex"),
    ("opencode", "OpenCode", "opencode"),
    ("gemini", "Gemini CLI", "gemini"),
    ("cursor", "Cursor Agent", "cursor-agent"),
    ("grok", "Grok", "grok"),
    ("github-copilot", "Copilot CLI", "copilot"),
    ("amp", "Amp", "amp"),
    ("qwen", "Qwen Code", "qwen"),
    ("kimi", "Kimi", "kimi"),
    ("droid", "Droid", "droid"),
    ("cline", "Cline", "cline"),
    ("kilo", "Kilo", "kilo"),
    ("pi", "Pi", "pi"),
    ("antigravity", "Antigravity", "agy"),
    ("aider", "Aider", "aider"),
    ("goose", "Goose", "goose"),
    ("omp", "Oh My Pi", "omp"),
];

/// Expand `%VAR%` placeholders using process environment variables (used for Windows registry PATH entries).
#[cfg(any(windows, test))]
pub(crate) fn expand_win_env_vars(raw: &str, lookup: impl Fn(&str) -> Option<String>) -> String {
    let mut out = String::with_capacity(raw.len());
    let bytes = raw.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' {
            if let Some(rel_end) = raw[i + 1..].find('%') {
                let name = &raw[i + 1..i + 1 + rel_end];
                if !name.is_empty() {
                    if let Some(val) = lookup(name) {
                        out.push_str(&val);
                        i += rel_end + 2;
                        continue;
                    }
                }
            }
        }
        let ch = raw[i..].chars().next().unwrap();
        out.push(ch);
        i += ch.len_utf8();
    }
    out
}

#[cfg(windows)]
fn read_win_reg_path(hkey: windows_sys::Win32::System::Registry::HKEY, sub: &str) -> Option<String> {
    use windows_sys::Win32::System::Registry::{
        RegGetValueW, RRF_RT_REG_EXPAND_SZ, RRF_RT_REG_SZ,
    };
    let sub_w: Vec<u16> = sub.encode_utf16().chain(std::iter::once(0)).collect();
    let name_w: Vec<u16> = "Path".encode_utf16().chain(std::iter::once(0)).collect();
    let mut buf = vec![0u16; 8192];
    let mut len = (buf.len() * 2) as u32;
    let status = unsafe {
        RegGetValueW(
            hkey,
            sub_w.as_ptr(),
            name_w.as_ptr(),
            RRF_RT_REG_SZ | RRF_RT_REG_EXPAND_SZ,
            std::ptr::null_mut(),
            buf.as_mut_ptr() as *mut _,
            &mut len,
        )
    };
    if status != 0 || len < 2 {
        return None;
    }
    let n = (len as usize / 2).saturating_sub(1);
    Some(String::from_utf16_lossy(&buf[..n]))
}

pub(crate) fn agent_cli_search_dirs() -> Vec<std::path::PathBuf> {
    use std::collections::HashSet;
    use std::path::PathBuf;

    let mut dirs: Vec<PathBuf> = Vec::new();
    let mut seen: HashSet<String> = HashSet::new();
    let mut push = |p: PathBuf| {
        if p.as_os_str().is_empty() {
            return;
        }
        let key = if cfg!(windows) {
            p.to_string_lossy().to_ascii_lowercase()
        } else {
            p.to_string_lossy().into_owned()
        };
        if seen.insert(key) {
            dirs.push(p);
        }
    };

    if let Some(p) = std::env::var_os("PATH") {
        for d in std::env::split_paths(&p) {
            push(d);
        }
    }

    // Windows: live-read User & System Registry Path so CLIs installed after ShellAX launched are picked up immediately.
    #[cfg(windows)]
    {
        use windows_sys::Win32::System::Registry::{HKEY_CURRENT_USER, HKEY_LOCAL_MACHINE};
        for (hkey, sub) in [
            (HKEY_CURRENT_USER, "Environment"),
            (
                HKEY_LOCAL_MACHINE,
                "SYSTEM\\CurrentControlSet\\Control\\Session Manager\\Environment",
            ),
        ] {
            if let Some(raw) = read_win_reg_path(hkey, sub) {
                let expanded = expand_win_env_vars(&raw, |k| std::env::var(k).ok());
                for part in expanded.split(';') {
                    let trimmed = part.trim().trim_matches('"');
                    if !trimmed.is_empty() {
                        push(PathBuf::from(trimmed));
                    }
                }
            }
        }
        if let Some(appdata) = std::env::var_os("APPDATA") {
            let ad = PathBuf::from(appdata);
            push(ad.join("npm"));
            if let Ok(rd) = std::fs::read_dir(ad.join("Python")) {
                for ent in rd.flatten() {
                    push(ent.path().join("Scripts"));
                }
            }
        }
        if let Some(local) = std::env::var_os("LOCALAPPDATA") {
            let ld = PathBuf::from(local);
            push(ld.join("pnpm"));
            push(ld.join("agy").join("bin"));
            push(ld.join("Microsoft").join("WinGet").join("Links"));
            if let Ok(rd) = std::fs::read_dir(ld.join("Programs").join("Python")) {
                for ent in rd.flatten() {
                    push(ent.path().join("Scripts"));
                }
            }
        }
    }

    if let Some(home) = std::env::var_os("HOME").or_else(|| std::env::var_os("USERPROFILE")) {
        let h = PathBuf::from(home);
        for rel in [
            ".local/bin",
            ".cargo/bin",
            ".npm-global/bin",
            ".bun/bin",
            ".volta/bin",
            ".deno/bin",
            ".asdf/shims",
            ".mise/shims",
            ".local/share/pnpm",
            ".fnm/aliases/default/bin",
            ".antigravity/antigravity/bin",
            ".claude/local",
            ".claude/local/bin",
            ".opencode/bin",
            ".amp/bin",
            ".cursor/bin",
            ".kilo/bin",
            ".factory/bin",
        ] {
            push(h.join(rel));
        }
        #[cfg(windows)]
        {
            push(h.join("scoop").join("shims"));
        }
        #[cfg(target_os = "macos")]
        {
            push(h.join("Library/pnpm"));
        }
        // nvm installed Node versions (newest first)
        if let Ok(rd) = std::fs::read_dir(h.join(".nvm/versions/node")) {
            let mut vers: Vec<PathBuf> = rd.flatten().map(|e| e.path()).collect();
            vers.sort();
            for v in vers.into_iter().rev().take(4) {
                push(v.join("bin"));
            }
        }
    }
    #[cfg(target_os = "macos")]
    {
        push(PathBuf::from("/opt/homebrew/bin"));
        push(PathBuf::from("/usr/local/bin"));
    }
    #[cfg(all(unix, not(target_os = "macos")))]
    {
        push(PathBuf::from("/usr/local/bin"));
        push(PathBuf::from("/snap/bin"));
    }
    dirs
}

pub(crate) fn has_cli_in_dirs(dirs: &[std::path::PathBuf], bin: &str) -> bool {
    dirs.iter().any(|d| {
        let p = d.join(bin);
        if p.is_file() {
            return true;
        }
        #[cfg(windows)]
        for ext in ["exe", "cmd", "bat", "ps1"] {
            if d.join(format!("{bin}.{ext}")).is_file() {
                return true;
            }
        }
        false
    })
}

fn scan_installed_agent_clis(force: bool) -> Vec<(&'static str, &'static str, &'static str)> {
    use std::sync::{Mutex, OnceLock};
    use std::time::{Duration, Instant};

    type CliTuple = (&'static str, &'static str, &'static str);
    static CACHE: OnceLock<Mutex<Option<(Instant, Vec<CliTuple>)>>> = OnceLock::new();
    let cache = CACHE.get_or_init(|| Mutex::new(None));
    if !force {
        if let Ok(g) = cache.lock() {
            if let Some((at, ref list)) = *g {
                if at.elapsed() < Duration::from_secs(30) {
                    return list.clone();
                }
            }
        }
    }

    let dirs = agent_cli_search_dirs();
    let found: Vec<CliTuple> = KNOWN_AGENT_CLIS
        .iter()
        .copied()
        .filter(|(_, _, bin)| has_cli_in_dirs(&dirs, bin))
        .collect();
    if let Ok(mut g) = cache.lock() {
        *g = Some((Instant::now(), found.clone()));
    }
    found
}

/// Detect which known coding-agent CLIs exist on `PATH` (cached for 30s).
pub fn installed_agent_clis() -> Vec<(&'static str, &'static str, &'static str)> {
    scan_installed_agent_clis(false)
}

/// Force-rescan installed coding-agent CLIs (bypasses cache; picks up newly installed CLIs immediately).
pub fn refresh_installed_agent_clis() -> Vec<(&'static str, &'static str, &'static str)> {
    scan_installed_agent_clis(true)
}

pub(crate) fn parse_scaled_number(raw: &str) -> Option<f64> {
    let clean = raw.trim().replace(',', "");
    let (num_str, mult) = if let Some(s) = clean.strip_suffix(['k', 'K']) {
        (s, 1_000.0)
    } else if let Some(s) = clean.strip_suffix(['m', 'M']) {
        (s, 1_000_000.0)
    } else {
        (clean.as_str(), 1.0)
    };
    let v: f64 = num_str.parse().ok()?;
    (v.is_finite() && v >= 0.0).then_some(v * mult)
}

/// Structured context usage scraped from an agent's bottom terminal status footer.
#[derive(Debug, Clone, PartialEq)]
pub struct ScreenContextUsage {
    /// Fraction of the context window currently USED (`0.0..=1.0`).
    pub frac: f32,
    /// Compact label for narrow lists (e.g. `"42%"`, `"0%"`, `"12k"`).
    pub short_label: String,
    /// Detailed label for the bottom status bar (e.g. `"42% · 84k/200k"` or `"42%"`).
    pub bar_label: String,
    /// Used tokens if an explicit count was visible on screen.
    pub used_tokens: Option<u64>,
    /// Context window size if an explicit window was visible on screen.
    pub window_tokens: Option<u64>,
}

fn is_non_context_status_line(lower: &str) -> bool {
    // Reject per-category `/context` breakdown rows and streaming/thinking token readouts
    // so they are never mistaken for current context-window occupancy.
    lower.contains("system prompt:")
        || lower.contains("system tools:")
        || lower.contains("memory files:")
        || lower.contains("autocompact buffer:")
        || lower.contains("free space:")
        || lower.contains("mcp tools:")
        || lower.contains("custom agents:")
        || lower.contains("skills:")
        || lower.contains("messages:")
        || lower.contains("reserved:")
        || lower.contains("thought for")
        || lower.contains("output tokens")
        || lower.contains("esc to interrupt")
        || lower.contains("esc to cancel")
        || lower.contains("↓ ")
        || lower.contains("↑ ")
}

fn is_remaining_context_phrase(lower: &str) -> bool {
    lower.contains("left")
        || lower.contains("remaining")
        || lower.contains("free")
        || lower.contains("available")
}

/// Scrape context usage from the bottom status region of a terminal screen.
///
/// Only inspects the last 8 non-empty lines so historical chat output cannot pollute the reading,
/// prefers explicit `used / window` ratios over bare percentages, converts `"N% context left"` /
/// `"left until auto-compact"` into USED percentage (`100 - N`), and ignores per-turn thinking or
/// streaming token counters (e.g. `↓ 2.5k tokens`, `Thought for 40s, 6.2k tokens`).
pub fn screen_context_usage(screen: &str) -> Option<ScreenContextUsage> {
    static RE_PCT: std::sync::OnceLock<Regex> = std::sync::OnceLock::new();
    static RE_RATIO: std::sync::OnceLock<Regex> = std::sync::OnceLock::new();
    static RE_TOKENS: std::sync::OnceLock<Regex> = std::sync::OnceLock::new();

    let re_pct = RE_PCT.get_or_init(|| Regex::new(r"(?i)\b(\d{1,3})(?:\.\d+)?%").unwrap());
    let re_ratio = RE_RATIO.get_or_init(|| {
        Regex::new(r"(?i)\b(\d[\d,]*(?:\.\d+)?[km]?)\s*/\s*(\d[\d,]*(?:\.\d+)?[km]?)\b").unwrap()
    });
    let re_tokens = RE_TOKENS.get_or_init(|| {
        Regex::new(r"(?i)\b(\d[\d,]*(?:\.\d+)?[km]?)\s*(?:tokens?|tok)\b").unwrap()
    });

    // Restrict scanning to the bottom status footer (last 8 non-empty lines).
    let tail: Vec<&str> = screen
        .lines()
        .rev()
        .filter(|l| !l.trim().is_empty())
        .take(8)
        .collect();

    // 1. Highest precision: explicit `used / window` ratio (e.g. `701k/1m tokens (70%)`, `12.4k / 200k`).
    for &line in &tail {
        let lower = line.to_lowercase();
        if is_non_context_status_line(&lower) {
            continue;
        }
        if lower.contains("context")
            || lower.contains("token")
            || lower.contains("tok")
            || lower.contains("ctx")
            || lower.contains("window")
        {
            if let Some(cap) = re_ratio.captures(line) {
                if let (Some(used), Some(total)) =
                    (parse_scaled_number(&cap[1]), parse_scaled_number(&cap[2]))
                {
                    if total >= 8_000.0 && used <= total * 1.5 {
                        let frac = (used / total).clamp(0.0, 1.0) as f32;
                        let pct = (frac * 100.0).round().min(100.0) as u32;
                        let used_u = used.round() as u64;
                        let win_u = total.round() as u64;
                        let used_s = format_tokens(used_u);
                        let win_s = format_tokens(win_u);
                        let short_label = if pct >= 1 || used_u == 0 {
                            format!("{pct}%")
                        } else {
                            used_s.clone()
                        };
                        let bar_label = if pct >= 1 || used_u == 0 {
                            format!("{pct}% · {used_s}/{win_s}")
                        } else {
                            format!("{used_s}/{win_s}")
                        };
                        return Some(ScreenContextUsage {
                            frac,
                            short_label,
                            bar_label,
                            used_tokens: Some(used_u),
                            window_tokens: Some(win_u),
                        });
                    }
                }
            }
        }
    }

    // 2. Status-bar percentage with `left` / `remaining` -> USED inversion.
    for &line in &tail {
        let lower = line.to_lowercase();
        if is_non_context_status_line(&lower) {
            continue;
        }
        if lower.contains("context")
            || lower.contains("token")
            || lower.contains("ctx")
            || lower.contains("window")
            || lower.contains("auto-compact")
            || lower.contains("autocompact")
        {
            if let Some(cap) = re_pct.captures(line) {
                if let Ok(n) = cap[1].parse::<u8>() {
                    if n <= 100 {
                        let used_pct = if is_remaining_context_phrase(&lower) {
                            100u8.saturating_sub(n)
                        } else {
                            n
                        };
                        let used_opt = re_tokens
                            .captures(line)
                            .and_then(|tc| parse_scaled_number(&tc[1]))
                            .filter(|&v| v > 0.0);
                        let (used_tokens, window_tokens, bar_label) = if let Some(val) = used_opt {
                            let used_u = val.round() as u64;
                            let win_opt = (used_pct > 0)
                                .then(|| (val / (used_pct as f64 / 100.0)).round() as u64)
                                .filter(|&w| w >= 32_000);
                            let used_s = format_tokens(used_u);
                            let bar = if let Some(w) = win_opt {
                                format!("{used_pct}% · {used_s}/{}", format_tokens(w))
                            } else {
                                format!("{used_pct}% · {used_s}")
                            };
                            (Some(used_u), win_opt, bar)
                        } else {
                            (None, None, format!("{used_pct}%"))
                        };
                        return Some(ScreenContextUsage {
                            frac: used_pct as f32 / 100.0,
                            short_label: format!("{used_pct}%"),
                            bar_label,
                            used_tokens,
                            window_tokens,
                        });
                    }
                }
            }
        }
    }

    // 3. Conservative fallback: explicit `context`/`ctx` token count (never bare thinking/output tokens).
    let lower_screen = screen.to_ascii_lowercase();
    let mut est_window = if lower_screen.contains("[2m]") {
        2_000_000.0
    } else {
        1_000_000.0
    };
    for &line in &tail {
        let lower = line.to_lowercase();
        if is_non_context_status_line(&lower) {
            continue;
        }
        if !(lower.contains("context") || lower.contains("ctx")) {
            continue;
        }
        if let Some(cap) = re_tokens.captures(line) {
            if let Some(val) = parse_scaled_number(&cap[1]) {
                if val > 0.0 {
                    while val > est_window {
                        est_window = if est_window < 1_000_000.0 {
                            1_000_000.0
                        } else {
                            est_window * 2.0
                        };
                    }
                    let used_u = val.round() as u64;
                    let win_u = est_window.round() as u64;
                    let frac = (val / est_window).clamp(0.0, 1.0) as f32;
                    let tok = format_tokens(used_u);
                    return Some(ScreenContextUsage {
                        frac,
                        short_label: tok.clone(),
                        bar_label: format!("{tok} tok"),
                        used_tokens: Some(used_u),
                        window_tokens: Some(win_u),
                    });
                }
            }
        }
    }

    // 4. OpenCode TUI header / right-sidebar `Context` section fallback:
    //    OpenCode displays context in the top header (`12,345 tokens (12%)`) or right sidebar
    //    under a `Context` heading across adjacent lines (`Context` / `12,345 tokens` / `12% used`).
    let all_lines: Vec<&str> = screen
        .lines()
        .filter(|l| !l.trim().is_empty())
        .collect();
    // 4a. Top header lines (first 5 non-empty lines) with explicit tokens + `(N%)` or `N% used`.
    for &line in all_lines.iter().take(5) {
        let lower = line.to_lowercase();
        if is_non_context_status_line(&lower) {
            continue;
        }
        let has_tok = re_tokens.captures(line);
        let has_pct = re_pct.captures(line);
        if let (Some(tc), Some(pc)) = (has_tok, has_pct) {
            if let (Some(val), Ok(n)) = (parse_scaled_number(&tc[1]), pc[1].parse::<u8>()) {
                if val > 0.0 && n <= 100 {
                    let used_pct = if is_remaining_context_phrase(&lower) {
                        100u8.saturating_sub(n)
                    } else {
                        n
                    };
                    let used_u = val.round() as u64;
                    let win_u = if used_pct > 0 {
                        let inferred = (val / (used_pct as f64 / 100.0)).round() as u64;
                        if inferred >= 32_000 {
                            Some(inferred)
                        } else {
                            Some(est_window.round() as u64)
                        }
                    } else {
                        Some(est_window.round() as u64)
                    };
                    let used_s = format_tokens(used_u);
                    let short_label = if used_pct >= 1 {
                        format!("{used_pct}%")
                    } else {
                        used_s.clone()
                    };
                    let bar_label = if let Some(w) = win_u {
                        let win_s = format_tokens(w);
                        if used_pct >= 1 {
                            format!("{used_pct}% · {used_s}/{win_s}")
                        } else {
                            format!("{used_s}/{win_s}")
                        }
                    } else {
                        short_label.clone()
                    };
                    return Some(ScreenContextUsage {
                        frac: (used_pct as f32 / 100.0).clamp(0.0, 1.0),
                        short_label,
                        bar_label,
                        used_tokens: Some(used_u),
                        window_tokens: win_u,
                    });
                }
            }
        }
    }
    // 4b. Multi-line sidebar `Context` block (header line ending with `context`, followed within 3
    //     lines by `<N> tokens` and/or `<N>% used`).
    let is_context_heading = |raw: &str| -> bool {
        let seg = raw
            .rsplit(['│', '┃', '║', '▎', '▍'])
            .next()
            .unwrap_or(raw)
            .trim()
            .trim_start_matches(['#', '▾', '▸', '▼', '▶', '•', ' '])
            .trim();
        seg.eq_ignore_ascii_case("context")
    };
    for (idx, &line) in all_lines.iter().take(24).enumerate() {
        if !is_context_heading(line) {
            continue;
        }
        let mut found_tok: Option<f64> = None;
        let mut found_pct: Option<u8> = None;
        for &next in all_lines.iter().skip(idx + 1).take(3) {
            let seg = next
                .rsplit(['│', '┃', '║', '▎', '▍'])
                .next()
                .unwrap_or(next)
                .trim();
            let sl = seg.to_lowercase();
            if is_non_context_status_line(&sl) {
                continue;
            }
            if found_tok.is_none() {
                if let Some(cap) = re_tokens.captures(seg) {
                    if let Some(v) = parse_scaled_number(&cap[1]) {
                        if v > 0.0 {
                            found_tok = Some(v);
                        }
                    }
                }
            }
            if found_pct.is_none()
                && (sl.contains("used")
                    || sl.contains("left")
                    || sl.contains("remaining")
                    || found_tok.is_some())
            {
                if let Some(cap) = re_pct.captures(seg) {
                    if let Ok(n) = cap[1].parse::<u8>() {
                        if n <= 100 {
                            let used_pct = if is_remaining_context_phrase(&sl) {
                                100u8.saturating_sub(n)
                            } else {
                                n
                            };
                            found_pct = Some(used_pct);
                        }
                    }
                }
            }
        }
        if found_tok.is_some() || found_pct.is_some() {
            if let Some(val) = found_tok {
                let mut win = est_window;
                if let Some(pct) = found_pct.filter(|&p| p > 0) {
                    let inferred = val / (pct as f64 / 100.0);
                    if inferred >= 32_000.0 {
                        win = inferred;
                    }
                }
                while val > win {
                    win = if win < 1_000_000.0 {
                        1_000_000.0
                    } else {
                        win * 2.0
                    };
                }
                let used_u = val.round() as u64;
                let win_u = win.round() as u64;
                let frac = found_pct
                    .map(|p| p as f32 / 100.0)
                    .unwrap_or_else(|| (val / win).clamp(0.0, 1.0) as f32);
                let pct = found_pct.unwrap_or_else(|| (frac * 100.0).round().min(100.0) as u8);
                let used_s = format_tokens(used_u);
                let win_s = format_tokens(win_u);
                let short_label = if pct >= 1 {
                    format!("{pct}%")
                } else {
                    used_s.clone()
                };
                let bar_label = if pct >= 1 {
                    format!("{pct}% · {used_s}/{win_s}")
                } else {
                    format!("{used_s}/{win_s}")
                };
                return Some(ScreenContextUsage {
                    frac,
                    short_label,
                    bar_label,
                    used_tokens: Some(used_u),
                    window_tokens: Some(win_u),
                });
            } else if let Some(pct) = found_pct {
                let lbl = format!("{pct}%");
                return Some(ScreenContextUsage {
                    frac: pct as f32 / 100.0,
                    short_label: lbl.clone(),
                    bar_label: lbl,
                    used_tokens: None,
                    window_tokens: None,
                });
            }
        }
    }

    None
}

/// Scrape context usage from recent terminal status lines, returning `(optional_0_to_1_fraction, label)`.
pub fn context_usage_info(screen: &str) -> Option<(Option<f32>, String)> {
    screen_context_usage(screen).map(|u| (Some(u.frac), u.short_label))
}

/// Scrape context window percentage or token usage printed on screen.
pub fn context_usage(screen: &str) -> Option<String> {
    context_usage_info(screen).map(|(_, label)| label)
}

/// Structured subscription quota scraped from a terminal status footer or `/quota` readout.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ScreenQuotaUsage {
    pub label: String,
    pub used_pct: u8,
    pub resets_hint: Option<String>,
}

/// Scrape subscription quota / rate-limit percentage from the bottom lines of a terminal screen.
///
/// Only inspects the last 10 non-empty lines and requires an explicit quota/limit/window keyword
/// (`quota`, `rate limit`, `usage limit`, `5h`, `7d`, `credits`) so context percentages are never
/// misread as subscription quota. Converts `"remaining"` / `"left"` phrases to USED percentage.
pub fn screen_quota_usage(screen: &str) -> Option<ScreenQuotaUsage> {
    static RE_PCT: std::sync::OnceLock<Regex> = std::sync::OnceLock::new();
    static RE_RESET: std::sync::OnceLock<Regex> = std::sync::OnceLock::new();

    let re_pct = RE_PCT.get_or_init(|| Regex::new(r"(?i)\b(\d{1,3})(?:\.\d+)?%").unwrap());
    let re_reset = RE_RESET.get_or_init(|| {
        Regex::new(r"(?i)(?:resets?\s+in\s+|resets?\s+at\s+)([0-9a-zA-Z: ]{2,20})").unwrap()
    });

    let tail: Vec<&str> = screen
        .lines()
        .rev()
        .filter(|l| !l.trim().is_empty())
        .take(10)
        .collect();

    for &line in &tail {
        let lower = line.to_lowercase();
        if lower.contains("context") || lower.contains("ctx") || lower.contains("auto-compact") {
            continue;
        }
        let label = if lower.contains("5h")
            || lower.contains("5-hour")
            || lower.contains("5 hour")
            || lower.contains("current session")
        {
            "5h"
        } else if lower.contains("7d")
            || lower.contains("7-day")
            || lower.contains("weekly")
            || lower.contains("current week")
        {
            "7d"
        } else if lower.contains("quota")
            || lower.contains("rate limit")
            || lower.contains("usage limit")
            || lower.contains("credits")
        {
            "quota"
        } else {
            continue;
        };
        if let Some(cap) = re_pct.captures(line) {
            if let Ok(n) = cap[1].parse::<u8>() {
                if n <= 100 {
                    let used_pct = if is_remaining_context_phrase(&lower) {
                        100u8.saturating_sub(n)
                    } else {
                        n
                    };
                    let resets_hint = re_reset
                        .captures(line)
                        .map(|c| c[1].trim().to_string())
                        .filter(|s| !s.is_empty());
                    return Some(ScreenQuotaUsage {
                        label: label.to_string(),
                        used_pct,
                        resets_hint,
                    });
                }
            }
        }
    }
    None
}

fn is_effort_token(tok: &str) -> bool {
    matches!(
        tok,
        "low" | "medium" | "med" | "high" | "xhigh" | "max" | "thinking"
    )
}

/// Whether `raw` already includes an explicit reasoning-effort / variant suffix.
pub fn model_has_effort(raw: &str) -> bool {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return false;
    }
    let clean = match trimmed.find('[') {
        Some(i) => trimmed[..i].trim(),
        None => trimmed,
    };
    let lower = clean.to_ascii_lowercase();
    if let Some(open) = lower.rfind('(') {
        if lower.ends_with(')') {
            let inner = lower[open + 1..lower.len() - 1].trim();
            if is_effort_token(inner) {
                return true;
            }
        }
    }
    lower
        .rsplit(['-', ' '])
        .next()
        .is_some_and(is_effort_token)
}

/// Normalized base model key (stripping `[1M]`, date tags, and effort/variant suffixes) for
/// comparing a truncated footer model label against a full settings or transcript model ID.
pub fn model_base_key(raw: &str) -> String {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return String::new();
    }
    let clean = match trimmed.find('[') {
        Some(i) => trimmed[..i].trim(),
        None => trimmed,
    };
    let mut lower = clean.to_ascii_lowercase();
    if let Some(open) = lower.rfind('(') {
        if lower.ends_with(')') {
            let inner = lower[open + 1..lower.len() - 1].trim();
            if is_effort_token(inner) {
                lower = lower[..open].trim().to_string();
            }
        }
    }
    let mut tokens: Vec<&str> = lower
        .split(|c: char| !c.is_ascii_alphanumeric())
        .filter(|s| !s.is_empty())
        .collect();
    if tokens.len() > 2
        && tokens
            .last()
            .is_some_and(|p| p.len() == 8 && p.chars().all(|c| c.is_ascii_digit()))
    {
        tokens.pop();
    }
    if tokens.len() > 1 && tokens.last().is_some_and(|p| is_effort_token(p)) {
        tokens.pop();
    }
    tokens.join(" ")
}

/// Whether two model identifiers refer to the same underlying model (ignoring effort level).
pub fn same_model_base(a: &str, b: &str) -> bool {
    let ka = model_base_key(a);
    let kb = model_base_key(b);
    !ka.is_empty() && ka == kb
}

fn format_effort_cap(tok: &str) -> &'static str {
    match tok {
        "low" => "Low",
        "medium" => "Medium",
        "med" => "Med",
        "high" => "High",
        "xhigh" => "XHigh",
        "max" => "Max",
        "thinking" => "Thinking",
        _ => "",
    }
}

fn is_model_cmd_line(lower: &str) -> bool {
    lower.contains("model set to")
        || lower.contains("model already set to")
        || lower.contains("set model to")
        || lower.contains("model changed to")
        || lower.contains("switched model to")
        || lower.contains("current model")
}

fn is_footer_status_line(line: &str, lower: &str, match_len: usize) -> bool {
    if line.contains('·')
        || line.contains('│')
        || line.contains('|')
        || line.contains('%')
        || lower.contains("shortcuts")
        || lower.contains("esc to cancel")
        || lower.contains("esc to interrupt")
        || lower.contains("context")
        || lower.contains("ctx")
        || lower.contains("left")
        || lower.contains("remaining")
        || lower.contains("accept-edits")
        || lower.contains("bypass")
        || lower.contains("auto-edit")
        || lower.contains("plan")
        || lower.contains("default")
    {
        return true;
    }
    let trimmed = line.trim_matches(|c: char| {
        c.is_whitespace() || matches!(c, '─' | '│' | '┃' | '▎' | '▍' | '>' | '›' | '❯')
    });
    trimmed.len() <= match_len.saturating_add(4)
}

/// Scrape the active model name from the bottom status footer or `/model` confirmation of a
/// terminal screen (used both when live screen updates ahead of transcript and for remote SSH).
pub fn screen_model_name(screen: &str) -> Option<String> {
    static RE_MODEL: std::sync::OnceLock<Regex> = std::sync::OnceLock::new();
    static RE_TRAIL_EFFORT: std::sync::OnceLock<Regex> = std::sync::OnceLock::new();
    let re = RE_MODEL.get_or_init(|| {
        Regex::new(
            r"(?i)\b(?:(?:gemini[\s-][0-9]+(?:\.[0-9]+)?(?:[\s-][a-z]+){0,2}(?:\s*\((?:low|medium|med|high|xhigh|max)\))?)|(?:claude[\s-](?:opus|sonnet|haiku|fable)[\s-][0-9]+(?:[.\-][0-9]+)?(?:[\s-](?:low|medium|med|high|xhigh|max))?(?:\s*\((?:low|medium|med|high|xhigh|max|thinking)\))?)|(?:claude[\s-][0-9]+(?:\.[0-9]+)?[\s-]+(?:opus|sonnet|haiku)(?:\s*\((?:low|medium|med|high|xhigh|max|thinking)\))?)|(?:(?:opus|sonnet|haiku)[\s-][0-9]+(?:[.\-][0-9]+)?(?:\s*\((?:low|medium|med|high|xhigh|max|thinking)\))?\b)|(?:gpt-oss[\s-][0-9]+[a-z]*(?:\s*\((?:low|medium|med|high|xhigh|max)\))?)|(?:gpt-[0-9]+(?:\.[0-9]+)?(?:-[a-z0-9]+){0,2}\b)|(?:o[134](?:-mini|-pro)?\b)|(?:orchestrator(?:\s*\([a-z]+\))?))",
        )
        .unwrap()
    });
    let re_trail = RE_TRAIL_EFFORT.get_or_init(|| {
        Regex::new(r"(?i)^(?:\s*·\s*|\s+)(low|medium|med|high|xhigh|max)\b").unwrap()
    });

    let extract_from_line = |line: &str| -> Option<(String, usize)> {
        let m = re.find(line)?;
        let raw = m.as_str().trim();
        if raw.is_empty() {
            return None;
        }
        let mut total_len = raw.len();
        if !model_has_effort(raw) {
            if let Some(cap) = re_trail.captures(&line[m.end()..]) {
                let eff_lower = cap[1].to_ascii_lowercase();
                total_len += cap[0].len();
                let formatted = if raw.contains(' ') {
                    format!("{raw} ({})", format_effort_cap(&eff_lower))
                } else {
                    format!("{raw}-{eff_lower}")
                };
                return Some((formatted, total_len));
            }
        }
        Some((raw.to_string(), total_len))
    };

    let tail: Vec<&str> = screen
        .lines()
        .rev()
        .filter(|l| !l.trim().is_empty())
        .take(12)
        .collect();

    let mut footer_match: Option<String> = None;
    let mut cmd_match: Option<String> = None;

    for (idx, &line) in tail.iter().enumerate() {
        let lower = line.to_ascii_lowercase();
        if footer_match.is_none() && idx < 4 {
            if let Some((model, mlen)) = extract_from_line(line) {
                if is_footer_status_line(line, &lower, mlen) {
                    footer_match = Some(model);
                }
            }
        }
        if cmd_match.is_none() && is_model_cmd_line(&lower) {
            if let Some((model, _)) = extract_from_line(line) {
                cmd_match = Some(model);
            }
        }
        if footer_match.is_some() && cmd_match.is_some() {
            break;
        }
    }

    match (footer_match, cmd_match) {
        (Some(f), Some(c)) => {
            if same_model_base(&f, &c) && !model_has_effort(&f) && model_has_effort(&c) {
                Some(c)
            } else {
                Some(f)
            }
        }
        (Some(f), None) => Some(f),
        (None, Some(c)) => Some(c),
        (None, None) => None,
    }
}

/// Scrape the signed-in account email (or `"Gemini API key"`) from the Antigravity CLI startup
/// welcome banner at the top of a terminal screen.
///
/// Only inspects the top lines before any prompt input box so emails appearing later in code,
/// git logs, or agent prose are never misread as the active account.
pub fn screen_account_email(screen: &str, agent_id: &str) -> Option<String> {
    if normalize_id(agent_id) != "agy" {
        return None;
    }
    static RE_EMAIL: std::sync::OnceLock<Regex> = std::sync::OnceLock::new();
    let re_email = RE_EMAIL
        .get_or_init(|| Regex::new(r"\b([A-Za-z0-9._%+\-]+@[A-Za-z0-9.\-]+\.[A-Za-z]{2,})\b").unwrap());

    let top: Vec<&str> = screen
        .lines()
        .filter(|l| !l.trim().is_empty())
        .take(15)
        .collect();
    if top.is_empty() {
        return None;
    }
    let mut header_end = top.len();
    for (idx, line) in top.iter().enumerate() {
        let t = line.trim_start();
        if t.starts_with('>') || t.starts_with('❯') || t.starts_with('›') {
            header_end = idx;
            break;
        }
    }
    if header_end == 0 {
        return None;
    }
    let has_banner_ctx = |idx: usize| -> bool {
        let lo = idx.saturating_sub(2);
        let hi = (idx + 2).min(header_end - 1);
        (lo..=hi).any(|i| {
            let l = top[i];
            let lower = l.to_ascii_lowercase();
            lower.contains("antigravity")
                || lower.contains("gemini")
                || lower.contains("google")
                || l.contains('╭')
                || l.contains('│')
                || l.contains('╰')
                || l.contains('┌')
                || l.contains('└')
        })
    };
    for (idx, &line) in top[..header_end].iter().enumerate() {
        if !(idx < 6 || has_banner_ctx(idx)) {
            continue;
        }
        if line.to_ascii_lowercase().contains("gemini api key") {
            return Some("Gemini API key".to_string());
        }
        if let Some(cap) = re_email.captures(line) {
            return Some(cap[1].to_string());
        }
    }
    None
}

/// Identify which agent (manifest index) is running. Original shellax logic:
/// 1) local PTY foreground process name (e.g. "claude", "codex", "grok");
/// 2) first word of the last command the user submitted (works over SSH);
/// 3) an OSC title that names the agent.
pub fn identify(
    manifests: &[Manifest],
    fg_process: Option<&str>,
    last_command: Option<&str>,
    title: &str,
) -> Option<usize> {
    let norm = |s: &str| {
        let base = s.rsplit(['/', '\\']).next().unwrap_or(s).to_ascii_lowercase();
        base.strip_suffix(".exe")
            .or_else(|| base.strip_suffix(".cmd"))
            .or_else(|| base.strip_suffix(".bat"))
            .unwrap_or(&base)
            .to_string()
    };
    let by_name = |name: &str| manifests.iter().position(|m| m.names().any(|n| n == name));
    if let Some(p) = fg_process {
        if let Some(i) = by_name(&norm(p)) {
            return Some(i);
        }
    }
    if let Some(cmd) = last_command {
        let mut words = cmd
            .split_whitespace()
            .skip_while(|w| w.contains('=') || *w == "sudo" || *w == "npx" || *w == "exec");
        if let Some(w) = words.next() {
            if let Some(i) = by_name(&norm(w)) {
                return Some(i);
            }
        }
    }
    let t = title.to_ascii_lowercase();
    if t.starts_with("oc |") || t.starts_with("oc|") {
        if let Some(i) = by_name("opencode") {
            return Some(i);
        }
    }
    manifests.iter().position(|m| {
        m.names().any(|n| {
            t.split(|c: char| !c.is_ascii_alphanumeric() && c != '-')
                .any(|w| w == n)
        })
    })
}

// ------------------------------------------------------------------ [3p] gate compile/match

fn gate_from_rule(r: &ManifestRule) -> ManifestGate {
    ManifestGate {
        all: r.all.clone(),
        any: r.any.clone(),
        not_gate: r.not_gate.clone(),
        contains: r.contains.clone(),
        regex: r.regex.clone(),
        line_regex: r.line_regex.clone(),
    }
}

fn compile_gate(g: &ManifestGate) -> Result<CompiledGate, String> {
    let re = |v: &Vec<String>| {
        v.iter()
            .map(|p| Regex::new(p).map_err(|e| e.to_string()))
            .collect::<Result<Vec<_>, _>>()
    };
    Ok(CompiledGate {
        all: g.all.iter().map(compile_gate).collect::<Result<_, _>>()?,
        any: g.any.iter().map(compile_gate).collect::<Result<_, _>>()?,
        not_gate: g
            .not_gate
            .iter()
            .map(compile_gate)
            .collect::<Result<_, _>>()?,
        contains: g.contains.iter().map(|n| n.to_lowercase()).collect(),
        regex: re(&g.regex)?,
        line_regex: re(&g.line_regex)?,
    })
}

fn gate_matches(g: &CompiledGate, text: &str, lower: &str) -> bool {
    g.contains.iter().all(|n| lower.contains(n.as_str()))
        && g.regex.iter().all(|r| r.is_match(text))
        && g.line_regex
            .iter()
            .all(|r| text.lines().any(|l| r.is_match(l)))
        && g.all.iter().all(|n| gate_matches(n, text, lower))
        && (g.any.is_empty() || g.any.iter().any(|n| gate_matches(n, text, lower)))
        && !g.not_gate.iter().any(|n| gate_matches(n, text, lower))
}

// ------------------------------------------------------------------ [3p] regions

fn region<'a>(input: DetectionInput<'a>, spec: &str) -> &'a str {
    let spec = spec.trim();
    match spec {
        "osc_title" => return input.osc_title,
        "osc_progress" => return input.osc_progress,
        _ => {}
    }
    let c = input.screen;
    match spec {
        "whole_recent" => c,
        "after_last_prompt_marker" => after_last_prompt_marker(c),
        "before_current_prompt_marker" => before_current_prompt_marker(c),
        "whole_recent_without_current_prompt_marker" => {
            if current_codex_prompt_index(&c.lines().collect::<Vec<_>>()).is_some() {
                ""
            } else {
                c
            }
        }
        "current_prompt_block_marker" => current_prompt_block_marker(c).unwrap_or(""),
        "after_current_prompt_block_marker" => after_current_prompt_block_marker(c).unwrap_or(""),
        "prompt_box_body" => prompt_box_body(c).unwrap_or(""),
        "above_prompt_box" => above_prompt_box(c),
        "last_non_empty_above_prompt_box" => last_non_empty_line(above_prompt_box(c)),
        "after_last_horizontal_rule" => after_last_horizontal_rule(c),
        _ => {
            if let Some(n) = region_count(spec, "bottom_lines") {
                return bottom_lines(c, n);
            }
            if let Some(n) = region_count(spec, "bottom_non_empty_lines") {
                return bottom_non_empty_lines(c, n);
            }
            if let Some(n) = region_count(spec, "top_non_empty_lines").filter(|n| *n > 0) {
                return top_non_empty_lines(c, n);
            }
            ""
        }
    }
}

fn region_count(spec: &str, name: &str) -> Option<usize> {
    spec.strip_prefix(name)?
        .strip_prefix('(')?
        .strip_suffix(')')?
        .parse()
        .ok()
}
fn bottom_lines(c: &str, n: usize) -> &str {
    let lines: Vec<&str> = c.lines().collect();
    slice_from_line(c, &lines, lines.len().saturating_sub(n))
}
fn bottom_non_empty_lines(c: &str, n: usize) -> &str {
    let lines: Vec<&str> = c.lines().collect();
    let Some(start) = lines
        .iter()
        .enumerate()
        .rev()
        .filter(|(_, l)| !l.trim().is_empty())
        .take(n)
        .last()
        .map(|(i, _)| i)
    else {
        return "";
    };
    slice_from_line(c, &lines, start)
}
fn top_non_empty_lines(c: &str, n: usize) -> &str {
    let lines: Vec<&str> = c.lines().collect();
    let Some(end) = lines
        .iter()
        .enumerate()
        .filter(|(_, l)| !l.trim().is_empty())
        .take(n)
        .last()
        .map(|(i, _)| i)
    else {
        return "";
    };
    &c[..line_start(c, &lines, end + 1)]
}
fn codex_prompt_line(l: &str) -> bool {
    l == "›" || l.starts_with("› ")
}
fn codex_block_marker_line(l: &str) -> bool {
    l.starts_with('•') || l.starts_with('■') || l.starts_with('✗') || l.starts_with('✓')
}
fn current_codex_prompt_index(lines: &[&str]) -> Option<usize> {
    let i = lines.iter().rposition(|l| codex_prompt_line(l))?;
    if lines[i + 1..].iter().any(|l| codex_block_marker_line(l)) {
        None
    } else {
        Some(i)
    }
}
fn after_last_prompt_marker(c: &str) -> &str {
    let lines: Vec<&str> = c.lines().collect();
    match lines.iter().rposition(|l| codex_prompt_line(l)) {
        Some(i) => slice_from_line(c, &lines, i + 1),
        None => c,
    }
}
fn before_current_prompt_marker(c: &str) -> &str {
    let lines: Vec<&str> = c.lines().collect();
    match current_codex_prompt_index(&lines) {
        Some(i) => &c[..line_start(c, &lines, i)],
        None => c,
    }
}
fn current_prompt_block_marker(c: &str) -> Option<&str> {
    let lines: Vec<&str> = c.lines().collect();
    let p = current_codex_prompt_index(&lines)?;
    lines[..p]
        .iter()
        .rev()
        .find(|l| codex_block_marker_line(l))
        .copied()
}
fn after_current_prompt_block_marker(c: &str) -> Option<&str> {
    let lines: Vec<&str> = c.lines().collect();
    let p = current_codex_prompt_index(&lines)?;
    let b = lines[..p]
        .iter()
        .rposition(|l| codex_block_marker_line(l))?;
    Some(slice_from_line(c, &lines, b))
}
fn is_horizontal_rule(line: &str) -> bool {
    let t = line.trim();
    let n = t.chars().take_while(|&ch| ch == '─').count();
    if n == 0 {
        return false;
    }
    let bytes = t.char_indices().nth(n).map(|(i, _)| i).unwrap_or(t.len());
    t[bytes..].trim_start().is_empty() || n >= 3
}
fn prompt_box_top(lines: &[&str]) -> Option<usize> {
    let mut seen = 0;
    for i in (0..lines.len()).rev() {
        if is_horizontal_rule(lines[i]) {
            seen += 1;
            if seen == 2 {
                return Some(i);
            }
        }
    }
    None
}
fn prompt_box_body(c: &str) -> Option<&str> {
    let lines: Vec<&str> = c.lines().collect();
    let top = prompt_box_top(&lines)?;
    let start = line_start(c, &lines, top + 1);
    let end_i = lines[top + 1..]
        .iter()
        .position(|l| is_horizontal_rule(l))
        .map(|r| top + 1 + r)
        .unwrap_or(lines.len());
    let end = line_start(c, &lines, end_i);
    Some(&c[start.min(c.len())..end.min(c.len())])
}
fn above_prompt_box(c: &str) -> &str {
    let lines: Vec<&str> = c.lines().collect();
    match prompt_box_top(&lines) {
        Some(t) => &c[..line_start(c, &lines, t)],
        None => c,
    }
}
fn after_last_horizontal_rule(c: &str) -> &str {
    let (mut last, mut off) = (0usize, 0usize);
    for l in c.lines() {
        let next = off + l.len() + 1;
        if is_horizontal_rule(l) {
            last = next.min(c.len());
        }
        off = next;
    }
    &c[last..]
}
fn last_non_empty_line(c: &str) -> &str {
    c.lines().rev().find(|l| !l.trim().is_empty()).unwrap_or("")
}
fn slice_from_line<'a>(c: &'a str, lines: &[&str], i: usize) -> &'a str {
    &c[line_start(c, lines, i).min(c.len())..]
}
fn line_start(c: &str, lines: &[&str], i: usize) -> usize {
    lines[..i.min(lines.len())]
        .iter()
        .map(|l| l.len() + 1)
        .sum::<usize>()
        .min(c.len())
}

/// One conversation shown in Claude's `agents` screen.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ListedSession {
    pub title: String,
    pub status: String,
    pub ago: String,
    pub needs: bool,
}

/// Claude's agents overview: sessions grouped later by `cwd`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AgentsBoard {
    pub cwd: Option<String>,
    pub sessions: Vec<ListedSession>,
    pub state: AgentState,
}

/// Parse the Claude Code agents overview. None when this screen is a normal shell or chat.
pub fn parse_claude_agents(screen: &str) -> Option<AgentsBoard> {
    if !is_agents_overview(screen) {
        return None;
    }
    let mut section = Section::Other;
    let mut sessions = Vec::new();
    for line in screen.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        if eq_heading(trimmed, "needs input") {
            section = Section::Needs;
            continue;
        }
        if eq_heading(trimmed, "working") {
            section = Section::Working;
            continue;
        }
        if eq_heading(trimmed, "completed") {
            section = Section::Done;
            continue;
        }
        if let Some((title, status, ago)) = session_line(trimmed) {
            sessions.push(ListedSession {
                title,
                status,
                ago,
                needs: section == Section::Needs,
            });
        }
    }
    Some(AgentsBoard {
        cwd: directory_in(screen),
        sessions,
        state: rollup_state(screen),
    })
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Section {
    Other,
    Needs,
    Working,
    Done,
}

fn is_agents_overview(screen: &str) -> bool {
    if screen.to_lowercase().contains("awaiting input") {
        return true;
    }
    screen.lines().any(|line| {
        let line = line.trim();
        eq_heading(line, "needs input")
            || eq_heading(line, "working")
            || eq_heading(line, "completed")
    })
}

fn eq_heading(line: &str, heading: &str) -> bool {
    line.trim_matches(|c: char| c == '*' || c == '#' || c.is_whitespace())
        .eq_ignore_ascii_case(heading)
}

fn session_line(line: &str) -> Option<(String, String, String)> {
    let rest = strip_bullet(line)?.trim();
    if rest.len() < 2 || rest.to_lowercase().starts_with("sessions ") {
        return None;
    }
    let (title, status) = split_columns(rest);
    let (title, ago) = split_ago(&title);
    let (status, ago) = if ago.is_empty() {
        split_ago(&status)
    } else {
        (status, ago)
    };
    if title.is_empty() {
        return None;
    }
    Some((title, status, ago))
}

fn split_columns(text: &str) -> (String, String) {
    let mut parts = text.split("  ").filter(|p| !p.trim().is_empty());
    let title = parts.next().unwrap_or("").trim().to_string();
    let status = parts.map(str::trim).collect::<Vec<_>>().join(" ");
    if title.is_empty() {
        (text.trim().to_string(), String::new())
    } else {
        (title, status)
    }
}

fn strip_bullet(line: &str) -> Option<&str> {
    let mut chars = line.chars();
    let first = chars.next()?;
    if is_marker(first) {
        Some(chars.as_str())
    } else {
        None
    }
}

/// Claude's agents list marks each conversation with a star (`*` or `✻`), not the window title.
fn is_marker(c: char) -> bool {
    matches!(
        c,
        '*' | '＊' | '﹡' | '∗' | '✱' | '•' | '·' | '●' | '◦' | '∙' | '⋅' | '▸' | '▶' | '►'
            | '▹' | '‣' | '⁃'
    ) || ('\u{2731}'..='\u{274B}').contains(&c)
}

fn is_ago(token: &str) -> bool {
    let bytes = token.as_bytes();
    if bytes.len() < 2 {
        return false;
    }
    let unit = bytes[bytes.len() - 1];
    matches!(unit, b's' | b'm' | b'h' | b'd' | b'S' | b'M' | b'H' | b'D')
        && bytes[..bytes.len() - 1].iter().all(|c| c.is_ascii_digit())
}

fn split_ago(text: &str) -> (String, String) {
    let trimmed = text.trim();
    if is_ago(trimmed) {
        return (String::new(), trimmed.to_string());
    }
    let bytes = text.as_bytes();
    let mut i = bytes.len();
    while i > 0 && bytes[i - 1].is_ascii_whitespace() {
        i -= 1;
    }
    let end = i;
    while i > 0 && bytes[i - 1].is_ascii_alphanumeric() {
        i -= 1;
    }
    if i < end && i > 0 && bytes[i - 1].is_ascii_whitespace() {
        let token = &text[i..end];
        let unit = token.as_bytes()[token.len() - 1];
        if matches!(unit, b's' | b'm' | b'h' | b'd' | b'S' | b'M' | b'H' | b'D')
            && token[..token.len() - 1]
                .chars()
                .all(|c| c.is_ascii_digit())
        {
            let title = text[..i].trim().to_string();
            if !title.is_empty() {
                return (title, token.to_string());
            }
        }
    }
    (text.trim().to_string(), String::new())
}

fn directory_in(screen: &str) -> Option<String> {
    for line in screen.lines().take(12) {
        if let Some(path) = windows_path(line).or_else(|| unix_path(line)) {
            return Some(path);
        }
        if line.to_lowercase().contains("awaiting input") {
            break;
        }
    }
    None
}

fn windows_path(line: &str) -> Option<String> {
    let b = line.as_bytes();
    let mut i = 0;
    while i + 2 < b.len() {
        if b[i].is_ascii_alphabetic() && b[i + 1] == b':' && (b[i + 2] == b'\\' || b[i + 2] == b'/')
        {
            let rest = &line[i..];
            let end = rest
                .find(|c: char| c.is_whitespace() || c == '·')
                .unwrap_or(rest.len());
            return Some(rest[..end].trim_end_matches(['\\', '/']).to_string());
        }
        i += 1;
    }
    None
}

fn unix_path(line: &str) -> Option<String> {
    let start = line.find(" /")?;
    let rest = line[start + 1..].trim_start();
    if !rest.starts_with('/') {
        return None;
    }
    let end = rest
        .find(|c: char| c.is_whitespace() || c == '·')
        .unwrap_or(rest.len());
    let path = rest[..end].trim_end_matches('/');
    (path.len() > 1).then(|| path.to_string())
}

fn rollup_state(screen: &str) -> AgentState {
    let lower = screen.to_lowercase();
    let awaiting = number_before(&lower, "awaiting input").unwrap_or(0);
    let working = number_before(&lower, "working").unwrap_or(0);
    if awaiting > 0 {
        AgentState::Blocked
    } else if working > 0 {
        AgentState::Working
    } else {
        AgentState::Idle
    }
}

/// Shell command that opens one Claude background session by its list name.
pub fn attach_command(title: &str, powershell: bool) -> Option<String> {
    let title = title.trim();
    if title.is_empty() || title.chars().any(|c| c.is_control()) {
        return None;
    }
    let quoted = if powershell {
        format!("'{}'", title.replace('\'', "''"))
    } else {
        format!("'{}'", title.replace('\'', "'\\''"))
    };
    Some(format!("claude attach {quoted}"))
}

/// Context already used by a Claude session, such as `5%`. Read from Claude's local
/// session record. None when this name has no record in `cwd`.
pub fn claude_context_label(name: &str, cwd: &str) -> Option<String> {
    use std::sync::Mutex;
    use std::time::{Duration, Instant};
    struct Slot {
        at: Instant,
        map: std::collections::HashMap<String, String>,
    }
    static CACHE: Mutex<Option<Slot>> = Mutex::new(None);
    let mut guard = CACHE.lock().ok()?;
    let fresh = guard
        .as_ref()
        .is_some_and(|s| s.at.elapsed() < Duration::from_secs(2));
    if !fresh {
        let map = load_context_map();
        *guard = Some(Slot {
            at: Instant::now(),
            map,
        });
    }
    let map = &guard.as_ref()?.map;
    let key = context_key(name, cwd);
    if let Some(label) = map.get(&key) {
        return Some(label.clone());
    }
    if cwd.trim().is_empty() {
        let prefix = format!("{}\n", name.trim());
        let mut hits = map.iter().filter(|(k, _)| k.starts_with(&prefix));
        let first = hits.next()?;
        if hits.next().is_none() {
            return Some(first.1.clone());
        }
    }
    None
}

fn context_key(name: &str, cwd: &str) -> String {
    format!("{}\n{}", name.trim(), norm_path(cwd))
}

fn norm_path(path: &str) -> String {
    let path = path.replace('\\', "/").trim_end_matches('/').to_string();
    if cfg!(windows) {
        path.to_lowercase()
    } else {
        path
    }
}

fn jobs_dir() -> Option<std::path::PathBuf> {
    if let Some(dir) = std::env::var_os("CLAUDE_CONFIG_DIR") {
        return Some(std::path::PathBuf::from(dir).join("jobs"));
    }
    let home = std::env::var_os("HOME").or_else(|| std::env::var_os("USERPROFILE"))?;
    Some(std::path::PathBuf::from(home).join(".claude").join("jobs"))
}

fn load_context_map() -> std::collections::HashMap<String, String> {
    let Some(dir) = jobs_dir() else {
        return std::collections::HashMap::new();
    };
    context_from_jobs(&dir)
}

fn context_from_jobs(jobs: &std::path::Path) -> std::collections::HashMap<String, String> {
    let mut map = std::collections::HashMap::new();
    let Ok(rd) = std::fs::read_dir(jobs) else {
        return map;
    };
    for ent in rd.flatten() {
        let text = std::fs::read_to_string(ent.path().join("state.json")).ok();
        let Some(text) = text else { continue };
        let Ok(v) = serde_json::from_str::<serde_json::Value>(&text) else {
            continue;
        };
        let name = v.get("name").and_then(|x| x.as_str()).unwrap_or("").trim();
        if name.is_empty() {
            continue;
        }
        let cwd = v.get("cwd").and_then(|x| x.as_str()).unwrap_or("");
        let Some(transcript) = v.get("linkScanPath").and_then(|x| x.as_str()) else {
            continue;
        };
        let Some(used) = last_context_used(std::path::Path::new(transcript)) else {
            continue;
        };
        if used == 0 {
            continue;
        }
        let window = context_window(&text).max(1);
        let pct = (used.saturating_mul(100) / window).min(100);
        let label = if pct == 0 {
            "<1%".to_string()
        } else {
            format!("{pct}%")
        };
        map.insert(context_key(name, cwd), label);
    }
    map
}

/// One Claude conversation stored on this machine.
#[derive(Clone, Debug)]
pub struct ClaudeRecord {
    pub name: String,
    pub cwd: String,
    pub status: String,
    pub working: bool,
    pub needs: bool,
    pub used: u64,
    pub window: u64,
    updated: String,
}

/// Conversations whose directory is `cwd`. Empty when this folder has no session records.
pub fn claude_records_for(cwd: &str) -> Vec<ClaudeRecord> {
    if cwd.trim().is_empty() {
        return Vec::new();
    }
    let want = norm_path(cwd);
    let mut rows: Vec<_> = cached_records()
        .into_iter()
        .filter(|r| norm_path(&r.cwd) == want)
        .collect();
    rows.sort_by(|a, b| b.updated.cmp(&a.updated).then_with(|| a.name.cmp(&b.name)));
    rows
}

/// `53338` → `53k`, `1000000` → `1M`.
pub fn format_tokens(n: u64) -> String {
    if n >= 1_000_000 {
        let v = n as f64 / 1_000_000.0;
        if (v - v.round()).abs() < 0.05 {
            format!("{}M", v.round() as u64)
        } else {
            format!("{v:.1}M")
        }
    } else if n >= 1_000 {
        format!("{}k", ((n as f64) / 1_000.0).round() as u64)
    } else {
        n.to_string()
    }
}

/// One-decimal uppercase token count for detailed context breakdown popovers (`2.0K`, `337.6K`, `1.0M`).
pub fn format_tokens_precise(n: u64) -> String {
    if n >= 1_000_000 {
        let v = n as f64 / 1_000_000.0;
        if (v - v.round()).abs() < 0.005 {
            format!("{}M", v.round() as u64)
        } else {
            let s = format!("{v:.2}");
            let s = s.trim_end_matches('0').trim_end_matches('.');
            format!("{s}M")
        }
    } else if n >= 1_000 {
        format!("{:.1}K", n as f64 / 1_000.0)
    } else {
        n.to_string()
    }
}

fn cached_records() -> Vec<ClaudeRecord> {
    use std::sync::Mutex;
    use std::time::{Duration, Instant};
    struct Slot {
        at: Instant,
        rows: Vec<ClaudeRecord>,
    }
    static CACHE: Mutex<Option<Slot>> = Mutex::new(None);
    let Ok(mut guard) = CACHE.lock() else {
        return Vec::new();
    };
    let fresh = guard
        .as_ref()
        .is_some_and(|s| s.at.elapsed() < Duration::from_secs(2));
    if !fresh {
        let rows = jobs_dir().map(|d| records_from_jobs(&d)).unwrap_or_default();
        *guard = Some(Slot {
            at: Instant::now(),
            rows,
        });
    }
    guard.as_ref().map(|s| s.rows.clone()).unwrap_or_default()
}

fn records_from_jobs(jobs: &std::path::Path) -> Vec<ClaudeRecord> {
    let mut rows = Vec::new();
    let Ok(rd) = std::fs::read_dir(jobs) else {
        return rows;
    };
    for ent in rd.flatten() {
        let Ok(text) = std::fs::read_to_string(ent.path().join("state.json")) else {
            continue;
        };
        let Ok(v) = serde_json::from_str::<serde_json::Value>(&text) else {
            continue;
        };
        let name = v.get("name").and_then(|x| x.as_str()).unwrap_or("").trim();
        if name.is_empty() {
            continue;
        }
        let cwd = v.get("cwd").and_then(|x| x.as_str()).unwrap_or("").to_string();
        let status = v
            .get("detail")
            .and_then(|x| x.as_str())
            .unwrap_or("")
            .trim()
            .to_string();
        let tempo = v.get("tempo").and_then(|x| x.as_str()).unwrap_or("");
        let state = v.get("state").and_then(|x| x.as_str()).unwrap_or("");
        let tasks = v
            .pointer("/inFlight/tasks")
            .and_then(|x| x.as_u64())
            .unwrap_or(0);
        let working = tasks > 0
            || tempo == "working"
            || tempo == "active"
            || state == "working";
        let needs = tempo == "blocked" || state == "blocked";
        let (used, window) = v
            .get("linkScanPath")
            .and_then(|x| x.as_str())
            .and_then(|p| last_context_used(std::path::Path::new(p)))
            .filter(|n| *n > 0)
            .map(|used| (used, context_window(&text).max(1)))
            .unwrap_or((0, 0));
        let updated = v
            .get("updatedAt")
            .and_then(|x| x.as_str())
            .unwrap_or("")
            .to_string();
        rows.push(ClaudeRecord {
            name: name.to_string(),
            cwd,
            status,
            working,
            needs,
            used,
            window,
            updated,
        });
    }
    rows
}

/// Context window in tokens. Model ids look like `deepseek-flash[1M]` or
/// `claude-sonnet[200k]`. The largest explicit tag/field wins, so a later mention
/// of a smaller tag does not shrink a 1M model. With no explicit tag or window
/// field, the unified default fallback is 1M.
fn context_window(text: &str) -> u64 {
    let lower = text.to_ascii_lowercase();
    let bytes = lower.as_bytes();
    let mut window = 0u64;
    let mut i = 0;
    while i + 3 < bytes.len() {
        if bytes[i] == b'[' {
            let start = i + 1;
            let mut j = start;
            while j < bytes.len() && bytes[j].is_ascii_digit() {
                j += 1;
            }
            if j > start
                && j + 1 < bytes.len()
                && matches!(bytes[j], b'm' | b'k')
                && bytes[j + 1] == b']'
            {
                if let Some(n) = parse_u64(&bytes[start..j]) {
                    let size = if bytes[j] == b'm' {
                        n.saturating_mul(1_000_000)
                    } else {
                        n.saturating_mul(1_000)
                    };
                    if size >= 8_000 {
                        window = window.max(size);
                    }
                }
            }
        }
        i += 1;
    }
    for key in [
        b"\"context_window\"".as_slice(),
        b"\"contextwindow\"".as_slice(),
        b"\"context_length\"".as_slice(),
    ] {
        if let Some(n) = number_after_bytes(bytes, key) {
            if n >= 8_000 {
                window = window.max(n);
            }
        }
    }
    if window > 0 { window } else { 1_000_000 }
}

fn last_context_used(path: &std::path::Path) -> Option<u64> {
    use std::io::{Read, Seek, SeekFrom};
    let mut file = std::fs::File::open(path).ok()?;
    let len = file.metadata().ok()?.len();
    if len == 0 {
        return None;
    }
    let take = len.min(512 * 1024);
    file.seek(SeekFrom::Start(len - take)).ok()?;
    let mut buf = Vec::new();
    file.read_to_end(&mut buf).ok()?;
    // Scan bytes, not a String. The usage object sits next to Chinese text, and
    // a fixed look-back (`at - 240`) often lands in the middle of a character.
    // Slicing a String there aborts the process while the sidebar paints the ring.
    let mut last = None;
    let key = b"\"input_tokens\"";
    let mut from = 0;
    while let Some(rel) = find_bytes(&buf[from..], key) {
        let at = from + rel;
        let start = at.saturating_sub(480);
        let end = (at + 720).min(buf.len());
        let rest = &buf[start..end];
        if let Some(input) = number_after_bytes(rest, key) {
            let read = number_after_bytes(rest, b"\"cache_read_input_tokens\"").unwrap_or(0);
            let create = number_after_bytes(rest, b"\"cache_creation_input_tokens\"").unwrap_or(0);
            last = Some(input.saturating_add(read).saturating_add(create));
        }
        from = at + key.len();
    }
    last
}

fn find_bytes(hay: &[u8], needle: &[u8]) -> Option<usize> {
    hay.windows(needle.len()).position(|w| w == needle)
}

fn number_after_bytes(text: &[u8], key: &[u8]) -> Option<u64> {
    let at = find_bytes(text, key)?;
    let mut i = at + key.len();
    while i < text.len() && matches!(text[i], b':' | b' ' | b'"') {
        i += 1;
    }
    let start = i;
    while i < text.len() && text[i].is_ascii_digit() {
        i += 1;
    }
    parse_u64(&text[start..i])
}

fn parse_u64(digits: &[u8]) -> Option<u64> {
    if digits.is_empty() {
        return None;
    }
    std::str::from_utf8(digits).ok()?.parse().ok()
}

fn number_before(text: &str, marker: &str) -> Option<u32> {
    let at = text.find(marker)?;
    let head = text[..at].trim_end();
    let digits: String = head
        .chars()
        .rev()
        .take_while(|c| c.is_ascii_digit())
        .collect::<String>()
        .chars()
        .rev()
        .collect();
    digits.parse().ok()
}

#[cfg(test)]
mod tests {
    use super::*;
    fn inp<'a>(screen: &'a str, title: &'a str) -> DetectionInput<'a> {
        DetectionInput {
            screen,
            osc_title: title,
            osc_progress: "",
        }
    }

    #[test]
    fn claude_agents_screen_lists_sessions_by_directory() {
        let screen = "\
Claude Code v2.1.314
New sessions: deepseek-flash[1m] · high effort · D:\\Workspace\\qkchi\\air2
0 awaiting input · 0 working · 1 completed

Needs input
Sessions that have a question or need your decision land here

Working
Sessions Claude is actively working on

Completed
Finished sessions wait here for you to review
* greeting response 已回复问候，等待用户提出具体任务。          1s
";
        let board = parse_claude_agents(screen).unwrap();
        assert_eq!(board.cwd.as_deref(), Some(r"D:\Workspace\qkchi\air2"));
        assert_eq!(board.state, AgentState::Idle);
        assert_eq!(board.sessions.len(), 1);
        assert!(board.sessions[0].title.contains("greeting response"));
        assert_eq!(board.sessions[0].ago, "1s");
        assert!(!board.sessions[0].needs);
        let two = "\
Completed
* 回复 好的老板          待命中，等待下一步指令
* greeting response     已回复问候，等待用户提出具体任务。
";
        let board = parse_claude_agents(two).unwrap();
        assert_eq!(board.sessions.len(), 2);
        assert_eq!(board.sessions[0].title, "回复 好的老板");
        assert!(board.sessions[0].status.contains("待命中"));
        assert_eq!(board.sessions[1].title, "greeting response");
        assert!(board.sessions[1].status.contains("已回复问候"));
        assert!(parse_claude_agents("user@host:~$ ").is_none());
        let live = "\
 ▐▛███▛█   Claude Code v2.1.318
▝▜██████▀  New sessions: deepseek-flash[1m] · high effort · D:\\Workspace\\qkchi\\air2
 ▝▝   ▝▝   0 awaiting input · 0 working · 2 completed

Completed
✻ standby acknowledgment  待命中，等待下一步指令                                                             2s
✻ greeting response       已回复问候，等待用户提出具体任务。                                                 1s

❯ describe a task for a new session
  enter to open · space to reply
";
        let board = parse_claude_agents(live).unwrap();
        assert_eq!(board.cwd.as_deref(), Some(r"D:\Workspace\qkchi\air2"));
        assert_eq!(board.sessions.len(), 2);
        assert_eq!(board.sessions[0].title, "standby acknowledgment");
        assert!(board.sessions[0].status.contains("待命中"));
        assert_eq!(board.sessions[0].ago, "2s");
        assert_eq!(board.sessions[1].title, "greeting response");
        assert!(board.sessions[1].status.contains("已回复问候"));
        assert_eq!(board.sessions[1].ago, "1s");
        assert!(board.sessions.iter().all(|s| !s.title.contains("claude agents")));
        assert!(board.sessions.iter().all(|s| !s.title.contains("describe a task")));
    }

    #[test]
    fn bundled_manifests_compile() {
        let m = bundled();
        assert_eq!(m.len(), 24);
        assert_eq!(
            &m.iter().map(|m| m.id.as_str()).collect::<Vec<_>>()[..3],
            ["claude", "codex", "grok"]
        );
        assert!(m.iter().any(|x| x.id == "goose"));
        assert!(m.iter().any(|x| x.id == "omp"));
        // Reject future engine versions cleanly without panicking.
        let future = "id = \"x\"\nmin_engine_version = 99\n[[rules]]\nid = \"r\"\nstate = \"idle\"\ncontains = [\"ok\"]\n";
        assert!(Manifest::parse(future).is_err());
    }
    #[test]
    fn identify_by_process_command_and_title() {
        let m = bundled();
        assert_eq!(identify(&m, Some("claude"), None, ""), Some(0));
        assert_eq!(
            identify(&m, Some("bash"), Some("FOO=1 codex --full-auto"), ""),
            Some(1)
        );
        assert_eq!(
            identify(&m, None, Some("ls -la"), "⠋ Thinking - grok"),
            Some(2)
        );
        assert_eq!(
            identify(&m, Some("bash"), Some("vim a.txt"), "user@host: ~"),
            None
        );
    }
    #[test]
    fn grok_states_from_title() {
        let m = bundled();
        let g = &m[2];
        assert_eq!(
            g.detect(inp("", "⠙ Reading files - grok")).state,
            AgentState::Working
        );
        assert_eq!(g.detect(inp("", "grok")).state, AgentState::Idle);
        assert_eq!(
            g.detect(inp("", "⚠ Action Required - grok")).state,
            AgentState::Blocked
        );
    }
    #[test]
    fn claude_states_from_screen() {
        let m = bundled();
        let c = &m[0];
        assert_eq!(c.detect(inp("", "⠂ Fix tests")).state, AgentState::Working);
        let blocked = "Bash command\n  rm -rf build\nDo you want to proceed?\n❯ 1. Yes\n  2. No\n";
        assert_eq!(c.detect(inp(blocked, "")).state, AgentState::Blocked);
        assert_eq!(c.detect(inp("", "✳ Claude Code")).state, AgentState::Idle);
        let working_dots = "────────────────────────────────\n✻ Fulling.. (28s · ↓ 2.5k tokens · thinking with high effort)\n  Tip: Hit shift+tab\n────────────────────────────────\n❯ \n";
        assert_eq!(c.detect(inp(working_dots, "")).state, AgentState::Working);
        let single_rule_idle = "────────────────────────────────\n❯ \n";
        assert_eq!(c.detect(inp(single_rule_idle, "")).state, AgentState::Idle);
        let (cmd, sid) = prepare_fresh_launch("claude", "claude");
        let sid = sid.expect("claude fresh launch generates uuid");
        assert_eq!(sid.len(), 36);
        assert_eq!(cmd, format!("claude --session-id {sid}"));
        assert_eq!(
            prepare_fresh_launch("claude", "claude --resume abc"),
            ("claude --resume abc".into(), None)
        );
        assert_eq!(
            prepare_fresh_launch("agy", "agy"),
            ("agy".into(), None)
        );
    }

    #[test]
    fn attach_quotes_the_session_name() {
        assert_eq!(
            attach_command("standby acknowledgment", true).as_deref(),
            Some("claude attach 'standby acknowledgment'")
        );
        assert_eq!(
            attach_command("it's mine", false).as_deref(),
            Some("claude attach 'it'\\''s mine'")
        );
        assert!(attach_command("a\nb", true).is_none());
    }

    #[test]
    fn context_percent_comes_from_the_session_record() {
        let dir = std::env::temp_dir().join(format!("shellax-ctx-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let job = dir.join("jobs").join("abc");
        std::fs::create_dir_all(&job).unwrap();
        let transcript = dir.join("session.jsonl");
        std::fs::write(
            &transcript,
            "{\"message\":{\"usage\":{\"input_tokens\":40000,\"cache_read_input_tokens\":10000,\"cache_creation_input_tokens\":0}}}\n",
        )
        .unwrap();
        let state = format!(
            "{{\"name\":\"greeting response\",\"cwd\":\"D:\\\\Workspace\\\\qkchi\\\\air2\",\"model\":\"deepseek-flash[1M]\",\"linkScanPath\":{}}}",
            serde_json::to_string(&transcript).unwrap()
        );
        std::fs::write(job.join("state.json"), state).unwrap();
        let map = context_from_jobs(&dir.join("jobs"));
        let key = context_key("greeting response", r"D:\Workspace\qkchi\air2");
        assert_eq!(map.get(&key).map(String::as_str), Some("5%"));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn one_meg_window_survives_a_later_200k_tag_and_cjk_usage() {
        let dir = std::env::temp_dir().join(format!(
            "shellax-ctx-big-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        let job = dir.join("abc");
        std::fs::create_dir_all(&job).unwrap();
        let transcript = dir.join("session.jsonl");
        let mut body = "中".repeat(80);
        body.push_str(
            r#"{"usage":{"input_tokens":180000,"cache_creation_input_tokens":20000,"cache_read_input_tokens":850000}}"#,
        );
        body.push('\n');
        std::fs::write(&transcript, body).unwrap();
        let state = format!(
            "{{\"name\":\"long chat\",\"cwd\":\"D:\\\\work\",\"model\":\"deepseek-flash[1M]\",\"note\":\"fallback [200k]\",\"linkScanPath\":{}}}",
            serde_json::to_string(&transcript).unwrap()
        );
        std::fs::write(job.join("state.json"), &state).unwrap();
        assert_eq!(context_window(&state), 1_000_000);
        assert_eq!(context_window(r#"{"name":"plain","model":"claude-sonnet"}"#), 1_000_000);
        assert_eq!(context_window(r#"{"name":"explicit","model":"claude-sonnet[200k]"}"#), 200_000);
        assert_eq!(last_context_used(&transcript), Some(1_050_000));
        let rows = records_from_jobs(&dir);
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].used, 1_050_000);
        assert_eq!(rows[0].window, 1_000_000);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn records_stay_listed_for_the_directory() {
        let dir = std::env::temp_dir().join(format!("shellax-recs-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let job = dir.join("abc");
        std::fs::create_dir_all(&job).unwrap();
        std::fs::write(
            job.join("state.json"),
            r#"{"name":"greeting response","cwd":"D:\\Workspace\\qkchi\\air2","detail":"已回复问候","tempo":"working","state":"working","updatedAt":"2026-11-05T08:00:00Z","inFlight":{"tasks":1}}"#,
        )
        .unwrap();
        let rows = records_from_jobs(&dir);
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].name, "greeting response");
        assert!(rows[0].working);
        assert_eq!(rows[0].status, "已回复问候");
        assert_eq!(format_tokens(53_338), "53k");
        assert_eq!(format_tokens(1_000_000), "1M");
        assert_eq!(format_tokens_precise(2_000), "2.0K");
        assert_eq!(format_tokens_precise(337_600), "337.6K");
        assert_eq!(format_tokens_precise(1_000_000), "1M");
        assert_eq!(format_tokens_precise(1_500_000), "1.5M");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn antigravity_states_and_context_usage_formats() {
        let m = bundled();
        let agy = m.iter().find(|x| x.id == "agy").expect("agy manifest");
        assert_eq!(display_name("agy"), "Antigravity");
        assert_eq!(agy.detect(inp("─────────────\nesc to cancel\n", "")).state, AgentState::Working);
        assert_eq!(agy.detect(inp("─────────────\n> \n─────────────\n? for shortcuts\n", "")).state, AgentState::Idle);
        assert_eq!(agy.detect(inp("─────────────\n> \n", "")).state, AgentState::Idle);

        // "context left" / "remaining" is inverted into USED percentage.
        assert_eq!(context_usage("context left 40%").as_deref(), Some("60%"));
        assert_eq!(
            context_usage("95% context left · ? for shortcuts").as_deref(),
            Some("5%")
        );
        assert_eq!(
            context_usage("Context left until auto-compact: 15%").as_deref(),
            Some("85%")
        );
        // Per-turn thinking / streaming token counters must NOT be mistaken for context usage.
        assert_eq!(context_usage("Thought for 40s, 6.2k tokens\n你好"), None);
        assert_eq!(
            context_usage("✻ Fulling.. (28s · ↓ 2.5k tokens · thinking)\n❯ "),
            None
        );
        // Explicit `used / window` ratio takes precedence and formats detailed bar label.
        assert_eq!(
            context_usage_info("tokens: 12.4k / 200k"),
            Some((Some(0.062), "6%".into()))
        );
        let ratio = screen_context_usage("701k/1m tokens (70%)").expect("ratio");
        assert_eq!(ratio.short_label, "70%");
        assert_eq!(ratio.bar_label, "70% · 701k/1M");
        assert_eq!(ratio.used_tokens, Some(701_000));
        assert_eq!(ratio.window_tokens, Some(1_000_000));
        // `/context` breakdown rows must be ignored in favor of the total line (or None if scrolled out).
        let breakdown = "701k/1m tokens (70%)\n⛁ System prompt: 3.4k tokens (0.3%)\n⛁ Autocompact buffer: 33k tokens (3.3%)\n⛁ Free space: 266k (26.6%)";
        assert_eq!(context_usage(breakdown).as_deref(), Some("70%"));
        // Stale context mentions scrolled more than 8 non-empty lines above the footer are ignored.
        let mut scrolled = String::from("context: 88%\n");
        for i in 0..10 {
            scrolled.push_str(&format!("normal output line {i}\n"));
        }
        assert_eq!(context_usage(&scrolled), None);
        // Explicit `ctx` token readout without ratio defaults to a 1M window.
        let ctx_tok = screen_context_usage("ctx: 45k tokens").expect("ctx tok");
        assert_eq!(ctx_tok.short_label, "45k");
        assert_eq!(ctx_tok.bar_label, "45k tok");
        assert_eq!(ctx_tok.window_tokens, Some(1_000_000));
    }

    #[test]
    fn screen_model_and_quota_scraping() {
        assert_eq!(
            screen_model_name("Gemini 4 Neon (High) · ? for shortcuts").as_deref(),
            Some("Gemini 4 Neon (High)")
        );
        assert_eq!(
            screen_model_name("claude-opus-5-5-high · 42% context").as_deref(),
            Some("claude-opus-5-5-high")
        );
        assert_eq!(
            screen_model_name("gpt-5.3-codex · 20% context left").as_deref(),
            Some("gpt-5.3-codex")
        );
        assert_eq!(
            screen_model_name("accept-edits · Gemini 4 Hydrogen · high").as_deref(),
            Some("Gemini 4 Hydrogen (High)")
        );
        assert_eq!(
            screen_model_name("gpt-5.3-codex high · 80% left").as_deref(),
            Some("gpt-5.3-codex-high")
        );
        // Narrow footer (`· hi`) paired with `/model` output restores full `(High)` label.
        let agy_narrow = "> /model\n  └ Model already set to Gemini 4 Hydrogen (High)\n───\n> 继续复验\n  Generating...\n───\nesc to cancel        accept-edits · Gemini 4 Hydrogen · hi\n";
        assert_eq!(
            screen_model_name(agy_narrow).as_deref(),
            Some("Gemini 4 Hydrogen (High)")
        );
        // `/model` confirmation is picked up even when footer has no model (e.g. Claude default).
        let claude_cmd = "Set model to sonnet (claude-sonnet-4-6)\n───\n❯ \n───\n? for shortcuts\n";
        assert_eq!(
            screen_model_name(claude_cmd).as_deref(),
            Some("claude-sonnet-4-6")
        );
        // Ordinary prose mentioning another model must not hijack the model pill.
        let prose_only = "You could also compare gpt-4o or claude-opus-4-5.\n───\n❯ \n───\n? for shortcuts\n";
        assert_eq!(screen_model_name(prose_only), None);
        assert!(same_model_base("Gemini 4 Hydrogen", "Gemini 4 Hydrogen (High)"));
        assert!(same_model_base("Gemini 4 Hydrogen", "gemini-4-hydrogen-high"));
        assert!(!same_model_base("Gemini 4 Hydrogen", "gemini-4-neon-high"));

        let q1 = screen_quota_usage("Quota: 75% remaining · resets in 2h 10m").expect("q1");
        assert_eq!(q1.label, "quota");
        assert_eq!(q1.used_pct, 25);
        assert_eq!(q1.resets_hint.as_deref(), Some("2h 10m"));

        let q2 = screen_quota_usage("5h usage: 38%").expect("q2");
        assert_eq!(q2.label, "5h");
        assert_eq!(q2.used_pct, 38);

        // Context lines must not be misread as quota.
        assert_eq!(screen_quota_usage("context: 42% · 5h ago"), None);
    }

    #[test]
    fn expand_win_env_vars_expands_known_and_keeps_unknown() {
        let lookup = |k: &str| match k {
            "USERPROFILE" => Some("C:\\Users\\Alice".to_string()),
            "APPDATA" => Some("C:\\Users\\Alice\\AppData\\Roaming".to_string()),
            _ => None,
        };
        assert_eq!(
            expand_win_env_vars("%APPDATA%\\npm;%USERPROFILE%\\.bun\\bin;%UNKNOWN%\\bin", lookup),
            "C:\\Users\\Alice\\AppData\\Roaming\\npm;C:\\Users\\Alice\\.bun\\bin;%UNKNOWN%\\bin"
        );
        assert_eq!(expand_win_env_vars("plain\\path", lookup), "plain\\path");
    }

    #[test]
    fn agy_session_settings_injection_and_banner_account_scraping() {
        let p = std::path::Path::new("/Users/test/.local/share/shellax/agy-session-settings.json");
        assert_eq!(
            inject_agy_session_settings("agy", p),
            "agy --settings /Users/test/.local/share/shellax/agy-session-settings.json"
        );
        assert_eq!(
            inject_agy_session_settings("agy --conversation 1234", p),
            "agy --conversation 1234 --settings /Users/test/.local/share/shellax/agy-session-settings.json"
        );
        assert_eq!(
            inject_agy_session_settings("agy --settings /tmp/custom.json", p),
            "agy --settings /tmp/custom.json"
        );
        assert_eq!(inject_agy_session_settings("agy usage", p), "agy usage");
        assert_eq!(inject_agy_session_settings("claude", p), "claude");

        let with_spaces = std::path::Path::new("/Users/Alice Smith/data/agy.json");
        assert_eq!(
            inject_agy_session_settings("agy", with_spaces),
            "agy --settings '/Users/Alice Smith/data/agy.json'"
        );

        let banner = "╭─── Antigravity CLI ────────────────────╮\n│ alice@example.com · Gemini 4 Neon      │\n╰────────────────────────────────────────╯\n> hello\n";
        assert_eq!(
            screen_account_email(banner, "agy").as_deref(),
            Some("alice@example.com")
        );
        let api_banner = "Antigravity CLI\nGemini API key\n> hi\n";
        assert_eq!(
            screen_account_email(api_banner, "agy").as_deref(),
            Some("Gemini API key")
        );
        // Emails below the prompt box (e.g. git log output) must not be picked up.
        let body_only = "> git log -1\nAuthor: bob@corp.com\n";
        assert_eq!(screen_account_email(body_only, "agy"), None);
        assert_eq!(screen_account_email(banner, "claude"), None);
    }

    #[test]
    fn screen_context_usage_parses_opencode_header_and_sidebar_blocks() {
        let header = "  # 账户额度查询                        58,978 tokens (6%)\n\n  user message\n\n  Ask anything...\n";
        let h = screen_context_usage(header).expect("opencode header");
        assert_eq!(h.short_label, "6%");
        assert_eq!(h.used_tokens, Some(58_978));

        // Tall screen where top header is well above the bottom 8 lines.
        let mut tall = String::from("  # 账户额度查询                        58,978 tokens (6%)\n");
        for i in 0..15 {
            tall.push_str(&format!("  line {i} regular conversation text\n"));
        }
        let ht = screen_context_usage(&tall).expect("opencode tall header");
        assert_eq!(ht.short_label, "6%");
        assert_eq!(ht.used_tokens, Some(58_978));

        let sidebar = concat!(
            "  Welcome to OpenCode             │ Context\n",
            "  Let's inspect src/agent.rs      │ 120,000 tokens\n",
            "                                  │ 12% used\n",
            "                                  │ $0.00 spent\n",
            "  ────────────────────────────────┴──────────────────\n",
            "  Ask anything...\n"
        );
        let s = screen_context_usage(sidebar).expect("opencode sidebar");
        assert_eq!(s.short_label, "12%");
        assert_eq!(s.used_tokens, Some(120_000));
        assert_eq!(s.window_tokens, Some(1_000_000));
    }

    #[test]
    fn opencode_manifest_detects_v2_working_idle_and_blocked_states() {
        let all = bundled();
        let oc = all.iter().find(|m| m.id == "opencode").expect("opencode manifest");
        fn inp(screen: &str) -> DetectionInput<'_> {
            DetectionInput {
                screen,
                osc_title: "OC | 重启当前服务",
                osc_progress: "",
            }
        }

        // Working with animations disabled (`[⋯] esc interrupt`)
        let no_anim_working = concat!(
            "  已调整轻提示圆角...\n",
            "┃ Ask anything… \"Fix a TODO\"\n",
            "┃ Build · Gemini 4 Neon · medium\n",
            "╹▀▀▀▀▀▀▀▀▀▀▀▀▀▀▀▀▀▀▀▀▀▀▀▀▀▀▀▀▀▀▀▀▀▀▀▀▀▀\n",
            " [⋯] esc interrupt\n",
        );
        assert_eq!(oc.detect(inp(no_anim_working)).state, AgentState::Working);

        // Working with Esc armed (`esc again to interrupt`)
        let armed_working = concat!(
            "┃ Build · Gemini 4 Neon\n",
            "╹▀▀▀▀▀▀▀▀▀▀▀▀▀▀▀▀▀▀▀▀▀▀▀\n",
            " [⋯] esc again to interrupt\n",
        );
        assert_eq!(oc.detect(inp(armed_working)).state, AgentState::Working);

        // Working with animated block progress bar (even if `esc interrupt` is truncated)
        let block_working = concat!(
            "┃ Build · Gemini 4 Neon\n",
            "╹▀▀▀▀▀▀▀▀▀▀▀▀▀▀▀▀▀▀▀▀▀▀▀\n",
            " ■■■■⬝⬝⬝⬝ esc int…\n",
        );
        assert_eq!(oc.detect(inp(block_working)).state, AgentState::Working);

        // Idle after turn finishes, even if earlier scrollback mentioned `esc interrupt` or `■■■■`
        let idle_after_turn = concat!(
            "  We fixed esc interrupt and ■■■■ detection.\n",
            "  Line 2\n",
            "  Line 3\n",
            "  Line 4\n",
            "  Line 5\n",
            "  Line 6\n",
            "┃ Ask anything… \"Fix a TODO\"\n",
            "┃ Build · Gemini 4 Neon · medium\n",
            "╹▀▀▀▀▀▀▀▀▀▀▀▀▀▀▀▀▀▀▀▀▀▀▀▀▀▀▀▀▀▀▀▀▀▀▀▀▀▀\n",
            "~/workspace/DXAiFlow:main\n",
        );
        assert_eq!(oc.detect(inp(idle_after_turn)).state, AgentState::Idle);

        // Idle with transparent theme (no `╹▀` border) and draft text
        let idle_transparent = concat!(
            "┃ 请优化这个组件\n",
            "┃ Build · Gemini 4 Neon · medium\n",
            "~/workspace/DXAiFlow:main\n",
        );
        assert_eq!(oc.detect(inp(idle_transparent)).state, AgentState::Idle);

        // Blocked on permission prompt and interactive question form
        assert_eq!(
            oc.detect(inp("△ Permission required\nRun git push?\nenter allow   esc dismiss\n"))
                .state,
            AgentState::Blocked
        );
        assert_eq!(
            oc.detect(inp("Choose mode\n↑↓ select   enter choose   tab next   esc dismiss\n"))
                .state,
            AgentState::Blocked
        );
        assert_eq!(
            oc.detect(inp("Enter value\nenter submit   esc dismiss\n")).state,
            AgentState::Blocked
        );

        // Identify OpenCode from its `OC | <title>` OSC title prefix
        let idx = identify(&all, None, None, "OC | 重启当前服务").expect("identify OC title");
        assert_eq!(all[idx].id, "opencode");
    }

    #[test]
    fn opencode_cli_config_disable_tabs_merges_cleanly() {
        let fresh: serde_json::Value =
            serde_json::from_str(&opencode_cli_config_disable_tabs(None)).unwrap();
        assert_eq!(fresh, serde_json::json!({"tabs": {"mode": "off"}}));

        let merged: serde_json::Value = serde_json::from_str(
            &opencode_cli_config_disable_tabs(Some(
                r#"{"animations":false,"tabs":{"indicators":"numbers"}}"#,
            )),
        )
        .unwrap();
        assert_eq!(
            merged,
            serde_json::json!({"animations": false, "tabs": {"indicators": "numbers", "mode": "off"}})
        );

        let preserved: serde_json::Value = serde_json::from_str(
            &opencode_cli_config_disable_tabs(Some(r#"{"tabs":{"mode":"on"}}"#)),
        )
        .unwrap();
        assert_eq!(preserved, serde_json::json!({"tabs": {"mode": "on"}}));

        let invalid: serde_json::Value =
            serde_json::from_str(&opencode_cli_config_disable_tabs(Some("not-json"))).unwrap();
        assert_eq!(invalid, serde_json::json!({"tabs": {"mode": "off"}}));
    }
}
