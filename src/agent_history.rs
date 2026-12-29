//! Local coding-agent conversation history scanner and incremental index cache.
//!
//! Scans Claude Code (`~/.claude/projects/*/*.jsonl`) and Codex (`~/.codex/sessions/**/*.jsonl`)
//! using bounded head/tail reads (never loading multi-MB transcripts into memory), caches metadata
//! by `(mtime, size)` in `<data_dir>/agent-history.json`, and groups sessions by project.

use std::collections::{HashMap, HashSet};
use std::fs::File;
use std::io::{BufRead, BufReader, ErrorKind, Read, Seek, SeekFrom};
use std::path::{Component, Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};
use serde_json::Value;

const HEAD_BYTES: u64 = 64 * 1024;
const TAIL_BYTES: u64 = 128 * 1024;
const TAIL_EXPAND_BYTES: [u64; 2] = [512 * 1024, 2 * 1024 * 1024];
const CACHE_VERSION: u32 = 8;
const DEFAULT_CONTEXT_WINDOW: u64 = 1_000_000;

/// One subscription quota window (e.g. 5-hour rolling window or 7-day weekly window).
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct QuotaWindow {
    /// Short window label (`"5h"`, `"7d"`, `"quota"`).
    pub label: String,
    /// Used percentage (`0..=100`).
    pub used_pct: u8,
    /// Optional unix timestamp (seconds) when this window resets.
    #[serde(default)]
    pub resets_at: Option<i64>,
}

impl QuotaWindow {
    pub fn frac(&self) -> f32 {
        (self.used_pct.min(100) as f32) / 100.0
    }
}

/// One model-group quota breakdown (e.g. Antigravity "Gemini Models" vs "Claude and GPT models").
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct QuotaGroup {
    pub name: String,
    pub windows: Vec<QuotaWindow>,
}

/// Structured subscription quota snapshot (e.g. Antigravity `/usage`, Codex `rate_limits`, or screen-scraped quota).
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct SubscriptionQuota {
    #[serde(default)]
    pub plan: Option<String>,
    pub primary: QuotaWindow,
    #[serde(default)]
    pub secondary: Option<QuotaWindow>,
    #[serde(default)]
    pub groups: Vec<QuotaGroup>,
    #[serde(default)]
    pub updated_at: i64,
}

/// Aggregated local token usage over a rolling time window (fallback when CLI has no quota API).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct LocalUsageWindow {
    pub input_tokens: u64,
    pub cache_read_tokens: u64,
    pub output_tokens: u64,
    pub turns: u32,
    pub sessions: u32,
}

impl LocalUsageWindow {
    pub fn total_tokens(&self) -> u64 {
        self.input_tokens
            .saturating_add(self.cache_read_tokens)
            .saturating_add(self.output_tokens)
    }
}

/// Billing / auth mode detected for a coding-agent CLI.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BillingMode {
    /// Consumer subscription plan (e.g. Antigravity consumer OAuth, Claude Pro/Max, Codex Plus/Pro).
    Subscription,
    /// Direct API key / custom base URL / third-party proxy (no subscription quota).
    Api,
    /// Unknown (only display quota if explicitly reported).
    Unknown,
}

fn has_non_empty_env(name: &str) -> bool {
    std::env::var(name)
        .ok()
        .is_some_and(|v| !v.trim().is_empty())
}

fn claude_settings_uses_api(v: &Value) -> bool {
    if v.get("apiKeyHelper")
        .and_then(Value::as_str)
        .is_some_and(|s| !s.trim().is_empty())
    {
        return true;
    }
    if let Some(env) = v.get("env").and_then(Value::as_object) {
        for key in [
            "ANTHROPIC_API_KEY",
            "ANTHROPIC_AUTH_TOKEN",
            "ANTHROPIC_BASE_URL",
        ] {
            if env
                .get(key)
                .and_then(Value::as_str)
                .is_some_and(|s| !s.trim().is_empty())
            {
                return true;
            }
        }
        for flag in [
            "CLAUDE_CODE_USE_BEDROCK",
            "CLAUDE_CODE_USE_VERTEX",
            "CLAUDE_CODE_USE_FOUNDRY",
        ] {
            if env
                .get(flag)
                .and_then(Value::as_str)
                .is_some_and(|s| matches!(s.trim(), "1" | "true" | "TRUE"))
            {
                return true;
            }
        }
    }
    false
}

fn parse_codex_toml_uses_api(src: &str) -> bool {
    for line in src.lines() {
        let t = line.split('#').next().unwrap_or("").trim();
        if let Some((k, v)) = t.split_once('=') {
            let key = k.trim();
            let val = v.trim().trim_matches(['"', '\'']).trim();
            if key == "model_provider" && !val.is_empty() && !val.eq_ignore_ascii_case("openai") {
                return true;
            }
            if key == "base_url" && !val.is_empty() {
                return true;
            }
        }
    }
    false
}

fn parse_codex_toml_top_value(src: &str, target_key: &str) -> Option<String> {
    let mut in_table = false;
    for line in src.lines() {
        let t = line.split('#').next().unwrap_or("").trim();
        if t.starts_with('[') {
            in_table = true;
            continue;
        }
        if in_table {
            continue;
        }
        if let Some((k, v)) = t.split_once('=') {
            if k.trim() == target_key {
                let val = v.trim().trim_matches(['"', '\'']).trim();
                if !val.is_empty() {
                    return Some(val.to_string());
                }
            }
        }
    }
    None
}

fn parse_codex_toml_model(src: &str) -> Option<String> {
    parse_codex_toml_top_value(src, "model")
}

fn parse_codex_toml_effort(src: &str) -> Option<String> {
    parse_codex_toml_top_value(src, "model_reasoning_effort")
}

/// Detect whether `agent` is currently configured for subscription or direct API / proxy usage.
/// Cached by config file `(mtime, size)` so UI renders incur zero redundant disk I/O.
pub fn detect_billing_mode(agent: &str) -> BillingMode {
    use std::sync::{Mutex, OnceLock};
    type Stamp = Option<(i64, u64)>;
    static CACHE: OnceLock<Mutex<HashMap<String, ((Stamp, Stamp), BillingMode)>>> = OnceLock::new();

    let aid = crate::agent::normalize_id(agent);
    match aid.as_str() {
        "claude" => {
            if has_non_empty_env("ANTHROPIC_API_KEY")
                || has_non_empty_env("ANTHROPIC_AUTH_TOKEN")
                || has_non_empty_env("ANTHROPIC_BASE_URL")
                || has_non_empty_env("CLAUDE_CODE_USE_BEDROCK")
                || has_non_empty_env("CLAUDE_CODE_USE_VERTEX")
            {
                return BillingMode::Api;
            }
            let Some(home) = home_dir() else {
                return BillingMode::Subscription;
            };
            let base = std::env::var_os("CLAUDE_CONFIG_DIR")
                .filter(|s| !s.is_empty())
                .map(PathBuf::from)
                .unwrap_or_else(|| home.join(".claude"));
            let p1 = base.join("settings.json");
            let p2 = base.join("settings.local.json");
            let stamps = (file_stamp(&p1), file_stamp(&p2));
            let cache = CACHE.get_or_init(|| Mutex::new(HashMap::new()));
            if let Ok(g) = cache.lock() {
                if let Some((cs, mode)) = g.get(&aid) {
                    if *cs == stamps {
                        return *mode;
                    }
                }
            }
            let mut is_api = false;
            for p in [&p1, &p2] {
                if let Ok(text) = std::fs::read_to_string(p) {
                    if let Ok(v) = serde_json::from_str::<Value>(&text) {
                        if claude_settings_uses_api(&v) {
                            is_api = true;
                            break;
                        }
                    }
                }
            }
            let mode = if is_api {
                BillingMode::Api
            } else {
                BillingMode::Subscription
            };
            if let Ok(mut g) = cache.lock() {
                g.insert(aid, (stamps, mode));
            }
            mode
        }
        "agy" => {
            if has_non_empty_env("GEMINI_API_KEY") || has_non_empty_env("GOOGLE_API_KEY") {
                return BillingMode::Api;
            }
            let Some(home) = AntigravityProvider::default().agy_home() else {
                return BillingMode::Subscription;
            };
            let p1 = home.join("settings.json");
            let stamps = (file_stamp(&p1), None);
            let cache = CACHE.get_or_init(|| Mutex::new(HashMap::new()));
            if let Ok(g) = cache.lock() {
                if let Some((cs, mode)) = g.get(&aid) {
                    if *cs == stamps {
                        return *mode;
                    }
                }
            }
            let is_api = std::fs::read_to_string(&p1)
                .ok()
                .and_then(|s| serde_json::from_str::<Value>(&s).ok())
                .and_then(|v| {
                    v.get("authMethod")
                        .and_then(Value::as_str)
                        .map(|m| m.to_ascii_lowercase())
                })
                .is_some_and(|m| m.contains("api") || m.contains("vertex"));
            let mode = if is_api {
                BillingMode::Api
            } else {
                BillingMode::Subscription
            };
            if let Ok(mut g) = cache.lock() {
                g.insert(aid, (stamps, mode));
            }
            mode
        }
        "codex" => {
            if has_non_empty_env("OPENAI_API_KEY") || has_non_empty_env("OPENAI_BASE_URL") {
                return BillingMode::Api;
            }
            let Some(home) = CodexProvider::default().codex_home() else {
                return BillingMode::Subscription;
            };
            let p1 = home.join("config.toml");
            let stamps = (file_stamp(&p1), None);
            let cache = CACHE.get_or_init(|| Mutex::new(HashMap::new()));
            if let Ok(g) = cache.lock() {
                if let Some((cs, mode)) = g.get(&aid) {
                    if *cs == stamps {
                        return *mode;
                    }
                }
            }
            let is_api = std::fs::read_to_string(&p1)
                .ok()
                .is_some_and(|s| parse_codex_toml_uses_api(&s));
            let mode = if is_api {
                BillingMode::Api
            } else {
                BillingMode::Subscription
            };
            if let Ok(mut g) = cache.lock() {
                g.insert(aid, (stamps, mode));
            }
            mode
        }
        _ => BillingMode::Unknown,
    }
}

/// Read default model from `~/.claude/settings.json` / `settings.local.json` (cached by mtime/size)
/// so fresh Claude Code sessions before turn 1 display the configured model.
pub fn load_claude_settings_model() -> Option<String> {
    use std::sync::{Mutex, OnceLock};
    type Stamp = Option<(i64, u64)>;
    static CACHE: OnceLock<Mutex<Option<((Stamp, Stamp), Option<String>)>>> = OnceLock::new();

    let home = home_dir()?;
    let base = std::env::var_os("CLAUDE_CONFIG_DIR")
        .filter(|s| !s.is_empty())
        .map(PathBuf::from)
        .unwrap_or_else(|| home.join(".claude"));
    let p1 = base.join("settings.json");
    let p2 = base.join("settings.local.json");
    let stamps = (file_stamp(&p1), file_stamp(&p2));
    let cache = CACHE.get_or_init(|| Mutex::new(None));
    if let Ok(g) = cache.lock() {
        if let Some((cs, m)) = g.as_ref() {
            if *cs == stamps {
                return m.clone();
            }
        }
    }
    let mut model: Option<String> = None;
    for p in [&p2, &p1] {
        if let Ok(text) = std::fs::read_to_string(p) {
            if let Ok(v) = serde_json::from_str::<Value>(&text) {
                if let Some(m) = v
                    .get("model")
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                {
                    model = Some(m.to_string());
                    break;
                }
                if let Some(env) = v.get("env").and_then(Value::as_object) {
                    for k in [
                        "ANTHROPIC_MODEL",
                        "ANTHROPIC_DEFAULT_OPUS_MODEL_NAME",
                        "ANTHROPIC_DEFAULT_OPUS_MODEL",
                        "ANTHROPIC_DEFAULT_SONNET_MODEL_NAME",
                        "ANTHROPIC_DEFAULT_SONNET_MODEL",
                    ] {
                        if let Some(m) = env
                            .get(k)
                            .and_then(Value::as_str)
                            .map(str::trim)
                            .filter(|s| !s.is_empty())
                        {
                            model = Some(m.to_string());
                            break;
                        }
                    }
                    if model.is_some() {
                        break;
                    }
                }
            }
        }
    }
    if let Ok(mut g) = cache.lock() {
        *g = Some((stamps, model.clone()));
    }
    model
}

/// Read default model from `~/.codex/config.toml` (cached by mtime/size).
pub fn load_codex_config_model() -> Option<String> {
    use std::sync::{Mutex, OnceLock};
    type Stamp = Option<(i64, u64)>;
    static CACHE: OnceLock<Mutex<Option<(Stamp, Option<String>)>>> = OnceLock::new();

    let home = CodexProvider::default().codex_home()?;
    let p1 = home.join("config.toml");
    let stamp = file_stamp(&p1);
    let cache = CACHE.get_or_init(|| Mutex::new(None));
    if let Ok(g) = cache.lock() {
        if let Some((cs, m)) = g.as_ref() {
            if *cs == stamp {
                return m.clone();
            }
        }
    }
    let model = std::fs::read_to_string(&p1)
        .ok()
        .and_then(|s| parse_codex_toml_model(&s));
    if let Ok(mut g) = cache.lock() {
        *g = Some((stamp, model.clone()));
    }
    model
}

/// Source of detected agent account metadata.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AccountSource {
    Telemetry,
    Config,
    Cli,
    Screen,
}

/// Active subscription / API account metadata for display in the quota popover.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AgentAccountInfo {
    /// Display identifier (e.g. email, organization name, or `"Gemini API key"`).
    pub label: String,
    /// Optional subscription plan tier (e.g. `"Pro"`, `"Ultra"`, `"Max"`, `"Plus"`).
    pub plan_tier: Option<String>,
    pub source: AccountSource,
}

/// Reasoning-effort capability and active tier for an agent's current model.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AgentEffortInfo {
    pub adjustable: bool,
    /// Canonical lowercase tier (`"low"`, `"medium"`, `"high"`, `"xhigh"`, `"max"`).
    pub current: Option<String>,
    /// Ordered canonical levels supported by the active model.
    pub available: Vec<String>,
    /// Optional reason key when `adjustable == false` (e.g. `"codex_tui"`).
    pub readonly_reason: Option<String>,
}

/// Cached telemetry emitted by Antigravity CLI's `title` / `statusLine` JSON hook.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
pub struct AgyTelemetryCache {
    #[serde(default)]
    pub email: Option<String>,
    #[serde(default)]
    pub plan_tier: Option<String>,
    #[serde(default)]
    pub model_id: Option<String>,
    #[serde(default)]
    pub model_display: Option<String>,
    #[serde(default)]
    pub effort: Option<String>,
    #[serde(default)]
    pub conversation_id: Option<String>,
    #[serde(default)]
    pub updated_at: i64,
}

pub fn agy_telemetry_cache_path(data_dir: &Path) -> PathBuf {
    data_dir.join("agy_telemetry.json")
}

/// Normalize effort tier aliases into canonical lowercase (`low`, `medium`, `high`, `xhigh`, `max`).
pub fn normalize_effort_level(raw: &str) -> Option<String> {
    match raw.trim().to_ascii_lowercase().as_str() {
        "low" => Some("low".into()),
        "med" | "medium" => Some("medium".into()),
        "high" => Some("high".into()),
        "xhigh" | "extra" | "extra-high" => Some("xhigh".into()),
        "max" => Some("max".into()),
        _ => None,
    }
}

/// Extract trailing reasoning effort from a model name or ID (e.g. `"Gemini 4 Neon (High)"` -> `"high"`).
pub fn extract_effort_from_model(raw: &str) -> Option<String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return None;
    }
    let clean = match trimmed.find('[') {
        Some(i) => trimmed[..i].trim(),
        None => trimmed,
    };
    if let Some(open) = clean.rfind('(') {
        if clean.ends_with(')') {
            let inner = &clean[open + 1..clean.len() - 1];
            if let Some(norm) = normalize_effort_level(inner) {
                return Some(norm);
            }
        }
    }
    clean
        .rsplit(['-', ' '])
        .next()
        .and_then(normalize_effort_level)
}

fn format_plan_tier(raw: &str) -> Option<String> {
    let t = raw.trim();
    if t.is_empty() {
        return None;
    }
    let mut chars = t.chars();
    let first = chars.next()?;
    if t.chars().all(|c| c.is_ascii_lowercase() || c == '_' || c == '-') {
        Some(format!(
            "{}{}",
            first.to_ascii_uppercase(),
            chars.as_str().replace(['_', '-'], " ")
        ))
    } else {
        Some(t.to_string())
    }
}

fn sanitize_single_line_title(raw: &str) -> Option<String> {
    let clean: String = raw
        .chars()
        .map(|c| if c.is_control() { ' ' } else { c })
        .collect::<String>()
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ");
    (!clean.is_empty()).then_some(clean)
}

/// Parse Antigravity CLI `title`/`statusLine` JSON stdin payload into `(AgyTelemetryCache, fallback_title)`.
pub fn parse_agy_status_payload(raw: &str) -> Option<(AgyTelemetryCache, Option<String>)> {
    let v: Value = serde_json::from_str(raw.trim()).ok()?;
    let opt_str = |ptr: &str| -> Option<String> {
        v.pointer(ptr)
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string)
    };
    let email = opt_str("/email");
    let plan_tier = opt_str("/plan_tier").and_then(|s| format_plan_tier(&s));
    let model_id = opt_str("/model/id");
    let model_display = opt_str("/model/display_name");
    let effort = opt_str("/model/effort").and_then(|s| normalize_effort_level(&s));
    let conversation_id = opt_str("/conversation_id").or_else(|| opt_str("/session_id"));

    let fallback_title = opt_str("/conversation_title")
        .and_then(|s| sanitize_single_line_title(&s))
        .or_else(|| {
            let dir = opt_str("/workspace/current_dir").or_else(|| opt_str("/cwd"))?;
            let base = Path::new(&dir)
                .file_name()
                .and_then(|n| n.to_str())
                .map(str::trim)
                .filter(|s| !s.is_empty())?;
            sanitize_single_line_title(&format!("Antigravity · {base}"))
        })
        .or_else(|| Some("Antigravity".to_string()));

    let cache = AgyTelemetryCache {
        email,
        plan_tier,
        model_id,
        model_display,
        effort,
        conversation_id,
        updated_at: now_unix_secs(),
    };
    Some((cache, fallback_title))
}

/// Atomically persist non-secret Antigravity telemetry metadata under `<data_dir>/agy_telemetry.json`.
pub fn write_agy_telemetry_cache(data_dir: &Path, cache: &AgyTelemetryCache) -> std::io::Result<()> {
    std::fs::create_dir_all(data_dir)?;
    let path = agy_telemetry_cache_path(data_dir);
    let tmp = path.with_extension("json.tmp");
    let body = serde_json::to_string_pretty(cache)
        .map_err(|e| std::io::Error::new(std::io::ErrorKind::InvalidData, e))?;
    std::fs::write(&tmp, format!("{body}\n"))?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = std::fs::set_permissions(&tmp, std::fs::Permissions::from_mode(0o600));
    }
    std::fs::rename(&tmp, &path)?;
    Ok(())
}

/// Load `<data_dir>/agy_telemetry.json`, cached by `(mtime, size)` so UI renders incur zero redundant I/O.
pub fn load_agy_telemetry_cache(data_dir: &Path) -> Option<AgyTelemetryCache> {
    use std::sync::{Mutex, OnceLock};
    type Entry = (PathBuf, Option<(i64, u64)>, Option<AgyTelemetryCache>);
    static CACHE: OnceLock<Mutex<Option<Entry>>> = OnceLock::new();

    let path = agy_telemetry_cache_path(data_dir);
    let stamp = file_stamp(&path);
    let cache = CACHE.get_or_init(|| Mutex::new(None));
    if let Ok(g) = cache.lock() {
        if let Some((cp, cs, val)) = g.as_ref() {
            if cp == &path && *cs == stamp {
                return val.clone();
            }
        }
    }
    let val = std::fs::read_to_string(&path)
        .ok()
        .and_then(|s| serde_json::from_str::<AgyTelemetryCache>(&s).ok());
    if let Ok(mut g) = cache.lock() {
        *g = Some((path, stamp, val.clone()));
    }
    val
}

fn agy_settings_file() -> Option<PathBuf> {
    let home = std::env::var_os("ANTIGRAVITY_CLI_HOME")
        .filter(|s| !s.is_empty())
        .map(PathBuf::from)
        .or_else(|| home_dir().map(|h| h.join(".gemini").join("antigravity-cli")))?;
    Some(home.join("settings.json"))
}

/// Read Antigravity account metadata from telemetry cache or settings (API / GCP fallback).
pub fn load_antigravity_account(data_dir: &Path) -> Option<AgentAccountInfo> {
    if let Some(tel) = load_agy_telemetry_cache(data_dir) {
        if let Some(email) = tel.email.filter(|s| !s.is_empty()) {
            return Some(AgentAccountInfo {
                label: email,
                plan_tier: tel.plan_tier,
                source: AccountSource::Telemetry,
            });
        }
    }
    let settings = agy_settings_file()
        .and_then(|p| std::fs::read_to_string(p).ok())
        .and_then(|s| serde_json::from_str::<Value>(&s).ok());
    if let Some(v) = settings {
        let provider_gemini = v
            .get("modelProvider")
            .and_then(Value::as_str)
            .is_some_and(|p| p.eq_ignore_ascii_case("gemini"));
        if provider_gemini && has_non_empty_env("GEMINI_API_KEY") {
            return Some(AgentAccountInfo {
                label: "Gemini API key".into(),
                plan_tier: Some("API".into()),
                source: AccountSource::Config,
            });
        }
        if let Some(proj) = v
            .pointer("/gcp/project")
            .or_else(|| v.pointer("/gcp/projectId"))
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            return Some(AgentAccountInfo {
                label: format!("GCP · {proj}"),
                plan_tier: Some("Cloud".into()),
                source: AccountSource::Config,
            });
        }
    }
    None
}

/// Read `editorMode` (`"default"` | `"vim"`) from `~/.gemini/antigravity-cli/settings.json` (cached).
pub fn load_antigravity_editor_mode() -> Option<String> {
    use std::sync::{Mutex, OnceLock};
    type Cache = (Option<(i64, u64)>, Option<String>);
    static CACHE: OnceLock<Mutex<Option<Cache>>> = OnceLock::new();

    let path = agy_settings_file()?;
    let stamp = file_stamp(&path);
    let cache = CACHE.get_or_init(|| Mutex::new(None));
    if let Ok(g) = cache.lock() {
        if let Some((cs, val)) = g.as_ref() {
            if *cs == stamp {
                return val.clone();
            }
        }
    }
    let val = std::fs::read_to_string(&path)
        .ok()
        .and_then(|s| serde_json::from_str::<Value>(&s).ok())
        .and_then(|v| {
            v.get("editorMode")
                .and_then(Value::as_str)
                .map(|s| s.trim().to_ascii_lowercase())
                .filter(|s| !s.is_empty())
        });
    if let Ok(mut g) = cache.lock() {
        *g = Some((stamp, val.clone()));
    }
    val
}

fn claude_state_json_paths() -> Vec<PathBuf> {
    let mut out = Vec::new();
    if let Some(dir) = std::env::var_os("CLAUDE_CONFIG_DIR")
        .filter(|s| !s.is_empty())
        .map(PathBuf::from)
    {
        out.push(dir.join(".claude.json"));
    }
    if let Some(home) = home_dir() {
        let p = home.join(".claude.json");
        if !out.contains(&p) {
            out.push(p);
        }
    }
    out
}

/// Parse Claude account info from `~/.claude.json` (`oauthAccount` + `subscriptionType`).
pub fn parse_claude_account_json(raw: &str) -> Option<AgentAccountInfo> {
    let v: Value = serde_json::from_str(raw.trim()).ok()?;
    let opt = |ptr: &str| -> Option<String> {
        v.pointer(ptr)
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string)
    };
    let label = opt("/oauthAccount/emailAddress")
        .or_else(|| opt("/oauthAccount/email"))
        .or_else(|| opt("/oauthAccount/displayName"))
        .or_else(|| opt("/oauthAccount/organizationName"))?;
    let plan_tier = opt("/subscriptionType")
        .or_else(|| opt("/oauthAccount/subscriptionType"))
        .and_then(|s| format_plan_tier(&s));
    Some(AgentAccountInfo {
        label,
        plan_tier,
        source: AccountSource::Config,
    })
}

/// Read Claude Code account info from `~/.claude.json` (cached by `(mtime, size)`).
pub fn load_claude_account_from_config() -> Option<AgentAccountInfo> {
    use std::sync::{Mutex, OnceLock};
    type Stamp = Option<(i64, u64)>;
    static CACHE: OnceLock<Mutex<Option<(Vec<(PathBuf, Stamp)>, Option<AgentAccountInfo>)>>> =
        OnceLock::new();

    let paths = claude_state_json_paths();
    if paths.is_empty() {
        return None;
    }
    let stamps: Vec<(PathBuf, Stamp)> = paths.iter().map(|p| (p.clone(), file_stamp(p))).collect();
    let cache = CACHE.get_or_init(|| Mutex::new(None));
    if let Ok(g) = cache.lock() {
        if let Some((cs, val)) = g.as_ref() {
            if *cs == stamps {
                return val.clone();
            }
        }
    }
    let mut found = None;
    for p in &paths {
        if let Ok(text) = std::fs::read_to_string(p) {
            if let Some(info) = parse_claude_account_json(&text) {
                found = Some(info);
                break;
            }
        }
    }
    if let Ok(mut g) = cache.lock() {
        *g = Some((stamps, found.clone()));
    }
    found
}

/// Read default reasoning effort from `~/.claude/settings.json` / `settings.local.json` (cached).
pub fn load_claude_settings_effort() -> Option<String> {
    use std::sync::{Mutex, OnceLock};
    type Stamp = Option<(i64, u64)>;
    static CACHE: OnceLock<Mutex<Option<((Stamp, Stamp), Option<String>)>>> = OnceLock::new();

    let home = home_dir()?;
    let base = std::env::var_os("CLAUDE_CONFIG_DIR")
        .filter(|s| !s.is_empty())
        .map(PathBuf::from)
        .unwrap_or_else(|| home.join(".claude"));
    let p1 = base.join("settings.json");
    let p2 = base.join("settings.local.json");
    let stamps = (file_stamp(&p1), file_stamp(&p2));
    let cache = CACHE.get_or_init(|| Mutex::new(None));
    if let Ok(g) = cache.lock() {
        if let Some((cs, val)) = g.as_ref() {
            if *cs == stamps {
                return val.clone();
            }
        }
    }
    let mut eff = None;
    for p in [&p2, &p1] {
        if let Ok(text) = std::fs::read_to_string(p) {
            if let Ok(v) = serde_json::from_str::<Value>(&text) {
                for k in ["effortLevel", "effort"] {
                    if let Some(s) = v.get(k).and_then(Value::as_str).and_then(normalize_effort_level)
                    {
                        eff = Some(s);
                        break;
                    }
                }
                if eff.is_some() {
                    break;
                }
            }
        }
    }
    if let Ok(mut g) = cache.lock() {
        *g = Some((stamps, eff.clone()));
    }
    eff
}

/// Read `model_reasoning_effort` from `~/.codex/config.toml` (cached by mtime/size).
pub fn load_codex_config_effort() -> Option<String> {
    use std::sync::{Mutex, OnceLock};
    type Stamp = Option<(i64, u64)>;
    static CACHE: OnceLock<Mutex<Option<(Stamp, Option<String>)>>> = OnceLock::new();

    let home = CodexProvider::default().codex_home()?;
    let p1 = home.join("config.toml");
    let stamp = file_stamp(&p1);
    let cache = CACHE.get_or_init(|| Mutex::new(None));
    if let Ok(g) = cache.lock() {
        if let Some((cs, val)) = g.as_ref() {
            if *cs == stamp {
                return val.clone();
            }
        }
    }
    let eff = std::fs::read_to_string(&p1)
        .ok()
        .and_then(|s| parse_codex_toml_effort(&s))
        .and_then(|s| normalize_effort_level(&s));
    if let Ok(mut g) = cache.lock() {
        *g = Some((stamp, eff.clone()));
    }
    eff
}

/// Parse `claude auth status --json` output into `AgentAccountInfo`.
pub fn parse_claude_auth_status_json(raw: &str) -> Option<AgentAccountInfo> {
    let v: Value = serde_json::from_str(raw.trim()).ok()?;
    if v.get("loggedIn").and_then(Value::as_bool) != Some(true) {
        return None;
    }
    let opt = |k: &str| -> Option<String> {
        v.get(k)
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string)
    };
    let label = opt("email")
        .or_else(|| opt("emailAddress"))
        .or_else(|| opt("orgName"))
        .or_else(|| match opt("authMethod").as_deref() {
            Some("oauth_token") => Some("Claude OAuth".into()),
            Some(other) => Some(other.to_string()),
            None => None,
        })?;
    let plan_tier = opt("subscriptionType").and_then(|s| format_plan_tier(&s));
    Some(AgentAccountInfo {
        label,
        plan_tier,
        source: AccountSource::Cli,
    })
}

/// Query Claude Code auth status via `claude auth status --json` (read-only).
pub fn fetch_claude_account_cli() -> Option<AgentAccountInfo> {
    use std::process::{Command, Stdio};
    let bin = find_cli_binary("claude")?;
    let mut cmd = Command::new(bin);
    cmd.args(["auth", "status", "--json"])
        .stdin(Stdio::null())
        .stderr(Stdio::null());
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        cmd.creation_flags(0x0800_0000);
    }
    let out = cmd.output().ok()?;
    if !out.status.success() {
        return None;
    }
    let text = String::from_utf8_lossy(&out.stdout);
    parse_claude_auth_status_json(&text)
}

/// Parse `codex login status` human-readable output into `AgentAccountInfo`.
pub fn parse_codex_login_status(raw: &str) -> Option<AgentAccountInfo> {
    let text = raw.trim();
    if text.is_empty() {
        return None;
    }
    let lower = text.to_ascii_lowercase();
    if lower.contains("not logged in") || lower.contains("logged out") {
        return None;
    }
    for tok in text.split_whitespace() {
        let clean = tok.trim_matches(|c: char| matches!(c, ',' | '.' | '(' | ')' | '"' | '\''));
        if clean.contains('@') && clean.contains('.') && clean.len() >= 5 {
            return Some(AgentAccountInfo {
                label: clean.to_string(),
                plan_tier: None,
                source: AccountSource::Cli,
            });
        }
    }
    if lower.contains("chatgpt") {
        return Some(AgentAccountInfo {
            label: "ChatGPT".into(),
            plan_tier: None,
            source: AccountSource::Cli,
        });
    }
    if lower.contains("api key") {
        return Some(AgentAccountInfo {
            label: "OpenAI API key".into(),
            plan_tier: Some("API".into()),
            source: AccountSource::Cli,
        });
    }
    if lower.contains("logged in") {
        return Some(AgentAccountInfo {
            label: text.lines().next().unwrap_or(text).trim().to_string(),
            plan_tier: None,
            source: AccountSource::Cli,
        });
    }
    None
}

/// Query Codex login account status via `codex login status` (read-only).
pub fn fetch_codex_account_cli() -> Option<AgentAccountInfo> {
    use std::process::{Command, Stdio};
    let bin = find_cli_binary("codex")?;
    let mut cmd = Command::new(bin);
    cmd.args(["login", "status"])
        .stdin(Stdio::null())
        .stderr(Stdio::null());
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        cmd.creation_flags(0x0800_0000);
    }
    let out = cmd.output().ok()?;
    if !out.status.success() {
        return None;
    }
    let text = String::from_utf8_lossy(&out.stdout);
    parse_codex_login_status(&text)
}

/// Parse `agy -p "/effort" --output-format json` response.
pub fn parse_antigravity_effort_json(raw: &str) -> Option<AgentEffortInfo> {
    let v: Value = serde_json::from_str(raw.trim()).ok()?;
    let data = v.pointer("/command/data")?;
    let adjustable = data.get("adjustable").and_then(Value::as_bool)?;
    if !adjustable {
        return Some(AgentEffortInfo {
            adjustable: false,
            current: None,
            available: Vec::new(),
            readonly_reason: None,
        });
    }
    let current = data
        .get("current")
        .and_then(Value::as_str)
        .and_then(normalize_effort_level);
    let mut available: Vec<String> = data
        .get("available")
        .and_then(Value::as_array)
        .map(|arr| {
            arr.iter()
                .filter_map(Value::as_str)
                .filter_map(normalize_effort_level)
                .collect()
        })
        .unwrap_or_default();
    if available.is_empty() {
        available = vec!["low".into(), "medium".into(), "high".into()];
    }
    Some(AgentEffortInfo {
        adjustable: true,
        current,
        available,
        readonly_reason: None,
    })
}

/// Query Antigravity reasoning effort capability for `active_model` via read-only
/// `agy [--model <M>] -p "/effort" --output-format json`.
pub fn fetch_antigravity_effort(active_model: Option<&str>) -> Option<AgentEffortInfo> {
    use std::process::{Command, Stdio};
    let bin = find_cli_binary("agy")?;
    let mut cmd = Command::new(bin);
    if let Some(m) = active_model.map(str::trim).filter(|s| !s.is_empty()) {
        cmd.args(["--model", m]);
    }
    cmd.args(["-p", "/effort", "--output-format", "json"])
        .stdin(Stdio::null())
        .stderr(Stdio::null());
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        cmd.creation_flags(0x0800_0000);
    }
    let out = cmd.output().ok()?;
    if !out.status.success() {
        return None;
    }
    let text = String::from_utf8_lossy(&out.stdout);
    parse_antigravity_effort_json(&text)
}

/// Infer Claude Code reasoning effort capability and current tier from model name + settings.
pub fn infer_claude_effort_info(
    active_model: Option<&str>,
    settings_effort: Option<&str>,
) -> AgentEffortInfo {
    let lower = active_model.unwrap_or("").to_ascii_lowercase();
    if lower.contains("haiku") {
        return AgentEffortInfo {
            adjustable: false,
            current: None,
            available: Vec::new(),
            readonly_reason: None,
        };
    }
    let available = if lower.contains("opus") {
        vec!["low".into(), "medium".into(), "high".into(), "max".into()]
    } else {
        vec!["low".into(), "medium".into(), "high".into()]
    };
    let current = active_model
        .and_then(extract_effort_from_model)
        .or_else(|| settings_effort.and_then(normalize_effort_level));
    AgentEffortInfo {
        adjustable: true,
        current,
        available,
        readonly_reason: None,
    }
}

/// Infer Codex reasoning effort display (read-only in Phase 1; changed via `/model` in TUI).
pub fn infer_codex_effort_info(
    active_model: Option<&str>,
    config_effort: Option<&str>,
) -> AgentEffortInfo {
    let current = active_model
        .and_then(extract_effort_from_model)
        .or_else(|| config_effort.and_then(normalize_effort_level));
    AgentEffortInfo {
        adjustable: false,
        current,
        available: Vec::new(),
        readonly_reason: Some("codex_tui".into()),
    }
}

/// Rolling 5h and 24h local usage summary aggregated from an agent's local transcripts.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct LocalUsageSummary {
    pub win_5h: LocalUsageWindow,
    pub win_24h: LocalUsageWindow,
}

/// Structured context-window usage derived from a session transcript.
#[derive(Debug, Clone, PartialEq)]
pub struct ContextDetail {
    /// Fill fraction (`0.0..=1.0`). `0.0` represents an explicitly cleared session.
    pub frac: f32,
    pub used: u64,
    pub window: u64,
    /// Compact label for narrow session cards (`"70%"`, `"0%"`, `"6k"`).
    pub short_label: String,
    /// Detailed label for the bottom status bar (`"70% · 701k/1M"`, `"0%"`).
    pub bar_label: String,
    /// Human-readable tooltip breakdown.
    pub tooltip: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct SessionMeta {
    pub agent: String,
    pub id: String,
    pub path: PathBuf,
    #[serde(default)]
    pub cwd: Option<String>,
    pub project: String,
    #[serde(default)]
    pub branch: Option<String>,
    #[serde(default)]
    pub title: Option<String>,
    #[serde(default)]
    pub first_prompt: Option<String>,
    #[serde(default)]
    pub last_prompt: Option<String>,
    pub started: i64,
    pub updated: i64,
    pub messages: u32,
    #[serde(default)]
    pub ctx_used: Option<u64>,
    #[serde(default)]
    pub ctx_window: Option<u64>,
    /// True if the latest context-affecting event in the transcript was a `/clear` or `/compact`
    /// boundary with no subsequent assistant turn yet.
    #[serde(default)]
    pub ctx_reset: bool,
    /// Target session ID if the transcript ended with a `continued-in` handoff.
    #[serde(default)]
    pub continued_in: Option<String>,
    /// Latest model identifier observed in the transcript (e.g. `"gemini-4-neon-high"`).
    #[serde(default)]
    pub model: Option<String>,
    /// Latest turn output throughput in tenths of tokens/sec (`645` = `64.5 tok/s`).
    #[serde(default)]
    pub last_speed_tps_x10: Option<u32>,
    /// Output token count of the turn used to compute `last_speed_tps_x10`.
    #[serde(default)]
    pub last_output_tokens: Option<u64>,
    /// Elapsed milliseconds of the turn used to compute `last_speed_tps_x10`.
    #[serde(default)]
    pub last_turn_ms: Option<u64>,
    /// Latest subscription quota snapshot observed in the transcript (e.g. Codex `rate_limits`).
    #[serde(default)]
    pub quota: Option<SubscriptionQuota>,
    /// Parent session ID when this record is a child / subagent session (e.g. OpenCode `parent_id`).
    #[serde(default)]
    pub parent_id: Option<String>,
}

impl SessionMeta {
    /// Latest turn output throughput in tokens/sec, if available.
    pub fn speed_tps(&self) -> Option<f32> {
        self.last_speed_tps_x10
            .filter(|&v| v > 0)
            .map(|v| v as f32 / 10.0)
    }
    /// Rich context-window usage detail derived from transcript token accounting.
    pub fn context_detail(&self) -> Option<ContextDetail> {
        let used = self.ctx_used?;
        if used == 0 {
            if !self.ctx_reset {
                return None;
            }
            let win = self.ctx_window.unwrap_or(1_000_000).max(1);
            let tooltip = format!("ctx 0% (0 / {} tokens)", crate::agent::format_tokens(win));
            return Some(ContextDetail {
                frac: 0.0,
                used: 0,
                window: win,
                short_label: "0%".into(),
                bar_label: "0%".into(),
                tooltip,
            });
        }
        let mut win = self.ctx_window.unwrap_or(1_000_000).max(1);
        while used > win {
            win = if win < 1_000_000 {
                1_000_000
            } else {
                win.saturating_mul(2)
            };
        }
        let ratio = (used as f64 / win as f64).clamp(0.0, 1.0);
        let frac = ratio.max(0.04) as f32;
        let pct = (ratio * 100.0).round().min(100.0) as u32;
        let used_s = crate::agent::format_tokens(used);
        let win_s = crate::agent::format_tokens(win);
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
        let tooltip = format!("ctx {pct}% ({used_s} / {win_s} tokens)");
        Some(ContextDetail {
            frac,
            used,
            window: win,
            short_label,
            bar_label,
            tooltip,
        })
    }

    /// Context window fill `(0.0..=1.0)` and compact label (`"42%"` / `"12k"` / `"0%"`), if known.
    pub fn context_ring_info(&self) -> Option<(f32, String)> {
        self.context_detail().map(|d| (d.frac, d.short_label))
    }
    /// Best human-readable title for list display.
    pub fn display_title(&self) -> &str {
        for cand in [
            self.title.as_deref(),
            self.last_prompt.as_deref(),
            self.first_prompt.as_deref(),
        ]
        .into_iter()
        .flatten()
        {
            let t = cand.trim();
            if !t.is_empty() {
                return t;
            }
        }
        &self.id
    }

    /// Case-insensitive substring match across title, prompts, project, cwd, branch, and id.
    pub fn matches_query(&self, lower_query: &str) -> bool {
        if lower_query.is_empty() {
            return true;
        }
        let has = |opt: Option<&str>| {
            opt.is_some_and(|s| s.to_lowercase().contains(lower_query))
        };
        self.project.to_lowercase().contains(lower_query)
            || self.agent.to_lowercase().contains(lower_query)
            || self.id.to_lowercase().contains(lower_query)
            || has(self.title.as_deref())
            || has(self.first_prompt.as_deref())
            || has(self.last_prompt.as_deref())
            || has(self.branch.as_deref())
            || has(self.cwd.as_deref())
    }
}

#[derive(Debug, Clone, Default)]
pub struct DeleteSessionsReport {
    pub deleted: Vec<(String, String)>,
    pub failed: Vec<(String, String, String)>,
}

fn is_safe_session_id(id: &str) -> bool {
    !id.is_empty()
        && !id.contains('/')
        && !id.contains('\\')
        && !id.contains("..")
        && !id.contains('\0')
}

fn path_within_any(path: &Path, roots: &[PathBuf]) -> bool {
    if path
        .components()
        .any(|c| matches!(c, Component::ParentDir))
    {
        return false;
    }
    let canon_roots: Vec<PathBuf> = roots
        .iter()
        .filter_map(|r| std::fs::canonicalize(r).ok())
        .collect();
    if canon_roots.is_empty() {
        return false;
    }
    let candidate = if let Ok(c) = std::fs::canonicalize(path) {
        c
    } else if let (Some(parent), Some(name)) = (path.parent(), path.file_name()) {
        let Ok(cp) = std::fs::canonicalize(parent) else {
            return false;
        };
        cp.join(name)
    } else {
        return false;
    };
    canon_roots.iter().any(|root| candidate.starts_with(root))
}

fn remove_file_allow_missing(path: &Path) -> std::io::Result<()> {
    match std::fs::remove_file(path) {
        Ok(()) => Ok(()),
        Err(e) if e.kind() == ErrorKind::NotFound => Ok(()),
        Err(e) => Err(e),
    }
}

fn remove_dir_all_allow_missing(path: &Path) -> std::io::Result<()> {
    match std::fs::remove_dir_all(path) {
        Ok(()) => Ok(()),
        Err(e) if e.kind() == ErrorKind::NotFound => Ok(()),
        Err(e) => Err(e),
    }
}

pub trait HistoryProvider: Send + Sync {
    fn agent(&self) -> &'static str;
    fn roots(&self) -> Vec<PathBuf>;
    fn list_files(&self) -> Vec<PathBuf>;
    fn parse_file(&self, path: &Path, mtime: i64, size: u64) -> Option<SessionMeta>;
    fn extra_sessions(&self) -> Vec<SessionMeta> {
        Vec::new()
    }
    fn delete_sessions(&self, metas: &[SessionMeta]) -> DeleteSessionsReport {
        let mut rep = DeleteSessionsReport::default();
        for m in metas {
            rep.failed.push((
                m.agent.clone(),
                m.id.clone(),
                format!("deletion not supported for provider {}", self.agent()),
            ));
        }
        rep
    }
}

#[derive(Serialize, Deserialize, Default)]
struct CacheFile {
    version: u32,
    entries: HashMap<String, CachedEntry>,
}

#[derive(Serialize, Deserialize, Clone)]
struct CachedEntry {
    mtime: i64,
    size: u64,
    /// `None` caches a negative result (e.g. sidechain or empty file) so we don't re-parse it.
    meta: Option<SessionMeta>,
}

/// Load cached sessions immediately for fast (<100ms) first paint.
pub fn load_cached(cache_path: &Path) -> Vec<SessionMeta> {
    let Ok(bytes) = std::fs::read(cache_path) else {
        return Vec::new();
    };
    let Ok(cf) = serde_json::from_slice::<CacheFile>(&bytes) else {
        return Vec::new();
    };
    if cf.version != CACHE_VERSION {
        return Vec::new();
    }
    let mut out: Vec<SessionMeta> = cf.entries.into_values().filter_map(|e| e.meta).collect();
    out.sort_by(|a, b| b.updated.cmp(&a.updated).then_with(|| a.id.cmp(&b.id)));
    out
}

/// Default providers (Claude Code + Codex + Antigravity + OpenCode). Adding a new provider requires no UI changes.
pub fn default_providers() -> Vec<Box<dyn HistoryProvider>> {
    vec![
        Box::new(ClaudeProvider::default()),
        Box::new(CodexProvider::default()),
        Box::new(AntigravityProvider::default()),
        Box::new(OpenCodeProvider::default()),
    ]
}

/// Incrementally scan all providers, updating `cache_path` on disk if anything changed.
pub fn scan_all(cache_path: &Path, providers: &[Box<dyn HistoryProvider>]) -> Vec<SessionMeta> {
    let mut prev: CacheFile = std::fs::read(cache_path)
        .ok()
        .and_then(|b| serde_json::from_slice(&b).ok())
        .filter(|c: &CacheFile| c.version == CACHE_VERSION)
        .unwrap_or_else(|| CacheFile {
            version: CACHE_VERSION,
            entries: HashMap::new(),
        });

    let mut next_entries: HashMap<String, CachedEntry> = HashMap::new();
    let mut dirty = false;
    let mut repo_cache: HashMap<String, String> = HashMap::new();

    for provider in providers {
        for path in provider.list_files() {
            let Ok(md) = std::fs::metadata(&path) else {
                continue;
            };
            let size = md.len();
            if size == 0 {
                continue;
            }
            let mtime = md
                .modified()
                .ok()
                .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
                .map(|d| d.as_secs() as i64)
                .unwrap_or(0);
            let key = path.to_string_lossy().into_owned();
            if let Some(existing) = prev.entries.remove(&key) {
                if existing.mtime == mtime && existing.size == size {
                    next_entries.insert(key, existing);
                    continue;
                }
            }
            dirty = true;
            let mut meta = provider.parse_file(&path, mtime, size);
            if let Some(m) = meta.as_mut() {
                if let Some(cwd) = m.cwd.as_deref() {
                    m.project = resolve_project_name(cwd, &mut repo_cache);
                }
            }
            next_entries.insert(key, CachedEntry { mtime, size, meta });
        }
    }

    if !prev.entries.is_empty() {
        dirty = true;
    }

    if dirty {
        let cf = CacheFile {
            version: CACHE_VERSION,
            entries: next_entries.clone(),
        };
        if let Some(parent) = cache_path.parent() {
            let _ = std::fs::create_dir_all(parent);
        }
        if let Ok(bytes) = serde_json::to_vec(&cf) {
            let tmp = cache_path.with_extension("json.tmp");
            if std::fs::write(&tmp, bytes).is_ok() {
                let _ = std::fs::rename(tmp, cache_path);
            }
        }
    }

    let mut out: Vec<SessionMeta> = next_entries.into_values().filter_map(|e| e.meta).collect();
    let mut seen: std::collections::HashSet<(String, String)> = out
        .iter()
        .map(|m| (m.agent.clone(), m.id.clone()))
        .collect();
    for provider in providers {
        for mut m in provider.extra_sessions() {
            if let Some(cwd) = m.cwd.as_deref() {
                m.project = resolve_project_name(cwd, &mut repo_cache);
            }
            if seen.insert((m.agent.clone(), m.id.clone())) {
                out.push(m);
            }
        }
    }
    out.sort_by(|a, b| b.updated.cmp(&a.updated).then_with(|| a.id.cmp(&b.id)));
    out
}

/// Delete local session records across matching providers and prune the incremental scan cache.
pub fn delete_sessions(
    cache_path: &Path,
    providers: &[Box<dyn HistoryProvider>],
    targets: &[SessionMeta],
) -> DeleteSessionsReport {
    let mut report = DeleteSessionsReport::default();
    if targets.is_empty() {
        return report;
    }

    let mut deduped: Vec<SessionMeta> = Vec::with_capacity(targets.len());
    let mut seen_keys: HashSet<(String, String)> = HashSet::new();
    for m in targets {
        if seen_keys.insert((m.agent.clone(), m.id.clone())) {
            deduped.push(m.clone());
        }
    }

    let mut by_agent: HashMap<String, Vec<SessionMeta>> = HashMap::new();
    for m in &deduped {
        by_agent.entry(m.agent.clone()).or_default().push(m.clone());
    }

    for (agent_id, group) in by_agent {
        if let Some(provider) = providers.iter().find(|p| p.agent() == agent_id) {
            let sub = provider.delete_sessions(&group);
            report.deleted.extend(sub.deleted);
            report.failed.extend(sub.failed);
        } else {
            for m in group {
                report.failed.push((
                    m.agent,
                    m.id,
                    format!("unknown history provider: {agent_id}"),
                ));
            }
        }
    }

    if !report.deleted.is_empty() && cache_path.is_file() {
        let deleted_ids: HashSet<(String, String)> = report.deleted.iter().cloned().collect();
        let deleted_paths: HashSet<String> = deduped
            .iter()
            .filter(|m| deleted_ids.contains(&(m.agent.clone(), m.id.clone())))
            .map(|m| m.path.to_string_lossy().into_owned())
            .collect();
        if let Ok(bytes) = std::fs::read(cache_path) {
            if let Ok(mut cf) = serde_json::from_slice::<CacheFile>(&bytes) {
                if cf.version == CACHE_VERSION {
                    let before = cf.entries.len();
                    cf.entries.retain(|k, entry| {
                        if deleted_paths.contains(k) {
                            return false;
                        }
                        if let Some(meta) = entry.meta.as_ref() {
                            if deleted_ids.contains(&(meta.agent.clone(), meta.id.clone())) {
                                return false;
                            }
                        }
                        true
                    });
                    if cf.entries.len() != before {
                        if let Ok(out_bytes) = serde_json::to_vec(&cf) {
                            let tmp = cache_path.with_extension("json.tmp");
                            if std::fs::write(&tmp, out_bytes).is_ok() {
                                let _ = std::fs::rename(tmp, cache_path);
                            }
                        }
                    }
                }
            }
        }
    }

    report
}

/// Parse an optional bracketed context-window suffix such as `"claude-fable-5-2[1M]"`
/// or `"my-model[512k]"` into `(base_model_lower, window_tokens)`.
fn parse_bracket_window(raw: &str) -> Option<(String, u64)> {
    let start = raw.rfind('[')?;
    let rest = &raw[start + 1..];
    let end = rest.find(']')?;
    let inner = rest[..end].trim();
    let tokens = crate::agent::parse_scaled_number(inner)?.round() as u64;
    if tokens < 10_000 {
        return None;
    }
    let base = format!("{}{}", &raw[..start], &rest[end + 1..])
        .trim()
        .to_ascii_lowercase();
    Some((base, tokens))
}

fn extract_claude_settings_model_windows(v: &Value, out: &mut HashMap<String, u64>) {
    if let Some(m) = v.get("model").and_then(Value::as_str) {
        if let Some((base, win)) = parse_bracket_window(m) {
            if !base.is_empty() {
                out.insert(base, win);
            }
        }
    }
    if let Some(env) = v.get("env").and_then(Value::as_object) {
        for (k, val) in env {
            if !k.to_ascii_uppercase().contains("MODEL") {
                continue;
            }
            if let Some(s) = val.as_str() {
                if let Some((base, win)) = parse_bracket_window(s) {
                    if !base.is_empty() {
                        out.insert(base, win);
                    }
                }
            }
        }
    }
}

fn load_claude_settings_model_windows() -> HashMap<String, u64> {
    use std::sync::{Mutex, OnceLock};
    type Stamp = Option<(i64, u64)>;
    type Cache = ((Stamp, Stamp), HashMap<String, u64>);
    static CACHE: OnceLock<Mutex<Option<Cache>>> = OnceLock::new();

    let Some(home) = home_dir() else {
        return HashMap::new();
    };
    let p1 = home.join(".claude").join("settings.json");
    let p2 = home.join(".claude").join("settings.local.json");
    let stamps = (file_stamp(&p1), file_stamp(&p2));

    let cache = CACHE.get_or_init(|| Mutex::new(None));
    if let Ok(g) = cache.lock() {
        if let Some((cs, map)) = g.as_ref() {
            if *cs == stamps {
                return map.clone();
            }
        }
    }

    let mut out = HashMap::new();
    for (k, v) in std::env::vars() {
        if !k.to_ascii_uppercase().contains("MODEL") {
            continue;
        }
        if let Some((base, win)) = parse_bracket_window(&v) {
            if !base.is_empty() {
                out.insert(base, win);
            }
        }
    }
    for p in [&p1, &p2] {
        if let Ok(text) = std::fs::read_to_string(p) {
            if let Ok(v) = serde_json::from_str::<Value>(&text) {
                extract_claude_settings_model_windows(&v, &mut out);
            }
        }
    }
    if let Ok(mut g) = cache.lock() {
        *g = Some((stamps, out.clone()));
    }
    out
}

fn claude_model_context_window_with_overrides(
    model: &str,
    overrides: &HashMap<String, u64>,
) -> u64 {
    if let Some((_, w)) = parse_bracket_window(model) {
        return w;
    }
    let ml = model.to_ascii_lowercase();
    if let Some(&w) = overrides.get(&ml) {
        return w;
    }
    if let Some((_, &w)) = overrides
        .iter()
        .find(|(k, _)| !k.is_empty() && ml.starts_with(k.as_str()))
    {
        return w;
    }
    if ml.contains("[2m]") || ml.contains("2m") {
        2_000_000
    } else {
        DEFAULT_CONTEXT_WINDOW
    }
}

fn normalize_explicit_model_key(raw: &str) -> String {
    parse_bracket_window(raw)
        .map(|(base, _)| base)
        .filter(|b| !b.is_empty())
        .unwrap_or_else(|| raw.trim().to_ascii_lowercase())
}

fn claude_model_context_window(model: &str) -> u64 {
    let overrides = load_claude_settings_model_windows();
    claude_model_context_window_with_overrides(model, &overrides)
}

fn home_dir() -> Option<PathBuf> {
    if cfg!(windows) {
        std::env::var_os("USERPROFILE")
            .or_else(|| std::env::var_os("HOME"))
            .map(PathBuf::from)
    } else {
        std::env::var_os("HOME").map(PathBuf::from)
    }
}

pub fn resolve_project_name_for_dir(cwd: &str) -> String {
    use std::sync::{Mutex, OnceLock};
    static GLOBAL_CACHE: OnceLock<Mutex<HashMap<String, String>>> = OnceLock::new();
    let global = GLOBAL_CACHE.get_or_init(|| Mutex::new(HashMap::new()));
    if let Ok(mut map) = global.lock() {
        if map.len() > 1024 {
            map.clear();
        }
        return resolve_project_name(cwd, &mut map);
    }
    let mut fallback = HashMap::new();
    resolve_project_name(cwd, &mut fallback)
}

fn resolve_project_name(cwd: &str, cache: &mut HashMap<String, String>) -> String {
    if let Some(v) = cache.get(cwd) {
        return v.clone();
    }
    let p = Path::new(cwd);
    let mut cur = Some(p);
    let mut found: Option<String> = None;
    while let Some(dir) = cur {
        if dir.join(".git").exists() {
            found = dir
                .file_name()
                .map(|s| s.to_string_lossy().into_owned())
                .filter(|s| !s.is_empty());
            break;
        }
        cur = dir.parent();
    }
    let name = found.unwrap_or_else(|| {
        cwd.trim_end_matches(['/', '\\'])
            .rsplit(['/', '\\'])
            .next()
            .filter(|s| !s.is_empty())
            .unwrap_or(cwd)
            .to_string()
    });
    cache.insert(cwd.to_string(), name.clone());
    name
}

/// Read complete JSONL lines from the head and (if larger) the tail of `path`.
fn read_head_tail_lines(path: &Path, size: u64) -> Option<(Vec<String>, Vec<String>, bool)> {
    let mut f = File::open(path).ok()?;
    if size <= HEAD_BYTES + TAIL_BYTES {
        let mut buf = Vec::with_capacity(size as usize);
        f.read_to_end(&mut buf).ok()?;
        let lines = split_lines_lossy(&buf, false);
        return Some((lines, Vec::new(), true));
    }
    let mut head = vec![0u8; HEAD_BYTES as usize];
    f.read_exact(&mut head).ok()?;
    // Trim incomplete trailing line in head chunk.
    if let Some(last_nl) = head.iter().rposition(|&b| b == b'\n') {
        head.truncate(last_nl + 1);
    }
    f.seek(SeekFrom::Start(size - TAIL_BYTES)).ok()?;
    let mut tail = vec![0u8; TAIL_BYTES as usize];
    f.read_exact(&mut tail).ok()?;
    Some((
        split_lines_lossy(&head, false),
        split_lines_lossy(&tail, true),
        false,
    ))
}

/// Read complete JSONL lines from the last `tail_bytes` of `path`.
fn read_tail_lines(path: &Path, size: u64, tail_bytes: u64) -> Option<Vec<String>> {
    let mut f = File::open(path).ok()?;
    let take = size.min(tail_bytes);
    let skip_first = size > take;
    if skip_first {
        f.seek(SeekFrom::Start(size - take)).ok()?;
    }
    let mut buf = vec![0u8; take as usize];
    f.read_exact(&mut buf).ok()?;
    Some(split_lines_lossy(&buf, skip_first))
}

fn split_lines_lossy(bytes: &[u8], skip_first_partial: bool) -> Vec<String> {
    let start = if skip_first_partial {
        match bytes.iter().position(|&b| b == b'\n') {
            Some(i) => i + 1,
            None => return Vec::new(),
        }
    } else {
        0
    };
    bytes[start..]
        .split(|&b| b == b'\n')
        .filter(|l| !l.is_empty())
        .map(|l| {
            let l = l.strip_suffix(b"\r").unwrap_or(l);
            String::from_utf8_lossy(l).into_owned()
        })
        .collect()
}

fn clean_prompt_snippet(raw: &str) -> Option<String> {
    let mut cleaned = String::new();
    let mut in_tag = false;
    for ch in raw.chars() {
        match ch {
            '<' => in_tag = true,
            '>' if in_tag => {
                in_tag = false;
                cleaned.push(' ');
            }
            _ if !in_tag => cleaned.push(ch),
            _ => {}
        }
    }
    let one_line: String = cleaned.split_whitespace().collect::<Vec<_>>().join(" ");
    let trimmed = one_line.trim();
    if trimmed.is_empty()
        || trimmed.starts_with("[Request interrupted")
        || trimmed == "Warmup"
    {
        return None;
    }
    Some(trimmed.chars().take(160).collect())
}

fn parse_iso_secs(ts: &str) -> Option<i64> {
    chrono::DateTime::parse_from_rfc3339(ts)
        .ok()
        .map(|dt| dt.timestamp())
}

fn parse_iso_ms(ts: &str) -> Option<i64> {
    chrono::DateTime::parse_from_rfc3339(ts)
        .ok()
        .map(|dt| dt.timestamp_millis())
}

/// Whether an RFC3339 timestamp string includes sub-second precision (e.g. `.123Z`).
fn ts_has_subsec(ts: &str) -> bool {
    ts.split_once('T')
        .or_else(|| ts.split_once('t'))
        .is_some_and(|(_, time_part)| time_part.contains('.'))
}

fn compute_tps_x10(output_tokens: u64, elapsed_ms: u64) -> Option<u32> {
    if output_tokens == 0 || !(200..=600_000).contains(&elapsed_ms) {
        return None;
    }
    let tps_x10 = ((output_tokens as f64) * 10_000.0 / (elapsed_ms as f64)).round();
    // Cap at 1,000.0 tok/s (10_000 tenths) to reject sub-second timestamp artifacts.
    if !tps_x10.is_finite() || tps_x10 < 1.0 || tps_x10 > 10_000.0 {
        return None;
    }
    Some(tps_x10 as u32)
}

/// Format a raw model identifier into a compact, readable label for the bottom status bar.
///
/// Examples:
/// - `"gemini-4-neon-high"` -> `"Gemini 4 Neon (High)"`
/// - `"claude-opus-5-5-high"` -> `"Opus 5.5 (High)"`
/// - `"claude-sonnet-4-6-20251022"` -> `"Sonnet 4.6"`
/// - `"gpt-5.3-codex"` -> `"GPT-5.3 Codex"`
pub fn format_model_short(raw: &str) -> String {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return String::new();
    }
    // Strip optional bracketed context window suffix like `[1M]`.
    let clean = match trimmed.find('[') {
        Some(i) => trimmed[..i].trim(),
        None => trimmed,
    };
    // Already human-formatted (contains space, e.g. `"Gemini 4 Neon (High)"`).
    if clean.contains(' ') {
        return clean.to_string();
    }
    let lower = clean.to_ascii_lowercase();
    let cap_effort = |tok: &str| -> Option<&'static str> {
        match tok {
            "low" => Some("Low"),
            "medium" | "med" => Some("Med"),
            "high" => Some("High"),
            "xhigh" => Some("XHigh"),
            "max" => Some("Max"),
            _ => None,
        }
    };
    let title_word = |w: &str| -> String {
        let mut ch = w.chars();
        match ch.next() {
            None => String::new(),
            Some(first) => first.to_uppercase().collect::<String>() + ch.as_str(),
        }
    };

    // Strip trailing YYYYMMDD date tag (e.g. `-20251022`).
    let mut parts: Vec<&str> = lower.split('-').filter(|s| !s.is_empty()).collect();
    if parts.len() > 2
        && parts
            .last()
            .is_some_and(|p| p.len() == 8 && p.chars().all(|c| c.is_ascii_digit()))
    {
        parts.pop();
    }
    let effort = parts.last().and_then(|p| cap_effort(p));
    if effort.is_some() && parts.len() > 1 {
        parts.pop();
    }

    let base = if parts.first() == Some(&"claude") && parts.len() >= 2 {
        // claude-opus-5-5 -> Opus 5.5
        let family = title_word(parts[1]);
        let ver_parts = &parts[2..];
        let ver = if ver_parts.len() == 2
            && ver_parts.iter().all(|s| s.chars().all(|c| c.is_ascii_digit()))
        {
            format!("{}.{}", ver_parts[0], ver_parts[1])
        } else {
            ver_parts.join(".")
        };
        if ver.is_empty() {
            family
        } else {
            format!("{family} {ver}")
        }
    } else if parts.first() == Some(&"gemini") {
        // gemini-4-neon -> Gemini 4 Neon, gemini-pro-orchestrator-neon -> Orchestrator (Neon)
        if parts.get(1) == Some(&"pro") && parts.get(2) == Some(&"orchestrator") {
            if let Some(sub) = parts.get(3) {
                format!("Orchestrator ({})", title_word(sub))
            } else {
                "Orchestrator".to_string()
            }
        } else {
            parts.iter().map(|p| title_word(p)).collect::<Vec<_>>().join(" ")
        }
    } else if parts.first() == Some(&"gpt") && parts.len() >= 2 {
        let rest = parts[1..]
            .iter()
            .map(|p| {
                if p.chars().next().is_some_and(|c| c.is_ascii_digit()) {
                    (*p).to_string()
                } else {
                    title_word(p)
                }
            })
            .collect::<Vec<_>>();
        if rest.len() >= 2 {
            format!("GPT-{} {}", rest[0], rest[1..].join(" "))
        } else {
            format!("GPT-{}", rest[0])
        }
    } else {
        clean.to_string()
    };

    match effort {
        Some(ef) => format!("{base} ({ef})"),
        None => base,
    }
}

#[derive(Default, Clone)]
struct CtxParseState {
    used: Option<u64>,
    window: Option<u64>,
    /// Explicit context window observed from `/context` markdown `(model_key_lower, window)` so
    /// subsequent assistant turns for the same API model preserve the exact reported window.
    explicit_window: Option<(Option<String>, u64)>,
    reset: bool,
    continued_in: Option<String>,
    saw_event: bool,
    model: Option<String>,
    last_speed_tps_x10: Option<u32>,
    last_output_tokens: Option<u64>,
    last_turn_ms: Option<u64>,
    /// Start timestamp (ms) of the current in-flight LLM API request, anchored strictly on
    /// request-initiating events (`api-request`/`user` for Claude, `user_message`/`task_started`/
    /// `function_call_output` for Codex) so intervening noise/streaming lines never distort `dt_ms`.
    req_start_ms: Option<i64>,
    /// Claude: `message.id` of the multi-block assistant turn currently being accumulated.
    claude_msg_id: Option<String>,
    /// Claude: request-start timestamp (ms) captured when the first block of `claude_msg_id` arrived.
    claude_msg_start_ms: Option<i64>,
    /// Codex: last observed cumulative `total_token_usage.output_tokens` to skip duplicate `token_count` events.
    codex_last_total_out: Option<u64>,
    quota: Option<SubscriptionQuota>,
}

impl CtxParseState {
    /// Clear transient per-turn timing anchors when jumping across a non-contiguous slice boundary (`head` -> `tail`).
    fn reset_timing(&mut self) {
        self.req_start_ms = None;
        self.claude_msg_id = None;
        self.claude_msg_start_ms = None;
        self.codex_last_total_out = None;
    }
}

struct ClaudeContextMarkdown {
    used: Option<u64>,
    parsed_win: Option<u64>,
    model_win: Option<u64>,
    model_name: Option<String>,
}

fn parse_claude_context_usage_markdown(raw: &str) -> Option<ClaudeContextMarkdown> {
    if !raw.contains("## Context Usage") && !raw.to_ascii_lowercase().contains("## context usage") {
        return None;
    }
    let mut used = None;
    let mut parsed_win = None;
    let mut model_win = None;
    let mut model_name = None;
    for line in raw.lines() {
        let cleaned = line.trim().trim_start_matches(['-', '*', ' ']).replace("**", "");
        let lower = cleaned.to_ascii_lowercase();
        if let Some(rest) = lower
            .strip_prefix("model:")
            .and_then(|_| cleaned.split_once(':').map(|(_, v)| v.trim()))
        {
            if !rest.is_empty() {
                model_name = Some(rest.to_string());
                model_win = Some(claude_model_context_window(rest));
            }
        } else if lower.starts_with("tokens:") {
            if let Some((_, val)) = cleaned.split_once(':') {
                if let Some((lhs, rhs)) = val.split_once('/') {
                    used = lhs
                        .split_whitespace()
                        .next()
                        .and_then(crate::agent::parse_scaled_number)
                        .map(|v| v.round() as u64);
                    parsed_win = rhs
                        .split_whitespace()
                        .next()
                        .and_then(crate::agent::parse_scaled_number)
                        .map(|v| v.round() as u64);
                }
            }
        }
    }
    (used.is_some() || parsed_win.is_some()).then_some(ClaudeContextMarkdown {
        used,
        parsed_win,
        model_win,
        model_name,
    })
}

fn inspect_claude_ctx(v: &Value, st: &mut CtxParseState) {
    let cur_ts_ms = v
        .get("timestamp")
        .and_then(Value::as_str)
        .and_then(parse_iso_ms);
    match v.get("type").and_then(Value::as_str) {
        Some("continued-in") => {
            if let Some(next_id) = v
                .get("continuedInSessionId")
                .or_else(|| v.get("newSessionId"))
                .or_else(|| v.get("targetSessionId"))
                .and_then(Value::as_str)
                .filter(|s| !s.is_empty())
            {
                st.continued_in = Some(next_id.to_string());
            }
        }
        Some("api-request") => {
            // Exact API dispatch timestamp: anchor for the upcoming assistant response.
            if cur_ts_ms.is_some() {
                st.req_start_ms = cur_ts_ms;
                st.claude_msg_id = None;
                st.claude_msg_start_ms = None;
            }
        }
        Some("system") => {
            let sub = v.get("subtype").and_then(Value::as_str);
            match sub {
                Some("compact_boundary" | "microcompact_boundary") => {
                    let post = v
                        .get("compactMetadata")
                        .and_then(|m| {
                            m.get("postTokens")
                                .or_else(|| m.get("post_tokens"))
                                .and_then(Value::as_u64)
                        })
                        .filter(|&n| n > 0);
                    st.used = post;
                    st.reset = true;
                    st.saw_event = true;
                    st.reset_timing();
                }
                Some("local_command") => {
                    let cmd = v
                        .get("commandRun")
                        .and_then(|c| c.get("command"))
                        .and_then(Value::as_str);
                    let content = v.get("content").and_then(Value::as_str).unwrap_or("");
                    if cmd == Some("clear")
                        || content.contains("<command-name>/clear</command-name>")
                    {
                        st.used = Some(0);
                        st.reset = true;
                        st.saw_event = true;
                        st.reset_timing();
                    } else if cmd == Some("compact")
                        || content.contains("<command-name>/compact</command-name>")
                    {
                        st.used = None;
                        st.reset = true;
                        st.saw_event = true;
                        st.reset_timing();
                    }
                }
                Some("turn_duration") => {
                    st.reset_timing();
                }
                _ => {}
            }
        }
        Some("user") => {
            if v.get("isCompactSummary").and_then(Value::as_bool) == Some(true) {
                st.used = None;
                st.reset = true;
                st.saw_event = true;
                st.reset_timing();
            } else {
                let is_meta = v.get("isMeta").and_then(Value::as_bool) == Some(true);
                let mut is_local_cmd = false;
                if let Some(raw) = extract_claude_message_text(v) {
                    if raw.contains("<command-name>/clear</command-name>") {
                        st.used = Some(0);
                        st.reset = true;
                        st.saw_event = true;
                        st.reset_timing();
                        is_local_cmd = true;
                    } else if raw.contains("<command-name>/compact</command-name>") {
                        st.used = None;
                        st.reset = true;
                        st.saw_event = true;
                        st.reset_timing();
                        is_local_cmd = true;
                    } else if is_meta {
                        if let Some(cm) = parse_claude_context_usage_markdown(&raw) {
                            if let Some(u) = cm.used {
                                st.used = Some(u);
                                st.saw_event = true;
                            }
                            if let Some(pw) = cm.parsed_win.filter(|&w| w > 0) {
                                st.window = Some(pw);
                                st.explicit_window = Some((
                                    cm.model_name.as_deref().map(normalize_explicit_model_key),
                                    pw,
                                ));
                            } else if let Some(mw) = cm.model_win {
                                st.window = Some(mw);
                            }
                        }
                    } else if is_claude_local_cmd_wrapper(&raw) {
                        is_local_cmd = true;
                    }
                }
                // Fallback request-start anchor (older Claude logs without `api-request`, or tool_result turns).
                if !is_meta && !is_local_cmd && cur_ts_ms.is_some() {
                    st.req_start_ms = cur_ts_ms;
                    st.claude_msg_id = None;
                    st.claude_msg_start_ms = None;
                }
            }
        }
        Some("assistant") => {
            if let Some(msg) = v.get("message") {
                let model = msg.get("model").and_then(Value::as_str);
                if model == Some("<synthetic>") {
                    return;
                }
                if let Some(model) = model.filter(|s| !s.is_empty()) {
                    st.model = Some(model.to_string());
                    let inferred = claude_model_context_window(model);
                    let ml = normalize_explicit_model_key(model);
                    let kept_explicit = st.explicit_window.as_ref().and_then(|(em, ew)| {
                        em.as_deref()
                            .is_none_or(|m| m == ml)
                            .then_some(*ew)
                    });
                    if let Some(w) = kept_explicit {
                        st.window = Some(w);
                    } else {
                        st.explicit_window = None;
                        st.window = Some(inferred);
                    }
                }
                // Claude splits a single API response into multiple JSONL `assistant` rows
                // (`thinking`, `text`, `tool_use`) sharing `message.id` and repeating the full
                // `output_tokens`. Keep the original request start across all blocks of the same
                // `message.id` so the final block measures the true full-response elapsed time.
                let msg_id = msg
                    .get("id")
                    .and_then(Value::as_str)
                    .filter(|s| !s.is_empty());
                let start_ms = if msg_id.is_some() && st.claude_msg_id.as_deref() == msg_id {
                    st.claude_msg_start_ms
                } else {
                    let s = st.req_start_ms.take();
                    st.claude_msg_id = msg_id.map(str::to_string);
                    st.claude_msg_start_ms = s;
                    s
                };
                if let Some(u) = msg.get("usage").or_else(|| v.get("usage")) {
                    let input = u.get("input_tokens").and_then(Value::as_u64).unwrap_or(0);
                    let create = u
                        .get("cache_creation_input_tokens")
                        .and_then(Value::as_u64)
                        .unwrap_or(0);
                    let read = u
                        .get("cache_read_input_tokens")
                        .and_then(Value::as_u64)
                        .unwrap_or(0);
                    let sum = input.saturating_add(create).saturating_add(read);
                    if sum > 0 {
                        st.used = Some(sum);
                        st.reset = false;
                        st.saw_event = true;
                    }
                    let out_tok = u.get("output_tokens").and_then(Value::as_u64).unwrap_or(0);
                    if out_tok > 0 {
                        if let (Some(cur_ms), Some(req_ms)) = (cur_ts_ms, start_ms) {
                            if cur_ms > req_ms {
                                let dt_ms = (cur_ms - req_ms) as u64;
                                if let Some(tps_x10) = compute_tps_x10(out_tok, dt_ms) {
                                    st.last_speed_tps_x10 = Some(tps_x10);
                                    st.last_output_tokens = Some(out_tok);
                                    st.last_turn_ms = Some(dt_ms);
                                }
                            }
                        }
                    }
                }
            }
        }
        _ => {}
    }
}

fn parse_codex_quota_window(v: &Value, default_label: &str) -> Option<QuotaWindow> {
    let pct_raw = v.get("used_percent").and_then(Value::as_f64)?;
    if !pct_raw.is_finite() {
        return None;
    }
    let used_pct = pct_raw.round().clamp(0.0, 100.0) as u8;
    let label = match v.get("window_minutes").and_then(Value::as_u64) {
        Some(m) if m >= 24 * 60 => format!("{}d", (m + 720) / (24 * 60)),
        Some(m) if m >= 60 => format!("{}h", (m + 30) / 60),
        Some(m) if m > 0 => format!("{m}m"),
        _ => default_label.to_string(),
    };
    let resets_at = v
        .get("resets_at")
        .and_then(|r| {
            r.as_i64()
                .or_else(|| r.as_str().and_then(parse_iso_secs))
        });
    Some(QuotaWindow {
        label,
        used_pct,
        resets_at,
    })
}

fn inspect_codex_ctx(v: &Value, st: &mut CtxParseState) {
    let cur_ts_ms = v
        .get("timestamp")
        .and_then(Value::as_str)
        .and_then(parse_iso_ms);
    match v.get("type").and_then(Value::as_str) {
        Some("compacted") => {
            st.used = None;
            st.reset = true;
            st.saw_event = true;
            st.reset_timing();
        }
        Some("turn_context") => {
            if let Some(m) = v
                .get("payload")
                .and_then(|p| p.get("model"))
                .and_then(Value::as_str)
                .filter(|s| !s.is_empty())
            {
                st.model = Some(m.to_string());
            }
        }
        Some("response_item") => {
            if let Some(p) = v.get("payload") {
                let ptype = p.get("type").and_then(Value::as_str);
                let role = p.get("role").and_then(Value::as_str);
                // Tool outputs returned to the model initiate the next LLM call; user response items
                // act as fallback anchors when no `event_msg(user_message)` preceded them.
                // Never update `req_start_ms` on assistant reasoning/message/function_call items.
                if matches!(ptype, Some("function_call_output" | "custom_tool_call_output")) {
                    if cur_ts_ms.is_some() {
                        st.req_start_ms = cur_ts_ms;
                    }
                } else if role == Some("user") && st.req_start_ms.is_none() && cur_ts_ms.is_some() {
                    st.req_start_ms = cur_ts_ms;
                }
            }
        }
        Some("event_msg") => {
            if let Some(p) = v.get("payload") {
                match p.get("type").and_then(Value::as_str) {
                    Some("context_compacted") => {
                        st.used = None;
                        st.reset = true;
                        st.saw_event = true;
                        st.reset_timing();
                    }
                    Some("user_message" | "task_started") => {
                        if cur_ts_ms.is_some() {
                            st.req_start_ms = cur_ts_ms;
                        }
                    }
                    Some("task_complete" | "turn_aborted") => {
                        st.req_start_ms = None;
                    }
                    Some("token_count") => {
                        if let Some(info) = p.get("info").filter(|x| !x.is_null()) {
                            if let Some(win) = info
                                .get("model_context_window")
                                .and_then(Value::as_u64)
                                .filter(|&w| w > 0)
                            {
                                st.window = Some(win);
                            }
                            let total_out = info
                                .get("total_token_usage")
                                .and_then(|t| t.get("output_tokens"))
                                .and_then(Value::as_u64);
                            let is_dup =
                                total_out.is_some() && st.codex_last_total_out == total_out;
                            if total_out.is_some() {
                                st.codex_last_total_out = total_out;
                            }
                            if let Some(last_u) = info.get("last_token_usage") {
                                if let Some(u) = last_u
                                    .get("input_tokens")
                                    .or_else(|| last_u.get("total_tokens"))
                                    .and_then(Value::as_u64)
                                    .filter(|&n| n > 0)
                                {
                                    st.used = Some(u);
                                    st.reset = false;
                                    st.saw_event = true;
                                }
                                let out_tok = last_u
                                    .get("output_tokens")
                                    .and_then(Value::as_u64)
                                    .unwrap_or(0);
                                if !is_dup && out_tok > 0 {
                                    if let (Some(c_ms), Some(req_ms)) =
                                        (cur_ts_ms, st.req_start_ms.take())
                                    {
                                        if c_ms > req_ms {
                                            let dt_ms = (c_ms - req_ms) as u64;
                                            if let Some(tps_x10) = compute_tps_x10(out_tok, dt_ms) {
                                                st.last_speed_tps_x10 = Some(tps_x10);
                                                st.last_output_tokens = Some(out_tok);
                                                st.last_turn_ms = Some(dt_ms);
                                            }
                                        }
                                    }
                                }
                            }
                        }
                        if let Some(rl) = p.get("rate_limits").filter(|x| x.is_object()) {
                            let primary = rl
                                .get("primary")
                                .and_then(|w| parse_codex_quota_window(w, "5h"));
                            let secondary = rl
                                .get("secondary")
                                .and_then(|w| parse_codex_quota_window(w, "7d"));
                            if let Some(prim) = primary {
                                let plan = rl
                                    .get("plan_type")
                                    .and_then(Value::as_str)
                                    .filter(|s| !s.is_empty())
                                    .map(str::to_string);
                                st.quota = Some(SubscriptionQuota {
                                    plan,
                                    primary: prim,
                                    secondary,
                                    groups: Vec::new(),
                                    updated_at: cur_ts_ms
                                        .map(|ms| ms / 1000)
                                        .unwrap_or_else(now_unix_secs),
                                });
                            }
                        }
                    }
                    _ => {}
                }
            }
        }
        _ => {}
    }
}

// ============================================================================
// Claude Code Provider (`~/.claude/projects/<project>/<sessionId>.jsonl`)
// ============================================================================

#[derive(Default)]
pub struct ClaudeProvider {
    custom_root: Option<PathBuf>,
}

impl ClaudeProvider {
    pub fn with_root(root: PathBuf) -> Self {
        Self {
            custom_root: Some(root),
        }
    }

    fn projects_dir(&self) -> Option<PathBuf> {
        if let Some(r) = &self.custom_root {
            return Some(r.clone());
        }
        if let Some(dir) = std::env::var_os("CLAUDE_CONFIG_DIR").filter(|s| !s.is_empty()) {
            return Some(PathBuf::from(dir).join("projects"));
        }
        Some(home_dir()?.join(".claude").join("projects"))
    }
}

impl HistoryProvider for ClaudeProvider {
    fn agent(&self) -> &'static str {
        "claude"
    }

    fn roots(&self) -> Vec<PathBuf> {
        self.projects_dir().into_iter().collect()
    }

    fn list_files(&self) -> Vec<PathBuf> {
        let Some(root) = self.projects_dir() else {
            return Vec::new();
        };
        let Ok(projects) = std::fs::read_dir(root) else {
            return Vec::new();
        };
        let mut out = Vec::new();
        for proj in projects.flatten() {
            let p = proj.path();
            if !p.is_dir() {
                continue;
            }
            let Ok(files) = std::fs::read_dir(&p) else {
                continue;
            };
            for f in files.flatten() {
                let fp = f.path();
                if fp.extension().and_then(|e| e.to_str()) == Some("jsonl") {
                    out.push(fp);
                }
            }
        }
        out
    }

    fn parse_file(&self, path: &Path, mtime: i64, size: u64) -> Option<SessionMeta> {
        let stem = path.file_stem()?.to_str()?.to_string();
        if stem.is_empty() || stem.starts_with("agent-") {
            return None;
        }
        let (head, tail, full) = read_head_tail_lines(path, size)?;
        let mut session_id = stem;
        let mut cwd: Option<String> = None;
        let mut branch: Option<String> = None;
        let mut title: Option<String> = None;
        let mut first_prompt: Option<String> = None;
        let mut last_prompt: Option<String> = None;
        let mut started: Option<i64> = None;
        let mut updated: Option<i64> = None;
        let mut sampled_msgs: u32 = 0;
        let mut ctx_st = CtxParseState::default();

        {
            let mut inspect = |line: &str| -> bool {
                let Ok(v) = serde_json::from_str::<Value>(line) else {
                    return true;
                };
                if v.get("isSidechain").and_then(Value::as_bool) == Some(true) {
                    return false;
                }
                if let Some(sid) = v.get("sessionId").and_then(Value::as_str) {
                    if !sid.is_empty() && sid.len() >= session_id.len() {
                        session_id = sid.to_string();
                    }
                }
                if cwd.is_none() {
                    cwd = v
                        .get("cwd")
                        .and_then(Value::as_str)
                        .filter(|s| !s.is_empty())
                        .map(str::to_string);
                }
                if let Some(b) = v
                    .get("gitBranch")
                    .and_then(Value::as_str)
                    .filter(|s| !s.is_empty() && *s != "HEAD")
                {
                    branch = Some(b.to_string());
                }
                if let Some(ts) = v.get("timestamp").and_then(Value::as_str).and_then(parse_iso_secs) {
                    if started.is_none_or(|s| ts < s) {
                        started = Some(ts);
                    }
                    if updated.is_none_or(|u| ts > u) {
                        updated = Some(ts);
                    }
                }
                match v.get("type").and_then(Value::as_str) {
                    Some("custom-title") => {
                        if let Some(t) = v
                            .get("customTitle")
                            .and_then(Value::as_str)
                            .filter(|s| !s.trim().is_empty())
                        {
                            title = Some(t.trim().to_string());
                        }
                    }
                    Some("ai-title") => {
                        if let Some(t) = v.get("aiTitle").and_then(Value::as_str).filter(|s| !s.trim().is_empty()) {
                            title = Some(t.trim().to_string());
                        }
                    }
                    Some("agent-name") if title.is_none() => {
                        if let Some(t) = v.get("agentName").and_then(Value::as_str).filter(|s| !s.trim().is_empty()) {
                            title = Some(t.trim().to_string());
                        }
                    }
                    Some("summary") if title.is_none() => {
                        if let Some(t) = v.get("summary").and_then(Value::as_str).filter(|s| !s.trim().is_empty()) {
                            title = Some(t.trim().to_string());
                        }
                    }
                    Some("last-prompt") => {
                        if let Some(lp) = v
                            .get("lastPrompt")
                            .and_then(Value::as_str)
                            .and_then(clean_prompt_snippet)
                        {
                            last_prompt = Some(lp);
                        }
                    }
                    Some("user") => {
                        sampled_msgs += 1;
                        if v.get("isMeta").and_then(Value::as_bool) != Some(true)
                            && v.get("isCompactSummary").and_then(Value::as_bool) != Some(true)
                        {
                            if let Some(raw) = extract_claude_message_text(&v) {
                                if !is_claude_local_cmd_wrapper(&raw) {
                                    if let Some(text) = clean_prompt_snippet(&raw) {
                                        if first_prompt.is_none() {
                                            first_prompt = Some(text.clone());
                                        }
                                        last_prompt = Some(text);
                                    }
                                }
                            }
                        }
                    }
                    Some("assistant") => {
                        sampled_msgs += 1;
                    }
                    _ => {}
                }
                inspect_claude_ctx(&v, &mut ctx_st);
                true
            };

            for line in &head {
                if !inspect(line) {
                    return None;
                }
            }
        }
        ctx_st.saw_event = false;
        ctx_st.reset_timing();
        {
            let mut inspect = |line: &str| -> bool {
                let Ok(v) = serde_json::from_str::<Value>(line) else {
                    return true;
                };
                if v.get("isSidechain").and_then(Value::as_bool) == Some(true) {
                    return false;
                }
                if let Some(sid) = v.get("sessionId").and_then(Value::as_str) {
                    if !sid.is_empty() && sid.len() >= session_id.len() {
                        session_id = sid.to_string();
                    }
                }
                if cwd.is_none() {
                    cwd = v
                        .get("cwd")
                        .and_then(Value::as_str)
                        .filter(|s| !s.is_empty())
                        .map(str::to_string);
                }
                if let Some(b) = v
                    .get("gitBranch")
                    .and_then(Value::as_str)
                    .filter(|s| !s.is_empty() && *s != "HEAD")
                {
                    branch = Some(b.to_string());
                }
                if let Some(ts) = v.get("timestamp").and_then(Value::as_str).and_then(parse_iso_secs) {
                    if started.is_none_or(|s| ts < s) {
                        started = Some(ts);
                    }
                    if updated.is_none_or(|u| ts > u) {
                        updated = Some(ts);
                    }
                }
                match v.get("type").and_then(Value::as_str) {
                    Some("custom-title") => {
                        if let Some(t) = v
                            .get("customTitle")
                            .and_then(Value::as_str)
                            .filter(|s| !s.trim().is_empty())
                        {
                            title = Some(t.trim().to_string());
                        }
                    }
                    Some("ai-title") => {
                        if let Some(t) = v.get("aiTitle").and_then(Value::as_str).filter(|s| !s.trim().is_empty()) {
                            title = Some(t.trim().to_string());
                        }
                    }
                    Some("agent-name") if title.is_none() => {
                        if let Some(t) = v.get("agentName").and_then(Value::as_str).filter(|s| !s.trim().is_empty()) {
                            title = Some(t.trim().to_string());
                        }
                    }
                    Some("summary") if title.is_none() => {
                        if let Some(t) = v.get("summary").and_then(Value::as_str).filter(|s| !s.trim().is_empty()) {
                            title = Some(t.trim().to_string());
                        }
                    }
                    Some("last-prompt") => {
                        if let Some(lp) = v
                            .get("lastPrompt")
                            .and_then(Value::as_str)
                            .and_then(clean_prompt_snippet)
                        {
                            last_prompt = Some(lp);
                        }
                    }
                    Some("user") => {
                        sampled_msgs += 1;
                        if v.get("isMeta").and_then(Value::as_bool) != Some(true)
                            && v.get("isCompactSummary").and_then(Value::as_bool) != Some(true)
                        {
                            if let Some(raw) = extract_claude_message_text(&v) {
                                if !is_claude_local_cmd_wrapper(&raw) {
                                    if let Some(text) = clean_prompt_snippet(&raw) {
                                        if first_prompt.is_none() {
                                            first_prompt = Some(text.clone());
                                        }
                                        last_prompt = Some(text);
                                    }
                                }
                            }
                        }
                    }
                    Some("assistant") => {
                        sampled_msgs += 1;
                    }
                    _ => {}
                }
                inspect_claude_ctx(&v, &mut ctx_st);
                true
            };
            for line in &tail {
                if !inspect(line) {
                    return None;
                }
            }
        }
        // If a large trailing blob/snapshot pushed the last assistant usage or compact boundary
        // outside the default 128KB tail slice, expand the tail read so we never fall back to
        // stale turn-1 context from `head`.
        if !full && !ctx_st.saw_event {
            for &win_bytes in &TAIL_EXPAND_BYTES {
                if size <= TAIL_BYTES {
                    break;
                }
                let Some(expanded) = read_tail_lines(path, size, win_bytes) else {
                    break;
                };
                let mut probe = CtxParseState {
                    window: ctx_st.window,
                    explicit_window: ctx_st.explicit_window.clone(),
                    continued_in: ctx_st.continued_in.clone(),
                    ..Default::default()
                };
                for line in &expanded {
                    let Ok(v) = serde_json::from_str::<Value>(line) else {
                        continue;
                    };
                    if v.get("isSidechain").and_then(Value::as_bool) == Some(true) {
                        continue;
                    }
                    inspect_claude_ctx(&v, &mut probe);
                }
                if probe.saw_event {
                    ctx_st = probe;
                    break;
                }
                if probe.continued_in.is_some() {
                    ctx_st.continued_in = probe.continued_in;
                }
                if win_bytes >= size {
                    break;
                }
            }
        }

        if sampled_msgs == 0 && title.is_none() && first_prompt.is_none() && last_prompt.is_none() {
            return None;
        }
        let messages = if full {
            sampled_msgs.max(1)
        } else {
            let ratio = (size as f64) / ((HEAD_BYTES + TAIL_BYTES) as f64);
            ((sampled_msgs as f64) * ratio).round().max(1.0) as u32
        };
        let project = cwd
            .as_deref()
            .and_then(|c| c.trim_end_matches(['/', '\\']).rsplit(['/', '\\']).next())
            .filter(|s| !s.is_empty())
            .unwrap_or("Claude")
            .to_string();
        let updated = updated.unwrap_or(mtime);
        let started = started.unwrap_or(updated);

        Some(SessionMeta {
            agent: "claude".into(),
            id: session_id,
            path: path.to_path_buf(),
            cwd,
            project,
            branch,
            title,
            first_prompt,
            last_prompt,
            started,
            updated,
            messages,
            ctx_used: ctx_st.used,
            ctx_window: ctx_st.window,
            ctx_reset: ctx_st.reset,
            continued_in: ctx_st.continued_in,
            model: ctx_st.model,
            last_speed_tps_x10: ctx_st.last_speed_tps_x10,
            last_output_tokens: ctx_st.last_output_tokens,
            last_turn_ms: ctx_st.last_turn_ms,
            quota: ctx_st.quota,
            parent_id: None,
        })
    }

    fn delete_sessions(&self, metas: &[SessionMeta]) -> DeleteSessionsReport {
        let mut rep = DeleteSessionsReport::default();
        let Some(root) = self.projects_dir() else {
            for m in metas {
                rep.failed.push((
                    m.agent.clone(),
                    m.id.clone(),
                    "Claude projects directory not found".into(),
                ));
            }
            return rep;
        };
        let roots = [root];
        for m in metas {
            if m.path.extension().and_then(|e| e.to_str()) != Some("jsonl")
                || !path_within_any(&m.path, &roots)
            {
                rep.failed.push((
                    m.agent.clone(),
                    m.id.clone(),
                    format!("unsafe Claude session path: {}", m.path.display()),
                ));
                continue;
            }
            if let Err(e) = remove_file_allow_missing(&m.path) {
                rep.failed.push((m.agent.clone(), m.id.clone(), e.to_string()));
                continue;
            }
            if let (Some(parent), Some(stem)) = (m.path.parent(), m.path.file_stem()) {
                let sub = parent.join(stem);
                if sub.is_dir() && path_within_any(&sub, &roots) {
                    let _ = remove_dir_all_allow_missing(&sub);
                }
            }
            rep.deleted.push((m.agent.clone(), m.id.clone()));
        }
        rep
    }
}

fn is_claude_local_cmd_wrapper(raw: &str) -> bool {
    let t = raw.trim_start();
    t.starts_with("<local-command-caveat>")
        || t.starts_with("<command-name>")
        || t.starts_with("<local-command-stdout>")
}

fn extract_claude_message_text(v: &Value) -> Option<String> {
    let msg = v.get("message")?;
    if let Some(s) = msg.get("content").and_then(Value::as_str) {
        return Some(s.to_string());
    }
    if let Some(arr) = msg.get("content").and_then(Value::as_array) {
        for item in arr {
            if item.get("type").and_then(Value::as_str) == Some("text") {
                if let Some(t) = item.get("text").and_then(Value::as_str) {
                    if !t.trim().is_empty() {
                        return Some(t.to_string());
                    }
                }
            }
        }
    }
    None
}

// ============================================================================
// Codex Provider (`~/.codex/sessions/**/*.jsonl` + `archived_sessions/*.jsonl`)
// ============================================================================

#[derive(Default)]
pub struct CodexProvider {
    custom_home: Option<PathBuf>,
}

impl CodexProvider {
    pub fn with_home(home: PathBuf) -> Self {
        Self {
            custom_home: Some(home),
        }
    }

    fn codex_home(&self) -> Option<PathBuf> {
        if let Some(h) = &self.custom_home {
            return Some(h.clone());
        }
        if let Some(h) = std::env::var_os("CODEX_HOME").filter(|s| !s.is_empty()) {
            return Some(PathBuf::from(h));
        }
        Some(home_dir()?.join(".codex"))
    }

    fn thread_titles(&self) -> HashMap<String, String> {
        let mut map = HashMap::new();
        let Some(idx) = self.codex_home().map(|h| h.join("session_index.jsonl")) else {
            return map;
        };
        let Ok(body) = std::fs::read_to_string(idx) else {
            return map;
        };
        for line in body.lines() {
            let Ok(v) = serde_json::from_str::<Value>(line) else {
                continue;
            };
            if let (Some(id), Some(name)) = (
                v.get("id").and_then(Value::as_str),
                v.get("thread_name").and_then(Value::as_str),
            ) {
                if !id.is_empty() && !name.trim().is_empty() {
                    map.insert(id.to_string(), name.trim().to_string());
                }
            }
        }
        map
    }
}

fn collect_jsonl_recursive(dir: &Path, depth: usize, out: &mut Vec<PathBuf>) {
    if depth > 5 || !dir.is_dir() {
        return;
    }
    let Ok(rd) = std::fs::read_dir(dir) else {
        return;
    };
    for ent in rd.flatten() {
        let p = ent.path();
        if p.is_dir() {
            collect_jsonl_recursive(&p, depth + 1, out);
        } else if p.extension().and_then(|e| e.to_str()) == Some("jsonl") {
            out.push(p);
        }
    }
}

impl HistoryProvider for CodexProvider {
    fn agent(&self) -> &'static str {
        "codex"
    }

    fn roots(&self) -> Vec<PathBuf> {
        let Some(h) = self.codex_home() else {
            return Vec::new();
        };
        vec![h.join("sessions"), h.join("archived_sessions")]
    }

    fn list_files(&self) -> Vec<PathBuf> {
        let mut out = Vec::new();
        for root in self.roots() {
            collect_jsonl_recursive(&root, 0, &mut out);
        }
        out
    }

    fn parse_file(&self, path: &Path, mtime: i64, size: u64) -> Option<SessionMeta> {
        let (head, tail, full) = read_head_tail_lines(path, size)?;
        let titles = self.thread_titles();
        let mut session_id: Option<String> = None;
        let mut cwd: Option<String> = None;
        let mut branch: Option<String> = None;
        let mut first_prompt: Option<String> = None;
        let mut last_prompt: Option<String> = None;
        let mut started: Option<i64> = None;
        let mut updated: Option<i64> = None;
        let mut sampled_msgs: u32 = 0;
        let mut ctx_st = CtxParseState::default();

        let inspect_slice = |lines: &[String],
                             session_id: &mut Option<String>,
                             cwd: &mut Option<String>,
                             branch: &mut Option<String>,
                             first_prompt: &mut Option<String>,
                             last_prompt: &mut Option<String>,
                             started: &mut Option<i64>,
                             updated: &mut Option<i64>,
                             sampled_msgs: &mut u32,
                             ctx_st: &mut CtxParseState| {
            for line in lines {
                let Ok(v) = serde_json::from_str::<Value>(line) else {
                    continue;
                };
                if let Some(ts) = v.get("timestamp").and_then(Value::as_str).and_then(parse_iso_secs)
                {
                    if started.is_none_or(|s| ts < s) {
                        *started = Some(ts);
                    }
                    if updated.is_none_or(|u| ts > u) {
                        *updated = Some(ts);
                    }
                }
                match v.get("type").and_then(Value::as_str) {
                    Some("session_meta") => {
                        if let Some(p) = v.get("payload") {
                            if let Some(id) =
                                p.get("id").and_then(Value::as_str).filter(|s| !s.is_empty())
                            {
                                *session_id = Some(id.to_string());
                            }
                            if let Some(c) =
                                p.get("cwd").and_then(Value::as_str).filter(|s| !s.is_empty())
                            {
                                *cwd = Some(c.to_string());
                            }
                            if let Some(b) = p
                                .get("git")
                                .and_then(|g| g.get("branch"))
                                .and_then(Value::as_str)
                                .filter(|s| !s.is_empty())
                            {
                                *branch = Some(b.to_string());
                            }
                        }
                    }
                    Some("event_msg") => {
                        if let Some(p) = v.get("payload") {
                            if p.get("type").and_then(Value::as_str) == Some("user_message") {
                                *sampled_msgs += 1;
                                if let Some(m) = p
                                    .get("message")
                                    .and_then(Value::as_str)
                                    .and_then(clean_prompt_snippet)
                                {
                                    if first_prompt.is_none() {
                                        *first_prompt = Some(m.clone());
                                    }
                                    *last_prompt = Some(m);
                                }
                            }
                        }
                    }
                    Some("response_item") => {
                        if let Some(p) = v.get("payload") {
                            let role = p.get("role").and_then(Value::as_str);
                            if matches!(role, Some("user" | "assistant")) {
                                *sampled_msgs += 1;
                            }
                            if role == Some("user") {
                                if let Some(arr) = p.get("content").and_then(Value::as_array) {
                                    for item in arr {
                                        if let Some(t) = item.get("text").and_then(Value::as_str) {
                                            let trimmed = t.trim_start();
                                            if trimmed.starts_with("<environment_context>")
                                                || trimmed.starts_with("# AGENTS.md")
                                                || trimmed.starts_with("<INSTRUCTIONS>")
                                            {
                                                continue;
                                            }
                                            if let Some(clean) = clean_prompt_snippet(trimmed) {
                                                if first_prompt.is_none() {
                                                    *first_prompt = Some(clean.clone());
                                                }
                                                *last_prompt = Some(clean);
                                            }
                                        }
                                    }
                                }
                            }
                        }
                    }
                    None => {
                        // Legacy flat header `{"id":"...","cwd":"..."}`
                        if session_id.is_none() {
                            *session_id = v
                                .get("id")
                                .and_then(Value::as_str)
                                .filter(|s| !s.is_empty())
                                .map(str::to_string);
                        }
                        if cwd.is_none() {
                            *cwd = v
                                .get("cwd")
                                .and_then(Value::as_str)
                                .filter(|s| !s.is_empty())
                                .map(str::to_string);
                        }
                    }
                    _ => {}
                }
                inspect_codex_ctx(&v, ctx_st);
            }
        };

        inspect_slice(
            &head,
            &mut session_id,
            &mut cwd,
            &mut branch,
            &mut first_prompt,
            &mut last_prompt,
            &mut started,
            &mut updated,
            &mut sampled_msgs,
            &mut ctx_st,
        );
        ctx_st.saw_event = false;
        ctx_st.reset_timing();
        inspect_slice(
            &tail,
            &mut session_id,
            &mut cwd,
            &mut branch,
            &mut first_prompt,
            &mut last_prompt,
            &mut started,
            &mut updated,
            &mut sampled_msgs,
            &mut ctx_st,
        );
        if !full && !ctx_st.saw_event {
            for &win_bytes in &TAIL_EXPAND_BYTES {
                if size <= TAIL_BYTES {
                    break;
                }
                let Some(expanded) = read_tail_lines(path, size, win_bytes) else {
                    break;
                };
                let mut probe = CtxParseState {
                    window: ctx_st.window,
                    ..Default::default()
                };
                for line in &expanded {
                    if let Ok(v) = serde_json::from_str::<Value>(line) {
                        inspect_codex_ctx(&v, &mut probe);
                    }
                }
                if probe.saw_event {
                    ctx_st = probe;
                    break;
                }
                if win_bytes >= size {
                    break;
                }
            }
        }

        let id = session_id.or_else(|| {
            let stem = path.file_stem()?.to_str()?;
            // rollout-2026-10-01T12-00-00-<uuid> -> extract trailing 36-char uuid if present
            if stem.len() >= 36 {
                let cand = &stem[stem.len() - 36..];
                if cand.chars().filter(|&c| c == '-').count() == 4 {
                    return Some(cand.to_string());
                }
            }
            Some(stem.to_string())
        })?;

        let title = titles.get(&id).cloned();
        if sampled_msgs == 0 && title.is_none() && first_prompt.is_none() {
            return None;
        }
        let messages = if full {
            sampled_msgs.max(1)
        } else {
            let ratio = (size as f64) / ((HEAD_BYTES + TAIL_BYTES) as f64);
            ((sampled_msgs as f64) * ratio).round().max(1.0) as u32
        };
        let project = cwd
            .as_deref()
            .and_then(|c| c.trim_end_matches(['/', '\\']).rsplit(['/', '\\']).next())
            .filter(|s| !s.is_empty())
            .unwrap_or("Codex")
            .to_string();
        let updated = updated.unwrap_or(mtime);
        let started = started.unwrap_or(updated);

        Some(SessionMeta {
            agent: "codex".into(),
            id,
            path: path.to_path_buf(),
            cwd,
            project,
            branch,
            title,
            first_prompt,
            last_prompt,
            started,
            updated,
            messages,
            ctx_used: ctx_st.used,
            ctx_window: ctx_st.window,
            ctx_reset: ctx_st.reset,
            continued_in: None,
            model: ctx_st.model,
            last_speed_tps_x10: ctx_st.last_speed_tps_x10,
            last_output_tokens: ctx_st.last_output_tokens,
            last_turn_ms: ctx_st.last_turn_ms,
            quota: ctx_st.quota,
            parent_id: None,
        })
    }

    fn delete_sessions(&self, metas: &[SessionMeta]) -> DeleteSessionsReport {
        let mut rep = DeleteSessionsReport::default();
        let roots = self.roots();
        if roots.is_empty() {
            for m in metas {
                rep.failed.push((
                    m.agent.clone(),
                    m.id.clone(),
                    "Codex home directory not found".into(),
                ));
            }
            return rep;
        }
        let mut deleted_ids: HashSet<String> = HashSet::new();
        for m in metas {
            if m.path.extension().and_then(|e| e.to_str()) != Some("jsonl")
                || !path_within_any(&m.path, &roots)
            {
                rep.failed.push((
                    m.agent.clone(),
                    m.id.clone(),
                    format!("unsafe Codex session path: {}", m.path.display()),
                ));
                continue;
            }
            if let Err(e) = remove_file_allow_missing(&m.path) {
                rep.failed.push((m.agent.clone(), m.id.clone(), e.to_string()));
                continue;
            }
            deleted_ids.insert(m.id.clone());
            rep.deleted.push((m.agent.clone(), m.id.clone()));
        }

        if !deleted_ids.is_empty() {
            if let Some(idx_path) = self.codex_home().map(|h| h.join("session_index.jsonl")) {
                if idx_path.is_file() {
                    if let Ok(body) = std::fs::read_to_string(&idx_path) {
                        let had_trailing_nl = body.ends_with('\n');
                        let mut changed = false;
                        let mut kept: Vec<&str> = Vec::new();
                        for line in body.lines() {
                            let drop_line = serde_json::from_str::<Value>(line)
                                .ok()
                                .and_then(|v| {
                                    v.get("id")
                                        .and_then(Value::as_str)
                                        .map(|id| deleted_ids.contains(id))
                                })
                                .unwrap_or(false);
                            if drop_line {
                                changed = true;
                            } else {
                                kept.push(line);
                            }
                        }
                        if changed {
                            let mut out = kept.join("\n");
                            if had_trailing_nl && !out.is_empty() {
                                out.push('\n');
                            }
                            let tmp = idx_path.with_extension("jsonl.tmp");
                            if std::fs::write(&tmp, out).is_ok() {
                                let _ = std::fs::rename(tmp, &idx_path);
                            }
                        }
                    }
                }
            }
        }
        rep
    }
}

// ============================================================================
// Antigravity CLI Provider (`~/.gemini/antigravity-cli/conversation_summaries.db`)
// ============================================================================

#[derive(Default)]
pub struct AntigravityProvider {
    custom_home: Option<PathBuf>,
}

impl AntigravityProvider {
    pub fn with_home(home: PathBuf) -> Self {
        Self {
            custom_home: Some(home),
        }
    }

    fn agy_home(&self) -> Option<PathBuf> {
        if let Some(h) = &self.custom_home {
            return Some(h.clone());
        }
        if let Some(h) = std::env::var_os("ANTIGRAVITY_CLI_HOME").filter(|s| !s.is_empty()) {
            return Some(PathBuf::from(h));
        }
        Some(home_dir()?.join(".gemini").join("antigravity-cli"))
    }
}

impl HistoryProvider for AntigravityProvider {
    fn agent(&self) -> &'static str {
        "agy"
    }

    fn roots(&self) -> Vec<PathBuf> {
        self.agy_home().into_iter().collect()
    }

    fn list_files(&self) -> Vec<PathBuf> {
        Vec::new()
    }

    fn parse_file(&self, _path: &Path, _mtime: i64, _size: u64) -> Option<SessionMeta> {
        None
    }

    fn extra_sessions(&self) -> Vec<SessionMeta> {
        let Some(home) = self.agy_home() else {
            return Vec::new();
        };
        let db_path = home.join("conversation_summaries.db");
        let mut out = if db_path.is_file() {
            read_antigravity_summaries_db(&home, &db_path)
        } else {
            Vec::new()
        };
        if out.is_empty() {
            let meta_path = home.join("cache").join("conversation_metadata.json");
            if meta_path.is_file() {
                out = read_antigravity_metadata_cache(&home, &meta_path);
            }
        }
        out
    }

    fn delete_sessions(&self, metas: &[SessionMeta]) -> DeleteSessionsReport {
        let mut rep = DeleteSessionsReport::default();
        let Some(home) = self.agy_home() else {
            for m in metas {
                rep.failed.push((
                    m.agent.clone(),
                    m.id.clone(),
                    "Antigravity home directory not found".into(),
                ));
            }
            return rep;
        };

        let mut valid_metas: Vec<&SessionMeta> = Vec::with_capacity(metas.len());
        for m in metas {
            if !is_safe_session_id(&m.id) {
                rep.failed.push((
                    m.agent.clone(),
                    m.id.clone(),
                    format!("unsafe Antigravity session id: {}", m.id),
                ));
            } else {
                valid_metas.push(m);
            }
        }
        if valid_metas.is_empty() {
            return rep;
        }

        let db_path = home.join("conversation_summaries.db");
        if db_path.is_file() {
            let ids: Vec<&str> = valid_metas.iter().map(|m| m.id.as_str()).collect();
            if let Err(e) = delete_antigravity_summaries_db(&db_path, &ids) {
                for m in valid_metas {
                    rep.failed
                        .push((m.agent.clone(), m.id.clone(), e.clone()));
                }
                return rep;
            }
        }

        let roots = [home.clone()];
        let mut deleted_ids: HashSet<String> = HashSet::new();
        for m in valid_metas {
            let pb_path = home.join("conversations").join(format!("{}.pb", m.id));
            if path_within_any(&pb_path, &roots) {
                if let Err(e) = remove_file_allow_missing(&pb_path) {
                    rep.failed.push((m.agent.clone(), m.id.clone(), e.to_string()));
                    continue;
                }
            }
            let brain_dir = home.join("brain").join(&m.id);
            if path_within_any(&brain_dir, &roots) {
                if let Err(e) = remove_dir_all_allow_missing(&brain_dir) {
                    rep.failed.push((m.agent.clone(), m.id.clone(), e.to_string()));
                    continue;
                }
            }
            deleted_ids.insert(m.id.clone());
            rep.deleted.push((m.agent.clone(), m.id.clone()));
        }

        if !deleted_ids.is_empty() {
            let meta_path = home.join("cache").join("conversation_metadata.json");
            if meta_path.is_file() {
                if let Ok(bytes) = std::fs::read(&meta_path) {
                    if let Ok(mut v) = serde_json::from_slice::<Value>(&bytes) {
                        if let Some(convs) =
                            v.get_mut("conversations").and_then(Value::as_object_mut)
                        {
                            let before = convs.len();
                            for id in &deleted_ids {
                                convs.remove(id);
                            }
                            if convs.len() != before {
                                if let Ok(out_bytes) = serde_json::to_vec(&v) {
                                    let tmp = meta_path.with_extension("json.tmp");
                                    if std::fs::write(&tmp, out_bytes).is_ok() {
                                        let _ = std::fs::rename(tmp, &meta_path);
                                    }
                                }
                            }
                        }
                    }
                }
            }
        }

        rep
    }
}

fn delete_antigravity_summaries_db(db_path: &Path, ids: &[&str]) -> Result<(), String> {
    if ids.is_empty() {
        return Ok(());
    }
    struct DbGuard(*mut libsqlite3_sys::sqlite3);
    impl Drop for DbGuard {
        fn drop(&mut self) {
            if !self.0.is_null() {
                unsafe {
                    libsqlite3_sys::sqlite3_close(self.0);
                }
            }
        }
    }
    struct StmtGuard(*mut libsqlite3_sys::sqlite3_stmt);
    impl Drop for StmtGuard {
        fn drop(&mut self) {
            if !self.0.is_null() {
                unsafe {
                    libsqlite3_sys::sqlite3_finalize(self.0);
                }
            }
        }
    }

    let sqlite_err = |db: *mut libsqlite3_sys::sqlite3, ctx: &str| -> String {
        if db.is_null() {
            return ctx.to_string();
        }
        unsafe {
            let ptr = libsqlite3_sys::sqlite3_errmsg(db);
            if ptr.is_null() {
                ctx.to_string()
            } else {
                let msg = std::ffi::CStr::from_ptr(ptr).to_string_lossy();
                format!("{ctx}: {msg}")
            }
        }
    };

    let cpath = std::ffi::CString::new(db_path.to_string_lossy().as_bytes())
        .map_err(|e| format!("invalid db path: {e}"))?;
    let mut db: *mut libsqlite3_sys::sqlite3 = std::ptr::null_mut();
    let rc = unsafe {
        libsqlite3_sys::sqlite3_open_v2(
            cpath.as_ptr(),
            &mut db,
            libsqlite3_sys::SQLITE_OPEN_READWRITE | libsqlite3_sys::SQLITE_OPEN_NOMUTEX,
            std::ptr::null(),
        )
    };
    let _db_guard = DbGuard(db);
    if rc != libsqlite3_sys::SQLITE_OK || db.is_null() {
        return Err(sqlite_err(db, "failed to open Antigravity summary DB"));
    }
    unsafe {
        libsqlite3_sys::sqlite3_busy_timeout(db, 1500);
    }

    let exec_sql = |sql: &std::ffi::CStr| -> Result<(), String> {
        let mut errmsg: *mut std::ffi::c_char = std::ptr::null_mut();
        let rc = unsafe {
            libsqlite3_sys::sqlite3_exec(
                db,
                sql.as_ptr(),
                None,
                std::ptr::null_mut(),
                &mut errmsg,
            )
        };
        if !errmsg.is_null() {
            unsafe {
                libsqlite3_sys::sqlite3_free(errmsg as *mut std::ffi::c_void);
            }
        }
        if rc != libsqlite3_sys::SQLITE_OK {
            Err(sqlite_err(db, "sqlite exec failed"))
        } else {
            Ok(())
        }
    };

    exec_sql(c"BEGIN IMMEDIATE")?;

    let sql = c"DELETE FROM conversation_summaries WHERE conversation_id = ?1 AND app_data_dir = 'antigravity-cli'";
    let mut stmt: *mut libsqlite3_sys::sqlite3_stmt = std::ptr::null_mut();
    let prep = unsafe {
        libsqlite3_sys::sqlite3_prepare_v2(db, sql.as_ptr(), -1, &mut stmt, std::ptr::null_mut())
    };
    let _stmt_guard = StmtGuard(stmt);
    if prep != libsqlite3_sys::SQLITE_OK || stmt.is_null() {
        let _ = exec_sql(c"ROLLBACK");
        return Err(sqlite_err(db, "failed to prepare delete statement"));
    }

    for id in ids {
        unsafe {
            libsqlite3_sys::sqlite3_reset(stmt);
            libsqlite3_sys::sqlite3_clear_bindings(stmt);
            let bind_rc = libsqlite3_sys::sqlite3_bind_text(
                stmt,
                1,
                id.as_ptr() as *const std::ffi::c_char,
                id.len() as i32,
                None,
            );
            if bind_rc != libsqlite3_sys::SQLITE_OK {
                let _ = exec_sql(c"ROLLBACK");
                return Err(sqlite_err(db, "failed to bind conversation_id"));
            }
            let step_rc = libsqlite3_sys::sqlite3_step(stmt);
            if step_rc != libsqlite3_sys::SQLITE_DONE {
                let _ = exec_sql(c"ROLLBACK");
                return Err(sqlite_err(db, "failed to delete conversation summary"));
            }
        }
    }

    exec_sql(c"COMMIT")
}

fn decode_workspace_uri(raw: &str) -> Option<String> {
    let trimmed = raw.trim();
    let path_raw = trimmed.strip_prefix("file://").unwrap_or(trimmed);
    if path_raw.is_empty() {
        return None;
    }
    let bytes = path_raw.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' && i + 2 < bytes.len() {
            if let Ok(hex_str) = std::str::from_utf8(&bytes[i + 1..i + 3]) {
                if let Ok(b) = u8::from_str_radix(hex_str, 16) {
                    out.push(b);
                    i += 3;
                    continue;
                }
            }
        }
        out.push(bytes[i]);
        i += 1;
    }
    let decoded = String::from_utf8(out).ok()?;
    let final_path = if cfg!(windows) && decoded.starts_with('/') && decoded.as_bytes().get(2) == Some(&b':') {
        decoded[1..].to_string()
    } else {
        decoded
    };
    (!final_path.is_empty()).then_some(final_path)
}

fn first_workspace_from_json_array(raw: &str) -> Option<String> {
    let arr = serde_json::from_str::<Vec<String>>(raw).ok()?;
    arr.first().and_then(|u| decode_workspace_uri(u))
}

struct AgyRawSummary<'a> {
    id: String,
    title: String,
    preview: String,
    step_count: i64,
    cwd: Option<String>,
    updated_raw: &'a str,
    started_raw: &'a str,
}

fn agy_model_context_window(model: &str) -> u64 {
    let ml = model.to_ascii_lowercase();
    if ml.contains("[2m]") || ml.contains("2m") {
        2_000_000
    } else if ml.contains("claude") {
        claude_model_context_window(model)
    } else if ml.contains("gpt-4o") || ml.contains("o1") || ml.contains("o3") {
        200_000
    } else {
        // Antigravity Gemini models default to a 1M context window.
        1_000_000
    }
}

fn agy_transcript_path(home: &Path, id: &str) -> PathBuf {
    home.join("brain")
        .join(id)
        .join(".system_generated")
        .join("logs")
        .join("transcript.jsonl")
}

/// Telemetry parsed from an Antigravity CLI `transcript.jsonl` tail.
#[derive(Debug, Clone, Default)]
struct AgyTranscriptTelemetry {
    ctx_used: Option<u64>,
    ctx_window: Option<u64>,
    ctx_reset: bool,
    model: Option<String>,
    last_speed_tps_x10: Option<u32>,
    last_output_tokens: Option<u64>,
    last_turn_ms: Option<u64>,
}

/// Read default model from `~/.gemini/antigravity-cli/settings.json` (cached by mtime/size)
/// so fresh Antigravity sessions before turn 1 still display the configured model.
pub fn load_antigravity_settings_model() -> Option<String> {
    use std::sync::{Mutex, OnceLock};
    type Cache = (Option<(i64, u64)>, Option<String>);
    static CACHE: OnceLock<Mutex<Option<Cache>>> = OnceLock::new();

    let home = std::env::var_os("ANTIGRAVITY_CLI_HOME")
        .filter(|s| !s.is_empty())
        .map(PathBuf::from)
        .or_else(|| home_dir().map(|h| h.join(".gemini").join("antigravity-cli")))?;
    let path = home.join("settings.json");
    let stamp = file_stamp(&path);

    let cache = CACHE.get_or_init(|| Mutex::new(None));
    if let Ok(g) = cache.lock() {
        if let Some((cs, m)) = g.as_ref() {
            if *cs == stamp {
                return m.clone();
            }
        }
    }

    let model = std::fs::read_to_string(&path)
        .ok()
        .and_then(|s| serde_json::from_str::<Value>(&s).ok())
        .and_then(|v| {
            v.get("model")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_string)
        });
    if let Ok(mut g) = cache.lock() {
        *g = Some((stamp, model.clone()));
    }
    model
}

fn pick_antigravity_group_idx(groups: &[QuotaGroup], active_model: Option<&str>) -> usize {
    if groups.len() <= 1 {
        return 0;
    }
    let ml = active_model.unwrap_or("").to_ascii_lowercase();
    let want_3p = ml.contains("claude")
        || ml.contains("gpt")
        || ml.contains("opus")
        || ml.contains("sonnet")
        || ml.contains("haiku");
    groups
        .iter()
        .position(|g| {
            let gl = g.name.to_ascii_lowercase();
            if want_3p {
                gl.contains("claude") || gl.contains("gpt")
            } else {
                gl.contains("gemini")
            }
        })
        .unwrap_or(0)
}

/// Re-select `primary` (5h) and `secondary` (7d) from `q.groups` for `active_model`.
pub fn select_antigravity_quota_for_model(
    q: &SubscriptionQuota,
    active_model: Option<&str>,
) -> SubscriptionQuota {
    if q.groups.is_empty() {
        return q.clone();
    }
    let idx = pick_antigravity_group_idx(&q.groups, active_model);
    let grp = &q.groups[idx];
    let primary = grp
        .windows
        .iter()
        .find(|w| w.label == "5h")
        .or_else(|| grp.windows.first())
        .cloned()
        .unwrap_or_else(|| q.primary.clone());
    let secondary = grp
        .windows
        .iter()
        .find(|w| w.label != primary.label)
        .cloned();
    SubscriptionQuota {
        plan: Some(grp.name.clone()),
        primary,
        secondary,
        groups: q.groups.clone(),
        updated_at: q.updated_at,
    }
}

/// Parse the structured JSON output of `agy -p "/usage" --output-format json`.
pub fn parse_antigravity_usage_json(
    raw: &str,
    active_model: Option<&str>,
) -> Option<SubscriptionQuota> {
    let v: Value = serde_json::from_str(raw.trim()).ok()?;
    let arr = v
        .pointer("/command/data/groups")
        .and_then(Value::as_array)?;
    let mut groups = Vec::new();
    for g in arr {
        let name = g
            .get("name")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or("Models")
            .to_string();
        let Some(buckets) = g.get("buckets").and_then(Value::as_array) else {
            continue;
        };
        let mut windows = Vec::new();
        for b in buckets {
            let Some(rem) = b.get("remaining_fraction").and_then(Value::as_f64) else {
                continue;
            };
            if !rem.is_finite() {
                continue;
            }
            let used_pct = ((1.0 - rem.clamp(0.0, 1.0)) * 100.0).round().clamp(0.0, 100.0) as u8;
            let raw_win = b
                .get("window")
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_ascii_lowercase();
            let label = match raw_win.as_str() {
                "5h" | "five_hour" => "5h".to_string(),
                "weekly" | "7d" => "7d".to_string(),
                other if !other.is_empty() => other.to_string(),
                _ => b
                    .get("name")
                    .and_then(Value::as_str)
                    .unwrap_or("quota")
                    .to_string(),
            };
            let resets_at = b
                .get("reset_time")
                .and_then(Value::as_str)
                .and_then(parse_iso_secs);
            windows.push(QuotaWindow {
                label,
                used_pct,
                resets_at,
            });
        }
        // Order 5h first, then 7d/weekly so callers have a predictable layout.
        windows.sort_by_key(|w| match w.label.as_str() {
            "5h" => 0,
            "7d" => 1,
            _ => 2,
        });
        if !windows.is_empty() {
            groups.push(QuotaGroup { name, windows });
        }
    }
    if groups.is_empty() {
        return None;
    }
    let idx = pick_antigravity_group_idx(&groups, active_model);
    let grp = &groups[idx];
    let primary = grp
        .windows
        .iter()
        .find(|w| w.label == "5h")
        .or_else(|| grp.windows.first())?
        .clone();
    let secondary = grp
        .windows
        .iter()
        .find(|w| w.label != primary.label)
        .cloned();
    Some(SubscriptionQuota {
        plan: Some(grp.name.clone()),
        primary,
        secondary,
        groups,
        updated_at: now_unix_secs(),
    })
}

fn find_cli_binary(name: &str) -> Option<PathBuf> {
    let mut dirs: Vec<PathBuf> = std::env::var_os("PATH")
        .map(|p| std::env::split_paths(&p).collect())
        .unwrap_or_default();
    if let Some(h) = home_dir() {
        dirs.push(h.join(".local/bin"));
        dirs.push(h.join(".cargo/bin"));
        dirs.push(h.join(".npm-global/bin"));
    }
    #[cfg(target_os = "macos")]
    {
        dirs.push(PathBuf::from("/opt/homebrew/bin"));
        dirs.push(PathBuf::from("/usr/local/bin"));
    }
    for d in dirs {
        let p = d.join(name);
        if p.is_file() {
            return Some(p);
        }
        #[cfg(windows)]
        for ext in ["exe", "cmd", "bat"] {
            let pw = d.join(format!("{name}.{ext}"));
            if pw.is_file() {
                return Some(pw);
            }
        }
    }
    None
}

/// Query live Antigravity subscription quota via the documented read-only print-mode slash command
/// `agy -p "/usage" --output-format json` (zero turns, zero quota spend, no conversation created).
pub fn fetch_antigravity_quota(active_model: Option<&str>) -> Option<SubscriptionQuota> {
    use std::process::{Command, Stdio};
    let bin = find_cli_binary("agy")?;
    let mut cmd = Command::new(bin);
    cmd.args(["-p", "/usage", "--output-format", "json"])
        .stdin(Stdio::null())
        .stderr(Stdio::null());
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        cmd.creation_flags(0x0800_0000); // CREATE_NO_WINDOW
    }
    let out = cmd.output().ok()?;
    if !out.status.success() {
        return None;
    }
    let text = String::from_utf8_lossy(&out.stdout);
    parse_antigravity_usage_json(&text, active_model)
}

/// Parse context usage, active model, and turn speed from an Antigravity CLI transcript.
/// Cached by `(mtime, size)` so repeated history scans incur zero redundant I/O.
fn parse_antigravity_transcript_telemetry(path: &Path) -> AgyTranscriptTelemetry {
    use std::sync::{Mutex, OnceLock};
    type Entry = (i64, u64, AgyTranscriptTelemetry);
    static CACHE: OnceLock<Mutex<HashMap<PathBuf, Entry>>> = OnceLock::new();

    let Ok(md) = std::fs::metadata(path) else {
        return AgyTranscriptTelemetry::default();
    };
    let size = md.len();
    if size == 0 {
        return AgyTranscriptTelemetry::default();
    }
    let mtime_ms = md
        .modified()
        .ok()
        .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
        .map(|d| d.as_millis() as i64)
        .unwrap_or(0);

    let cache = CACHE.get_or_init(|| Mutex::new(HashMap::new()));
    if let Ok(g) = cache.lock() {
        if let Some((cm, cs, tel)) = g.get(path) {
            if *cm == mtime_ms && *cs == size {
                return tel.clone();
            }
        }
    }

    let mut out = AgyTranscriptTelemetry::default();

    for &win_bytes in &[TAIL_BYTES, TAIL_EXPAND_BYTES[0], TAIL_EXPAND_BYTES[1]] {
        let Some(lines) = read_tail_lines(path, size, win_bytes) else {
            break;
        };
        let mut saw = false;
        let mut u_cur: Option<u64> = None;
        let mut w_cur: Option<u64> = None;
        let mut r_cur = false;
        let mut m_cur: Option<String> = None;

        // Track latest PLANNER_RESPONSE with output_tokens > 0 and its immediately following GENERIC step.
        // `(created_ms, out_tok, is_done, has_subsec)`
        let mut pending_pr: Option<(i64, u64, bool, bool)> = None;
        let mut best_speed: Option<(u32, u64, u64)> = None; // (tps_x10, out_tok, elapsed_ms)

        for line in &lines {
            let Ok(v) = serde_json::from_str::<Value>(line) else {
                continue;
            };
            let step_type = v.get("type").and_then(Value::as_str);
            let step_ts_str = v
                .get("created_at")
                .or_else(|| v.get("timestamp"))
                .and_then(Value::as_str);
            let step_ts_ms = step_ts_str.and_then(parse_iso_ms);
            let step_has_subsec = step_ts_str.is_some_and(ts_has_subsec);

            // Only a `GENERIC` (tool-execution) step immediately following a `PLANNER_RESPONSE`
            // marks completion of that model step. Never measure across `USER_INPUT` (user reading
            // time), `SYSTEM_MESSAGE` (async task wait), `ERROR_MESSAGE`, or `CHECKPOINT`.
            if let Some((pr_ms, pr_out, _, pr_subsec)) = pending_pr.take() {
                if step_type == Some("GENERIC") {
                    if let Some(next_ms) = step_ts_ms {
                        if next_ms > pr_ms {
                            let dt_ms = (next_ms - pr_ms) as u64;
                            // Whole-second timestamps have up to ±1s quantization error; require >=2s.
                            let min_dt = if pr_subsec && step_has_subsec {
                                200
                            } else {
                                2_000
                            };
                            if dt_ms >= min_dt {
                                if let Some(tps_x10) = compute_tps_x10(pr_out, dt_ms) {
                                    best_speed = Some((tps_x10, pr_out, dt_ms));
                                }
                            }
                        }
                    }
                }
            }

            match step_type {
                Some("PLANNER_RESPONSE") => {
                    if let Some(m) = v
                        .get("model")
                        .and_then(Value::as_str)
                        .filter(|s| !s.is_empty())
                    {
                        m_cur = Some(m.to_string());
                        w_cur = Some(agy_model_context_window(m));
                    }
                    let input = v.get("input_tokens").and_then(Value::as_u64).unwrap_or(0);
                    let cache_read = v
                        .get("cache_read_tokens")
                        .and_then(Value::as_u64)
                        .unwrap_or(0);
                    let sum = input.saturating_add(cache_read);
                    if sum > 0 {
                        u_cur = Some(sum);
                        r_cur = false;
                        saw = true;
                    }
                    let out_tok = v.get("output_tokens").and_then(Value::as_u64).unwrap_or(0);
                    if out_tok > 0 {
                        if let Some(ts_ms) = step_ts_ms {
                            let is_done = v
                                .get("status")
                                .and_then(Value::as_str)
                                .is_none_or(|s| s.eq_ignore_ascii_case("DONE"));
                            pending_pr = Some((ts_ms, out_tok, is_done, step_has_subsec));
                        }
                    }
                }
                Some("CHECKPOINT") => {
                    // Compaction checkpoint: discard pre-compact prompt tokens and keep the
                    // compacted summary size (`output_tokens`) until the next planner turn.
                    let out = v
                        .get("output_tokens")
                        .and_then(Value::as_u64)
                        .filter(|&n| n > 0);
                    u_cur = out;
                    r_cur = true;
                    saw = true;
                    pending_pr = None;
                }
                _ => {}
            }
        }

        // Fallback for the final PLANNER_RESPONSE at the end of a turn (no subsequent GENERIC step):
        // Antigravity flushes transcript.jsonl when the final DONE response finishes, so `mtime_ms - pr_ms`
        // tracks the real turn duration. Guard with >=2s for integer-second `created_at` and <=180s to
        // reject sub-second rounding spikes or files touched later by external tools.
        if let Some((pr_ms, pr_out, true, pr_subsec)) = pending_pr {
            if mtime_ms > pr_ms {
                let dt_ms = (mtime_ms - pr_ms) as u64;
                let min_dt = if pr_subsec { 200 } else { 2_000 };
                if (min_dt..=180_000).contains(&dt_ms) {
                    if let Some(tps_x10) = compute_tps_x10(pr_out, dt_ms) {
                        best_speed = Some((tps_x10, pr_out, dt_ms));
                    }
                }
            }
        }

        if saw || win_bytes >= size {
            out.ctx_used = u_cur;
            out.ctx_window = w_cur;
            out.ctx_reset = r_cur;
            out.model = m_cur;
            if let Some((tps_x10, out_tok, dt_ms)) = best_speed {
                out.last_speed_tps_x10 = Some(tps_x10);
                out.last_output_tokens = Some(out_tok);
                out.last_turn_ms = Some(dt_ms);
            }
            break;
        }
    }

    if let Ok(mut g) = cache.lock() {
        if g.len() > 1024 {
            g.clear();
        }
        g.insert(path.to_path_buf(), (mtime_ms, size, out.clone()));
    }
    out
}

pub fn agy_transcript_path_for_session(session_id: &str) -> Option<PathBuf> {
    let sid = session_id.trim();
    if sid.is_empty() {
        return None;
    }
    let home = std::env::var_os("ANTIGRAVITY_CLI_HOME")
        .filter(|s| !s.is_empty())
        .map(PathBuf::from)
        .or_else(|| home_dir().map(|h| h.join(".gemini").join("antigravity-cli")))?;
    let p = agy_transcript_path(&home, sid);
    p.is_file().then_some(p)
}

/// Background task record parsed from an Antigravity CLI `transcript.jsonl`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AgyTranscriptTask {
    pub task_id: String,
    pub command: String,
    pub log_path: Option<PathBuf>,
    pub started_secs: Option<u64>,
    pub running: bool,
    pub pid_hint: Option<u32>,
}

fn unwrap_agy_cmd_arg(raw: &str) -> String {
    let trimmed = raw.trim();
    if trimmed.starts_with('"') && trimmed.ends_with('"') && trimmed.len() >= 2 {
        if let Ok(unwrapped) = serde_json::from_str::<String>(trimmed) {
            return unwrapped;
        }
    }
    trimmed.to_string()
}

fn split_shell_clauses(cmd: &str) -> Vec<&str> {
    let bytes = cmd.as_bytes();
    let mut out = Vec::new();
    let mut start = 0usize;
    let mut i = 0usize;
    let mut in_single = false;
    let mut in_double = false;
    let mut escaped = false;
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
            if b == b';' {
                out.push(&cmd[start..i]);
                start = i + 1;
            } else if i + 1 < bytes.len()
                && ((b == b'&' && bytes[i + 1] == b'&') || (b == b'|' && bytes[i + 1] == b'|'))
            {
                out.push(&cmd[start..i]);
                i += 2;
                start = i;
                continue;
            }
        }
        i += 1;
    }
    if start <= cmd.len() {
        out.push(&cmd[start..]);
    }
    out
}

/// Find the byte index of an unquoted background `&` operator (not `&&`, `>&`, `<&`, `&>`).
fn find_bg_ampersand(s: &str) -> Option<usize> {
    let bytes = s.as_bytes();
    let mut i = 0usize;
    let mut in_single = false;
    let mut in_double = false;
    let mut escaped = false;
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
        if !in_single && !in_double && b == b'&' {
            let prev = i.checked_sub(1).map(|p| bytes[p]);
            let next = bytes.get(i + 1).copied();
            if prev != Some(b'&')
                && next != Some(b'&')
                && prev != Some(b'>')
                && prev != Some(b'<')
                && next != Some(b'>')
            {
                return Some(i);
            }
        }
        i += 1;
    }
    None
}

fn strip_shell_redirections(s: &str) -> String {
    let bytes = s.as_bytes();
    let mut out = String::with_capacity(s.len());
    let mut i = 0usize;
    let mut in_single = false;
    let mut in_double = false;
    let mut escaped = false;
    while i < bytes.len() {
        let b = bytes[i];
        if escaped {
            escaped = false;
            out.push(b as char);
            i += 1;
            continue;
        }
        if b == b'\\' && !in_single {
            escaped = true;
            out.push(b as char);
            i += 1;
            continue;
        }
        if b == b'\'' && !in_double {
            in_single = !in_single;
            out.push(b as char);
            i += 1;
            continue;
        }
        if b == b'"' && !in_single {
            in_double = !in_double;
            out.push(b as char);
            i += 1;
            continue;
        }
        if !in_single && !in_double {
            // Optional fd prefix (`0`/`1`/`2`) immediately followed by `>` or `<` (only at token boundary).
            let at_tok_start = i == 0 || bytes[i - 1].is_ascii_whitespace();
            let fd_redir = at_tok_start
                && b.is_ascii_digit()
                && bytes.get(i + 1).is_some_and(|&n| n == b'>' || n == b'<');
            let amp_redir = at_tok_start && b == b'&' && bytes.get(i + 1) == Some(&b'>');
            let is_redir = fd_redir || amp_redir || b == b'>' || b == b'<';
            if is_redir {
                if fd_redir || amp_redir {
                    i += 2;
                } else {
                    i += 1;
                }
                if i < bytes.len() && (bytes[i] == b'>' || bytes[i] == b'&') {
                    i += 1;
                }
                // Handle `2>&1` vs `> /path/to/file`
                while i < bytes.len() && bytes[i].is_ascii_whitespace() {
                    i += 1;
                }
                let mut t_single = false;
                let mut t_double = false;
                let mut t_esc = false;
                while i < bytes.len() {
                    let tb = bytes[i];
                    if t_esc {
                        t_esc = false;
                        i += 1;
                        continue;
                    }
                    if tb == b'\\' && !t_single {
                        t_esc = true;
                        i += 1;
                        continue;
                    }
                    if tb == b'\'' && !t_double {
                        t_single = !t_single;
                        i += 1;
                        continue;
                    }
                    if tb == b'"' && !t_single {
                        t_double = !t_double;
                        i += 1;
                        continue;
                    }
                    if !t_single && !t_double && tb.is_ascii_whitespace() {
                        break;
                    }
                    i += 1;
                }
                continue;
            }
        }
        // Preserve multi-byte UTF-8 safely via char slicing.
        let ch = s[i..].chars().next().unwrap();
        out.push(ch);
        i += ch.len_utf8();
    }
    out.split_whitespace().collect::<Vec<_>>().join(" ")
}

fn extract_detached_bg_command(cmd: &str) -> Option<String> {
    for clause in split_shell_clauses(cmd) {
        let trimmed = clause.trim();
        if trimmed.is_empty() {
            continue;
        }
        let bg_pos = find_bg_ampersand(trimmed);
        let lower = trimmed.to_ascii_lowercase();
        let has_bg_launcher = lower.starts_with("nohup ")
            || lower.contains(" nohup ")
            || lower.starts_with("setsid ")
            || lower.contains(" setsid ");
        if bg_pos.is_none() && !has_bg_launcher {
            continue;
        }
        let before_amp = bg_pos.map_or(trimmed, |p| &trimmed[..p]).trim();
        let mut inner = before_amp
            .strip_prefix('(')
            .and_then(|s| s.strip_suffix(')'))
            .unwrap_or(before_amp)
            .trim();
        for prefix in ["nohup ", "setsid "] {
            if let Some(rest) = inner.strip_prefix(prefix) {
                inner = rest.trim();
            }
        }
        let cleaned = strip_shell_redirections(inner);
        if !cleaned.is_empty() {
            return Some(cleaned);
        }
    }
    None
}

fn parse_agy_pid_hint(content: &str) -> Option<u32> {
    for line in content.lines() {
        let t = line.trim();
        if let Some(rest) = t.strip_prefix("PID=").or_else(|| t.strip_prefix("pid=")) {
            let digits: String = rest.chars().take_while(|c| c.is_ascii_digit()).collect();
            if let Ok(pid) = digits.parse::<u32>() {
                if pid > 1 {
                    return Some(pid);
                }
            }
        }
    }
    None
}

fn parse_agy_exited_nonzero(content: &str) -> bool {
    if let Some(pos) = content.find("Command exited with code ") {
        let after = &content[pos + "Command exited with code ".len()..];
        let digits: String = after
            .chars()
            .take_while(|c| c.is_ascii_digit() || *c == '-')
            .collect();
        if let Ok(code) = digits.parse::<i32>() {
            return code != 0;
        }
    }
    false
}

fn parse_agy_bg_start(content: &str) -> Option<(String, String, Option<PathBuf>)> {
    let id_marker = "Tool is running as a background task with task id: ";
    let id_pos = content.find(id_marker)?;
    let after_id = &content[id_pos + id_marker.len()..];
    let raw_id = after_id.lines().next()?.trim();
    let task_id = raw_id.rsplit('/').next().unwrap_or(raw_id).trim();
    if task_id.is_empty() {
        return None;
    }

    let desc_marker = "\nTask Description: ";
    let command = if let Some(dp) = content.find(desc_marker) {
        let after_desc = &content[dp + desc_marker.len()..];
        let end = after_desc
            .find("\nTask logs are available at:")
            .or_else(|| after_desc.find("\nYOU MUST TAKE ONE OF"))
            .unwrap_or(after_desc.len());
        after_desc[..end].trim().to_string()
    } else {
        task_id.to_string()
    };

    let log_marker = "Task logs are available at: file://";
    let log_path = content.find(log_marker).and_then(|lp| {
        let after_log = &content[lp + log_marker.len()..];
        let p = after_log.lines().next()?.trim();
        (!p.is_empty()).then(|| PathBuf::from(p))
    });

    Some((task_id.to_string(), command, log_path))
}

fn parse_agy_bg_finish_id(content: &str) -> Option<String> {
    let lower = content.to_ascii_lowercase();
    let is_still_running = lower.contains("still running");
    let is_terminal = lower.contains("finished with")
        || lower.contains("was canceled")
        || lower.contains("was cancelled")
        || lower.contains("failed with")
        || lower.contains("completed with")
        || lower.contains("exited with");
    if is_still_running && !is_terminal {
        return None;
    }
    if let Some(sp) = content.find("sender=") {
        let after = &content[sp + "sender=".len()..];
        let sender = after.split_whitespace().next()?;
        let tid = sender.rsplit('/').next().unwrap_or(sender).trim();
        if tid.starts_with("task-") {
            return Some(tid.to_string());
        }
    }
    if let Some(tp) = content.find("Task id \"") {
        let after = &content[tp + "Task id \"".len()..];
        if let Some(end) = after.find('"') {
            let full = &after[..end];
            let tid = full.rsplit('/').next().unwrap_or(full).trim();
            if tid.starts_with("task-") {
                return Some(tid.to_string());
            }
        }
    }
    None
}

/// Parse active and finished background tasks from an Antigravity CLI `transcript.jsonl`.
/// Cached by `(mtime_ms, size)` so repeated polling incurs zero redundant disk reads.
pub fn parse_agy_background_tasks(path: &Path) -> Vec<AgyTranscriptTask> {
    use std::sync::{Mutex, OnceLock};
    type CacheEntry = (i64, u64, Vec<AgyTranscriptTask>);
    static CACHE: OnceLock<Mutex<HashMap<PathBuf, CacheEntry>>> = OnceLock::new();

    if path.extension().and_then(|e| e.to_str()) != Some("jsonl") {
        return Vec::new();
    }
    let Ok(md) = std::fs::metadata(path) else {
        return Vec::new();
    };
    let size = md.len();
    if size == 0 {
        return Vec::new();
    }
    let mtime_ms = md
        .modified()
        .ok()
        .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
        .map(|d| d.as_millis() as i64)
        .unwrap_or(0);

    let cache = CACHE.get_or_init(|| Mutex::new(HashMap::new()));
    if let Ok(g) = cache.lock() {
        if let Some((cm, cs, cached)) = g.get(path) {
            if *cm == mtime_ms && *cs == size {
                return cached.clone();
            }
        }
    }

    let max_scan = 4 * 1024 * 1024_u64;
    let lines = read_tail_lines(path, size, max_scan).unwrap_or_default();
    let mut tasks: Vec<AgyTranscriptTask> = Vec::new();
    let mut idx_by_id: HashMap<String, usize> = HashMap::new();
    let mut pending_tool_slots: Vec<Option<usize>> = Vec::new();

    for line in &lines {
        let Ok(v) = serde_json::from_str::<Value>(line) else {
            continue;
        };
        let Some(kind) = v.get("type").and_then(Value::as_str) else {
            continue;
        };
        let step_ts = v
            .get("created_at")
            .or_else(|| v.get("timestamp"))
            .and_then(Value::as_str)
            .and_then(parse_iso_secs)
            .and_then(|s| u64::try_from(s).ok());

        if kind == "PLANNER_RESPONSE" {
            pending_tool_slots.clear();
            let Some(tool_calls) = v.get("tool_calls").and_then(Value::as_array) else {
                continue;
            };
            let step_idx = v.get("step_index").and_then(Value::as_u64).unwrap_or(0);
            for (tc_idx, tc) in tool_calls.iter().enumerate() {
                let name = tc
                    .get("name")
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .to_ascii_lowercase();
                if !matches!(
                    name.as_str(),
                    "run_command"
                        | "run_shell_command"
                        | "execute_command"
                        | "shell_command"
                        | "bash"
                ) {
                    pending_tool_slots.push(None);
                    continue;
                }
                let Some(args) = tc.get("args") else {
                    pending_tool_slots.push(None);
                    continue;
                };
                let Some(raw_cmd) = args
                    .get("CommandLine")
                    .or_else(|| args.get("command"))
                    .or_else(|| args.get("cmd"))
                    .and_then(Value::as_str)
                else {
                    pending_tool_slots.push(None);
                    continue;
                };
                let cmd_unwrapped = unwrap_agy_cmd_arg(raw_cmd);
                let Some(bg_cmd) = extract_detached_bg_command(&cmd_unwrapped) else {
                    pending_tool_slots.push(None);
                    continue;
                };
                let tid = format!("detached-{step_idx}-{tc_idx}");
                let i = tasks.len();
                idx_by_id.insert(tid.clone(), i);
                tasks.push(AgyTranscriptTask {
                    task_id: tid,
                    command: bg_cmd,
                    log_path: None,
                    started_secs: step_ts,
                    running: true,
                    pid_hint: None,
                });
                pending_tool_slots.push(Some(i));
            }
            continue;
        }

        let Some(content) = v.get("content").and_then(Value::as_str) else {
            continue;
        };
        if kind == "GENERIC" {
            let slot = if pending_tool_slots.is_empty() {
                None
            } else {
                pending_tool_slots.remove(0)
            };
            if let Some((task_id, command, log_path)) = parse_agy_bg_start(content) {
                if let Some(di) = slot {
                    if tasks[di].command == command {
                        tasks[di].running = false;
                    }
                }
                if let Some(&existing_i) = idx_by_id.get(&task_id) {
                    tasks[existing_i].command = command;
                    tasks[existing_i].log_path = log_path;
                    tasks[existing_i].started_secs = step_ts;
                    tasks[existing_i].running = true;
                } else {
                    let i = tasks.len();
                    idx_by_id.insert(task_id.clone(), i);
                    tasks.push(AgyTranscriptTask {
                        task_id,
                        command,
                        log_path,
                        started_secs: step_ts,
                        running: true,
                        pid_hint: None,
                    });
                }
            } else if let Some(di) = slot {
                if parse_agy_exited_nonzero(content) {
                    tasks[di].running = false;
                } else if let Some(pid) = parse_agy_pid_hint(content) {
                    tasks[di].pid_hint = Some(pid);
                }
            }
        } else if kind == "SYSTEM_MESSAGE" {
            if let Some(tid) = parse_agy_bg_finish_id(content) {
                if let Some(&i) = idx_by_id.get(&tid) {
                    tasks[i].running = false;
                }
            }
        }
    }

    if let Ok(mut g) = cache.lock() {
        if g.len() > 512 {
            g.clear();
        }
        g.insert(path.to_path_buf(), (mtime_ms, size, tasks.clone()));
    }
    tasks
}

fn build_antigravity_meta(
    home: &Path,
    fallback_path: &Path,
    raw: AgyRawSummary<'_>,
) -> Option<SessionMeta> {
    let AgyRawSummary {
        id,
        title,
        preview,
        step_count,
        cwd,
        updated_raw,
        started_raw,
    } = raw;
    if id.is_empty() {
        return None;
    }
    let title_clean = clean_prompt_snippet(&title);
    let preview_clean = clean_prompt_snippet(&preview);
    if title_clean.is_none() && preview_clean.is_none() && step_count <= 0 {
        return None;
    }
    let transcript = agy_transcript_path(home, &id);
    let tel = if transcript.is_file() {
        parse_antigravity_transcript_telemetry(&transcript)
    } else {
        AgyTranscriptTelemetry::default()
    };
    let pb_path = home.join("conversations").join(format!("{id}.pb"));
    let path = if transcript.is_file() {
        transcript
    } else if pb_path.exists() {
        pb_path
    } else {
        fallback_path.to_path_buf()
    };
    let updated = parse_iso_secs(updated_raw).unwrap_or_else(now_unix_secs);
    let started = parse_iso_secs(started_raw).unwrap_or(updated);
    let project = cwd
        .as_deref()
        .and_then(|c| c.trim_end_matches(['/', '\\']).rsplit(['/', '\\']).next())
        .filter(|s| !s.is_empty())
        .unwrap_or("Antigravity")
        .to_string();
    Some(SessionMeta {
        agent: "agy".into(),
        id,
        path,
        cwd,
        project,
        branch: None,
        title: title_clean,
        first_prompt: preview_clean.clone(),
        last_prompt: preview_clean,
        started,
        updated,
        messages: (step_count.max(1)) as u32,
        ctx_used: tel.ctx_used,
        ctx_window: tel.ctx_window,
        ctx_reset: tel.ctx_reset,
        continued_in: None,
        model: tel.model,
        last_speed_tps_x10: tel.last_speed_tps_x10,
        last_output_tokens: tel.last_output_tokens,
        last_turn_ms: tel.last_turn_ms,
        quota: None,
        parent_id: None,
    })
}

fn read_antigravity_summaries_db(home: &Path, db_path: &Path) -> Vec<SessionMeta> {
    struct DbGuard(*mut libsqlite3_sys::sqlite3);
    impl Drop for DbGuard {
        fn drop(&mut self) {
            if !self.0.is_null() {
                unsafe {
                    libsqlite3_sys::sqlite3_close(self.0);
                }
            }
        }
    }
    struct StmtGuard(*mut libsqlite3_sys::sqlite3_stmt);
    impl Drop for StmtGuard {
        fn drop(&mut self) {
            if !self.0.is_null() {
                unsafe {
                    libsqlite3_sys::sqlite3_finalize(self.0);
                }
            }
        }
    }

    let Ok(cpath) = std::ffi::CString::new(db_path.to_string_lossy().as_bytes()) else {
        return Vec::new();
    };
    let mut db: *mut libsqlite3_sys::sqlite3 = std::ptr::null_mut();
    let rc = unsafe {
        libsqlite3_sys::sqlite3_open_v2(
            cpath.as_ptr(),
            &mut db,
            libsqlite3_sys::SQLITE_OPEN_READONLY | libsqlite3_sys::SQLITE_OPEN_NOMUTEX,
            std::ptr::null(),
        )
    };
    let _db_guard = DbGuard(db);
    if rc != libsqlite3_sys::SQLITE_OK || db.is_null() {
        return Vec::new();
    }
    unsafe {
        libsqlite3_sys::sqlite3_busy_timeout(db, 150);
    }

    let sql = c"SELECT conversation_id, title, preview, step_count, workspace_uris, last_modified_time, last_user_input_time FROM conversation_summaries WHERE app_data_dir = 'antigravity-cli' AND (step_count > 0 OR title != '' OR preview != '') ORDER BY last_modified_time DESC LIMIT 500";
    let mut stmt: *mut libsqlite3_sys::sqlite3_stmt = std::ptr::null_mut();
    let prep = unsafe {
        libsqlite3_sys::sqlite3_prepare_v2(db, sql.as_ptr(), -1, &mut stmt, std::ptr::null_mut())
    };
    let _stmt_guard = StmtGuard(stmt);
    if prep != libsqlite3_sys::SQLITE_OK || stmt.is_null() {
        return Vec::new();
    }

    let col_str = |stmt: *mut libsqlite3_sys::sqlite3_stmt, col: i32| -> String {
        unsafe {
            let ptr = libsqlite3_sys::sqlite3_column_text(stmt, col);
            if ptr.is_null() {
                return String::new();
            }
            let len = libsqlite3_sys::sqlite3_column_bytes(stmt, col).max(0) as usize;
            let slice = std::slice::from_raw_parts(ptr, len);
            String::from_utf8_lossy(slice).into_owned()
        }
    };

    let mut out = Vec::new();
    loop {
        let step = unsafe { libsqlite3_sys::sqlite3_step(stmt) };
        if step != libsqlite3_sys::SQLITE_ROW {
            break;
        }
        let id = col_str(stmt, 0);
        let title = col_str(stmt, 1);
        let preview = col_str(stmt, 2);
        let steps = unsafe { libsqlite3_sys::sqlite3_column_int64(stmt, 3) };
        let workspaces_json = col_str(stmt, 4);
        let updated_raw = col_str(stmt, 5);
        let started_raw = col_str(stmt, 6);
        let cwd = first_workspace_from_json_array(&workspaces_json);
        if let Some(meta) = build_antigravity_meta(
            home,
            db_path,
            AgyRawSummary {
                id,
                title,
                preview,
                step_count: steps,
                cwd,
                updated_raw: &updated_raw,
                started_raw: &started_raw,
            },
        ) {
            out.push(meta);
        }
    }
    out
}

fn read_antigravity_metadata_cache(home: &Path, cache_path: &Path) -> Vec<SessionMeta> {
    let Ok(bytes) = std::fs::read(cache_path) else {
        return Vec::new();
    };
    let Ok(v) = serde_json::from_slice::<Value>(&bytes) else {
        return Vec::new();
    };
    let Some(convs) = v.get("conversations").and_then(Value::as_object) else {
        return Vec::new();
    };
    let mut out = Vec::new();
    for (id, entry) in convs {
        let Some(sum) = entry.get("summary") else {
            continue;
        };
        if sum.get("AppDataDir").and_then(Value::as_str) != Some("antigravity-cli") {
            continue;
        }
        if sum.get("Internal").and_then(Value::as_bool) == Some(true) {
            continue;
        }
        let title = sum.get("Title").and_then(Value::as_str).unwrap_or("");
        let preview = sum.get("Preview").and_then(Value::as_str).unwrap_or("");
        let steps = sum.get("NumSteps").and_then(Value::as_i64).unwrap_or(0);
        let updated = sum.get("UpdatedAt").and_then(Value::as_str).unwrap_or("");
        let cwd = sum
            .get("WorkspaceURIs")
            .and_then(Value::as_array)
            .and_then(|arr| arr.first())
            .and_then(Value::as_str)
            .and_then(decode_workspace_uri);
        if let Some(meta) = build_antigravity_meta(
            home,
            cache_path,
            AgyRawSummary {
                id: id.clone(),
                title: title.to_string(),
                preview: preview.to_string(),
                step_count: steps,
                cwd,
                updated_raw: updated,
                started_raw: updated,
            },
        ) {
            out.push(meta);
        }
    }
    out
}

/// Recent prompt entries `(conversation_id, prompt_display, workspace_opt, timestamp_secs)` from
/// Antigravity CLI's `history.jsonl` (tail slice) for live pane-to-conversation association.
pub fn lookup_antigravity_history_tail() -> Vec<(String, String, Option<String>, i64)> {
    let Some(home) = std::env::var_os("ANTIGRAVITY_CLI_HOME")
        .filter(|s| !s.is_empty())
        .map(PathBuf::from)
        .or_else(|| home_dir().map(|h| h.join(".gemini").join("antigravity-cli")))
    else {
        return Vec::new();
    };
    let hist_path = home.join("history.jsonl");
    let Ok(md) = std::fs::metadata(&hist_path) else {
        return Vec::new();
    };
    let size = md.len();
    if size == 0 {
        return Vec::new();
    }
    let Ok(mut f) = File::open(&hist_path) else {
        return Vec::new();
    };
    let tail_start = size.saturating_sub(64 * 1024);
    if f.seek(SeekFrom::Start(tail_start)).is_err() {
        return Vec::new();
    }
    let mut buf = Vec::new();
    if f.read_to_end(&mut buf).is_err() {
        return Vec::new();
    }
    let lines = split_lines_lossy(&buf, tail_start > 0);
    let mut out = Vec::new();
    for line in lines.into_iter().rev().take(120) {
        let Ok(v) = serde_json::from_str::<Value>(&line) else {
            continue;
        };
        let Some(cid) = v
            .get("conversationId")
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
        else {
            continue;
        };
        let display = v
            .get("display")
            .and_then(Value::as_str)
            .and_then(clean_prompt_snippet)
            .unwrap_or_default();
        if display.is_empty() {
            continue;
        }
        let ws = v
            .get("workspace")
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
            .map(str::to_string);
        let ts_ms = v.get("timestamp").and_then(Value::as_i64).unwrap_or(0);
        let ts_secs = if ts_ms > 10_000_000_000 {
            ts_ms / 1000
        } else {
            ts_ms
        };
        out.push((cid.to_string(), display, ws, ts_secs));
    }
    out
}

/// Return `(mtime_secs, size_bytes)` for a transcript file on disk, if readable.
/// For SQLite `.db` files, folds in the `-wal` sidecar so WAL writes invalidate caches immediately.
pub fn file_stamp(path: &Path) -> Option<(i64, u64)> {
    let md = std::fs::metadata(path).ok()?;
    let mut mtime = md
        .modified()
        .ok()
        .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0);
    let mut size = md.len();
    if path
        .extension()
        .and_then(|e| e.to_str())
        .is_some_and(|e| e.eq_ignore_ascii_case("db"))
    {
        let mut wal_os = path.as_os_str().to_os_string();
        wal_os.push("-wal");
        if let Ok(wmd) = std::fs::metadata(PathBuf::from(wal_os)) {
            let wm = wmd
                .modified()
                .ok()
                .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
                .map(|d| d.as_secs() as i64)
                .unwrap_or(0);
            mtime = mtime.max(wm);
            size = size.saturating_add(wmd.len());
        }
    }
    Some((mtime, size))
}

/// Fast single-session refresh for an active live pane without scanning all history directories.
pub fn refresh_single_session(
    agent: &str,
    path: &Path,
    existing: Option<&SessionMeta>,
) -> Option<SessionMeta> {
    let (mtime, size) = file_stamp(path)?;
    if size == 0 {
        return None;
    }
    let aid = crate::agent::normalize_id(agent);
    match aid.as_str() {
        "claude" => {
            let mut m = ClaudeProvider::default().parse_file(path, mtime, size)?;
            if let Some(cwd) = m.cwd.as_deref() {
                m.project = resolve_project_name_for_dir(cwd);
            }
            Some(m)
        }
        "codex" => {
            let mut m = CodexProvider::default().parse_file(path, mtime, size)?;
            if let Some(cwd) = m.cwd.as_deref() {
                m.project = resolve_project_name_for_dir(cwd);
            }
            Some(m)
        }
        "agy" => {
            let mut m = existing?.clone();
            let tel = parse_antigravity_transcript_telemetry(path);
            m.ctx_used = tel.ctx_used;
            m.ctx_window = tel.ctx_window;
            m.ctx_reset = tel.ctx_reset;
            if tel.model.is_some() {
                m.model = tel.model;
            }
            if tel.last_speed_tps_x10.is_some() {
                m.last_speed_tps_x10 = tel.last_speed_tps_x10;
                m.last_output_tokens = tel.last_output_tokens;
                m.last_turn_ms = tel.last_turn_ms;
            }
            m.updated = m.updated.max(mtime);
            Some(m)
        }
        "opencode" => {
            let sid = existing.map(|m| m.id.as_str())?;
            let mut m = read_opencode_single_session(path, sid)?;
            if let Some(cwd) = m.cwd.as_deref() {
                m.project = resolve_project_name_for_dir(cwd);
            }
            Some(m)
        }
        _ => None,
    }
}

/// Summarize local token usage over the rolling 5-hour and 24-hour windows for `agent`.
/// Cached for 30s per agent so bottom-bar renders stay O(1).
pub fn summarize_recent_usage(agent: &str, now_secs: i64) -> Option<LocalUsageSummary> {
    use std::sync::{Mutex, OnceLock};
    static CACHE: OnceLock<Mutex<HashMap<String, (i64, LocalUsageSummary)>>> = OnceLock::new();

    let aid = crate::agent::normalize_id(agent);
    let cache = CACHE.get_or_init(|| Mutex::new(HashMap::new()));
    if let Ok(g) = cache.lock() {
        if let Some((at, sum)) = g.get(&aid) {
            if now_secs.saturating_sub(*at) < 30 {
                return (sum.win_24h.turns > 0).then(|| sum.clone());
            }
        }
    }

    if aid == "opencode" {
        let sum = OpenCodeProvider::default()
            .db_path()
            .map(|p| summarize_opencode_usage(&p, now_secs))
            .unwrap_or_default();
        if let Ok(mut g) = cache.lock() {
            g.insert(aid, (now_secs, sum.clone()));
        }
        return (sum.win_24h.turns > 0).then_some(sum);
    }

    let files: Vec<PathBuf> = match aid.as_str() {
        "agy" => {
            let Some(home) = AntigravityProvider::default().agy_home() else {
                return None;
            };
            let brain = home.join("brain");
            let Ok(rd) = std::fs::read_dir(&brain) else {
                return None;
            };
            rd.flatten()
                .map(|e| {
                    e.path()
                        .join(".system_generated")
                        .join("logs")
                        .join("transcript.jsonl")
                })
                .filter(|p| p.is_file())
                .collect()
        }
        "claude" => ClaudeProvider::default().list_files(),
        "codex" => CodexProvider::default().list_files(),
        _ => return None,
    };

    let sum = summarize_usage_files(&aid, &files, now_secs);
    if let Ok(mut g) = cache.lock() {
        g.insert(aid, (now_secs, sum.clone()));
    }
    (sum.win_24h.turns > 0).then_some(sum)
}

fn summarize_usage_files(agent: &str, files: &[PathBuf], now_secs: i64) -> LocalUsageSummary {
    let cutoff_5h = now_secs.saturating_sub(5 * 3600);
    let cutoff_24h = now_secs.saturating_sub(24 * 3600);
    let mut sum = LocalUsageSummary::default();

    for path in files {
        let Some((mtime, size)) = file_stamp(path) else {
            continue;
        };
        if size == 0 || mtime < cutoff_24h {
            continue;
        }
        // Bounded tail read (512 KB) keeps aggregation fast even for huge sessions.
        let Some(lines) = read_tail_lines(path, size, 512 * 1024) else {
            continue;
        };
        let mut hit_5h = false;
        let mut hit_24h = false;
        // Claude splits a single API response (`thinking`, `text`, `tool_use`) across multiple
        // `assistant` lines sharing `message.id` and repeating the full `usage`; deduplicate by id.
        let mut claude_by_id: HashMap<String, (i64, u64, u64, u64)> = HashMap::new();
        // Codex may emit repeated `token_count` events with identical cumulative `total_token_usage`.
        let mut codex_last_total: Option<(u64, u64)> = None;

        let mut record = |ts: i64, inp: u64, cache_r: u64, out: u64| {
            if inp == 0 && cache_r == 0 && out == 0 {
                return;
            }
            if ts >= cutoff_24h {
                sum.win_24h.input_tokens = sum.win_24h.input_tokens.saturating_add(inp);
                sum.win_24h.cache_read_tokens = sum.win_24h.cache_read_tokens.saturating_add(cache_r);
                sum.win_24h.output_tokens = sum.win_24h.output_tokens.saturating_add(out);
                sum.win_24h.turns = sum.win_24h.turns.saturating_add(1);
                hit_24h = true;
            }
            if ts >= cutoff_5h {
                sum.win_5h.input_tokens = sum.win_5h.input_tokens.saturating_add(inp);
                sum.win_5h.cache_read_tokens = sum.win_5h.cache_read_tokens.saturating_add(cache_r);
                sum.win_5h.output_tokens = sum.win_5h.output_tokens.saturating_add(out);
                sum.win_5h.turns = sum.win_5h.turns.saturating_add(1);
                hit_5h = true;
            }
        };

        for line in &lines {
            let Ok(v) = serde_json::from_str::<Value>(line) else {
                continue;
            };
            match agent {
                "agy" => {
                    if v.get("type").and_then(Value::as_str) != Some("PLANNER_RESPONSE") {
                        continue;
                    }
                    let ts = v
                        .get("created_at")
                        .or_else(|| v.get("timestamp"))
                        .and_then(Value::as_str)
                        .and_then(parse_iso_secs)
                        .unwrap_or(mtime);
                    let i = v.get("input_tokens").and_then(Value::as_u64).unwrap_or(0);
                    let c = v
                        .get("cache_read_tokens")
                        .and_then(Value::as_u64)
                        .unwrap_or(0);
                    let o = v.get("output_tokens").and_then(Value::as_u64).unwrap_or(0);
                    record(ts, i, c, o);
                }
                "claude" => {
                    if v.get("type").and_then(Value::as_str) != Some("assistant") {
                        continue;
                    }
                    let Some(msg) = v.get("message") else {
                        continue;
                    };
                    if msg.get("model").and_then(Value::as_str) == Some("<synthetic>") {
                        continue;
                    }
                    let Some(u) = msg.get("usage").or_else(|| v.get("usage")) else {
                        continue;
                    };
                    let ts = v
                        .get("timestamp")
                        .and_then(Value::as_str)
                        .and_then(parse_iso_secs)
                        .unwrap_or(mtime);
                    let i = u
                        .get("input_tokens")
                        .and_then(Value::as_u64)
                        .unwrap_or(0)
                        .saturating_add(
                            u.get("cache_creation_input_tokens")
                                .and_then(Value::as_u64)
                                .unwrap_or(0),
                        );
                    let c = u
                        .get("cache_read_input_tokens")
                        .and_then(Value::as_u64)
                        .unwrap_or(0);
                    let o = u.get("output_tokens").and_then(Value::as_u64).unwrap_or(0);
                    if i == 0 && c == 0 && o == 0 {
                        continue;
                    }
                    if let Some(mid) = msg
                        .get("id")
                        .and_then(Value::as_str)
                        .filter(|s| !s.is_empty())
                    {
                        claude_by_id
                            .entry(mid.to_string())
                            .and_modify(|e| {
                                if o >= e.3 {
                                    *e = (ts.max(e.0), i, c, o);
                                }
                            })
                            .or_insert((ts, i, c, o));
                    } else {
                        record(ts, i, c, o);
                    }
                }
                "codex" => {
                    if v.get("type").and_then(Value::as_str) != Some("event_msg") {
                        continue;
                    }
                    let Some(p) = v.get("payload") else {
                        continue;
                    };
                    if p.get("type").and_then(Value::as_str) != Some("token_count") {
                        continue;
                    }
                    let Some(inf) = p.get("info").filter(|x| !x.is_null()) else {
                        continue;
                    };
                    if let Some(tot) = inf.get("total_token_usage") {
                        let pair = (
                            tot.get("input_tokens").and_then(Value::as_u64).unwrap_or(0),
                            tot.get("output_tokens")
                                .and_then(Value::as_u64)
                                .unwrap_or(0),
                        );
                        if codex_last_total == Some(pair) {
                            continue;
                        }
                        codex_last_total = Some(pair);
                    }
                    let Some(u) = inf.get("last_token_usage") else {
                        continue;
                    };
                    let ts = v
                        .get("timestamp")
                        .and_then(Value::as_str)
                        .and_then(parse_iso_secs)
                        .unwrap_or(mtime);
                    // OpenAI `input_tokens` already includes `cached_input_tokens`; store non-cached
                    // input in `input_tokens` so `total_tokens() = input + cache_read + output`
                    // does not double-count cached prompt tokens.
                    let raw_in = u.get("input_tokens").and_then(Value::as_u64).unwrap_or(0);
                    let c = u
                        .get("cached_input_tokens")
                        .and_then(Value::as_u64)
                        .unwrap_or(0);
                    let i = raw_in.saturating_sub(c);
                    let o = u.get("output_tokens").and_then(Value::as_u64).unwrap_or(0);
                    record(ts, i, c, o);
                }
                _ => continue,
            }
        }
        for (ts, inp, cache_r, out) in claude_by_id.into_values() {
            record(ts, inp, cache_r, out);
        }
        if hit_5h {
            sum.win_5h.sessions = sum.win_5h.sessions.saturating_add(1);
        }
        if hit_24h {
            sum.win_24h.sessions = sum.win_24h.sessions.saturating_add(1);
        }
    }
    sum
}

/// Semantic category inside a session's context window (for segmented bar & breakdown popover).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum ContextCategoryKind {
    SystemPrompt,
    ToolDefinitions,
    Rules,
    Skills,
    McpTools,
    Subagents,
    Conversation,
    Other,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ContextCategory {
    pub kind: ContextCategoryKind,
    /// Optional concise qualifier (`"15 tools"`, `"2 files"`, `"21 skills"`, `"12 turns · tool I/O ~180K"`).
    pub detail: Option<String>,
    pub tokens: u64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ContextBreakdown {
    pub agent: String,
    pub model: Option<String>,
    pub used_tokens: u64,
    pub window_tokens: u64,
    pub is_estimated: bool,
    pub cleared: bool,
    pub compacted_summary_only: bool,
    pub categories: Vec<ContextCategory>,
    pub autocompact_buffer: Option<u64>,
}

/// Fast CJK-aware token estimator (`~3.5` ASCII bytes/tok, `~1.25` tokens per non-ASCII char).
pub fn estimate_text_tokens(text: &str) -> u64 {
    if text.is_empty() {
        return 0;
    }
    let mut ascii = 0u64;
    let mut non_ascii_chars = 0u64;
    for &b in text.as_bytes() {
        if b < 0x80 {
            ascii += 1;
        } else if (b & 0xC0) != 0x80 {
            non_ascii_chars += 1;
        }
    }
    ((ascii as f64 / 3.5) + (non_ascii_chars as f64 * 1.25)).ceil() as u64
}

fn estimate_json_tokens(v: &Value) -> u64 {
    match v {
        Value::Null => 0,
        Value::String(s) => estimate_text_tokens(s),
        _ => serde_json::to_string(v)
            .map(|s| estimate_text_tokens(&s))
            .unwrap_or(0),
    }
}

fn calibrate_breakdown_categories(
    fixed: Vec<(ContextCategoryKind, Option<String>, u64)>,
    conv_raw: u64,
    conv_detail: Option<String>,
    used_tokens: u64,
) -> Vec<ContextCategory> {
    if used_tokens == 0 {
        return Vec::new();
    }
    let mut out = Vec::new();
    let fixed_sum: u64 = fixed.iter().map(|(_, _, t)| *t).sum();
    if fixed_sum == 0 {
        out.push(ContextCategory {
            kind: ContextCategoryKind::Conversation,
            detail: conv_detail,
            tokens: used_tokens,
        });
        return out;
    }
    if fixed_sum <= used_tokens {
        for (kind, detail, tokens) in fixed {
            if tokens > 0 {
                out.push(ContextCategory {
                    kind,
                    detail,
                    tokens,
                });
            }
        }
        let conv_tokens = used_tokens.saturating_sub(fixed_sum);
        if conv_tokens > 0 {
            out.push(ContextCategory {
                kind: ContextCategoryKind::Conversation,
                detail: conv_detail,
                tokens: conv_tokens,
            });
        }
        return out;
    }

    // If raw estimation slightly overshoots `used_tokens` (e.g. turn 1 or right after compaction),
    // proportionally scale all non-zero buckets so the sum equals `used_tokens` exactly.
    let total_raw = fixed_sum.saturating_add(conv_raw).max(1);
    let mut allocated = 0u64;
    let mut items: Vec<(ContextCategoryKind, Option<String>, u64)> = fixed
        .into_iter()
        .filter(|(_, _, t)| *t > 0)
        .collect();
    if conv_raw > 0 {
        items.push((ContextCategoryKind::Conversation, conv_detail, conv_raw));
    }
    let last_idx = items.len().saturating_sub(1);
    for (idx, (kind, detail, raw)) in items.into_iter().enumerate() {
        let tok = if idx == last_idx {
            used_tokens.saturating_sub(allocated)
        } else {
            let scaled = ((raw as f64 / total_raw as f64) * used_tokens as f64).round() as u64;
            scaled.min(used_tokens.saturating_sub(allocated))
        };
        allocated = allocated.saturating_add(tok);
        if tok > 0 {
            out.push(ContextCategory {
                kind,
                detail,
                tokens: tok,
            });
        }
    }
    out
}

fn format_conv_detail(turns: u32, tool_io_share: u64) -> Option<String> {
    let mut parts = Vec::new();
    if turns > 0 {
        parts.push(crate::i18n::tf("ag.ctx_turns_n", &[("n", &turns)]));
    }
    if tool_io_share >= 1_000 {
        let tok_s = crate::agent::format_tokens_precise(tool_io_share);
        parts.push(crate::i18n::tf("ag.ctx_tool_io", &[("t", &tok_s)]));
    }
    (!parts.is_empty()).then(|| parts.join(" · "))
}

fn normalize_window_for_used(used: u64, win_opt: Option<u64>) -> u64 {
    let mut win = win_opt.unwrap_or(1_000_000).max(1);
    while used > win {
        win = if win < 1_000_000 {
            1_000_000
        } else {
            win.saturating_mul(2)
        };
    }
    win
}

/// On-demand, `(mtime, size)`-cached detailed context breakdown for one session transcript.
/// Never called during background list scans so idle/scroll performance stays O(1).
pub fn analyze_context_breakdown(agent: &str, path: &Path) -> Option<ContextBreakdown> {
    analyze_context_breakdown_for_session(agent, path, None)
}

/// Like [`analyze_context_breakdown`], with an optional `session_id` required for multi-session
/// SQLite stores such as OpenCode (`opencode.db`).
pub fn analyze_context_breakdown_for_session(
    agent: &str,
    path: &Path,
    session_id: Option<&str>,
) -> Option<ContextBreakdown> {
    use std::sync::{Mutex, OnceLock};
    type CacheKey = (PathBuf, String);
    type Entry = (i64, u64, Option<ContextBreakdown>);
    static CACHE: OnceLock<Mutex<HashMap<CacheKey, Entry>>> = OnceLock::new();

    let aid = crate::agent::normalize_id(agent);
    let effective_path = if aid == "agy" && path.file_name().and_then(|n| n.to_str()) == Some("transcript.jsonl") {
        let full = path.with_file_name("transcript_full.jsonl");
        if full.is_file() {
            full
        } else {
            path.to_path_buf()
        }
    } else if aid == "opencode" && !path.is_file() {
        OpenCodeProvider::default().db_path()?
    } else {
        path.to_path_buf()
    };

    let (mtime, size) = file_stamp(&effective_path)?;
    if size == 0 {
        return None;
    }

    let sid_key = if aid == "opencode" {
        session_id.unwrap_or_default().to_string()
    } else {
        String::new()
    };
    let cache_key = (effective_path.clone(), sid_key);
    let cache = CACHE.get_or_init(|| Mutex::new(HashMap::new()));
    if let Ok(g) = cache.lock() {
        if let Some((cm, cs, res)) = g.get(&cache_key) {
            if *cm == mtime && *cs == size {
                return res.clone();
            }
        }
    }

    let res = match aid.as_str() {
        "claude" => parse_claude_context_breakdown(&effective_path),
        "agy" => parse_agy_context_breakdown(&effective_path),
        "codex" => parse_codex_context_breakdown(&effective_path),
        "opencode" => {
            let sid = session_id.filter(|s| !s.trim().is_empty())?;
            parse_opencode_context_breakdown(&effective_path, sid)
        }
        _ => None,
    };

    if let Ok(mut g) = cache.lock() {
        if g.len() > 64 {
            g.clear();
        }
        g.insert(cache_key, (mtime, size, res.clone()));
    }
    res
}

fn parse_claude_context_breakdown(path: &Path) -> Option<ContextBreakdown> {
    let f = File::open(path).ok()?;
    let reader = BufReader::with_capacity(64 * 1024, f);

    #[derive(Default, Clone, Copy)]
    struct ShapeCounts {
        system: u64,
        builtin_tools: u64,
        builtin_count: usize,
        mcp_tools: u64,
        mcp_count: usize,
    }

    let mut shapes: HashMap<String, ShapeCounts> = HashMap::new();
    let mut last_shape_hash: Option<String> = None;
    let mut instructions: HashMap<String, u64> = HashMap::new();
    let mut skills_toks = 0u64;
    let mut skills_count = 0usize;
    let mut subagents_toks = 0u64;
    let mut deferred_mcp_toks = 0u64;
    let mut env_att_toks: HashMap<String, u64> = HashMap::new();

    let mut conv_user_text = 0u64;
    let mut conv_asst_text = 0u64;
    let mut conv_tool_io = 0u64;
    let mut conv_att = 0u64;
    let mut turns = 0u32;

    let mut last_model: Option<String> = None;
    let mut last_window: Option<u64> = None;
    let mut explicit_window: Option<(Option<String>, u64)> = None;
    let mut last_used: Option<u64> = None;
    let mut cleared = false;
    let mut compacted_only = false;

    for line_res in reader.lines() {
        let Ok(line) = line_res else {
            break;
        };
        if line.is_empty() {
            continue;
        }
        let Ok(v) = serde_json::from_str::<Value>(&line) else {
            continue;
        };
        if v.get("isSidechain").and_then(Value::as_bool) == Some(true) {
            continue;
        }
        match v.get("type").and_then(Value::as_str) {
            Some("api-request-shape") => {
                let Some(hash) = v.get("shapeHash").and_then(Value::as_str) else {
                    continue;
                };
                if shapes.contains_key(hash) {
                    continue;
                }
                let Some(sh) = v.get("shape") else {
                    continue;
                };
                let mut sc = ShapeCounts::default();
                if let Some(sys_arr) = sh.get("system").and_then(Value::as_array) {
                    for item in sys_arr {
                        if let Some(txt) = item.get("text").and_then(Value::as_str) {
                            sc.system += estimate_text_tokens(txt);
                        } else {
                            sc.system += estimate_json_tokens(item);
                        }
                    }
                }
                if let Some(tools) = sh.get("tools").and_then(Value::as_array) {
                    for tool in tools {
                        let name = tool.get("name").and_then(Value::as_str).unwrap_or("");
                        let toks = estimate_json_tokens(tool);
                        if name.starts_with("mcp__") {
                            sc.mcp_tools += toks;
                            sc.mcp_count += 1;
                        } else {
                            sc.builtin_tools += toks;
                            sc.builtin_count += 1;
                        }
                    }
                }
                shapes.insert(hash.to_string(), sc);
            }
            Some("api-request") => {
                if let Some(h) = v.get("shapeHash").and_then(Value::as_str) {
                    last_shape_hash = Some(h.to_string());
                }
            }
            Some("attachment") => {
                let Some(att) = v.get("attachment") else {
                    continue;
                };
                let at = att.get("type").and_then(Value::as_str).unwrap_or("");
                let rendered_toks = v.get("rendered").map(estimate_json_tokens).unwrap_or(0);
                match at {
                    "instructions" => {
                        if let Some(files) = att.get("files").and_then(Value::as_array) {
                            for (idx, fi) in files.iter().enumerate() {
                                let key = fi
                                    .get("path")
                                    .or_else(|| fi.get("filePath"))
                                    .and_then(Value::as_str)
                                    .map(str::to_string)
                                    .unwrap_or_else(|| format!("rule-{idx}"));
                                let t = fi
                                    .get("content")
                                    .and_then(Value::as_str)
                                    .map(estimate_text_tokens)
                                    .unwrap_or(0);
                                if t > 0 {
                                    instructions.insert(key, t);
                                }
                            }
                        } else if rendered_toks > 0 {
                            instructions.insert("instructions".into(), rendered_toks);
                        }
                    }
                    "skill_listing" => {
                        if rendered_toks > 0 {
                            skills_toks = rendered_toks;
                        }
                        if let Some(n) = att.get("skillCount").and_then(Value::as_u64) {
                            skills_count = n as usize;
                        }
                    }
                    "agent_listing_delta" => {
                        if rendered_toks > 0 {
                            subagents_toks = rendered_toks;
                        }
                    }
                    "deferred_tools_delta" | "deferred_tools_record" => {
                        if rendered_toks > 0 {
                            deferred_mcp_toks = deferred_mcp_toks.saturating_add(rendered_toks);
                        }
                    }
                    "environment" | "session_context" | "date" | "model" | "auto_mode" => {
                        if rendered_toks > 0 {
                            env_att_toks.insert(at.to_string(), rendered_toks);
                        }
                    }
                    "edited_text_file"
                    | "task_reminder"
                    | "hook_additional_context"
                    | "queued_command"
                    | "silent_turn_reminder" => {
                        conv_att = conv_att.saturating_add(rendered_toks);
                    }
                    _ => {}
                }
            }
            Some("system") => {
                let sub = v.get("subtype").and_then(Value::as_str);
                match sub {
                    Some("compact_boundary" | "microcompact_boundary") => {
                        conv_user_text = 0;
                        conv_asst_text = 0;
                        conv_tool_io = 0;
                        conv_att = 0;
                        turns = 0;
                        last_used = v
                            .get("compactMetadata")
                            .and_then(|m| {
                                m.get("postTokens")
                                    .or_else(|| m.get("post_tokens"))
                                    .and_then(Value::as_u64)
                            })
                            .filter(|&n| n > 0);
                        compacted_only = true;
                        cleared = false;
                    }
                    Some("local_command") => {
                        let cmd = v
                            .get("commandRun")
                            .and_then(|c| c.get("command"))
                            .and_then(Value::as_str);
                        let content = v.get("content").and_then(Value::as_str).unwrap_or("");
                        if cmd == Some("clear")
                            || content.contains("<command-name>/clear</command-name>")
                        {
                            conv_user_text = 0;
                            conv_asst_text = 0;
                            conv_tool_io = 0;
                            conv_att = 0;
                            turns = 0;
                            instructions.clear();
                            skills_toks = 0;
                            skills_count = 0;
                            subagents_toks = 0;
                            deferred_mcp_toks = 0;
                            env_att_toks.clear();
                            last_used = Some(0);
                            cleared = true;
                            compacted_only = false;
                        } else if cmd == Some("compact")
                            || content.contains("<command-name>/compact</command-name>")
                        {
                            conv_user_text = 0;
                            conv_asst_text = 0;
                            conv_tool_io = 0;
                            conv_att = 0;
                            turns = 0;
                            last_used = None;
                            compacted_only = true;
                            cleared = false;
                        }
                    }
                    _ => {}
                }
            }
            Some("user") => {
                if v.get("isCompactSummary").and_then(Value::as_bool) == Some(true) {
                    if !compacted_only {
                        conv_user_text = 0;
                        conv_asst_text = 0;
                        conv_tool_io = 0;
                        conv_att = 0;
                        turns = 0;
                        last_used = None;
                        compacted_only = true;
                    }
                    if let Some(msg) = v.get("message") {
                        if let Some(c) = msg.get("content") {
                            conv_user_text = conv_user_text.saturating_add(estimate_json_tokens(c));
                        }
                    }
                    continue;
                }
                if let Some(raw) = extract_claude_message_text(&v) {
                    if raw.contains("<command-name>/clear</command-name>") {
                        conv_user_text = 0;
                        conv_asst_text = 0;
                        conv_tool_io = 0;
                        conv_att = 0;
                        turns = 0;
                        instructions.clear();
                        skills_toks = 0;
                        skills_count = 0;
                        subagents_toks = 0;
                        deferred_mcp_toks = 0;
                        env_att_toks.clear();
                        last_used = Some(0);
                        cleared = true;
                        compacted_only = false;
                        continue;
                    }
                    if raw.contains("<command-name>/compact</command-name>") {
                        conv_user_text = 0;
                        conv_asst_text = 0;
                        conv_tool_io = 0;
                        conv_att = 0;
                        turns = 0;
                        last_used = None;
                        compacted_only = true;
                        cleared = false;
                        continue;
                    }
                    if v.get("isMeta").and_then(Value::as_bool) == Some(true) {
                        if let Some(cm) = parse_claude_context_usage_markdown(&raw) {
                            if let Some(u) = cm.used {
                                last_used = Some(u);
                            }
                            if let Some(m) = cm.model_name.as_ref() {
                                last_model = Some(m.clone());
                            }
                            if let Some(pw) = cm.parsed_win.filter(|&w| w > 0) {
                                last_window = Some(pw);
                                explicit_window = Some((
                                    cm.model_name.as_deref().map(normalize_explicit_model_key),
                                    pw,
                                ));
                            } else if let Some(mw) = cm.model_win {
                                last_window = Some(mw);
                            }
                            continue;
                        }
                    }
                    if is_claude_local_cmd_wrapper(&raw) {
                        continue;
                    }
                }
                if let Some(c) = v.get("message").and_then(|m| m.get("content")) {
                    match c {
                        Value::String(s) => {
                            conv_user_text = conv_user_text.saturating_add(estimate_text_tokens(s));
                            if v.get("isMeta").and_then(Value::as_bool) != Some(true) {
                                turns += 1;
                            }
                        }
                        Value::Array(arr) => {
                            let mut has_user_text = false;
                            for item in arr {
                                if item.get("type").and_then(Value::as_str) == Some("tool_result") {
                                    conv_tool_io = conv_tool_io.saturating_add(
                                        item.get("content").map(estimate_json_tokens).unwrap_or(0),
                                    );
                                } else {
                                    has_user_text = true;
                                    conv_user_text =
                                        conv_user_text.saturating_add(estimate_json_tokens(item));
                                }
                            }
                            if has_user_text && v.get("isMeta").and_then(Value::as_bool) != Some(true)
                            {
                                turns += 1;
                            }
                        }
                        _ => {}
                    }
                }
            }
            Some("assistant") => {
                let Some(msg) = v.get("message") else {
                    continue;
                };
                let model = msg.get("model").and_then(Value::as_str);
                if model == Some("<synthetic>") {
                    continue;
                }
                if let Some(m) = model.filter(|s| !s.is_empty()) {
                    last_model = Some(m.to_string());
                    let inferred = claude_model_context_window(m);
                    let ml = normalize_explicit_model_key(m);
                    let kept_explicit = explicit_window.as_ref().and_then(|(em, ew)| {
                        em.as_deref()
                            .is_none_or(|em| em == ml)
                            .then_some(*ew)
                    });
                    if let Some(w) = kept_explicit {
                        last_window = Some(w);
                    } else {
                        explicit_window = None;
                        last_window = Some(inferred);
                    }
                }
                if let Some(c) = msg.get("content") {
                    match c {
                        Value::String(s) => {
                            conv_asst_text = conv_asst_text.saturating_add(estimate_text_tokens(s));
                        }
                        Value::Array(arr) => {
                            for item in arr {
                                match item.get("type").and_then(Value::as_str) {
                                    Some("tool_use") => {
                                        let name_tok = item
                                            .get("name")
                                            .and_then(Value::as_str)
                                            .map(estimate_text_tokens)
                                            .unwrap_or(0);
                                        let inp_tok =
                                            item.get("input").map(estimate_json_tokens).unwrap_or(0);
                                        conv_tool_io = conv_tool_io
                                            .saturating_add(name_tok)
                                            .saturating_add(inp_tok);
                                    }
                                    Some("thinking") => {
                                        let t = item
                                            .get("thinking")
                                            .and_then(Value::as_str)
                                            .map(estimate_text_tokens)
                                            .unwrap_or(0);
                                        conv_asst_text = conv_asst_text.saturating_add(t);
                                    }
                                    Some("text") => {
                                        let t = item
                                            .get("text")
                                            .and_then(Value::as_str)
                                            .map(estimate_text_tokens)
                                            .unwrap_or(0);
                                        conv_asst_text = conv_asst_text.saturating_add(t);
                                    }
                                    _ => {
                                        conv_asst_text = conv_asst_text
                                            .saturating_add(estimate_json_tokens(item));
                                    }
                                }
                            }
                        }
                        _ => {}
                    }
                }
                if let Some(u) = msg.get("usage").or_else(|| v.get("usage")) {
                    let input = u.get("input_tokens").and_then(Value::as_u64).unwrap_or(0);
                    let create = u
                        .get("cache_creation_input_tokens")
                        .and_then(Value::as_u64)
                        .unwrap_or(0);
                    let read = u
                        .get("cache_read_input_tokens")
                        .and_then(Value::as_u64)
                        .unwrap_or(0);
                    let sum = input.saturating_add(create).saturating_add(read);
                    if sum > 0 {
                        last_used = Some(sum);
                        cleared = false;
                        compacted_only = false;
                    }
                }
            }
            _ => {}
        }
    }

    let used_tokens = last_used.unwrap_or(0);
    let window_tokens = normalize_window_for_used(used_tokens, last_window);
    if cleared || used_tokens == 0 {
        return Some(ContextBreakdown {
            agent: "claude".into(),
            model: last_model,
            used_tokens: 0,
            window_tokens,
            is_estimated: true,
            cleared,
            compacted_summary_only: compacted_only,
            categories: Vec::new(),
            autocompact_buffer: None,
        });
    }

    let shape = last_shape_hash
        .as_deref()
        .and_then(|h| shapes.get(h))
        .copied()
        .unwrap_or_default();
    let inst_toks: u64 = instructions.values().sum();
    let env_toks: u64 = env_att_toks.values().sum();
    let rules_toks = inst_toks.saturating_add(env_toks);
    let mcp_toks = shape.mcp_tools.saturating_add(deferred_mcp_toks);

    let mut fixed = Vec::new();
    if shape.system > 0 {
        fixed.push((ContextCategoryKind::SystemPrompt, None, shape.system));
    }
    if shape.builtin_tools > 0 {
        let d = (shape.builtin_count > 0).then(|| {
            crate::i18n::tf("ag.ctx_tools_n", &[("n", &shape.builtin_count)])
        });
        fixed.push((ContextCategoryKind::ToolDefinitions, d, shape.builtin_tools));
    }
    if rules_toks > 0 {
        let d = (!instructions.is_empty()).then(|| {
            crate::i18n::tf("ag.ctx_files_n", &[("n", &instructions.len())])
        });
        fixed.push((ContextCategoryKind::Rules, d, rules_toks));
    }
    if skills_toks > 0 {
        let d = (skills_count > 0)
            .then(|| crate::i18n::tf("ag.ctx_skills_n", &[("n", &skills_count)]));
        fixed.push((ContextCategoryKind::Skills, d, skills_toks));
    }
    if mcp_toks > 0 {
        let d = (shape.mcp_count > 0)
            .then(|| crate::i18n::tf("ag.ctx_tools_n", &[("n", &shape.mcp_count)]));
        fixed.push((ContextCategoryKind::McpTools, d, mcp_toks));
    }
    if subagents_toks > 0 {
        fixed.push((ContextCategoryKind::Subagents, None, subagents_toks));
    }

    let conv_raw = conv_user_text
        .saturating_add(conv_asst_text)
        .saturating_add(conv_tool_io)
        .saturating_add(conv_att);
    let fixed_sum: u64 = fixed.iter().map(|(_, _, t)| *t).sum();
    let eff_conv = if fixed_sum < used_tokens {
        used_tokens.saturating_sub(fixed_sum)
    } else {
        conv_raw
    };
    let tool_io_share = if conv_raw > 0 && conv_tool_io > 0 {
        ((conv_tool_io as f64 / conv_raw as f64) * eff_conv as f64).round() as u64
    } else {
        0
    };
    let conv_detail = if compacted_only {
        Some(crate::i18n::t("ag.ctx_compacted").to_string())
    } else {
        format_conv_detail(turns, tool_io_share)
    };
    let categories = calibrate_breakdown_categories(fixed, conv_raw, conv_detail, used_tokens);

    let autocompact_buffer = (window_tokens >= 200_000).then(|| {
        // Claude Code reserves ~3.3% (e.g. ~33k on 1M, ~13k-33k) for autocompact buffer.
        ((window_tokens as f64 * 0.033).round() as u64).min(45_000)
    });

    Some(ContextBreakdown {
        agent: "claude".into(),
        model: last_model,
        used_tokens,
        window_tokens,
        is_estimated: true,
        cleared: false,
        compacted_summary_only: compacted_only,
        categories,
        autocompact_buffer,
    })
}

fn parse_agy_context_breakdown(path: &Path) -> Option<ContextBreakdown> {
    let f = File::open(path).ok()?;
    let reader = BufReader::with_capacity(64 * 1024, f);

    let mut first_sys_tools_overhead: Option<u64> = None;
    let mut pre_first_visible = 0u64;
    let mut saw_first_pr = false;

    let mut sys_msg_toks = 0u64;
    let mut conv_user_toks = 0u64;
    let mut conv_asst_toks = 0u64;
    let mut conv_tool_io = 0u64;
    let mut turns = 0u32;

    let mut last_model: Option<String> = None;
    let mut last_window: Option<u64> = None;
    let mut last_used: Option<u64> = None;
    let mut compacted_only = false;

    for line_res in reader.lines() {
        let Ok(line) = line_res else {
            break;
        };
        if line.is_empty() {
            continue;
        }
        let Ok(v) = serde_json::from_str::<Value>(&line) else {
            continue;
        };
        match v.get("type").and_then(Value::as_str) {
            Some("CHECKPOINT") => {
                sys_msg_toks = 0;
                conv_user_toks = 0;
                conv_asst_toks = 0;
                conv_tool_io = 0;
                turns = 0;
                let out = v
                    .get("output_tokens")
                    .and_then(Value::as_u64)
                    .filter(|&n| n > 0);
                last_used = out;
                compacted_only = true;
                if let Some(o) = out {
                    conv_asst_toks = o;
                }
            }
            Some("SYSTEM_MESSAGE") => {
                let t = v
                    .get("content")
                    .and_then(Value::as_str)
                    .map(estimate_text_tokens)
                    .unwrap_or(0);
                sys_msg_toks = sys_msg_toks.saturating_add(t);
                if !saw_first_pr {
                    pre_first_visible = pre_first_visible.saturating_add(t);
                }
            }
            Some("USER_INPUT") => {
                let t = v
                    .get("content")
                    .and_then(Value::as_str)
                    .map(estimate_text_tokens)
                    .unwrap_or(0);
                conv_user_toks = conv_user_toks.saturating_add(t);
                turns += 1;
                if !saw_first_pr {
                    pre_first_visible = pre_first_visible.saturating_add(t);
                }
            }
            Some("GENERIC") => {
                let t = v
                    .get("content")
                    .and_then(Value::as_str)
                    .map(estimate_text_tokens)
                    .unwrap_or(0);
                conv_tool_io = conv_tool_io.saturating_add(t);
                if !saw_first_pr {
                    pre_first_visible = pre_first_visible.saturating_add(t);
                }
            }
            Some("PLANNER_RESPONSE") => {
                if let Some(m) = v.get("model").and_then(Value::as_str).filter(|s| !s.is_empty()) {
                    last_model = Some(m.to_string());
                    last_window = Some(agy_model_context_window(m));
                }
                let input = v.get("input_tokens").and_then(Value::as_u64).unwrap_or(0);
                let cache_read = v
                    .get("cache_read_tokens")
                    .and_then(Value::as_u64)
                    .unwrap_or(0);
                let sum = input.saturating_add(cache_read);
                if sum > 0 {
                    if !saw_first_pr {
                        saw_first_pr = true;
                        first_sys_tools_overhead = Some(sum.saturating_sub(pre_first_visible));
                    }
                    last_used = Some(sum);
                    compacted_only = false;
                }
                let txt_tok = v
                    .get("content")
                    .and_then(Value::as_str)
                    .map(estimate_text_tokens)
                    .unwrap_or(0);
                let think_tok = v
                    .get("thinking")
                    .and_then(Value::as_str)
                    .map(estimate_text_tokens)
                    .unwrap_or(0);
                let tc_tok = v.get("tool_calls").map(estimate_json_tokens).unwrap_or(0);
                conv_asst_toks = conv_asst_toks
                    .saturating_add(txt_tok)
                    .saturating_add(think_tok);
                conv_tool_io = conv_tool_io.saturating_add(tc_tok);
            }
            _ => {}
        }
    }

    let used_tokens = last_used.unwrap_or(0);
    let window_tokens = normalize_window_for_used(used_tokens, last_window.or(Some(1_000_000)));
    if used_tokens == 0 {
        return None;
    }

    let mut fixed = Vec::new();
    let base_overhead = first_sys_tools_overhead.unwrap_or(0);
    if !compacted_only && base_overhead > 0 {
        fixed.push((ContextCategoryKind::SystemPrompt, None, base_overhead));
    }
    if sys_msg_toks > 0 {
        fixed.push((ContextCategoryKind::Rules, None, sys_msg_toks));
    }
    let conv_raw = conv_user_toks
        .saturating_add(conv_asst_toks)
        .saturating_add(conv_tool_io);
    let fixed_sum: u64 = fixed.iter().map(|(_, _, t)| *t).sum();
    let eff_conv = if fixed_sum < used_tokens {
        used_tokens.saturating_sub(fixed_sum)
    } else {
        conv_raw
    };
    let tool_io_share = if conv_raw > 0 && conv_tool_io > 0 {
        ((conv_tool_io as f64 / conv_raw as f64) * eff_conv as f64).round() as u64
    } else {
        0
    };
    let conv_detail = if compacted_only {
        Some(crate::i18n::t("ag.ctx_compacted").to_string())
    } else {
        format_conv_detail(turns, tool_io_share)
    };
    let categories = calibrate_breakdown_categories(fixed, conv_raw, conv_detail, used_tokens);

    Some(ContextBreakdown {
        agent: "agy".into(),
        model: last_model,
        used_tokens,
        window_tokens,
        is_estimated: true,
        cleared: false,
        compacted_summary_only: compacted_only,
        categories,
        autocompact_buffer: None,
    })
}

fn parse_codex_context_breakdown(path: &Path) -> Option<ContextBreakdown> {
    let f = File::open(path).ok()?;
    let reader = BufReader::with_capacity(64 * 1024, f);

    let mut sys_rules_toks = 0u64;
    let mut conv_msg_toks = 0u64;
    let mut conv_tool_io = 0u64;
    let mut turns = 0u32;
    let mut last_window: Option<u64> = None;
    let mut last_used: Option<u64> = None;
    let mut compacted_only = false;

    for line_res in reader.lines() {
        let Ok(line) = line_res else {
            break;
        };
        if line.is_empty() {
            continue;
        }
        let Ok(v) = serde_json::from_str::<Value>(&line) else {
            continue;
        };
        match v.get("type").and_then(Value::as_str) {
            Some("compacted") => {
                sys_rules_toks = 0;
                conv_msg_toks = 0;
                conv_tool_io = 0;
                turns = 0;
                last_used = None;
                compacted_only = true;
            }
            Some("event_msg") => {
                if let Some(p) = v.get("payload") {
                    match p.get("type").and_then(Value::as_str) {
                        Some("context_compacted") => {
                            sys_rules_toks = 0;
                            conv_msg_toks = 0;
                            conv_tool_io = 0;
                            turns = 0;
                            last_used = None;
                            compacted_only = true;
                        }
                        Some("token_count") => {
                            if let Some(info) = p.get("info").filter(|x| !x.is_null()) {
                                if let Some(win) = info
                                    .get("model_context_window")
                                    .and_then(Value::as_u64)
                                    .filter(|&w| w > 0)
                                {
                                    last_window = Some(win);
                                }
                                if let Some(u) = info
                                    .get("last_token_usage")
                                    .and_then(|t| {
                                        t.get("input_tokens")
                                            .or_else(|| t.get("total_tokens"))
                                            .and_then(Value::as_u64)
                                    })
                                    .filter(|&n| n > 0)
                                {
                                    last_used = Some(u);
                                    compacted_only = false;
                                }
                            }
                        }
                        _ => {}
                    }
                }
            }
            Some("response_item") => {
                if let Some(p) = v.get("payload") {
                    let ptype = p.get("type").and_then(Value::as_str).unwrap_or("");
                    if matches!(
                        ptype,
                        "function_call" | "function_call_output" | "custom_tool_call" | "custom_tool_call_output"
                    ) {
                        conv_tool_io = conv_tool_io.saturating_add(estimate_json_tokens(p));
                        continue;
                    }
                    let role = p.get("role").and_then(Value::as_str);
                    if matches!(role, Some("developer" | "system")) {
                        sys_rules_toks = sys_rules_toks.saturating_add(
                            p.get("content").map(estimate_json_tokens).unwrap_or(0),
                        );
                    } else if role == Some("user") {
                        if let Some(arr) = p.get("content").and_then(Value::as_array) {
                            let mut has_user = false;
                            for item in arr {
                                if let Some(t) = item.get("text").and_then(Value::as_str) {
                                    let trimmed = t.trim_start();
                                    let tok = estimate_text_tokens(t);
                                    if trimmed.starts_with("<environment_context>")
                                        || trimmed.starts_with("# AGENTS.md")
                                        || trimmed.starts_with("<INSTRUCTIONS>")
                                    {
                                        sys_rules_toks = sys_rules_toks.saturating_add(tok);
                                    } else {
                                        has_user = true;
                                        conv_msg_toks = conv_msg_toks.saturating_add(tok);
                                    }
                                } else {
                                    has_user = true;
                                    conv_msg_toks =
                                        conv_msg_toks.saturating_add(estimate_json_tokens(item));
                                }
                            }
                            if has_user {
                                turns += 1;
                            }
                        }
                    } else if role == Some("assistant") {
                        conv_msg_toks = conv_msg_toks.saturating_add(
                            p.get("content").map(estimate_json_tokens).unwrap_or(0),
                        );
                    }
                }
            }
            _ => {}
        }
    }

    let used_tokens = last_used.filter(|&u| u > 0)?;
    let window_tokens = normalize_window_for_used(used_tokens, last_window);
    let mut fixed = Vec::new();
    if sys_rules_toks > 0 {
        fixed.push((ContextCategoryKind::Rules, None, sys_rules_toks));
    }
    let conv_raw = conv_msg_toks.saturating_add(conv_tool_io);
    let fixed_sum: u64 = fixed.iter().map(|(_, _, t)| *t).sum();
    let eff_conv = if fixed_sum < used_tokens {
        used_tokens.saturating_sub(fixed_sum)
    } else {
        conv_raw
    };
    let tool_io_share = if conv_raw > 0 && conv_tool_io > 0 {
        ((conv_tool_io as f64 / conv_raw as f64) * eff_conv as f64).round() as u64
    } else {
        0
    };
    let conv_detail = format_conv_detail(turns, tool_io_share);
    let categories = calibrate_breakdown_categories(fixed, conv_raw, conv_detail, used_tokens);

    Some(ContextBreakdown {
        agent: "codex".into(),
        model: None,
        used_tokens,
        window_tokens,
        is_estimated: true,
        cleared: false,
        compacted_summary_only: compacted_only,
        categories,
        autocompact_buffer: None,
    })
}

/// Local OpenCode CLI history & context provider reading `~/.local/share/opencode/opencode.db`.
#[derive(Default)]
pub struct OpenCodeProvider {
    db_path: Option<PathBuf>,
}

impl OpenCodeProvider {
    pub fn with_db(path: PathBuf) -> Self {
        Self {
            db_path: Some(path),
        }
    }

    pub fn db_path(&self) -> Option<PathBuf> {
        if let Some(ref p) = self.db_path {
            return p.is_file().then(|| p.clone());
        }
        opencode_db_path()
    }
}

/// Locate the local OpenCode SQLite database (`opencode.db`), if present on disk.
pub fn opencode_db_path() -> Option<PathBuf> {
    if let Some(env_p) = std::env::var_os("OPENCODE_DB_PATH").filter(|s| !s.is_empty()) {
        let p = PathBuf::from(env_p);
        if p.is_file() {
            return Some(p);
        }
    }
    if let Some(xdg) = std::env::var_os("XDG_DATA_HOME").filter(|s| !s.is_empty()) {
        let p = PathBuf::from(xdg).join("opencode").join("opencode.db");
        if p.is_file() {
            return Some(p);
        }
    }
    if let Some(h) = home_dir() {
        let p = h
            .join(".local")
            .join("share")
            .join("opencode")
            .join("opencode.db");
        if p.is_file() {
            return Some(p);
        }
    }
    #[cfg(target_os = "windows")]
    if let Some(local_app) = std::env::var_os("LOCALAPPDATA").filter(|s| !s.is_empty()) {
        let p = PathBuf::from(local_app).join("opencode").join("opencode.db");
        if p.is_file() {
            return Some(p);
        }
    }
    None
}

impl HistoryProvider for OpenCodeProvider {
    fn agent(&self) -> &'static str {
        "opencode"
    }

    fn roots(&self) -> Vec<PathBuf> {
        self.db_path()
            .and_then(|p| p.parent().map(Path::to_path_buf))
            .into_iter()
            .collect()
    }

    fn list_files(&self) -> Vec<PathBuf> {
        // Multi-session SQLite DB is returned via `extra_sessions()` so each session becomes its own entry.
        Vec::new()
    }

    fn parse_file(&self, _path: &Path, _mtime: i64, _size: u64) -> Option<SessionMeta> {
        None
    }

    fn extra_sessions(&self) -> Vec<SessionMeta> {
        let Some(db) = self.db_path() else {
            return Vec::new();
        };
        read_opencode_sessions_db(&db)
    }

    fn delete_sessions(&self, metas: &[SessionMeta]) -> DeleteSessionsReport {
        let mut rep = DeleteSessionsReport::default();
        for m in metas {
            rep.failed.push((
                m.agent.clone(),
                m.id.clone(),
                "OpenCode SQLite history deletion is not supported directly; delete inside OpenCode"
                    .into(),
            ));
        }
        rep
    }
}

struct OcDbGuard(*mut libsqlite3_sys::sqlite3);
impl Drop for OcDbGuard {
    fn drop(&mut self) {
        if !self.0.is_null() {
            unsafe {
                libsqlite3_sys::sqlite3_close(self.0);
            }
        }
    }
}

struct OcStmtGuard(*mut libsqlite3_sys::sqlite3_stmt);
impl Drop for OcStmtGuard {
    fn drop(&mut self) {
        if !self.0.is_null() {
            unsafe {
                libsqlite3_sys::sqlite3_finalize(self.0);
            }
        }
    }
}

fn open_opencode_db_readonly(db_path: &Path) -> Option<OcDbGuard> {
    let cpath = std::ffi::CString::new(db_path.to_string_lossy().as_bytes()).ok()?;
    let mut db: *mut libsqlite3_sys::sqlite3 = std::ptr::null_mut();
    let rc = unsafe {
        libsqlite3_sys::sqlite3_open_v2(
            cpath.as_ptr(),
            &mut db,
            libsqlite3_sys::SQLITE_OPEN_READONLY | libsqlite3_sys::SQLITE_OPEN_NOMUTEX,
            std::ptr::null(),
        )
    };
    let guard = OcDbGuard(db);
    if rc != libsqlite3_sys::SQLITE_OK || db.is_null() {
        return None;
    }
    unsafe {
        libsqlite3_sys::sqlite3_busy_timeout(db, 200);
        let _ = libsqlite3_sys::sqlite3_exec(
            db,
            c"PRAGMA query_only = ON;".as_ptr(),
            None,
            std::ptr::null_mut(),
            std::ptr::null_mut(),
        );
    }
    Some(guard)
}

fn oc_col_str(stmt: *mut libsqlite3_sys::sqlite3_stmt, col: i32) -> String {
    unsafe {
        let ptr = libsqlite3_sys::sqlite3_column_text(stmt, col);
        if ptr.is_null() {
            return String::new();
        }
        let len = libsqlite3_sys::sqlite3_column_bytes(stmt, col).max(0) as usize;
        let slice = std::slice::from_raw_parts(ptr, len);
        String::from_utf8_lossy(slice).into_owned()
    }
}

fn oc_col_opt_str(stmt: *mut libsqlite3_sys::sqlite3_stmt, col: i32) -> Option<String> {
    let s = oc_col_str(stmt, col);
    let trimmed = s.trim();
    (!trimmed.is_empty()).then(|| trimmed.to_string())
}

fn oc_has_table(db: *mut libsqlite3_sys::sqlite3, name: &str) -> bool {
    let Ok(cname) = std::ffi::CString::new(name) else {
        return false;
    };
    let mut stmt: *mut libsqlite3_sys::sqlite3_stmt = std::ptr::null_mut();
    let prep = unsafe {
        libsqlite3_sys::sqlite3_prepare_v2(
            db,
            c"SELECT 1 FROM sqlite_master WHERE type='table' AND name=?1 LIMIT 1".as_ptr(),
            -1,
            &mut stmt,
            std::ptr::null_mut(),
        )
    };
    let _g = OcStmtGuard(stmt);
    if prep != libsqlite3_sys::SQLITE_OK || stmt.is_null() {
        return false;
    }
    unsafe {
        libsqlite3_sys::sqlite3_bind_text(
            stmt,
            1,
            cname.as_ptr(),
            -1,
            libsqlite3_sys::SQLITE_TRANSIENT(),
        );
        libsqlite3_sys::sqlite3_step(stmt) == libsqlite3_sys::SQLITE_ROW
    }
}

fn oc_ts_to_secs(raw: i64) -> i64 {
    if raw > 10_000_000_000 {
        raw / 1000
    } else {
        raw
    }
}

fn oc_model_context_window(model: &str) -> u64 {
    if let Some((_, w)) = parse_bracket_window(model) {
        return w;
    }
    let ml = model.to_ascii_lowercase();
    if ml.contains("[2m]") || ml.contains("-2m") {
        2_000_000
    } else if ml.contains("[1m]") || ml.contains("gemini") || ml.contains("gpt-4.1") {
        1_000_000
    } else if ml.contains("claude") {
        claude_model_context_window(model)
    } else if ml.contains("gpt-5") {
        400_000
    } else if ml.contains("kimi-k2") || ml.contains("qwen3") {
        256_000
    } else if ml.contains("deepseek") {
        128_000
    } else {
        DEFAULT_CONTEXT_WINDOW
    }
}

fn oc_format_model_from_value(v: &Value) -> Option<String> {
    if let Some(s) = v.as_str() {
        let trimmed = s.trim();
        if trimmed.is_empty() {
            return None;
        }
        if let Ok(parsed) = serde_json::from_str::<Value>(trimmed) {
            if parsed.is_object() {
                return oc_format_model_from_value(&parsed);
            }
        }
        let clean = trimmed.rsplit('/').next().unwrap_or(trimmed).trim();
        return (!clean.is_empty()).then(|| clean.to_string());
    }
    let obj = v.as_object()?;
    let id = obj
        .get("id")
        .or_else(|| obj.get("modelID"))
        .or_else(|| obj.get("modelId"))
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())?;
    let base = id.rsplit('/').next().unwrap_or(id).trim();
    if base.is_empty() {
        return None;
    }
    let variant = obj
        .get("variant")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty());
    if let Some(var) = variant {
        let vl = var.to_ascii_lowercase();
        if !base.to_ascii_lowercase().ends_with(&format!("-{vl}")) {
            return Some(format!("{base}-{vl}"));
        }
    }
    Some(base.to_string())
}

fn oc_clean_session_title(raw: Option<String>) -> Option<String> {
    let s = raw?;
    let t = s.trim();
    if t.is_empty() {
        return None;
    }
    let low = t.to_ascii_lowercase();
    if low == "new session"
        || low.starts_with("new session -")
        || low.starts_with("new session —")
        || low == "untitled"
        || low == "opencode"
    {
        return None;
    }
    Some(t.to_string())
}

fn oc_clean_prompt_preview(raw: &str) -> Option<String> {
    let first_line = raw
        .lines()
        .map(str::trim)
        .find(|l| !l.is_empty())?;
    let clipped: String = first_line.chars().take(160).collect();
    let trimmed = clipped.trim();
    (!trimmed.is_empty()).then(|| trimmed.to_string())
}

#[derive(Default)]
struct OcTurnTelemetry {
    ctx_used: Option<u64>,
    ctx_window: Option<u64>,
    ctx_reset: bool,
    model: Option<String>,
    last_speed_tps_x10: Option<u32>,
    last_output_tokens: Option<u64>,
    last_turn_ms: Option<u64>,
}

fn oc_extract_assistant_tokens(v: &Value) -> Option<(u64, u64, u64, u64, u64)> {
    let tok = v.get("tokens")?.as_object()?;
    let inp = tok.get("input").and_then(Value::as_u64).unwrap_or(0);
    let out = tok.get("output").and_then(Value::as_u64).unwrap_or(0);
    let reasoning = tok.get("reasoning").and_then(Value::as_u64).unwrap_or(0);
    let cache_obj = tok.get("cache").and_then(Value::as_object);
    let cache_r = cache_obj
        .and_then(|c| c.get("read"))
        .and_then(Value::as_u64)
        .unwrap_or(0);
    let cache_w = cache_obj
        .and_then(|c| c.get("write"))
        .and_then(Value::as_u64)
        .unwrap_or(0);
    Some((inp, out, reasoning, cache_r, cache_w))
}

fn oc_extract_turn_speed(v: &Value, output_tokens: u64) -> (Option<u32>, Option<u64>, Option<u64>) {
    if output_tokens == 0 {
        return (None, None, None);
    }
    let Some(time) = v.get("time").and_then(Value::as_object) else {
        return (None, Some(output_tokens), None);
    };
    let start = time
        .get("firstToken")
        .or_else(|| time.get("created"))
        .and_then(Value::as_i64);
    let end = time
        .get("streamed")
        .or_else(|| time.get("completed"))
        .and_then(Value::as_i64);
    let Some((s, e)) = start.zip(end) else {
        return (None, Some(output_tokens), None);
    };
    let ms = e.saturating_sub(s).max(0) as u64;
    if ms < 150 {
        return (None, Some(output_tokens), Some(ms));
    }
    let tps_x10 = ((output_tokens as f64 * 10_000.0) / (ms as f64)).round() as u32;
    let tps_x10 = (tps_x10 > 0 && tps_x10 <= 50_000).then_some(tps_x10);
    (tps_x10, Some(output_tokens), Some(ms))
}

fn oc_query_v2_session_details(
    db: *mut libsqlite3_sys::sqlite3,
    sid: &str,
    fallback_model: Option<&str>,
    is_compacting: bool,
) -> (Option<String>, Option<String>, u32, OcTurnTelemetry) {
    let Ok(csid) = std::ffi::CString::new(sid) else {
        return (None, None, 0, OcTurnTelemetry::default());
    };

    // 1. User prompts & turn count
    let mut first_prompt: Option<String> = None;
    let mut last_prompt: Option<String> = None;
    let mut msg_count: u32 = 0;

    let mut stmt_cnt: *mut libsqlite3_sys::sqlite3_stmt = std::ptr::null_mut();
    if unsafe {
        libsqlite3_sys::sqlite3_prepare_v2(
            db,
            c"SELECT COUNT(*) FROM session_message WHERE session_id = ?1 AND type IN ('user', 'assistant')".as_ptr(),
            -1,
            &mut stmt_cnt,
            std::ptr::null_mut(),
        )
    } == libsqlite3_sys::SQLITE_OK
        && !stmt_cnt.is_null()
    {
        let _g = OcStmtGuard(stmt_cnt);
        unsafe {
            libsqlite3_sys::sqlite3_bind_text(
                stmt_cnt,
                1,
                csid.as_ptr(),
                -1,
                libsqlite3_sys::SQLITE_TRANSIENT(),
            );
            if libsqlite3_sys::sqlite3_step(stmt_cnt) == libsqlite3_sys::SQLITE_ROW {
                msg_count = libsqlite3_sys::sqlite3_column_int64(stmt_cnt, 0).max(0) as u32;
            }
        }
    }

    for (asc, slot) in [(true, &mut first_prompt), (false, &mut last_prompt)] {
        let sql = if asc {
            c"SELECT data FROM session_message WHERE session_id = ?1 AND type = 'user' ORDER BY seq ASC LIMIT 1"
        } else {
            c"SELECT data FROM session_message WHERE session_id = ?1 AND type = 'user' ORDER BY seq DESC LIMIT 1"
        };
        let mut stmt_u: *mut libsqlite3_sys::sqlite3_stmt = std::ptr::null_mut();
        if unsafe {
            libsqlite3_sys::sqlite3_prepare_v2(
                db,
                sql.as_ptr(),
                -1,
                &mut stmt_u,
                std::ptr::null_mut(),
            )
        } == libsqlite3_sys::SQLITE_OK
            && !stmt_u.is_null()
        {
            let _g = OcStmtGuard(stmt_u);
            unsafe {
                libsqlite3_sys::sqlite3_bind_text(
                    stmt_u,
                    1,
                    csid.as_ptr(),
                    -1,
                    libsqlite3_sys::SQLITE_TRANSIENT(),
                );
                if libsqlite3_sys::sqlite3_step(stmt_u) == libsqlite3_sys::SQLITE_ROW {
                    let raw = oc_col_str(stmt_u, 0);
                    if let Ok(v) = serde_json::from_str::<Value>(&raw) {
                        if let Some(txt) = v.get("text").and_then(Value::as_str) {
                            *slot = oc_clean_prompt_preview(txt);
                        }
                    }
                }
            }
        }
    }

    // 2. Latest assistant turns (for authoritative context tokens, model, and speed)
    let mut tel = OcTurnTelemetry {
        model: fallback_model.map(str::to_string),
        ..Default::default()
    };
    let mut stmt_a: *mut libsqlite3_sys::sqlite3_stmt = std::ptr::null_mut();
    if unsafe {
        libsqlite3_sys::sqlite3_prepare_v2(
            db,
            c"SELECT type, data FROM session_message WHERE session_id = ?1 AND type IN ('assistant', 'compaction', 'summary') ORDER BY seq DESC LIMIT 24".as_ptr(),
            -1,
            &mut stmt_a,
            std::ptr::null_mut(),
        )
    } == libsqlite3_sys::SQLITE_OK
        && !stmt_a.is_null()
    {
        let _g = OcStmtGuard(stmt_a);
        unsafe {
            libsqlite3_sys::sqlite3_bind_text(
                stmt_a,
                1,
                csid.as_ptr(),
                -1,
                libsqlite3_sys::SQLITE_TRANSIENT(),
            );
        }
        loop {
            if unsafe { libsqlite3_sys::sqlite3_step(stmt_a) } != libsqlite3_sys::SQLITE_ROW {
                break;
            }
            let mtype = oc_col_str(stmt_a, 0);
            let raw = oc_col_str(stmt_a, 1);
            if mtype != "assistant" {
                tel.ctx_reset = true;
                break;
            }
            let Ok(v) = serde_json::from_str::<Value>(&raw) else {
                continue;
            };
            if tel.model.is_none() {
                if let Some(m) = v.get("model").and_then(oc_format_model_from_value) {
                    tel.model = Some(m);
                }
            }
            if v.get("summary").and_then(Value::as_bool) == Some(true) {
                tel.ctx_reset = true;
            }
            if let Some((inp, out, reasoning, cache_r, cache_w)) = oc_extract_assistant_tokens(&v) {
                let ctx_used = inp.saturating_add(cache_r).saturating_add(cache_w);
                if ctx_used > 0 {
                    tel.ctx_used = Some(ctx_used);
                    if let Some(m) = v.get("model").and_then(oc_format_model_from_value) {
                        tel.model = Some(m);
                    }
                    let win = tel
                        .model
                        .as_deref()
                        .map(oc_model_context_window)
                        .unwrap_or(DEFAULT_CONTEXT_WINDOW);
                    tel.ctx_window = Some(normalize_window_for_used(ctx_used, Some(win)));
                    let (tps, out_tok, ms) = oc_extract_turn_speed(&v, out.saturating_add(reasoning));
                    tel.last_speed_tps_x10 = tps;
                    tel.last_output_tokens = out_tok;
                    tel.last_turn_ms = ms;
                    break;
                }
            }
        }
    }
    if is_compacting && tel.ctx_used.is_none() {
        tel.ctx_reset = true;
    }
    if tel.ctx_window.is_none() {
        if let Some(ref m) = tel.model {
            tel.ctx_window = Some(oc_model_context_window(m));
        }
    }

    (first_prompt, last_prompt, msg_count, tel)
}

fn oc_build_v2_meta(
    db: *mut libsqlite3_sys::sqlite3,
    db_path: &Path,
    stmt: *mut libsqlite3_sys::sqlite3_stmt,
) -> Option<SessionMeta> {
    let id = oc_col_str(stmt, 0);
    if id.is_empty() {
        return None;
    }
    let parent_id = oc_col_opt_str(stmt, 1);
    let cwd = oc_col_opt_str(stmt, 2);
    let title = oc_clean_session_title(oc_col_opt_str(stmt, 3));
    let model_raw = oc_col_opt_str(stmt, 4);
    let fallback_model = model_raw
        .as_deref()
        .and_then(|s| serde_json::from_str::<Value>(s).ok().or_else(|| Some(Value::String(s.to_string()))))
        .and_then(|v| oc_format_model_from_value(&v));
    let started = oc_ts_to_secs(unsafe { libsqlite3_sys::sqlite3_column_int64(stmt, 5) });
    let updated = oc_ts_to_secs(unsafe { libsqlite3_sys::sqlite3_column_int64(stmt, 6) });
    let is_compacting = unsafe { libsqlite3_sys::sqlite3_column_type(stmt, 7) }
        != libsqlite3_sys::SQLITE_NULL;

    let (first_prompt, last_prompt, messages, tel) =
        oc_query_v2_session_details(db, &id, fallback_model.as_deref(), is_compacting);

    // Skip empty phantom sessions that have neither messages nor title nor context tokens.
    if messages == 0 && title.is_none() && first_prompt.is_none() && tel.ctx_used.is_none() {
        return None;
    }

    let project = cwd
        .as_deref()
        .and_then(|c| c.trim_end_matches(['/', '\\']).rsplit(['/', '\\']).next())
        .filter(|s| !s.is_empty())
        .unwrap_or("OpenCode")
        .to_string();

    Some(SessionMeta {
        agent: "opencode".into(),
        id,
        path: db_path.to_path_buf(),
        cwd,
        project,
        branch: None,
        title,
        first_prompt,
        last_prompt,
        started,
        updated: updated.max(started),
        messages: messages.max(1),
        ctx_used: tel.ctx_used,
        ctx_window: tel.ctx_window,
        ctx_reset: tel.ctx_reset,
        continued_in: None,
        model: tel.model,
        last_speed_tps_x10: tel.last_speed_tps_x10,
        last_output_tokens: tel.last_output_tokens,
        last_turn_ms: tel.last_turn_ms,
        quota: None,
        parent_id,
    })
}

fn oc_query_v1_session_details(
    db: *mut libsqlite3_sys::sqlite3,
    sid: &str,
) -> (Option<String>, Option<String>, u32, OcTurnTelemetry) {
    let Ok(csid) = std::ffi::CString::new(sid) else {
        return (None, None, 0, OcTurnTelemetry::default());
    };
    let mut first_prompt: Option<String> = None;
    let mut last_prompt: Option<String> = None;
    let mut msg_count: u32 = 0;
    let mut tel = OcTurnTelemetry::default();

    let mut stmt: *mut libsqlite3_sys::sqlite3_stmt = std::ptr::null_mut();
    if unsafe {
        libsqlite3_sys::sqlite3_prepare_v2(
            db,
            c"SELECT id, data FROM message WHERE session_id = ?1 ORDER BY time_created ASC".as_ptr(),
            -1,
            &mut stmt,
            std::ptr::null_mut(),
        )
    } == libsqlite3_sys::SQLITE_OK
        && !stmt.is_null()
    {
        let _g = OcStmtGuard(stmt);
        unsafe {
            libsqlite3_sys::sqlite3_bind_text(
                stmt,
                1,
                csid.as_ptr(),
                -1,
                libsqlite3_sys::SQLITE_TRANSIENT(),
            );
        }
        let mut first_user_mid: Option<String> = None;
        let mut last_user_mid: Option<String> = None;
        loop {
            if unsafe { libsqlite3_sys::sqlite3_step(stmt) } != libsqlite3_sys::SQLITE_ROW {
                break;
            }
            let mid = oc_col_str(stmt, 0);
            let raw = oc_col_str(stmt, 1);
            let Ok(v) = serde_json::from_str::<Value>(&raw) else {
                continue;
            };
            let role = v.get("role").and_then(Value::as_str).unwrap_or("");
            match role {
                "user" => {
                    msg_count = msg_count.saturating_add(1);
                    if first_user_mid.is_none() {
                        first_user_mid = Some(mid.clone());
                    }
                    last_user_mid = Some(mid);
                }
                "assistant" => {
                    msg_count = msg_count.saturating_add(1);
                    if let Some(m) = oc_format_model_from_value(&v)
                        .or_else(|| v.get("model").and_then(oc_format_model_from_value))
                    {
                        tel.model = Some(m);
                    }
                    if let Some((inp, out, reasoning, cache_r, cache_w)) =
                        oc_extract_assistant_tokens(&v)
                    {
                        let ctx_used = inp.saturating_add(cache_r).saturating_add(cache_w);
                        if ctx_used > 0 {
                            tel.ctx_used = Some(ctx_used);
                            let win = tel
                                .model
                                .as_deref()
                                .map(oc_model_context_window)
                                .unwrap_or(DEFAULT_CONTEXT_WINDOW);
                            tel.ctx_window = Some(normalize_window_for_used(ctx_used, Some(win)));
                            let (tps, out_tok, ms) =
                                oc_extract_turn_speed(&v, out.saturating_add(reasoning));
                            tel.last_speed_tps_x10 = tps;
                            tel.last_output_tokens = out_tok;
                            tel.last_turn_ms = ms;
                        }
                    }
                }
                _ => {}
            }
        }
        let fetch_part_text = |mid: &str| -> Option<String> {
            let cmid = std::ffi::CString::new(mid).ok()?;
            let mut ps: *mut libsqlite3_sys::sqlite3_stmt = std::ptr::null_mut();
            if unsafe {
                libsqlite3_sys::sqlite3_prepare_v2(
                    db,
                    c"SELECT data FROM part WHERE message_id = ?1 ORDER BY time_created ASC LIMIT 4".as_ptr(),
                    -1,
                    &mut ps,
                    std::ptr::null_mut(),
                )
            } != libsqlite3_sys::SQLITE_OK
                || ps.is_null()
            {
                return None;
            }
            let _pg = OcStmtGuard(ps);
            unsafe {
                libsqlite3_sys::sqlite3_bind_text(
                    ps,
                    1,
                    cmid.as_ptr(),
                    -1,
                    libsqlite3_sys::SQLITE_TRANSIENT(),
                );
            }
            loop {
                if unsafe { libsqlite3_sys::sqlite3_step(ps) } != libsqlite3_sys::SQLITE_ROW {
                    break;
                }
                let raw = oc_col_str(ps, 0);
                if let Ok(v) = serde_json::from_str::<Value>(&raw) {
                    if v.get("type").and_then(Value::as_str) == Some("text") {
                        if let Some(txt) = v.get("text").and_then(Value::as_str) {
                            if let Some(clean) = oc_clean_prompt_preview(txt) {
                                return Some(clean);
                            }
                        }
                    }
                }
            }
            None
        };
        if let Some(ref fm) = first_user_mid {
            first_prompt = fetch_part_text(fm);
        }
        if let Some(ref lm) = last_user_mid {
            last_prompt = if last_user_mid == first_user_mid {
                first_prompt.clone()
            } else {
                fetch_part_text(lm)
            };
        }
    }
    (first_prompt, last_prompt, msg_count, tel)
}

fn read_opencode_sessions_db(db_path: &Path) -> Vec<SessionMeta> {
    use std::sync::{Mutex, OnceLock};
    type Cache = HashMap<PathBuf, ((i64, u64), Vec<SessionMeta>)>;
    static CACHE: OnceLock<Mutex<Cache>> = OnceLock::new();

    let stamp = file_stamp(db_path);
    if let Some(st) = stamp {
        let cache = CACHE.get_or_init(|| Mutex::new(HashMap::new()));
        if let Ok(g) = cache.lock() {
            if let Some((cs, list)) = g.get(db_path) {
                if *cs == st {
                    return list.clone();
                }
            }
        }
    }

    let out = read_opencode_sessions_db_uncached(db_path);
    if let Some(st) = stamp {
        let cache = CACHE.get_or_init(|| Mutex::new(HashMap::new()));
        if let Ok(mut g) = cache.lock() {
            if g.len() > 8 {
                g.clear();
            }
            g.insert(db_path.to_path_buf(), (st, out.clone()));
        }
    }
    out
}

fn read_opencode_sessions_db_uncached(db_path: &Path) -> Vec<SessionMeta> {
    let Some(guard) = open_opencode_db_readonly(db_path) else {
        return Vec::new();
    };
    let db = guard.0;
    let mut out = Vec::new();

    if oc_has_table(db, "session_v2") && oc_has_table(db, "session_message") {
        let mut stmt: *mut libsqlite3_sys::sqlite3_stmt = std::ptr::null_mut();
        let prep = unsafe {
            libsqlite3_sys::sqlite3_prepare_v2(
                db,
                c"SELECT id, parent_id, directory, title, model, time_created, time_updated, time_compacting FROM session_v2 WHERE time_archived IS NULL ORDER BY time_updated DESC LIMIT 500".as_ptr(),
                -1,
                &mut stmt,
                std::ptr::null_mut(),
            )
        };
        let _sg = OcStmtGuard(stmt);
        if prep == libsqlite3_sys::SQLITE_OK && !stmt.is_null() {
            loop {
                if unsafe { libsqlite3_sys::sqlite3_step(stmt) } != libsqlite3_sys::SQLITE_ROW {
                    break;
                }
                if let Some(meta) = oc_build_v2_meta(db, db_path, stmt) {
                    out.push(meta);
                }
            }
        }
        return out;
    }

    if oc_has_table(db, "session") && oc_has_table(db, "message") {
        let mut stmt: *mut libsqlite3_sys::sqlite3_stmt = std::ptr::null_mut();
        let prep = unsafe {
            libsqlite3_sys::sqlite3_prepare_v2(
                db,
                c"SELECT id, parent_id, directory, title, time_created, time_updated FROM session WHERE time_archived IS NULL ORDER BY time_updated DESC LIMIT 500".as_ptr(),
                -1,
                &mut stmt,
                std::ptr::null_mut(),
            )
        };
        let _sg = OcStmtGuard(stmt);
        if prep == libsqlite3_sys::SQLITE_OK && !stmt.is_null() {
            loop {
                if unsafe { libsqlite3_sys::sqlite3_step(stmt) } != libsqlite3_sys::SQLITE_ROW {
                    break;
                }
                let id = oc_col_str(stmt, 0);
                if id.is_empty() {
                    continue;
                }
                let parent_id = oc_col_opt_str(stmt, 1);
                let cwd = oc_col_opt_str(stmt, 2);
                let title = oc_clean_session_title(oc_col_opt_str(stmt, 3));
                let started = oc_ts_to_secs(unsafe { libsqlite3_sys::sqlite3_column_int64(stmt, 4) });
                let updated = oc_ts_to_secs(unsafe { libsqlite3_sys::sqlite3_column_int64(stmt, 5) });
                let (first_prompt, last_prompt, messages, tel) =
                    oc_query_v1_session_details(db, &id);
                if messages == 0 && title.is_none() && first_prompt.is_none() && tel.ctx_used.is_none()
                {
                    continue;
                }
                let project = cwd
                    .as_deref()
                    .and_then(|c| c.trim_end_matches(['/', '\\']).rsplit(['/', '\\']).next())
                    .filter(|s| !s.is_empty())
                    .unwrap_or("OpenCode")
                    .to_string();
                out.push(SessionMeta {
                    agent: "opencode".into(),
                    id,
                    path: db_path.to_path_buf(),
                    cwd,
                    project,
                    branch: None,
                    title,
                    first_prompt,
                    last_prompt,
                    started,
                    updated: updated.max(started),
                    messages: messages.max(1),
                    ctx_used: tel.ctx_used,
                    ctx_window: tel.ctx_window,
                    ctx_reset: tel.ctx_reset,
                    continued_in: None,
                    model: tel.model,
                    last_speed_tps_x10: tel.last_speed_tps_x10,
                    last_output_tokens: tel.last_output_tokens,
                    last_turn_ms: tel.last_turn_ms,
                    quota: None,
                    parent_id,
                });
            }
        }
    }
    out
}

fn read_opencode_single_session(db_path: &Path, session_id: &str) -> Option<SessionMeta> {
    let guard = open_opencode_db_readonly(db_path)?;
    let db = guard.0;
    let csid = std::ffi::CString::new(session_id).ok()?;

    if oc_has_table(db, "session_v2") && oc_has_table(db, "session_message") {
        let mut stmt: *mut libsqlite3_sys::sqlite3_stmt = std::ptr::null_mut();
        let prep = unsafe {
            libsqlite3_sys::sqlite3_prepare_v2(
                db,
                c"SELECT id, parent_id, directory, title, model, time_created, time_updated, time_compacting FROM session_v2 WHERE id = ?1 LIMIT 1".as_ptr(),
                -1,
                &mut stmt,
                std::ptr::null_mut(),
            )
        };
        let _sg = OcStmtGuard(stmt);
        if prep == libsqlite3_sys::SQLITE_OK && !stmt.is_null() {
            unsafe {
                libsqlite3_sys::sqlite3_bind_text(
                    stmt,
                    1,
                    csid.as_ptr(),
                    -1,
                    libsqlite3_sys::SQLITE_TRANSIENT(),
                );
                if libsqlite3_sys::sqlite3_step(stmt) == libsqlite3_sys::SQLITE_ROW {
                    return oc_build_v2_meta(db, db_path, stmt);
                }
            }
        }
        return None;
    }

    if oc_has_table(db, "session") && oc_has_table(db, "message") {
        let mut stmt: *mut libsqlite3_sys::sqlite3_stmt = std::ptr::null_mut();
        let prep = unsafe {
            libsqlite3_sys::sqlite3_prepare_v2(
                db,
                c"SELECT id, parent_id, directory, title, time_created, time_updated FROM session WHERE id = ?1 LIMIT 1".as_ptr(),
                -1,
                &mut stmt,
                std::ptr::null_mut(),
            )
        };
        let _sg = OcStmtGuard(stmt);
        if prep == libsqlite3_sys::SQLITE_OK && !stmt.is_null() {
            unsafe {
                libsqlite3_sys::sqlite3_bind_text(
                    stmt,
                    1,
                    csid.as_ptr(),
                    -1,
                    libsqlite3_sys::SQLITE_TRANSIENT(),
                );
                if libsqlite3_sys::sqlite3_step(stmt) == libsqlite3_sys::SQLITE_ROW {
                    let id = oc_col_str(stmt, 0);
                    let parent_id = oc_col_opt_str(stmt, 1);
                    let cwd = oc_col_opt_str(stmt, 2);
                    let title = oc_clean_session_title(oc_col_opt_str(stmt, 3));
                    let started = oc_ts_to_secs(libsqlite3_sys::sqlite3_column_int64(stmt, 4));
                    let updated = oc_ts_to_secs(libsqlite3_sys::sqlite3_column_int64(stmt, 5));
                    let (first_prompt, last_prompt, messages, tel) =
                        oc_query_v1_session_details(db, &id);
                    let project = cwd
                        .as_deref()
                        .and_then(|c| c.trim_end_matches(['/', '\\']).rsplit(['/', '\\']).next())
                        .filter(|s| !s.is_empty())
                        .unwrap_or("OpenCode")
                        .to_string();
                    return Some(SessionMeta {
                        agent: "opencode".into(),
                        id,
                        path: db_path.to_path_buf(),
                        cwd,
                        project,
                        branch: None,
                        title,
                        first_prompt,
                        last_prompt,
                        started,
                        updated: updated.max(started),
                        messages: messages.max(1),
                        ctx_used: tel.ctx_used,
                        ctx_window: tel.ctx_window,
                        ctx_reset: tel.ctx_reset,
                        continued_in: None,
                        model: tel.model,
                        last_speed_tps_x10: tel.last_speed_tps_x10,
                        last_output_tokens: tel.last_output_tokens,
                        last_turn_ms: tel.last_turn_ms,
                        quota: None,
                        parent_id,
                    });
                }
            }
        }
    }
    None
}

fn summarize_opencode_usage(db_path: &Path, now_secs: i64) -> LocalUsageSummary {
    let mut sum = LocalUsageSummary::default();
    let Some(guard) = open_opencode_db_readonly(db_path) else {
        return sum;
    };
    let db = guard.0;
    if !oc_has_table(db, "session_message") {
        return sum;
    }
    let cutoff_24h_ms = now_secs.saturating_sub(24 * 3600).saturating_mul(1000);
    let cutoff_5h = now_secs.saturating_sub(5 * 3600);
    let cutoff_24h = now_secs.saturating_sub(24 * 3600);

    let mut stmt: *mut libsqlite3_sys::sqlite3_stmt = std::ptr::null_mut();
    let prep = unsafe {
        libsqlite3_sys::sqlite3_prepare_v2(
            db,
            c"SELECT session_id, time_created, data FROM session_message WHERE type = 'assistant' AND time_created >= ?1".as_ptr(),
            -1,
            &mut stmt,
            std::ptr::null_mut(),
        )
    };
    let _sg = OcStmtGuard(stmt);
    if prep != libsqlite3_sys::SQLITE_OK || stmt.is_null() {
        return sum;
    }
    unsafe {
        libsqlite3_sys::sqlite3_bind_int64(stmt, 1, cutoff_24h_ms);
    }
    let mut sess_5h: HashSet<String> = HashSet::new();
    let mut sess_24h: HashSet<String> = HashSet::new();
    loop {
        if unsafe { libsqlite3_sys::sqlite3_step(stmt) } != libsqlite3_sys::SQLITE_ROW {
            break;
        }
        let sid = oc_col_str(stmt, 0);
        let ts = oc_ts_to_secs(unsafe { libsqlite3_sys::sqlite3_column_int64(stmt, 1) });
        let raw = oc_col_str(stmt, 2);
        let Ok(v) = serde_json::from_str::<Value>(&raw) else {
            continue;
        };
        let Some((inp, out, reasoning, cache_r, _cache_w)) = oc_extract_assistant_tokens(&v) else {
            continue;
        };
        let out_total = out.saturating_add(reasoning);
        if inp == 0 && cache_r == 0 && out_total == 0 {
            continue;
        }
        if ts >= cutoff_24h {
            sum.win_24h.input_tokens = sum.win_24h.input_tokens.saturating_add(inp);
            sum.win_24h.cache_read_tokens = sum.win_24h.cache_read_tokens.saturating_add(cache_r);
            sum.win_24h.output_tokens = sum.win_24h.output_tokens.saturating_add(out_total);
            sum.win_24h.turns = sum.win_24h.turns.saturating_add(1);
            sess_24h.insert(sid.clone());
        }
        if ts >= cutoff_5h {
            sum.win_5h.input_tokens = sum.win_5h.input_tokens.saturating_add(inp);
            sum.win_5h.cache_read_tokens = sum.win_5h.cache_read_tokens.saturating_add(cache_r);
            sum.win_5h.output_tokens = sum.win_5h.output_tokens.saturating_add(out_total);
            sum.win_5h.turns = sum.win_5h.turns.saturating_add(1);
            sess_5h.insert(sid);
        }
    }
    sum.win_5h.sessions = sess_5h.len() as u32;
    sum.win_24h.sessions = sess_24h.len() as u32;
    sum
}

fn parse_opencode_context_breakdown(db_path: &Path, session_id: &str) -> Option<ContextBreakdown> {
    let guard = open_opencode_db_readonly(db_path)?;
    let db = guard.0;
    let csid = std::ffi::CString::new(session_id).ok()?;

    if !oc_has_table(db, "session_v2") || !oc_has_table(db, "session_message") {
        // Minimal v1 fallback: use session metadata totals directly.
        let meta = read_opencode_single_session(db_path, session_id)?;
        let used = meta.ctx_used?;
        let window = normalize_window_for_used(used, meta.ctx_window);
        if used == 0 {
            return None;
        }
        return Some(ContextBreakdown {
            agent: "opencode".into(),
            model: meta.model,
            used_tokens: used,
            window_tokens: window,
            is_estimated: true,
            cleared: false,
            compacted_summary_only: false,
            categories: vec![ContextCategory {
                kind: ContextCategoryKind::Conversation,
                detail: format_conv_detail(meta.messages / 2, 0),
                tokens: used,
            }],
            autocompact_buffer: None,
        });
    }

    // Load all parts grouped by message_id so each message can be accounted accurately.
    let mut parts_by_msg: HashMap<String, Vec<(String, String)>> = HashMap::new();
    if oc_has_table(db, "session_part") {
        let mut ps: *mut libsqlite3_sys::sqlite3_stmt = std::ptr::null_mut();
        if unsafe {
            libsqlite3_sys::sqlite3_prepare_v2(
                db,
                c"SELECT message_id, type, data FROM session_part WHERE session_id = ?1 ORDER BY ordinal ASC".as_ptr(),
                -1,
                &mut ps,
                std::ptr::null_mut(),
            )
        } == libsqlite3_sys::SQLITE_OK
            && !ps.is_null()
        {
            let _pg = OcStmtGuard(ps);
            unsafe {
                libsqlite3_sys::sqlite3_bind_text(
                    ps,
                    1,
                    csid.as_ptr(),
                    -1,
                    libsqlite3_sys::SQLITE_TRANSIENT(),
                );
            }
            loop {
                if unsafe { libsqlite3_sys::sqlite3_step(ps) } != libsqlite3_sys::SQLITE_ROW {
                    break;
                }
                let mid = oc_col_str(ps, 0);
                let ptype = oc_col_str(ps, 1);
                let pdata = oc_col_str(ps, 2);
                parts_by_msg.entry(mid).or_default().push((ptype, pdata));
            }
        }
    }

    // Count child subagent sessions attached to this session (`parent_id = session_id`).
    let mut child_sessions_count: usize = 0;
    let mut child_stmt: *mut libsqlite3_sys::sqlite3_stmt = std::ptr::null_mut();
    if unsafe {
        libsqlite3_sys::sqlite3_prepare_v2(
            db,
            c"SELECT COUNT(*) FROM session_v2 WHERE parent_id = ?1".as_ptr(),
            -1,
            &mut child_stmt,
            std::ptr::null_mut(),
        )
    } == libsqlite3_sys::SQLITE_OK
        && !child_stmt.is_null()
    {
        let _cg = OcStmtGuard(child_stmt);
        unsafe {
            libsqlite3_sys::sqlite3_bind_text(
                child_stmt,
                1,
                csid.as_ptr(),
                -1,
                libsqlite3_sys::SQLITE_TRANSIENT(),
            );
            if libsqlite3_sys::sqlite3_step(child_stmt) == libsqlite3_sys::SQLITE_ROW {
                child_sessions_count =
                    libsqlite3_sys::sqlite3_column_int64(child_stmt, 0).max(0) as usize;
            }
        }
    }

    let mut stmt: *mut libsqlite3_sys::sqlite3_stmt = std::ptr::null_mut();
    let prep = unsafe {
        libsqlite3_sys::sqlite3_prepare_v2(
            db,
            c"SELECT id, type, data FROM session_message WHERE session_id = ?1 ORDER BY seq ASC".as_ptr(),
            -1,
            &mut stmt,
            std::ptr::null_mut(),
        )
    };
    let _sg = OcStmtGuard(stmt);
    if prep != libsqlite3_sys::SQLITE_OK || stmt.is_null() {
        return None;
    }
    unsafe {
        libsqlite3_sys::sqlite3_bind_text(
            stmt,
            1,
            csid.as_ptr(),
            -1,
            libsqlite3_sys::SQLITE_TRANSIENT(),
        );
    }

    let mut first_sys_tools_overhead: Option<u64> = None;
    let mut last_used: Option<u64> = None;
    let mut last_model: Option<String> = None;
    let mut compacted_only = false;

    let mut turns: u32 = 0;
    let mut rules_toks: u64 = 0;
    let mut conv_user_toks: u64 = 0;
    let mut conv_asst_toks: u64 = 0;
    let mut conv_tool_io: u64 = 0;
    let mut mcp_toks: u64 = 0;
    let mut mcp_tools_seen: HashSet<String> = HashSet::new();
    let mut subagent_toks: u64 = 0;

    loop {
        if unsafe { libsqlite3_sys::sqlite3_step(stmt) } != libsqlite3_sys::SQLITE_ROW {
            break;
        }
        let mid = oc_col_str(stmt, 0);
        let mtype = oc_col_str(stmt, 1);
        let raw = oc_col_str(stmt, 2);
        let Ok(v) = serde_json::from_str::<Value>(&raw) else {
            continue;
        };

        match mtype.as_str() {
            "compaction" | "summary" => {
                conv_user_toks = 0;
                conv_asst_toks = 0;
                conv_tool_io = 0;
                mcp_toks = 0;
                subagent_toks = 0;
                turns = 0;
                compacted_only = true;
            }
            "system" | "synthetic" => {
                if let Some(txt) = v.get("text").and_then(Value::as_str) {
                    rules_toks = rules_toks.saturating_add(estimate_text_tokens(txt));
                }
            }
            "user" => {
                turns = turns.saturating_add(1);
                compacted_only = false;
                if let Some(txt) = v.get("text").and_then(Value::as_str) {
                    conv_user_toks = conv_user_toks.saturating_add(estimate_text_tokens(txt));
                }
            }
            "assistant" => {
                if let Some(m) = v.get("model").and_then(oc_format_model_from_value) {
                    last_model = Some(m);
                }
                if v.get("summary").and_then(Value::as_bool) == Some(true) {
                    conv_user_toks = 0;
                    conv_asst_toks = 0;
                    conv_tool_io = 0;
                    mcp_toks = 0;
                    subagent_toks = 0;
                    turns = 0;
                    compacted_only = true;
                }
                if let Some((inp, _out, _reasoning, cache_r, cache_w)) =
                    oc_extract_assistant_tokens(&v)
                {
                    let used = inp.saturating_add(cache_r).saturating_add(cache_w);
                    if used > 0 {
                        if first_sys_tools_overhead.is_none() {
                            let prior = rules_toks
                                .saturating_add(conv_user_toks)
                                .saturating_add(conv_asst_toks)
                                .saturating_add(conv_tool_io)
                                .saturating_add(mcp_toks)
                                .saturating_add(subagent_toks);
                            first_sys_tools_overhead = Some(used.saturating_sub(prior));
                        }
                        last_used = Some(used);
                    }
                }
                if let Some(parts) = parts_by_msg.get(&mid) {
                    for (ptype, pdata) in parts {
                        let Ok(pv) = serde_json::from_str::<Value>(pdata) else {
                            continue;
                        };
                        match ptype.as_str() {
                            "text" => {
                                if let Some(txt) = pv.get("text").and_then(Value::as_str) {
                                    conv_asst_toks =
                                        conv_asst_toks.saturating_add(estimate_text_tokens(txt));
                                }
                            }
                            "tool" => {
                                let tname = pv
                                    .get("name")
                                    .and_then(Value::as_str)
                                    .unwrap_or("");
                                let tl = tname.to_ascii_lowercase();
                                let tok = pv
                                    .get("state")
                                    .map(estimate_json_tokens)
                                    .unwrap_or_else(|| estimate_json_tokens(&pv));
                                if tl == "subagent" || tl == "task" || tl.contains("subagent") {
                                    subagent_toks = subagent_toks.saturating_add(tok);
                                } else if tl.starts_with("mcp__")
                                    || tl.starts_with("mcp_")
                                    || tl.contains("__")
                                {
                                    mcp_tools_seen.insert(tname.to_string());
                                    mcp_toks = mcp_toks.saturating_add(tok);
                                } else {
                                    conv_tool_io = conv_tool_io.saturating_add(tok);
                                }
                            }
                            _ => {}
                        }
                    }
                }
            }
            _ => {}
        }
    }

    let used_tokens = last_used.filter(|&u| u > 0)?;
    let model_win = last_model.as_deref().map(oc_model_context_window);
    let window_tokens = normalize_window_for_used(used_tokens, model_win);

    let mut fixed = Vec::new();
    let base_overhead = first_sys_tools_overhead.unwrap_or(0);
    if !compacted_only && base_overhead > 0 {
        fixed.push((ContextCategoryKind::SystemPrompt, None, base_overhead));
    }
    if rules_toks > 0 {
        fixed.push((ContextCategoryKind::Rules, None, rules_toks));
    }
    if mcp_toks > 0 {
        let det = (!mcp_tools_seen.is_empty())
            .then(|| crate::i18n::tf("ag.ctx_tools_n", &[("n", &mcp_tools_seen.len())]));
        fixed.push((ContextCategoryKind::McpTools, det, mcp_toks));
    }
    if subagent_toks > 0 {
        let det = (child_sessions_count > 0).then(|| format!("{child_sessions_count} sessions"));
        fixed.push((ContextCategoryKind::Subagents, det, subagent_toks));
    }

    let conv_raw = conv_user_toks
        .saturating_add(conv_asst_toks)
        .saturating_add(conv_tool_io);
    let fixed_sum: u64 = fixed.iter().map(|(_, _, t)| *t).sum();
    let eff_conv = if fixed_sum < used_tokens {
        used_tokens.saturating_sub(fixed_sum)
    } else {
        conv_raw
    };
    let tool_io_share = if conv_raw > 0 && conv_tool_io > 0 {
        ((conv_tool_io as f64 / conv_raw as f64) * eff_conv as f64).round() as u64
    } else {
        0
    };
    let conv_detail = if compacted_only {
        Some(crate::i18n::t("ag.ctx_compacted").to_string())
    } else {
        format_conv_detail(turns, tool_io_share)
    };
    let categories = calibrate_breakdown_categories(fixed, conv_raw, conv_detail, used_tokens);

    Some(ContextBreakdown {
        agent: "opencode".into(),
        model: last_model,
        used_tokens,
        window_tokens,
        is_estimated: true,
        cleared: false,
        compacted_summary_only: compacted_only,
        categories,
        autocompact_buffer: None,
    })
}

/// Format a unix timestamp as a compact relative age (`2m`, `3h`, `昨天`, `11-09`).
pub fn relative_time_short(unix_secs: i64, now_secs: i64) -> String {
    let diff = (now_secs - unix_secs).max(0);
    if diff < 60 {
        "now".into()
    } else if diff < 3600 {
        format!("{}m", diff / 60)
    } else if diff < 86_400 {
        format!("{}h", diff / 3600)
    } else if diff < 86_400 * 7 {
        format!("{}d", diff / 86_400)
    } else {
        chrono::DateTime::from_timestamp(unix_secs, 0)
            .map(|dt| dt.format("%m-%d").to_string())
            .unwrap_or_else(|| format!("{}d", diff / 86_400))
    }
}

pub fn now_unix_secs() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_claude_head_tail_and_skips_sidechains() {
        let tmp = std::env::temp_dir().join(format!("shellax-hist-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&tmp);
        let proj = tmp.join("projects").join("-Users-test-ShellAX");
        std::fs::create_dir_all(&proj).unwrap();

        let main_file = proj.join("11111111-2222-3333-4444-555555555555.jsonl");
        let mut content = String::new();
        content.push_str(r#"{"type":"user","sessionId":"11111111-2222-3333-4444-555555555555","cwd":"/Users/test/ShellAX","gitBranch":"feat/ui","timestamp":"2026-11-17T01:00:00Z","isSidechain":false,"message":{"role":"user","content":"修复 SFTP 断点续传"}}"#);
        content.push('\n');
        // Pad > 250KB of multibyte CJK lines in the middle to exercise head/tail slicing safely.
        let filler = format!(r#"{{"type":"assistant","message":{{"role":"assistant","content":"{}"}}}}"#, "中文测试内容".repeat(40));
        for _ in 0..900 {
            content.push_str(&filler);
            content.push('\n');
        }
        content.push_str(r#"{"type":"ai-title","aiTitle":"SFTP resume fix","sessionId":"11111111-2222-3333-4444-555555555555"}"#);
        content.push('\n');
        content.push_str(r#"{"type":"assistant","message":{"role":"assistant","model":"claude-opus-5-5","usage":{"input_tokens":12000,"cache_read_input_tokens":686000}}}"#);
        content.push('\n');
        content.push_str(r#"{"type":"last-prompt","lastPrompt":"再加上单元测试","timestamp":"2026-11-17T02:00:00Z"}"#);
        content.push('\n');
        std::fs::write(&main_file, &content).unwrap();

        let side_file = proj.join("99999999-2222-3333-4444-555555555555.jsonl");
        std::fs::write(
            &side_file,
            r#"{"type":"user","sessionId":"99999999","isSidechain":true,"message":{"role":"user","content":"subtask"}}"#,
        )
        .unwrap();

        let codex_home = tmp.join("codex");
        let codex_day = codex_home.join("sessions/2026/11/17");
        std::fs::create_dir_all(&codex_day).unwrap();
        std::fs::write(
            codex_home.join("session_index.jsonl"),
            "{\"id\":\"019a0000-0000-7000-8000-000000000001\",\"thread_name\":\"Add IP ping latency\"}\n",
        )
        .unwrap();
        std::fs::write(
            codex_day.join("rollout-2026-11-17-019a0000-0000-7000-8000-000000000001.jsonl"),
            concat!(
                r#"{"timestamp":"2026-11-17T03:00:00Z","type":"session_meta","payload":{"id":"019a0000-0000-7000-8000-000000000001","cwd":"/Users/test/ShellAX","git":{"branch":"master"}}}"#,
                "\n",
                r#"{"timestamp":"2026-11-17T03:01:00Z","type":"event_msg","payload":{"type":"user_message","message":"增加 IP 延迟测试"}}"#,
                "\n"
            ),
        )
        .unwrap();

        let providers: Vec<Box<dyn HistoryProvider>> = vec![
            Box::new(ClaudeProvider::with_root(tmp.join("projects"))),
            Box::new(CodexProvider::with_home(codex_home)),
        ];
        let cache = tmp.join("agent-history.json");
        let list = scan_all(&cache, &providers);
        assert_eq!(list.len(), 2);
        assert_eq!(list[0].agent, "codex");
        assert_eq!(list[0].display_title(), "Add IP ping latency");
        assert_eq!(list[0].branch.as_deref(), Some("master"));

        assert_eq!(list[1].agent, "claude");
        assert_eq!(list[1].display_title(), "SFTP resume fix");
        assert_eq!(list[1].first_prompt.as_deref(), Some("修复 SFTP 断点续传"));
        assert_eq!(list[1].last_prompt.as_deref(), Some("再加上单元测试"));
        assert_eq!(list[1].branch.as_deref(), Some("feat/ui"));
        assert_eq!(list[1].ctx_used, Some(698_000));
        assert_eq!(list[1].ctx_window, Some(1_000_000));
        assert_eq!(list[1].context_ring_info(), Some((0.698, "70%".into())));
        assert!(list[1].matches_query("断点续传"));

        let cached = load_cached(&cache);
        assert_eq!(cached.len(), 2);

        let agy_home = tmp.join("agy");
        std::fs::create_dir_all(agy_home.join("cache")).unwrap();
        let agy_log_dir = agy_home.join("brain/c1/.system_generated/logs");
        std::fs::create_dir_all(&agy_log_dir).unwrap();
        std::fs::write(
            agy_log_dir.join("transcript.jsonl"),
            concat!(
                r#"{"step_index":10,"type":"PLANNER_RESPONSE","model":"gemini-4-hydrogen","input_tokens":6000,"cache_read_tokens":510000,"output_tokens":900}"#,
                "\n",
                r#"{"step_index":11,"type":"CHECKPOINT","input_tokens":6400,"cache_read_tokens":510858,"output_tokens":12972}"#,
                "\n"
            ),
        )
        .unwrap();
        std::fs::write(
            agy_home.join("cache/conversation_metadata.json"),
            r#"{"conversations":{"c1":{"summary":{"ID":"c1","Title":"Greeting And Hello","Preview":"你好","NumSteps":4,"UpdatedAt":"2026-11-17T10:43:06Z","WorkspaceURIs":["file:///Users/test/ShellAX"],"AppDataDir":"antigravity-cli"}},"c2":{"summary":{"ID":"c2","Title":"IDE Chat","NumSteps":10,"UpdatedAt":"2026-11-17T10:00:00Z","WorkspaceURIs":["file:///Users/test/ShellAX"],"AppDataDir":"antigravity"}}}}"#,
        )
        .unwrap();
        let agy_provider = AntigravityProvider::with_home(agy_home);
        let agy_list = agy_provider.extra_sessions();
        assert_eq!(agy_list.len(), 1);
        assert_eq!(agy_list[0].agent, "agy");
        assert_eq!(agy_list[0].display_title(), "Greeting And Hello");
        assert_eq!(agy_list[0].cwd.as_deref(), Some("/Users/test/ShellAX"));
        // After CHECKPOINT, context drops from 516k down to the compacted summary output (12,972).
        assert_eq!(agy_list[0].ctx_used, Some(12_972));
        assert!(agy_list[0].ctx_reset);

        // Next PLANNER_RESPONSE replaces checkpoint estimate with exact post-compact input+cache.
        std::fs::write(
            agy_log_dir.join("transcript.jsonl"),
            concat!(
                r#"{"step_index":10,"type":"PLANNER_RESPONSE","model":"gemini-4-hydrogen","input_tokens":6000,"cache_read_tokens":510000,"output_tokens":900}"#,
                "\n",
                r#"{"step_index":11,"type":"CHECKPOINT","input_tokens":6400,"cache_read_tokens":510858,"output_tokens":12972}"#,
                "\n",
                r#"{"step_index":12,"type":"PLANNER_RESPONSE","model":"gemini-4-hydrogen","input_tokens":24839,"cache_read_tokens":0,"output_tokens":335}"#,
                "\n"
            ),
        )
        .unwrap();
        let agy_list2 = agy_provider.extra_sessions();
        assert_eq!(agy_list2[0].ctx_used, Some(24_839));
        assert_eq!(agy_list2[0].ctx_window, Some(1_000_000));
        assert!(!agy_list2[0].ctx_reset);

        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[test]
    fn claude_and_codex_respect_compact_clear_continued_in_and_large_trailing_blobs() {
        let tmp = std::env::temp_dir().join(format!(
            "shellax-hist-ctx-{}-{}",
            std::process::id(),
            now_unix_secs()
        ));
        let _ = std::fs::remove_dir_all(&tmp);
        let proj = tmp.join("projects/p1");
        std::fs::create_dir_all(&proj).unwrap();

        // 1. Claude compact_boundary clears stale 700k pre-compact usage until next assistant turn.
        let compact_file = proj.join("compacted-session.jsonl");
        std::fs::write(
            &compact_file,
            concat!(
                r#"{"type":"user","sessionId":"compacted-session","cwd":"/repo","message":{"role":"user","content":"start"}}"#,
                "\n",
                r#"{"type":"assistant","message":{"role":"assistant","model":"claude-opus-5-5","usage":{"input_tokens":10000,"cache_read_input_tokens":690000}}}"#,
                "\n",
                r#"{"type":"system","subtype":"compact_boundary","compactMetadata":{"trigger":"manual","preTokens":700000}}"#,
                "\n",
                r#"{"type":"assistant","message":{"role":"assistant","model":"<synthetic>","usage":{"input_tokens":0}}}"#,
                "\n"
            ),
        )
        .unwrap();
        let cp = ClaudeProvider::with_root(tmp.join("projects"));
        let md = std::fs::metadata(&compact_file).unwrap();
        let m = cp.parse_file(&compact_file, 100, md.len()).unwrap();
        assert_eq!(m.ctx_used, None);
        assert!(m.ctx_reset);
        assert!(m.context_detail().is_none());

        // 2. Claude `/clear` resets usage to 0% (`Some(0)` + `ctx_reset`) and does not pollute prompts.
        let cleared_file = proj.join("cleared-session.jsonl");
        std::fs::write(
            &cleared_file,
            concat!(
                r#"{"type":"user","sessionId":"cleared-session","cwd":"/repo","message":{"role":"user","content":"real task"}}"#,
                "\n",
                r#"{"type":"assistant","message":{"role":"assistant","model":"claude-opus-5-5","usage":{"input_tokens":50000,"cache_read_input_tokens":450000}}}"#,
                "\n",
                r#"{"type":"user","sessionId":"cleared-session","message":{"role":"user","content":"<command-name>/clear</command-name>"}}"#,
                "\n",
                r#"{"type":"system","subtype":"local_command","commandRun":{"command":"clear","args":""}}"#,
                "\n",
                r#"{"type":"continued-in","sessionId":"cleared-session","continuedInSessionId":"next-session-id"}"#,
                "\n"
            ),
        )
        .unwrap();
        let md = std::fs::metadata(&cleared_file).unwrap();
        let m = cp.parse_file(&cleared_file, 100, md.len()).unwrap();
        assert_eq!(m.ctx_used, Some(0));
        assert!(m.ctx_reset);
        assert_eq!(m.first_prompt.as_deref(), Some("real task"));
        assert_eq!(m.last_prompt.as_deref(), Some("real task"));
        assert_eq!(m.continued_in.as_deref(), Some("next-session-id"));
        let det = m.context_detail().expect("cleared detail");
        assert_eq!(det.frac, 0.0);
        assert_eq!(det.short_label, "0%");
        assert_eq!(det.bar_label, "0%");

        // 3. Large trailing blob (>128KB) must NOT cause fallback to turn-1 `head` usage.
        let blob_file = proj.join("blob-session.jsonl");
        let mut body = String::new();
        body.push_str(r#"{"type":"user","sessionId":"blob-session","cwd":"/repo","message":{"role":"user","content":"big session"}}"#);
        body.push('\n');
        body.push_str(r#"{"type":"assistant","message":{"role":"assistant","model":"claude-opus-5-5","usage":{"input_tokens":5000,"cache_read_input_tokens":5000}}}"#);
        body.push('\n');
        // Later turn with 420k context
        body.push_str(r#"{"type":"assistant","message":{"role":"assistant","model":"claude-opus-5-5","usage":{"input_tokens":20000,"cache_read_input_tokens":400000}}}"#);
        body.push('\n');
        // >160KB trailing non-assistant blob so 128KB tail misses the 420k assistant line.
        let huge = format!(r#"{{"type":"api-request-blob","data":"{}"}}"#, "x".repeat(170_000));
        body.push_str(&huge);
        body.push('\n');
        std::fs::write(&blob_file, &body).unwrap();
        let md = std::fs::metadata(&blob_file).unwrap();
        let m = cp.parse_file(&blob_file, 100, md.len()).unwrap();
        assert_eq!(m.ctx_used, Some(420_000));
        assert_eq!(m.ctx_window, Some(1_000_000));
        assert!(!m.ctx_reset);

        // 4. Codex `compacted` / `context_compacted` clears stale token_count until next turn.
        let codex_home = tmp.join("codex");
        let codex_file = codex_home.join("sessions/rollout-1.jsonl");
        std::fs::create_dir_all(codex_file.parent().unwrap()).unwrap();
        std::fs::write(
            &codex_file,
            concat!(
                r#"{"type":"session_meta","payload":{"id":"cx-1","cwd":"/repo"}}"#,
                "\n",
                r#"{"type":"event_msg","payload":{"type":"user_message","message":"hello"}}"#,
                "\n",
                r#"{"type":"event_msg","payload":{"type":"token_count","info":{"model_context_window":200000,"last_token_usage":{"input_tokens":150000}}}}"#,
                "\n",
                r#"{"type":"event_msg","payload":{"type":"context_compacted"}}"#,
                "\n"
            ),
        )
        .unwrap();
        let xp = CodexProvider::with_home(codex_home);
        let md = std::fs::metadata(&codex_file).unwrap();
        let xm = xp.parse_file(&codex_file, 100, md.len()).unwrap();
        assert_eq!(xm.ctx_used, None);
        assert!(xm.ctx_reset);
        assert_eq!(xm.ctx_window, Some(200_000));

        // 5. Context breakdown calibration across Claude, Antigravity, and Codex.
        let bd_file = proj.join("breakdown-claude.jsonl");
        std::fs::write(
            &bd_file,
            concat!(
                r#"{"type":"api-request-shape","shapeHash":"h1","shape":{"system":[{"type":"text","text":"You are Claude Code."}],"tools":[{"name":"Bash","description":"Run shell"},{"name":"mcp__github__get_issue","description":"Read issue"}]}}"#,
                "\n",
                r#"{"type":"api-request","shapeHash":"h1"}"#,
                "\n",
                r#"{"type":"attachment","attachment":{"type":"instructions","files":[{"path":"/repo/AGENTS.md","content":"Keep code clean.\n保持代码整洁。"}]},"rendered":[]}"#,
                "\n",
                r#"{"type":"attachment","attachment":{"type":"skill_listing","skillCount":3},"rendered":["skill-a","skill-b","skill-c"]}"#,
                "\n",
                r#"{"type":"attachment","attachment":{"type":"agent_listing_delta"},"rendered":["subagent-research"]}"#,
                "\n",
                r#"{"type":"user","sessionId":"bd1","message":{"role":"user","content":"Analyze the repo"}}"#,
                "\n",
                r#"{"type":"assistant","message":{"role":"assistant","model":"claude-opus-5-5","content":[{"type":"tool_use","name":"Bash","input":{"command":"ls"}}],"usage":{"input_tokens":1000,"cache_read_input_tokens":19000}}}"#,
                "\n"
            ),
        )
        .unwrap();
        let bd = analyze_context_breakdown("claude", &bd_file).expect("claude breakdown");
        assert_eq!(bd.used_tokens, 20_000);
        assert_eq!(bd.window_tokens, 1_000_000);
        assert_eq!(
            bd.categories.iter().map(|c| c.tokens).sum::<u64>(),
            bd.used_tokens
        );
        assert!(bd
            .categories
            .iter()
            .any(|c| c.kind == ContextCategoryKind::SystemPrompt));
        assert!(bd
            .categories
            .iter()
            .any(|c| c.kind == ContextCategoryKind::ToolDefinitions));
        assert!(bd
            .categories
            .iter()
            .any(|c| c.kind == ContextCategoryKind::McpTools));
        assert!(bd
            .categories
            .iter()
            .any(|c| c.kind == ContextCategoryKind::Rules));
        assert!(bd
            .categories
            .iter()
            .any(|c| c.kind == ContextCategoryKind::Skills));
        assert!(bd
            .categories
            .iter()
            .any(|c| c.kind == ContextCategoryKind::Subagents));
        assert!(bd
            .categories
            .iter()
            .any(|c| c.kind == ContextCategoryKind::Conversation));

        // 6. Antigravity breakdown prefers transcript_full.jsonl and sums exactly to used_tokens.
        let agy_bd_dir = tmp.join("agy_bd/brain/c9/.system_generated/logs");
        std::fs::create_dir_all(&agy_bd_dir).unwrap();
        std::fs::write(agy_bd_dir.join("transcript.jsonl"), "{}\n").unwrap();
        std::fs::write(
            agy_bd_dir.join("transcript_full.jsonl"),
            concat!(
                r#"{"step_index":0,"type":"USER_INPUT","content":"你好，帮我看下项目"}"#,
                "\n",
                r#"{"step_index":1,"type":"PLANNER_RESPONSE","model":"gemini-4-hydrogen","input_tokens":15000,"cache_read_tokens":0,"thinking":"let me inspect","tool_calls":[{"name":"run_command"}]}"#,
                "\n",
                r#"{"step_index":2,"type":"GENERIC","content":"src/main.rs\nsrc/agent.rs"}"#,
                "\n",
                r#"{"step_index":3,"type":"PLANNER_RESPONSE","model":"gemini-4-hydrogen","input_tokens":3000,"cache_read_tokens":15000,"content":"查看完成"}"#,
                "\n"
            ),
        )
        .unwrap();
        let agy_bd =
            analyze_context_breakdown("agy", &agy_bd_dir.join("transcript.jsonl")).expect("agy bd");
        assert_eq!(agy_bd.used_tokens, 18_000);
        assert_eq!(agy_bd.window_tokens, 1_000_000);
        assert_eq!(
            agy_bd.categories.iter().map(|c| c.tokens).sum::<u64>(),
            agy_bd.used_tokens
        );

        // 6. Claude `/clear` + `/context` (`isMeta: true` markdown) reports context before first assistant turn,
        // and subsequent `assistant.usage` supersedes it cleanly.
        let ctx_cmd_file = proj.join("post-clear-context.jsonl");
        std::fs::write(
            &ctx_cmd_file,
            concat!(
                r#"{"type":"user","sessionId":"post-clear-context","cwd":"/repo","message":{"role":"user","content":"<command-name>/clear</command-name>"}}"#,
                "\n",
                r###"{"type":"user","isMeta":true,"sessionId":"post-clear-context","cwd":"/repo","message":{"role":"user","content":"## Context Usage\n\n**Model:** claude-opus-5-5  \n**Tokens:** 25.5k / 1m (3%)\n\n### Messages\n"}}"###,
                "\n"
            ),
        )
        .unwrap();
        let md = std::fs::metadata(&ctx_cmd_file).unwrap();
        let cm = cp.parse_file(&ctx_cmd_file, 100, md.len()).unwrap();
        assert_eq!(cm.ctx_used, Some(25_500));
        assert_eq!(cm.ctx_window, Some(1_000_000));
        assert!(cm.ctx_reset);
        let cdet = cm.context_detail().expect("context command detail");
        assert_eq!(cdet.short_label, "3%");
        assert_eq!(cdet.used, 25_500);
        assert_eq!(cdet.window, 1_000_000);

        std::fs::write(
            &ctx_cmd_file,
            concat!(
                r#"{"type":"user","sessionId":"post-clear-context","cwd":"/repo","message":{"role":"user","content":"<command-name>/clear</command-name>"}}"#,
                "\n",
                r###"{"type":"user","isMeta":true,"sessionId":"post-clear-context","cwd":"/repo","message":{"role":"user","content":"## Context Usage\n\n**Model:** claude-opus-5-5  \n**Tokens:** 25.5k / 1m (3%)"}}"###,
                "\n",
                r#"{"type":"assistant","message":{"role":"assistant","model":"claude-opus-5-5","usage":{"input_tokens":2,"cache_creation_input_tokens":22713,"cache_read_input_tokens":22933}}}"#,
                "\n"
            ),
        )
        .unwrap();
        let md2 = std::fs::metadata(&ctx_cmd_file).unwrap();
        let cm2 = cp.parse_file(&ctx_cmd_file, 101, md2.len()).unwrap();
        assert_eq!(cm2.ctx_used, Some(45_648));
        assert!(!cm2.ctx_reset);

        // 7. Claude API settings `[1M]` / `[2M]` overrides resolve without running `/context`,
        // and explicit `/context` 1M window is preserved across subsequent assistant turns for
        // unknown custom API models.
        let settings_val: Value = serde_json::from_str(
            r#"{
                "model": "custom-top[2M]",
                "env": {
                    "ANTHROPIC_DEFAULT_FABLE_MODEL": "claude-fable-5-2[1M]",
                    "ANTHROPIC_MODEL": "my-api-proxy[1M]"
                }
            }"#,
        )
        .unwrap();
        let mut overrides = HashMap::new();
        extract_claude_settings_model_windows(&settings_val, &mut overrides);
        assert_eq!(
            claude_model_context_window_with_overrides("claude-fable-5-2", &overrides),
            1_000_000
        );
        assert_eq!(
            claude_model_context_window_with_overrides("my-api-proxy-20260501", &overrides),
            1_000_000
        );
        assert_eq!(
            claude_model_context_window_with_overrides("custom-top", &overrides),
            2_000_000
        );
        assert_eq!(
            claude_model_context_window_with_overrides("claude-fable-5-2", &HashMap::new()),
            1_000_000
        );
        // Unrecognized Claude / custom proxy models default to 1M when no explicit window is set,
        // while explicit bracket suffixes still override cleanly.
        assert_eq!(
            claude_model_context_window_with_overrides("claude-sonnet-4-20250514", &HashMap::new()),
            1_000_000
        );
        assert_eq!(
            claude_model_context_window_with_overrides("custom-proxy-v1", &HashMap::new()),
            1_000_000
        );
        assert_eq!(
            claude_model_context_window_with_overrides("custom-proxy-v1[200k]", &HashMap::new()),
            200_000
        );
        assert_eq!(oc_model_context_window("unknown-custom-model"), 1_000_000);

        let api_file = proj.join("api-custom-model.jsonl");
        std::fs::write(
            &api_file,
            concat!(
                r#"{"type":"user","sessionId":"api-custom-model","cwd":"/repo","message":{"role":"user","content":"hi"}}"#,
                "\n",
                r###"{"type":"user","isMeta":true,"sessionId":"api-custom-model","cwd":"/repo","message":{"role":"user","content":"## Context Usage\n\n**Model:** custom-proxy-v1[2m]  \n**Tokens:** 25.5k / 2m (1%)"}}"###,
                "\n",
                r#"{"type":"assistant","message":{"role":"assistant","model":"custom-proxy-v1","usage":{"input_tokens":10000,"cache_read_input_tokens":35000}}}"#,
                "\n"
            ),
        )
        .unwrap();
        let md3 = std::fs::metadata(&api_file).unwrap();
        let cm3 = cp.parse_file(&api_file, 102, md3.len()).unwrap();
        assert_eq!(cm3.ctx_used, Some(45_000));
        assert_eq!(cm3.ctx_window, Some(2_000_000));
        let bd3 = analyze_context_breakdown("claude", &api_file).expect("api bd");
        assert_eq!(bd3.window_tokens, 2_000_000);

        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[test]
    fn telemetry_model_speed_quota_and_local_usage() {
        assert_eq!(
            format_model_short("gemini-4-neon-high"),
            "Gemini 4 Neon (High)"
        );
        assert_eq!(
            format_model_short("gemini-4-neon-medium"),
            "Gemini 4 Neon (Med)"
        );
        assert_eq!(
            format_model_short("claude-opus-5-5-high"),
            "Opus 5.5 (High)"
        );
        assert_eq!(
            format_model_short("claude-sonnet-4-6-20251022"),
            "Sonnet 4.6"
        );
        assert_eq!(format_model_short("gpt-5.3-codex"), "GPT-5.3 Codex");
        assert_eq!(
            format_model_short("Gemini 4 Neon (High)"),
            "Gemini 4 Neon (High)"
        );

        let tmp = std::env::temp_dir().join(format!(
            "shellax_tel_test_{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&tmp);
        let agy_dir = tmp.join("agy/brain/s1/.system_generated/logs");
        std::fs::create_dir_all(&agy_dir).unwrap();
        let agy_tr = agy_dir.join("transcript.jsonl");
        std::fs::write(
            &agy_tr,
            concat!(
                r#"{"step_index":0,"type":"USER_INPUT","created_at":"2026-11-27T09:59:19Z","content":"hi"}"#,
                "\n",
                r#"{"step_index":1,"type":"PLANNER_RESPONSE","created_at":"2026-11-27T09:59:19Z","model":"gemini-4-neon-high","input_tokens":20000,"cache_read_tokens":5000,"output_tokens":529,"status":"DONE"}"#,
                "\n",
                r#"{"step_index":2,"type":"GENERIC","created_at":"2026-11-27T09:59:27Z","status":"DONE"}"#,
                "\n"
            ),
        )
        .unwrap();
        let tel = parse_antigravity_transcript_telemetry(&agy_tr);
        assert_eq!(tel.model.as_deref(), Some("gemini-4-neon-high"));
        assert_eq!(tel.ctx_used, Some(25_000));
        assert_eq!(tel.ctx_window, Some(1_000_000));
        assert_eq!(tel.last_output_tokens, Some(529));
        assert_eq!(tel.last_turn_ms, Some(8_000));
        // 529 / 8.0 = 66.125 -> 661 tenths
        assert_eq!(tel.last_speed_tps_x10, Some(661));

        // Local 5h / 24h aggregation
        let now_secs = parse_iso_secs("2026-11-27T10:00:00Z").unwrap();
        let sum = summarize_usage_files("agy", std::slice::from_ref(&agy_tr), now_secs);
        assert_eq!(sum.win_5h.turns, 1);
        assert_eq!(sum.win_5h.sessions, 1);
        assert_eq!(sum.win_5h.total_tokens(), 25_529);
        assert_eq!(sum.win_24h.total_tokens(), 25_529);

        // Codex rate_limits + model + speed
        let codex_home = tmp.join("codex");
        let codex_file = codex_home.join("sessions/2026/11/27/rollout-test.jsonl");
        std::fs::create_dir_all(codex_file.parent().unwrap()).unwrap();
        std::fs::write(
            &codex_file,
            concat!(
                r#"{"timestamp":"2026-11-27T09:59:00Z","type":"session_meta","payload":{"id":"cx-q1","cwd":"/repo"}}"#,
                "\n",
                r#"{"timestamp":"2026-11-27T09:59:01Z","type":"turn_context","payload":{"model":"gpt-5.3-codex"}}"#,
                "\n",
                r#"{"timestamp":"2026-11-27T09:59:01Z","type":"event_msg","payload":{"type":"user_message","message":"analyze"}}"#,
                "\n",
                r#"{"timestamp":"2026-11-27T09:59:11Z","type":"event_msg","payload":{"type":"token_count","info":{"model_context_window":256000,"last_token_usage":{"input_tokens":30000,"output_tokens":500}},"rate_limits":{"plan_type":"plus","primary":{"used_percent":38.4,"window_minutes":300,"resets_at":1795780000},"secondary":{"used_percent":14.0,"window_minutes":10080,"resets_at":1796300000}}}}"#,
                "\n"
            ),
        )
        .unwrap();
        let cp = CodexProvider::with_home(codex_home);
        let md = std::fs::metadata(&codex_file).unwrap();
        let cm = cp.parse_file(&codex_file, 100, md.len()).unwrap();
        assert_eq!(cm.model.as_deref(), Some("gpt-5.3-codex"));
        assert_eq!(cm.last_speed_tps_x10, Some(500)); // 500 tok / 10s = 50.0 tok/s
        let q = cm.quota.expect("codex quota");
        assert_eq!(q.plan.as_deref(), Some("plus"));
        assert_eq!(q.primary.label, "5h");
        assert_eq!(q.primary.used_pct, 38);
        assert_eq!(q.primary.resets_at, Some(1795780000));
        let sec = q.secondary.expect("codex 7d quota");
        assert_eq!(sec.label, "7d");
        assert_eq!(sec.used_pct, 14);

        // Antigravity `agy -p "/usage" --output-format json` parsing + model-group selection
        let agy_usage_json = r#"{"conversation_id":"","status":"SUCCESS","command":{"name":"usage","data":{"groups":[{"name":"Gemini Models","buckets":[{"id":"gemini-weekly","name":"Weekly Limit Remaining","window":"weekly","remaining_fraction":0.5801,"reset_time":"2026-12-03T07:01:59Z"},{"id":"gemini-5h","name":"Five Hour Limit Remaining","window":"5h","remaining_fraction":0.8221,"reset_time":"2026-11-27T14:35:09Z"}]},{"name":"Claude and GPT models","buckets":[{"id":"3p-weekly","name":"Weekly Limit Remaining","window":"weekly","remaining_fraction":0.4761,"reset_time":"2026-12-03T01:57:30Z"},{"id":"3p-5h","name":"Five Hour Limit Remaining","window":"5h","remaining_fraction":0.9927,"reset_time":"2026-11-27T14:31:21Z"}]}]}}}"#;
        let aq_gem = parse_antigravity_usage_json(agy_usage_json, Some("gemini-4-neon-high"))
            .expect("agy gemini quota");
        assert_eq!(aq_gem.groups.len(), 2);
        assert_eq!(aq_gem.plan.as_deref(), Some("Gemini Models"));
        assert_eq!(aq_gem.primary.label, "5h");
        assert_eq!(aq_gem.primary.used_pct, 18); // 82% left
        assert_eq!(aq_gem.secondary.as_ref().unwrap().label, "7d");
        assert_eq!(aq_gem.secondary.as_ref().unwrap().used_pct, 42); // 58% left

        let aq_claude = select_antigravity_quota_for_model(&aq_gem, Some("claude-opus-5-5-high"));
        assert_eq!(aq_claude.plan.as_deref(), Some("Claude and GPT models"));
        assert_eq!(aq_claude.primary.used_pct, 1); // 99% left
        assert_eq!(aq_claude.secondary.as_ref().unwrap().used_pct, 52); // 48% left

        // BillingMode detection helpers (API vs Subscription)
        let claude_api: Value = serde_json::json!({
            "env": { "ANTHROPIC_BASE_URL": "https://proxy.example.com", "ANTHROPIC_AUTH_TOKEN": "tok" }
        });
        assert!(claude_settings_uses_api(&claude_api));
        let claude_sub: Value = serde_json::json!({ "model": "claude-opus-5-5" });
        assert!(!claude_settings_uses_api(&claude_sub));
        assert!(parse_codex_toml_uses_api("model = \"gpt-5.3-codex\"\nbase_url = \"https://custom.api\"\n"));
        assert!(!parse_codex_toml_uses_api("model = \"gpt-5.3-codex\"\n"));
        assert_eq!(
            parse_codex_toml_model("model = \"gpt-5.3-codex\"\n[mcp]\nmodel = \"other\"\n").as_deref(),
            Some("gpt-5.3-codex")
        );

        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[test]
    fn antigravity_subsecond_final_turn_uses_ms_mtime_fallback() {
        let tmp = std::env::temp_dir().join(format!(
            "shellax_tel_ms_test_{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&tmp);
        std::fs::create_dir_all(&tmp).unwrap();
        let tr = tmp.join("transcript.jsonl");
        let line = concat!(
            r#"{"step_index":0,"type":"PLANNER_RESPONSE","created_at":"2026-11-27T10:00:00.100Z","model":"gemini-4-neon-high","input_tokens":1000,"output_tokens":300,"status":"DONE"}"#,
            "\n"
        );
        std::fs::write(&tr, line).unwrap();
        // Set mtime to 2026-11-27T10:00:00.700Z (same second as created_at, +600ms).
        let pr_ms = parse_iso_ms("2026-11-27T10:00:00.100Z").unwrap() as u64;
        let mtime = UNIX_EPOCH + std::time::Duration::from_millis(pr_ms + 600);
        std::fs::OpenOptions::new()
            .write(true)
            .open(&tr)
            .unwrap()
            .set_modified(mtime)
            .unwrap();

        let tel = parse_antigravity_transcript_telemetry(&tr);
        assert_eq!(tel.last_output_tokens, Some(300));
        assert_eq!(tel.last_turn_ms, Some(600));
        // 300 / 0.6 = 500.0 tok/s -> 5000 tenths
        assert_eq!(tel.last_speed_tps_x10, Some(5000));

        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[test]
    fn tps_accuracy_and_usage_dedup_across_claude_codex_and_agy() {
        let tmp = std::env::temp_dir().join(format!(
            "shellax_tps_accuracy_{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&tmp);
        std::fs::create_dir_all(&tmp).unwrap();
        let now_secs = parse_iso_secs("2026-11-27T10:10:00Z").unwrap();

        // 1. Claude: multi-block response sharing `message.id` + intervening `attachment` rows.
        // True elapsed for msg_1 is `09:41:49.982Z - 09:41:33.571Z = 16_411ms` (44.0 tok/s, NOT 210 tok/s).
        // msg_2 is preceded by an `attachment` 1ms AFTER its own timestamp and must still measure 13_781ms.
        let claude_root = tmp.join("claude_proj");
        std::fs::create_dir_all(&claude_root).unwrap();
        let claude_file = claude_root.join("sess-1.jsonl");
        std::fs::write(
            &claude_file,
            concat!(
                r#"{"sessionId":"sess-1","cwd":"/repo","timestamp":"2026-11-27T09:41:33.483Z","type":"user","message":{"role":"user","content":"go"}}"#,
                "\n",
                r#"{"timestamp":"2026-11-27T09:41:33.571Z","type":"api-request"}"#,
                "\n",
                r#"{"timestamp":"2026-11-27T09:41:46.534Z","type":"attachment"}"#,
                "\n",
                r#"{"timestamp":"2026-11-27T09:41:46.532Z","type":"assistant","message":{"id":"msg_1","model":"claude-sonnet-4-6","usage":{"input_tokens":1000,"cache_read_input_tokens":5000,"output_tokens":722},"content":[{"type":"thinking"}]}}"#,
                "\n",
                r#"{"timestamp":"2026-11-27T09:41:46.548Z","type":"assistant","message":{"id":"msg_1","model":"claude-sonnet-4-6","usage":{"input_tokens":1000,"cache_read_input_tokens":5000,"output_tokens":722},"content":[{"type":"text","text":"ok"}]}}"#,
                "\n",
                r#"{"timestamp":"2026-11-27T09:41:49.982Z","type":"assistant","message":{"id":"msg_1","model":"claude-sonnet-4-6","usage":{"input_tokens":1000,"cache_read_input_tokens":5000,"output_tokens":722},"content":[{"type":"tool_use"}]}}"#,
                "\n"
            ),
        )
        .unwrap();
        let cp = ClaudeProvider::with_root(claude_root.clone());
        let md = std::fs::metadata(&claude_file).unwrap();
        let m1 = cp.parse_file(&claude_file, now_secs, md.len()).unwrap();
        assert_eq!(m1.last_output_tokens, Some(722));
        assert_eq!(m1.last_turn_ms, Some(16_411));
        assert_eq!(m1.last_speed_tps_x10, Some(440)); // 722 / 16.411 = 44.0 tok/s

        // Append turn 2 with out-of-order `attachment` right before single-block assistant.
        let mut content2 = std::fs::read_to_string(&claude_file).unwrap();
        content2.push_str(concat!(
            r#"{"timestamp":"2026-11-27T09:42:00.000Z","type":"user","message":{"role":"user","content":"next"}}"#,
            "\n",
            r#"{"timestamp":"2026-11-27T09:42:00.100Z","type":"api-request"}"#,
            "\n",
            r#"{"timestamp":"2026-11-27T09:42:13.882Z","type":"attachment"}"#,
            "\n",
            r#"{"timestamp":"2026-11-27T09:42:13.881Z","type":"assistant","message":{"id":"msg_2","model":"claude-sonnet-4-6","usage":{"input_tokens":500,"cache_read_input_tokens":6000,"output_tokens":633},"content":[{"type":"text","text":"done"}]}}"#,
            "\n"
        ));
        std::fs::write(&claude_file, &content2).unwrap();
        let md2 = std::fs::metadata(&claude_file).unwrap();
        let m2 = cp.parse_file(&claude_file, now_secs, md2.len()).unwrap();
        assert_eq!(m2.last_output_tokens, Some(633));
        assert_eq!(m2.last_turn_ms, Some(13_781));
        assert_eq!(m2.last_speed_tps_x10, Some(459)); // 633 / 13.781 = 45.9 tok/s

        // Claude 5h/24h usage must deduplicate msg_1's 3 blocks (2 turns total, not 4).
        let claude_sum = summarize_usage_files("claude", std::slice::from_ref(&claude_file), now_secs);
        assert_eq!(claude_sum.win_5h.turns, 2);
        assert_eq!(claude_sum.win_5h.output_tokens, 722 + 633);
        assert_eq!(claude_sum.win_5h.input_tokens, 1000 + 500);
        assert_eq!(claude_sum.win_5h.cache_read_tokens, 5000 + 6000);

        // 2. Codex: intervening `response_item` output rows + duplicate `token_count` + cached input dedup.
        let codex_home = tmp.join("codex_acc");
        let codex_file = codex_home.join("sessions/2026/11/27/rollout-acc.jsonl");
        std::fs::create_dir_all(codex_file.parent().unwrap()).unwrap();
        std::fs::write(
            &codex_file,
            concat!(
                r#"{"timestamp":"2026-11-27T09:59:00.000Z","type":"session_meta","payload":{"id":"cx-acc","cwd":"/repo"}}"#,
                "\n",
                r#"{"timestamp":"2026-11-27T09:59:01.000Z","type":"event_msg","payload":{"type":"user_message","message":"analyze"}}"#,
                "\n",
                r#"{"timestamp":"2026-11-27T09:59:09.500Z","type":"response_item","payload":{"type":"reasoning","summary":[]}}"#,
                "\n",
                r#"{"timestamp":"2026-11-27T09:59:10.800Z","type":"response_item","payload":{"type":"message","role":"assistant","content":[]}}"#,
                "\n",
                r#"{"timestamp":"2026-11-27T09:59:11.000Z","type":"event_msg","payload":{"type":"token_count","info":{"model_context_window":256000,"total_token_usage":{"input_tokens":30000,"output_tokens":500},"last_token_usage":{"input_tokens":30000,"cached_input_tokens":20000,"output_tokens":500}}}}"#,
                "\n",
                r#"{"timestamp":"2026-11-27T09:59:11.500Z","type":"event_msg","payload":{"type":"token_count","info":{"model_context_window":256000,"total_token_usage":{"input_tokens":30000,"output_tokens":500},"last_token_usage":{"input_tokens":30000,"cached_input_tokens":20000,"output_tokens":500}}}}"#,
                "\n"
            ),
        )
        .unwrap();
        let cxp = CodexProvider::with_home(codex_home);
        let cmd = std::fs::metadata(&codex_file).unwrap();
        let cm = cxp.parse_file(&codex_file, now_secs, cmd.len()).unwrap();
        assert_eq!(cm.last_output_tokens, Some(500));
        assert_eq!(cm.last_turn_ms, Some(10_000)); // 09:59:11 - 09:59:01, NOT 200ms from response_item!
        assert_eq!(cm.last_speed_tps_x10, Some(500)); // 50.0 tok/s

        let cx_sum = summarize_usage_files("codex", std::slice::from_ref(&codex_file), now_secs);
        assert_eq!(cx_sum.win_5h.turns, 1); // duplicate token_count skipped
        assert_eq!(cx_sum.win_5h.input_tokens, 10_000); // 30000 - 20000 cached
        assert_eq!(cx_sum.win_5h.cache_read_tokens, 20_000);
        assert_eq!(cx_sum.win_5h.output_tokens, 500);
        assert_eq!(cx_sum.win_5h.total_tokens(), 30_500); // no double-counting of cached_input_tokens

        // 3. Antigravity: ignore USER_INPUT / SYSTEM_MESSAGE waits and 1s whole-second quantization noise.
        let agy_tr = tmp.join("agy_acc_transcript.jsonl");
        std::fs::write(
            &agy_tr,
            concat!(
                r#"{"step_index":0,"type":"PLANNER_RESPONSE","created_at":"2026-11-27T09:50:00Z","model":"gemini-4-neon-high","input_tokens":5000,"output_tokens":426,"status":"DONE"}"#,
                "\n",
                r#"{"step_index":1,"type":"GENERIC","created_at":"2026-11-27T09:50:11Z","status":"DONE"}"#,
                "\n",
                r#"{"step_index":2,"type":"PLANNER_RESPONSE","created_at":"2026-11-27T09:50:12Z","model":"gemini-4-neon-high","input_tokens":5500,"output_tokens":300,"status":"DONE"}"#,
                "\n",
                r#"{"step_index":3,"type":"GENERIC","created_at":"2026-11-27T09:50:13Z","status":"DONE"}"#,
                "\n",
                r#"{"step_index":4,"type":"PLANNER_RESPONSE","created_at":"2026-11-27T09:50:15Z","model":"gemini-4-neon-high","input_tokens":6000,"output_tokens":740,"status":"DONE"}"#,
                "\n",
                r#"{"step_index":5,"type":"USER_INPUT","created_at":"2026-11-27T09:54:54Z","status":"DONE"}"#,
                "\n"
            ),
        )
        .unwrap();
        let agy_tel = parse_antigravity_transcript_telemetry(&agy_tr);
        // Step 2->3 (1s whole-second) rejected (<2s), step 4->5 (USER_INPUT +279s) discarded;
        // step 0->1 (GENERIC +11s) preserved: 426 / 11.0 = 38.7 tok/s.
        assert_eq!(agy_tel.last_output_tokens, Some(426));
        assert_eq!(agy_tel.last_turn_ms, Some(11_000));
        assert_eq!(agy_tel.last_speed_tps_x10, Some(387));

        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[test]
    fn parses_agy_background_tasks_running_and_finished() {
        let tmp = std::env::temp_dir().join(format!(
            "shellax_agy_bg_tasks_{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&tmp);
        std::fs::create_dir_all(&tmp).unwrap();
        let tr = tmp.join("transcript.jsonl");
        let body = concat!(
            r#"{"step_index":10,"type":"GENERIC","status":"RUNNING","created_at":"2026-12-02T14:00:00Z","content":"Created At: 2026-12-02T22:00:00+08:00\nTool is running as a background task with task id: conv-1/task-10\nTask Description: pnpm dev\nTask logs are available at: file:///tmp/task-10.log\nYOU MUST TAKE ONE"}"#,
            "\n",
            r#"{"step_index":11,"type":"GENERIC","status":"RUNNING","created_at":"2026-12-02T14:01:00Z","content":"Created At: 2026-12-02T22:01:00+08:00\nTool is running as a background task with task id: conv-1/task-11\nTask Description: cargo test\nTask logs are available at: file:///tmp/task-11.log\nYOU MUST TAKE ONE"}"#,
            "\n",
            r#"{"step_index":12,"type":"SYSTEM_MESSAGE","status":"DONE","created_at":"2026-12-02T14:01:30Z","content":"[Message] timestamp=2026-12-02T14:01:30Z sender=conv-1/task-11 priority=MESSAGE_PRIORITY_HIGH content=Task id \"conv-1/task-11\" finished with result:\nCommand exited with code 0."}"#,
            "\n"
        );
        std::fs::write(&tr, body).unwrap();

        let parsed = parse_agy_background_tasks(&tr);
        assert_eq!(parsed.len(), 2);
        assert_eq!(parsed[0].task_id, "task-10");
        assert_eq!(parsed[0].command, "pnpm dev");
        assert_eq!(parsed[0].log_path, Some(PathBuf::from("/tmp/task-10.log")));
        assert!(parsed[0].running);
        assert_eq!(parsed[1].task_id, "task-11");
        assert_eq!(parsed[1].command, "cargo test");
        assert!(!parsed[1].running);

        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[test]
    fn parses_agy_still_running_and_nohup_detached_tasks() {
        let tmp = std::env::temp_dir().join(format!(
            "shellax_agy_bg_nohup_{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&tmp);
        std::fs::create_dir_all(&tmp).unwrap();
        let tr = tmp.join("transcript.jsonl");
        let body = concat!(
            r#"{"step_index":10,"type":"GENERIC","status":"RUNNING","created_at":"2026-12-02T14:00:00Z","content":"Tool is running as a background task with task id: conv-1/task-10\nTask Description: mvn verify\nTask logs are available at: file:///tmp/task-10.log"}"#,
            "\n",
            r#"{"step_index":11,"type":"SYSTEM_MESSAGE","status":"DONE","created_at":"2026-12-02T14:02:00Z","content":"<SYSTEM_MESSAGE>\n[Message] timestamp=2026-12-02T14:02:00Z sender=conv-1/task-10 priority=MESSAGE_PRIORITY_HIGH content=Background command is still running after 120s: mvn verify\n</SYSTEM_MESSAGE>"}"#,
            "\n",
            r#"{"step_index":12,"type":"PLANNER_RESPONSE","status":"DONE","created_at":"2026-12-02T14:07:51Z","tool_calls":[{"name":"run_command","args":{"CommandLine":"\"mkdir -p /tmp/x && nohup pnpm dev > \\\"/tmp/x/dev.log\\\" 2>&1 < /dev/null & echo \\\"PID=$!\\\"\""}}]}"#,
            "\n",
            r#"{"step_index":13,"type":"GENERIC","status":"DONE","created_at":"2026-12-02T14:07:54Z","content":"Command exited with code 0.\n\nCommand output:\nPID=55963\r\n"}"#,
            "\n"
        );
        std::fs::write(&tr, body).unwrap();

        let parsed = parse_agy_background_tasks(&tr);
        assert_eq!(parsed.len(), 2);
        assert_eq!(parsed[0].task_id, "task-10");
        assert!(parsed[0].running, "still running notice must not finish task");
        assert_eq!(parsed[1].command, "pnpm dev");
        assert!(parsed[1].running);
        assert_eq!(parsed[1].pid_hint, Some(55963));

        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[test]
    fn parses_agy_telemetry_payload_effort_and_accounts() {
        let status_json = r#"{
            "cwd": "/Users/dev/ShellAX",
            "conversation_id": "conv-abc",
            "conversation_title": "Fix\nquota\tcard",
            "model": {
                "id": "gemini-4-neon-high",
                "display_name": "Gemini 4 Neon (High)",
                "effort": "high"
            },
            "workspace": { "current_dir": "/Users/dev/ShellAX" },
            "plan_tier": "pro",
            "email": "dev@example.com"
        }"#;
        let (cache, title) = parse_agy_status_payload(status_json).expect("agy status");
        assert_eq!(cache.email.as_deref(), Some("dev@example.com"));
        assert_eq!(cache.plan_tier.as_deref(), Some("Pro"));
        assert_eq!(cache.model_id.as_deref(), Some("gemini-4-neon-high"));
        assert_eq!(cache.effort.as_deref(), Some("high"));
        assert_eq!(cache.conversation_id.as_deref(), Some("conv-abc"));
        assert_eq!(title.as_deref(), Some("Fix quota card"));

        let tmp = std::env::temp_dir().join(format!("shellax_agy_tel_cache_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&tmp);
        write_agy_telemetry_cache(&tmp, &cache).unwrap();
        let loaded = load_agy_telemetry_cache(&tmp).expect("loaded cache");
        assert_eq!(loaded.email, cache.email);
        assert_eq!(loaded.plan_tier, cache.plan_tier);
        assert_eq!(loaded.effort, cache.effort);
        let _ = std::fs::remove_dir_all(&tmp);

        // Antigravity /effort JSON (adjustable vs Orchestrator non-adjustable)
        let eff_adj = parse_antigravity_effort_json(
            r#"{"status":"SUCCESS","command":{"name":"effort","data":{"adjustable":true,"current":"high","available":["low","medium","high","xhigh"]}}}"#,
        )
        .expect("adjustable effort");
        assert!(eff_adj.adjustable);
        assert_eq!(eff_adj.current.as_deref(), Some("high"));
        assert_eq!(eff_adj.available, vec!["low", "medium", "high", "xhigh"]);

        let eff_fixed = parse_antigravity_effort_json(
            r#"{"status":"SUCCESS","command":{"name":"effort","data":{"adjustable":false}}}"#,
        )
        .expect("fixed effort");
        assert!(!eff_fixed.adjustable);
        assert!(eff_fixed.available.is_empty());

        // Claude account + effort inference
        let claude_acct = parse_claude_account_json(
            r#"{"oauthAccount":{"emailAddress":"alice@anthropic.example","organizationName":"Acme"},"subscriptionType":"max"}"#,
        )
        .expect("claude account");
        assert_eq!(claude_acct.label, "alice@anthropic.example");
        assert_eq!(claude_acct.plan_tier.as_deref(), Some("Max"));

        let auth_cli = parse_claude_auth_status_json(
            r#"{"loggedIn":true,"authMethod":"oauth_token","email":"bob@claude.example","subscriptionType":"pro"}"#,
        )
        .expect("claude auth cli");
        assert_eq!(auth_cli.label, "bob@claude.example");
        assert_eq!(auth_cli.plan_tier.as_deref(), Some("Pro"));

        let opus_eff = infer_claude_effort_info(Some("claude-opus-5-5"), Some("medium"));
        assert!(opus_eff.adjustable);
        assert_eq!(opus_eff.available, vec!["low", "medium", "high", "max"]);
        assert_eq!(opus_eff.current.as_deref(), Some("medium"));

        let haiku_eff = infer_claude_effort_info(Some("claude-haiku-4-5"), Some("high"));
        assert!(!haiku_eff.adjustable);

        // Codex config effort + login status
        assert_eq!(
            parse_codex_toml_effort("model = \"gpt-5.3-codex\"\nmodel_reasoning_effort = \"xhigh\"\n[mcp]\nmodel_reasoning_effort = \"low\"\n").as_deref(),
            Some("xhigh")
        );
        let cx_acct = parse_codex_login_status("Logged in using ChatGPT (dev@openai.example)").unwrap();
        assert_eq!(cx_acct.label, "dev@openai.example");
    }

    #[test]
    fn delete_sessions_claude_codex_agy_and_cache() {
        let tmp = std::env::temp_dir().join(format!("shellax_del_test_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&tmp);
        std::fs::create_dir_all(&tmp).unwrap();

        // 1. Claude setup
        let claude_root = tmp.join("claude_projects");
        let claude_proj = claude_root.join("-Users-dev-proj");
        std::fs::create_dir_all(&claude_proj).unwrap();
        let claude_file = claude_proj.join("s-claude-1.jsonl");
        let claude_sub = claude_proj.join("s-claude-1");
        std::fs::create_dir_all(&claude_sub).unwrap();
        std::fs::write(claude_sub.join("subagent.jsonl"), "{}").unwrap();
        std::fs::write(
            &claude_file,
            r#"{"type":"user","sessionId":"s-claude-1","cwd":"/Users/dev/proj","timestamp":"2026-11-17T10:00:00Z","message":{"role":"user","content":"hello"}}"#,
        )
        .unwrap();
        let outside_file = tmp.join("outside.jsonl");
        std::fs::write(&outside_file, "{}").unwrap();

        // 2. Codex setup
        let codex_home = tmp.join("codex_home");
        let codex_sess_dir = codex_home.join("sessions").join("2026").join("11");
        let codex_arch_dir = codex_home.join("archived_sessions");
        std::fs::create_dir_all(&codex_sess_dir).unwrap();
        std::fs::create_dir_all(&codex_arch_dir).unwrap();
        let codex_f1 = codex_sess_dir.join("rollout-1.jsonl");
        let codex_f2 = codex_arch_dir.join("rollout-2.jsonl");
        std::fs::write(
            &codex_f1,
            r#"{"timestamp":"2026-11-17T10:00:00Z","type":"session_meta","payload":{"id":"cx-1","cwd":"/Users/dev/proj"}}"#,
        )
        .unwrap();
        std::fs::write(
            &codex_f2,
            r#"{"timestamp":"2026-11-17T10:01:00Z","type":"session_meta","payload":{"id":"cx-2","cwd":"/Users/dev/proj"}}"#,
        )
        .unwrap();
        std::fs::write(
            codex_home.join("session_index.jsonl"),
            "{\"id\":\"cx-1\",\"thread_name\":\"First\"}\n{\"id\":\"cx-2\",\"thread_name\":\"Second\"}\n",
        )
        .unwrap();

        // 3. Antigravity setup (SQLite + brain/ + conversations/*.pb + metadata cache)
        let agy_home = tmp.join("agy_home");
        std::fs::create_dir_all(agy_home.join("brain").join("agy-1").join(".system_generated")).unwrap();
        std::fs::write(
            agy_home.join("brain").join("agy-1").join(".system_generated").join("log.txt"),
            "log",
        )
        .unwrap();
        std::fs::create_dir_all(agy_home.join("conversations")).unwrap();
        std::fs::write(agy_home.join("conversations").join("agy-1.pb"), "pb").unwrap();
        std::fs::create_dir_all(agy_home.join("cache")).unwrap();
        std::fs::write(
            agy_home.join("cache").join("conversation_metadata.json"),
            r#"{"conversations":{"agy-1":{"summary":{"Title":"Delete me"}},"agy-keep":{"summary":{"Title":"Keep me"}}}}"#,
        )
        .unwrap();
        let db_path = agy_home.join("conversation_summaries.db");
        {
            let cdb = std::ffi::CString::new(db_path.to_string_lossy().as_bytes()).unwrap();
            let mut db: *mut libsqlite3_sys::sqlite3 = std::ptr::null_mut();
            let rc = unsafe {
                libsqlite3_sys::sqlite3_open_v2(
                    cdb.as_ptr(),
                    &mut db,
                    libsqlite3_sys::SQLITE_OPEN_READWRITE
                        | libsqlite3_sys::SQLITE_OPEN_CREATE
                        | libsqlite3_sys::SQLITE_OPEN_NOMUTEX,
                    std::ptr::null(),
                )
            };
            assert_eq!(rc, libsqlite3_sys::SQLITE_OK);
            let setup_sql = c"
                CREATE TABLE conversation_summaries (
                    conversation_id TEXT,
                    app_data_dir TEXT,
                    title TEXT,
                    preview TEXT,
                    step_count INTEGER,
                    workspace_uris TEXT,
                    last_modified_time TEXT,
                    last_user_input_time TEXT
                );
                INSERT INTO conversation_summaries VALUES ('agy-1','antigravity-cli','One','hi',2,'[\"file:///Users/dev/proj\"]','2026-11-17T10:00:00Z','2026-11-17T10:00:00Z');
                INSERT INTO conversation_summaries VALUES ('agy-keep','antigravity-cli','Two','yo',2,'[\"file:///Users/dev/proj\"]','2026-11-17T10:05:00Z','2026-11-17T10:05:00Z');
            ";
            let mut errmsg: *mut std::ffi::c_char = std::ptr::null_mut();
            let exec_rc = unsafe {
                libsqlite3_sys::sqlite3_exec(
                    db,
                    setup_sql.as_ptr(),
                    None,
                    std::ptr::null_mut(),
                    &mut errmsg,
                )
            };
            if !errmsg.is_null() {
                unsafe { libsqlite3_sys::sqlite3_free(errmsg as *mut std::ffi::c_void) };
            }
            assert_eq!(exec_rc, libsqlite3_sys::SQLITE_OK);
            unsafe { libsqlite3_sys::sqlite3_close(db) };
        }

        let cache_path = tmp.join("agent-history.json");
        let providers: Vec<Box<dyn HistoryProvider>> = vec![
            Box::new(ClaudeProvider::with_root(claude_root.clone())),
            Box::new(CodexProvider::with_home(codex_home.clone())),
            Box::new(AntigravityProvider::with_home(agy_home.clone())),
        ];
        let scanned = scan_all(&cache_path, &providers);
        assert!(scanned.iter().any(|m| m.id == "s-claude-1"));
        assert!(scanned.iter().any(|m| m.id == "cx-1"));
        assert!(scanned.iter().any(|m| m.id == "cx-2"));
        assert!(scanned.iter().any(|m| m.id == "agy-1"));
        assert!(scanned.iter().any(|m| m.id == "agy-keep"));

        let claude_meta = scanned.iter().find(|m| m.id == "s-claude-1").unwrap().clone();
        let codex_meta = scanned.iter().find(|m| m.id == "cx-1").unwrap().clone();
        let mut agy_meta = scanned.iter().find(|m| m.id == "agy-1").unwrap().clone();
        // Force fallback path to conversation_summaries.db to verify DB itself is never unlinked
        agy_meta.path = db_path.clone();

        let mut bad_claude = claude_meta.clone();
        bad_claude.id = "bad-outside".into();
        bad_claude.path = outside_file.clone();

        let mut bad_agy = agy_meta.clone();
        bad_agy.id = "../escape".into();

        let report = delete_sessions(
            &cache_path,
            &providers,
            &[claude_meta, codex_meta, agy_meta, bad_claude, bad_agy],
        );
        assert_eq!(report.deleted.len(), 3);
        assert_eq!(report.failed.len(), 2);

        // Claude file + companion dir removed, outside file untouched
        assert!(!claude_file.exists());
        assert!(!claude_sub.exists());
        assert!(outside_file.exists());

        // Codex file removed, session_index pruned while keeping cx-2
        assert!(!codex_f1.exists());
        assert!(codex_f2.exists());
        let idx_after = std::fs::read_to_string(codex_home.join("session_index.jsonl")).unwrap();
        assert!(!idx_after.contains("cx-1"));
        assert!(idx_after.contains("cx-2"));

        // Antigravity DB kept intact with agy-keep, agy-1 removed everywhere
        assert!(db_path.is_file());
        assert!(!agy_home.join("brain").join("agy-1").exists());
        assert!(!agy_home.join("conversations").join("agy-1.pb").exists());
        let agy_meta_after =
            std::fs::read_to_string(agy_home.join("cache").join("conversation_metadata.json"))
                .unwrap();
        assert!(!agy_meta_after.contains("agy-1"));
        assert!(agy_meta_after.contains("agy-keep"));
        let remaining_agy = read_antigravity_summaries_db(&agy_home, &db_path);
        assert_eq!(remaining_agy.len(), 1);
        assert_eq!(remaining_agy[0].id, "agy-keep");

        // Incremental cache pruned
        let cached_after = load_cached(&cache_path);
        assert!(!cached_after.iter().any(|m| m.id == "s-claude-1"));
        assert!(!cached_after.iter().any(|m| m.id == "cx-1"));
        assert!(cached_after.iter().any(|m| m.id == "cx-2"));

        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[test]
    fn opencode_provider_reads_v2_wal_sessions_subagents_and_context_breakdown() {
        let tmp = std::env::temp_dir().join(format!(
            "shellax_opencode_db_test_{}_{}",
            std::process::id(),
            now_unix_secs()
        ));
        let _ = std::fs::remove_dir_all(&tmp);
        std::fs::create_dir_all(&tmp).unwrap();
        let db_path = tmp.join("opencode.db");

        // Create a real WAL-mode OpenCode v2 SQLite database via libsqlite3_sys.
        let cpath = std::ffi::CString::new(db_path.to_string_lossy().as_bytes()).unwrap();
        let mut db: *mut libsqlite3_sys::sqlite3 = std::ptr::null_mut();
        let rc = unsafe {
            libsqlite3_sys::sqlite3_open_v2(
                cpath.as_ptr(),
                &mut db,
                libsqlite3_sys::SQLITE_OPEN_READWRITE | libsqlite3_sys::SQLITE_OPEN_CREATE,
                std::ptr::null(),
            )
        };
        assert_eq!(rc, libsqlite3_sys::SQLITE_OK);
        let _guard = OcDbGuard(db);

        let now_ms = now_unix_secs() * 1000;
        let sql = format!(
            r#"
            PRAGMA journal_mode = WAL;
            CREATE TABLE session_v2 (
                id TEXT PRIMARY KEY,
                parent_id TEXT,
                directory TEXT NOT NULL,
                title TEXT,
                model TEXT,
                time_created INTEGER NOT NULL,
                time_updated INTEGER NOT NULL,
                time_compacting INTEGER,
                time_archived INTEGER
            );
            CREATE TABLE session_message (
                id TEXT PRIMARY KEY,
                session_id TEXT NOT NULL,
                type TEXT NOT NULL,
                seq INTEGER NOT NULL,
                time_created INTEGER NOT NULL,
                time_updated INTEGER NOT NULL,
                data TEXT NOT NULL
            );
            CREATE TABLE session_part (
                message_id TEXT NOT NULL,
                session_id TEXT NOT NULL,
                ordinal INTEGER NOT NULL,
                type TEXT NOT NULL,
                data TEXT NOT NULL
            );
            INSERT INTO session_v2 VALUES (
                'ses_root_1', NULL, '/Users/dev/ShellAX', '账户额度查询',
                '{{"id":"gemini-4-neon","providerID":"google-ai-plan","variant":"high"}}',
                {t0}, {t1}, NULL, NULL
            );
            INSERT INTO session_v2 VALUES (
                'ses_child_1', 'ses_root_1', '/Users/dev/ShellAX', 'Explore codebase',
                '{{"id":"gemini-4-neon","providerID":"google-ai-plan","variant":"high"}}',
                {t0}, {t1}, NULL, NULL
            );
            INSERT INTO session_v2 VALUES (
                'ses_archived', NULL, '/Users/dev/ShellAX', 'Old archived',
                NULL, {t0}, {t1}, NULL, {t1}
            );
            INSERT INTO session_v2 VALUES (
                'ses_fresh_2', NULL, '/Users/dev/ShellAX', 'New session - 2026-12-10',
                '{{"id":"claude-sonnet-4-6","providerID":"anthropic"}}',
                {t0}, {t2}, NULL, NULL
            );
            INSERT INTO session_message VALUES (
                'm_u1', 'ses_root_1', 'user', 1, {t0}, {t0},
                '{{"text":"检查 OpenCode 上下文显示原因"}}'
            );
            INSERT INTO session_message VALUES (
                'm_a1', 'ses_root_1', 'assistant', 2, {t0}, {t1},
                '{{"model":{{"id":"gemini-4-neon","variant":"high"}},"tokens":{{"input":4200,"output":250,"reasoning":150,"cache":{{"read":54800,"write":1000}}}},"time":{{"created":{t0},"firstToken":{t0},"streamed":{t_stream}}}}}'
            );
            INSERT INTO session_part VALUES (
                'm_a1', 'ses_root_1', 0, 'text', '{{"type":"text","text":"找到了 4 个断点"}}'
            );
            INSERT INTO session_part VALUES (
                'm_a1', 'ses_root_1', 1, 'tool', '{{"type":"tool","name":"mcp__github__search","state":{{"status":"completed","output":"ok"}}}}'
            );
            INSERT INTO session_part VALUES (
                'm_a1', 'ses_root_1', 2, 'tool', '{{"type":"tool","name":"subagent","state":{{"status":"completed","output":"explored"}}}}'
            );
            INSERT INTO session_message VALUES (
                'm_cu1', 'ses_child_1', 'user', 1, {t0}, {t0},
                '{{"text":"scan files"}}'
            );
            INSERT INTO session_message VALUES (
                'm_fu1', 'ses_fresh_2', 'user', 1, {t0}, {t2},
                '{{"text":"重启当前服务"}}'
            );
            "#,
            t0 = now_ms - 60_000,
            t_stream = now_ms - 55_000,
            t1 = now_ms - 10_000,
            t2 = now_ms - 5_000,
        );
        let csql = std::ffi::CString::new(sql).unwrap();
        let exec_rc = unsafe {
            libsqlite3_sys::sqlite3_exec(
                db,
                csql.as_ptr(),
                None,
                std::ptr::null_mut(),
                std::ptr::null_mut(),
            )
        };
        assert_eq!(exec_rc, libsqlite3_sys::SQLITE_OK);

        let prov = OpenCodeProvider::with_db(db_path.clone());
        let sessions = prov.extra_sessions();
        // Archived session excluded; root + child + fresh returned (3 total).
        assert_eq!(sessions.len(), 3);
        let root = sessions.iter().find(|s| s.id == "ses_root_1").expect("root");
        assert!(root.parent_id.is_none());
        assert_eq!(root.title.as_deref(), Some("账户额度查询"));
        assert_eq!(
            root.first_prompt.as_deref(),
            Some("检查 OpenCode 上下文显示原因")
        );
        assert_eq!(root.model.as_deref(), Some("gemini-4-neon-high"));
        assert_eq!(
            format_model_short(root.model.as_deref().unwrap()),
            "Gemini 4 Neon (High)"
        );
        // ctx_used = input (4200) + cache.read (54800) + cache.write (1000) = 60000
        assert_eq!(root.ctx_used, Some(60_000));
        assert_eq!(root.ctx_window, Some(1_000_000));
        assert_eq!(root.last_output_tokens, Some(400)); // output 250 + reasoning 150
        assert_eq!(root.last_turn_ms, Some(5_000));
        assert_eq!(root.last_speed_tps_x10, Some(800)); // 400 / 5s = 80.0 tok/s

        let child = sessions.iter().find(|s| s.id == "ses_child_1").expect("child");
        assert_eq!(child.parent_id.as_deref(), Some("ses_root_1"));

        // Generic "New session - ..." title is stripped so display_title uses first_prompt.
        let fresh = sessions.iter().find(|s| s.id == "ses_fresh_2").expect("fresh");
        assert!(fresh.title.is_none());
        assert_eq!(fresh.display_title(), "重启当前服务");

        // Breakdown parses parts + child session count + system prompt overhead.
        let bd = analyze_context_breakdown_for_session("opencode", &db_path, Some("ses_root_1"))
            .expect("opencode breakdown");
        assert_eq!(bd.agent, "opencode");
        assert_eq!(bd.used_tokens, 60_000);
        assert_eq!(bd.window_tokens, 1_000_000);
        assert!(bd
            .categories
            .iter()
            .any(|c| c.kind == ContextCategoryKind::McpTools));
        assert!(bd
            .categories
            .iter()
            .any(|c| c.kind == ContextCategoryKind::Subagents));
        assert_eq!(
            bd.categories.iter().map(|c| c.tokens).sum::<u64>(),
            60_000
        );

        // Single-session refresh & rolling usage summary work on the WAL database.
        let refreshed = refresh_single_session("opencode", &db_path, Some(root)).expect("refresh");
        assert_eq!(refreshed.ctx_used, Some(60_000));
        let usage = summarize_opencode_usage(&db_path, now_unix_secs());
        assert_eq!(usage.win_5h.turns, 1);
        assert_eq!(usage.win_5h.sessions, 1);
        assert_eq!(usage.win_5h.input_tokens, 4_200);
        assert_eq!(usage.win_5h.cache_read_tokens, 54_800);
        assert_eq!(usage.win_5h.output_tokens, 400);

        drop(_guard);
        let _ = std::fs::remove_dir_all(&tmp);
    }
}
