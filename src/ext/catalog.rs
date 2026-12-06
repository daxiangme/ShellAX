//! Extensions v2 catalog schema, platform target matching, built-in fallback descriptors,
//! and v2/v1 JSON parsing & fetching.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Deserializer, Serialize};

use super::registry::{app_data_dir, atomic_write_bytes, extensions_dir, legacy_ext_dir, validate_ext_id};
use super::{pack_name, Index, IndexPack, IndexTool, ABI, INDEX_URL, KNOWN};

pub const PROTOCOL_API: u32 = 1;
pub const CATALOG_SCHEMA_VERSION: u32 = 2;

/// Official GitHub Releases download base URL prefix.
pub const GITHUB_RELEASE_BASE: &str = "https://github.com/daxiangme/ShellAX/releases/download/";
/// Official Gitee Releases mirror download base URL prefix.
pub const GITEE_RELEASE_BASE: &str = "https://gitee.com/daxiangme/ShellAX/releases/download/";

/// Official GitHub v2 catalog URL (falls back cleanly to v1 `GITHUB_INDEX_URL` if 404).
pub const GITHUB_CATALOG_URL: &str =
    "https://github.com/daxiangme/ShellAX/releases/download/ext-index/extensions-v2.json";
/// Official GitHub v1 catalog fallback URL.
pub const GITHUB_INDEX_URL: &str =
    "https://github.com/daxiangme/ShellAX/releases/download/ext-index/index.json";

/// Official Gitee mirror v2 catalog URL (falls back cleanly to v1 `GITEE_INDEX_URL` if 404).
pub const GITEE_CATALOG_URL: &str =
    "https://gitee.com/daxiangme/ShellAX/releases/download/ext-index/extensions-v2.json";
/// Official Gitee mirror v1 catalog fallback URL.
pub const GITEE_INDEX_URL: &str =
    "https://gitee.com/daxiangme/ShellAX/releases/download/ext-index/index.json";

/// Default v2 catalog URL (alias of [`GITHUB_CATALOG_URL`]; falls back cleanly to v1 `INDEX_URL`).
pub const CATALOG_URL: &str = GITHUB_CATALOG_URL;

/// Configured extension catalog & artifact download source.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ExtDataSource {
    #[default]
    Github,
    Gitee,
    Custom,
}

impl ExtDataSource {
    pub const ALL: [ExtDataSource; 3] = [
        ExtDataSource::Github,
        ExtDataSource::Gitee,
        ExtDataSource::Custom,
    ];

    pub fn as_str(self) -> &'static str {
        match self {
            ExtDataSource::Github => "github",
            ExtDataSource::Gitee => "gitee",
            ExtDataSource::Custom => "custom",
        }
    }

    pub fn from_str_lossy(s: &str) -> Self {
        match s.trim().to_ascii_lowercase().as_str() {
            "gitee" => ExtDataSource::Gitee,
            "custom" => ExtDataSource::Custom,
            _ => ExtDataSource::Github,
        }
    }
}

pub const TARGET_WIN_X64: &str = "x86_64-pc-windows-msvc";
pub const TARGET_MAC_ARM64: &str = "aarch64-apple-darwin";
pub const TARGET_MAC_X64: &str = "x86_64-apple-darwin";
pub const TARGET_LINUX_X64: &str = "x86_64-unknown-linux-gnu";
pub const TARGET_LINUX_ARM64: &str = "aarch64-unknown-linux-gnu";
pub const TARGET_WASM32: &str = "wasm32";

pub const NATIVE_TARGETS: &[&str] = &[
    TARGET_WIN_X64,
    TARGET_MAC_ARM64,
    TARGET_MAC_X64,
    TARGET_LINUX_X64,
    TARGET_LINUX_ARM64,
];

fn default_protocol_api() -> u32 {
    PROTOCOL_API
}

fn default_schema_version() -> u32 {
    CATALOG_SCHEMA_VERSION
}

/// Extension runtime kind.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ExtKind {
    #[default]
    Wasm,
    Sidecar,
}

impl ExtKind {
    pub fn as_str(self) -> &'static str {
        match self {
            ExtKind::Wasm => "wasm",
            ExtKind::Sidecar => "sidecar",
        }
    }
}

/// High-level functional category shown in Settings / Extension Manager.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ExtCategory {
    #[serde(alias = "protocol", alias = "Ops")]
    Ops,
    #[serde(alias = "dev_ops", alias = "dev-ops", alias = "DevOps")]
    DevOps,
    #[serde(alias = "database", alias = "db", alias = "Data")]
    Data,
    #[default]
    #[serde(alias = "tools", alias = "Toolbox")]
    Toolbox,
}

impl ExtCategory {
    pub fn as_str(self) -> &'static str {
        match self {
            ExtCategory::Ops => "ops",
            ExtCategory::DevOps => "devops",
            ExtCategory::Data => "data",
            ExtCategory::Toolbox => "toolbox",
        }
    }
}

/// Origin of an installed extension.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ExtSource {
    /// Installed by the user under `<data_dir>/extensions/`.
    User,
    /// Pre-bundled read-only alongside the ShellAX binary / app bundle.
    Bundled,
    /// Legacy read-only fallback discovered under `<config_dir>/ext/`.
    Legacy,
}

impl ExtSource {
    pub fn as_str(self) -> &'static str {
        match self {
            ExtSource::User => "user",
            ExtSource::Bundled => "bundled",
            ExtSource::Legacy => "legacy",
        }
    }
}

/// Returns the platform target triple for the currently running binary.
pub fn current_target_triple() -> &'static str {
    target_triple_for(std::env::consts::OS, std::env::consts::ARCH)
}

/// Maps `(std::env::consts::OS, std::env::consts::ARCH)` to a v2 catalog target triple.
pub fn target_triple_for(os: &str, arch: &str) -> &'static str {
    match (os, arch) {
        ("windows", "x86_64") => TARGET_WIN_X64,
        ("windows", "aarch64") => "aarch64-pc-windows-msvc",
        ("macos", "aarch64") => TARGET_MAC_ARM64,
        ("macos", "x86_64") => TARGET_MAC_X64,
        ("linux", "x86_64") => TARGET_LINUX_X64,
        ("linux", "aarch64") => TARGET_LINUX_ARM64,
        _ => "unknown",
    }
}

/// Default sidecar binary filename for an extension id and target triple.
pub fn default_sidecar_entry_for(id: &str, target: &str) -> String {
    if target.contains("windows") {
        format!("shellax-ext-{id}.exe")
    } else {
        format!("shellax-ext-{id}")
    }
}

/// Per-target downloadable artifact descriptor.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ArtifactSpec {
    #[serde(default)]
    pub url: String,
    #[serde(default)]
    pub mirrors: Vec<String>,
    #[serde(default)]
    pub size: u64,
    #[serde(default)]
    pub sha256: String,
    /// Relative entrypoint path inside the unpacked extension directory.
    #[serde(default)]
    pub entry: String,
}

impl ArtifactSpec {
    /// Returns deduplicated non-empty download URLs in priority order (primary URL, then mirrors).
    pub fn candidate_urls(&self) -> Vec<&str> {
        let mut out = Vec::new();
        let primary = self.url.trim();
        if !primary.is_empty() {
            out.push(primary);
        }
        for m in &self.mirrors {
            let m = m.trim();
            if !m.is_empty() && !out.contains(&m) {
                out.push(m);
            }
        }
        out
    }
}

/// Role preset definition in `extensions-v2.json`.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct PresetSpec {
    #[serde(default)]
    pub sidebar: Vec<String>,
    #[serde(default)]
    pub packs: Vec<String>,
}

fn deserialize_presets<'de, D>(deserializer: D) -> Result<BTreeMap<String, PresetSpec>, D::Error>
where
    D: Deserializer<'de>,
{
    #[derive(Deserialize)]
    #[serde(untagged)]
    enum RawPreset {
        Full(PresetSpec),
        List(Vec<String>),
    }

    let raw = Option::<BTreeMap<String, RawPreset>>::deserialize(deserializer)?.unwrap_or_default();
    let mut out = BTreeMap::new();
    for (k, v) in raw {
        let spec = match v {
            RawPreset::Full(p) => p,
            RawPreset::List(packs) => PresetSpec {
                sidebar: Vec::new(),
                packs,
            },
        };
        out.insert(k, spec);
    }
    Ok(out)
}

/// A single extension descriptor in the v2 catalog.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct CatalogEntry {
    pub id: String,
    #[serde(default)]
    pub name: String,
    #[serde(default)]
    pub description: String,
    #[serde(default)]
    pub kind: ExtKind,
    #[serde(default)]
    pub category: ExtCategory,
    #[serde(default)]
    pub version: String,
    #[serde(default = "default_protocol_api")]
    pub protocol_api: u32,
    #[serde(default)]
    pub min_app_version: Option<String>,
    #[serde(default)]
    pub max_app_version: Option<String>,
    #[serde(default)]
    pub sidebar_tool: Option<String>,
    #[serde(default)]
    pub presets: Vec<String>,
    #[serde(default)]
    pub requires: Vec<String>,
    /// Default entrypoint filename/relative path (overridden by target artifact `entry` if set).
    #[serde(default)]
    pub entry: String,
    /// Optional flat download URL (used when `artifacts` does not specify a target override).
    #[serde(default)]
    pub url: String,
    /// Optional fallback mirror URLs.
    #[serde(default)]
    pub mirrors: Vec<String>,
    /// Default artifact byte size (overridden by target artifact `size` when > 0).
    #[serde(default)]
    pub size: u64,
    /// Default SHA-256 hex digest (overridden by target artifact `sha256` when non-empty).
    #[serde(default)]
    pub sha256: String,
    /// Per-target artifacts keyed by target triple (`x86_64-pc-windows-msvc`, ..., `wasm32`).
    #[serde(default)]
    pub artifacts: BTreeMap<String, ArtifactSpec>,
    /// Tool IDs provided by this pack (mainly for WASM toolbox packs).
    #[serde(default)]
    pub tools: Vec<IndexTool>,
}

impl CatalogEntry {
    /// Resolves the artifact matching `target` (or `wasm32` for WASM packs), inheriting entry-level
    /// defaults for `entry`, `mirrors`, `size`, and `sha256` when omitted on the target object.
    pub fn artifact_for(&self, target: &str) -> Option<ArtifactSpec> {
        let mut resolved = match self.kind {
            ExtKind::Wasm => {
                if let Some(a) = self
                    .artifacts
                    .get(TARGET_WASM32)
                    .or_else(|| self.artifacts.get(target))
                {
                    a.clone()
                } else if !self.url.is_empty() || !self.entry.is_empty() {
                    ArtifactSpec {
                        url: self.url.clone(),
                        mirrors: self.mirrors.clone(),
                        size: self.size,
                        sha256: self.sha256.clone(),
                        entry: self.entry.clone(),
                    }
                } else {
                    return None;
                }
            }
            ExtKind::Sidecar => {
                if let Some(a) = self.artifacts.get(target) {
                    a.clone()
                } else if self.artifacts.is_empty() && !self.url.is_empty() {
                    ArtifactSpec {
                        url: self.url.clone(),
                        mirrors: self.mirrors.clone(),
                        size: self.size,
                        sha256: self.sha256.clone(),
                        entry: self.entry.clone(),
                    }
                } else {
                    return None;
                }
            }
        };

        if resolved.url.trim().is_empty() && !self.url.trim().is_empty() {
            resolved.url = self.url.clone();
        }
        if resolved.mirrors.is_empty() && !self.mirrors.is_empty() {
            resolved.mirrors = self.mirrors.clone();
        }
        if resolved.size == 0 && self.size > 0 {
            resolved.size = self.size;
        }
        if resolved.sha256.trim().is_empty() && !self.sha256.trim().is_empty() {
            resolved.sha256 = self.sha256.clone();
        }
        if resolved.entry.trim().is_empty() {
            if !self.entry.trim().is_empty() {
                resolved.entry = if self.kind == ExtKind::Sidecar
                    && target.contains("windows")
                    && !self.entry.to_ascii_lowercase().ends_with(".exe")
                {
                    format!("{}.exe", self.entry)
                } else {
                    self.entry.clone()
                };
            } else {
                resolved.entry = match self.kind {
                    ExtKind::Wasm => "pack.wasm".to_string(),
                    ExtKind::Sidecar => default_sidecar_entry_for(&self.id, target),
                };
            }
        }

        Some(resolved)
    }

    /// Resolves the artifact for the currently running OS/architecture.
    pub fn artifact_for_current_target(&self) -> Option<ArtifactSpec> {
        self.artifact_for(current_target_triple())
    }

    /// Returns the expected entrypoint filename for `target`.
    pub fn resolved_entry(&self, target: &str) -> String {
        if let Some(a) = self.artifact_for(target) {
            if !a.entry.trim().is_empty() {
                return a.entry;
            }
        }
        match self.kind {
            ExtKind::Wasm => {
                if self.entry.trim().is_empty() {
                    "pack.wasm".to_string()
                } else {
                    self.entry.clone()
                }
            }
            ExtKind::Sidecar => {
                if self.entry.trim().is_empty() {
                    default_sidecar_entry_for(&self.id, target)
                } else if target.contains("windows")
                    && !self.entry.to_ascii_lowercase().ends_with(".exe")
                {
                    format!("{}.exe", self.entry)
                } else {
                    self.entry.clone()
                }
            }
        }
    }

    /// Returns true when the catalog entry has at least one downloadable URL for `target`.
    pub fn is_downloadable(&self, target: &str) -> bool {
        self.artifact_for(target)
            .is_some_and(|a| !a.candidate_urls().is_empty())
    }

    /// Returns the byte size for `target` (falling back to entry-level `size`).
    pub fn effective_size(&self, target: &str) -> u64 {
        self.artifact_for(target)
            .map(|a| a.size)
            .filter(|&s| s > 0)
            .unwrap_or(self.size)
    }

    /// Returns true if this extension is compatible with the given ShellAX app version.
    pub fn is_compatible_with_app(&self, app_version: &str) -> bool {
        if let Some(min) = self.min_app_version.as_deref().map(str::trim) {
            if !min.is_empty() && crate::update::is_newer(min, app_version) {
                return false;
            }
        }
        if let Some(max) = self.max_app_version.as_deref().map(str::trim) {
            if !max.is_empty() && crate::update::is_newer(app_version, max) {
                return false;
            }
        }
        true
    }

    /// Best human-readable display name (i18n translation if defined, else catalog `name`, else `id`).
    pub fn display_name(&self) -> String {
        let translated = pack_name(&self.id);
        if translated != self.id {
            return translated;
        }
        if !self.name.trim().is_empty() {
            return self.name.clone();
        }
        self.id.clone()
    }
}

/// Unified v2 Extension Catalog.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ExtCatalog {
    #[serde(default = "default_schema_version")]
    pub schema_version: u32,
    #[serde(default)]
    pub published_at: Option<String>,
    #[serde(default)]
    pub extensions: Vec<CatalogEntry>,
    #[serde(default, deserialize_with = "deserialize_presets")]
    pub presets: BTreeMap<String, PresetSpec>,
}

impl ExtCatalog {
    pub fn find(&self, id: &str) -> Option<&CatalogEntry> {
        self.extensions.iter().find(|e| e.id == id)
    }

    pub fn by_category(&self, category: ExtCategory) -> Vec<&CatalogEntry> {
        self.extensions
            .iter()
            .filter(|e| e.category == category)
            .collect()
    }

    pub fn for_preset(&self, preset: &str) -> Vec<&CatalogEntry> {
        if let Some(p) = self.presets.get(preset) {
            let mut out = Vec::new();
            for id in &p.packs {
                if let Some(entry) = self.find(id) {
                    out.push(entry);
                }
            }
            if !out.is_empty() || p.packs.is_empty() {
                return out;
            }
        }
        self.extensions
            .iter()
            .filter(|e| e.presets.iter().any(|p| p == preset))
            .collect()
    }

    /// Converts WASM entries with download URLs into a legacy v1 [`Index`] for backward compatibility.
    pub fn to_v1_index(&self) -> Index {
        let mut packs = Vec::new();
        for e in &self.extensions {
            if e.kind != ExtKind::Wasm {
                continue;
            }
            let Some(art) = e.artifact_for(TARGET_WASM32) else {
                continue;
            };
            if art.url.trim().is_empty() {
                continue;
            }
            packs.push(IndexPack {
                id: e.id.clone(),
                version: e.version.clone(),
                size: art.size,
                sha256: art.sha256,
                url: art.url,
                tools: e.tools.clone(),
            });
        }
        Index { packs }
    }
}

/// Resolves the active catalog URL for `source` with precedence:
/// 1. `SHELLAX_EXT_URL` environment variable (when non-empty)
/// 2. Selected [`ExtDataSource`]:
///    - `Github` -> [`GITHUB_CATALOG_URL`]
///    - `Gitee` -> [`GITEE_CATALOG_URL`]
///    - `Custom` -> `custom_url` (when non-empty), falling back to [`GITHUB_CATALOG_URL`]
pub fn catalog_url_for_source(source: ExtDataSource, custom_url: Option<&str>) -> String {
    let env_url = std::env::var("SHELLAX_EXT_URL").ok();
    resolve_catalog_url_for_source(env_url.as_deref(), source, custom_url)
}

/// Pure helper implementing [`catalog_url_for_source`] precedence for deterministic testing.
pub fn resolve_catalog_url_for_source(
    env_url: Option<&str>,
    source: ExtDataSource,
    custom_url: Option<&str>,
) -> String {
    if let Some(u) = env_url.map(str::trim).filter(|s| !s.is_empty()) {
        return u.to_string();
    }
    match source {
        ExtDataSource::Github => GITHUB_CATALOG_URL.to_string(),
        ExtDataSource::Gitee => GITEE_CATALOG_URL.to_string(),
        ExtDataSource::Custom => custom_url
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string)
            .unwrap_or_else(|| GITHUB_CATALOG_URL.to_string()),
    }
}

/// Rewrites an official ShellAX release URL between GitHub and Gitee when switching data sources.
/// Returns `None` when `url` is not a matching ShellAX release URL or `source == Custom`.
pub fn rewrite_url_for_source(url: &str, source: ExtDataSource) -> Option<String> {
    let trimmed = url.trim();
    match source {
        ExtDataSource::Gitee => trimmed
            .strip_prefix(GITHUB_RELEASE_BASE)
            .map(|rest| format!("{GITEE_RELEASE_BASE}{rest}")),
        ExtDataSource::Github => trimmed
            .strip_prefix(GITEE_RELEASE_BASE)
            .map(|rest| format!("{GITHUB_RELEASE_BASE}{rest}")),
        ExtDataSource::Custom => None,
    }
}

fn is_gitee_url(url: &str) -> bool {
    let lower = url.to_ascii_lowercase();
    lower.starts_with("https://gitee.com/") || lower.starts_with("http://gitee.com/")
}

fn is_github_url(url: &str) -> bool {
    let lower = url.to_ascii_lowercase();
    lower.starts_with("https://github.com/") || lower.starts_with("http://github.com/")
}

fn push_unique_url(out: &mut Vec<String>, candidate: String) {
    let trimmed = candidate.trim();
    if trimmed.is_empty() {
        return;
    }
    if !out.iter().any(|existing| existing == trimmed) {
        out.push(trimmed.to_string());
    }
}

/// Returns ordered, deduplicated candidate download URLs for `(entry, target)` prioritizing `source`,
/// with other mirrors kept afterwards as automatic fallback.
pub fn resolve_download_urls(
    entry: &CatalogEntry,
    target: &str,
    source: ExtDataSource,
) -> Vec<String> {
    let Some(artifact) = entry.artifact_for(target) else {
        return Vec::new();
    };
    let raw = artifact.candidate_urls();
    if raw.is_empty() {
        return Vec::new();
    }

    let mut out = Vec::with_capacity(raw.len() + 2);
    match source {
        ExtDataSource::Gitee => {
            // 1. Existing Gitee URLs and GitHub->Gitee rewritten URLs first.
            for &u in &raw {
                if is_gitee_url(u) {
                    push_unique_url(&mut out, u.to_string());
                } else if let Some(rewritten) = rewrite_url_for_source(u, ExtDataSource::Gitee) {
                    push_unique_url(&mut out, rewritten);
                }
            }
            // 2. Remaining URLs (GitHub & other mirrors) as automatic fallback.
            for &u in &raw {
                push_unique_url(&mut out, u.to_string());
            }
        }
        ExtDataSource::Github => {
            // 1. Existing GitHub URLs and Gitee->GitHub rewritten URLs first.
            for &u in &raw {
                if is_github_url(u) {
                    push_unique_url(&mut out, u.to_string());
                } else if let Some(rewritten) = rewrite_url_for_source(u, ExtDataSource::Github) {
                    push_unique_url(&mut out, rewritten);
                }
            }
            // 2. Remaining URLs (Gitee & other mirrors) as automatic fallback.
            for &u in &raw {
                push_unique_url(&mut out, u.to_string());
            }
        }
        ExtDataSource::Custom => {
            for &u in &raw {
                push_unique_url(&mut out, u.to_string());
            }
        }
    }
    out
}

/// Computes the same-source v1 `index.json` fallback URL for a v2 `extensions-v2.json` URL.
pub fn v1_fallback_url_for(v2_url: &str) -> Option<String> {
    let trimmed = v2_url.trim();
    if trimmed == GITHUB_CATALOG_URL {
        return Some(GITHUB_INDEX_URL.to_string());
    }
    if trimmed == GITEE_CATALOG_URL {
        return Some(GITEE_INDEX_URL.to_string());
    }
    let (base, suffix) = match trimmed.find(['?', '#']) {
        Some(idx) => (&trimmed[..idx], &trimmed[idx..]),
        None => (trimmed, ""),
    };
    base.strip_suffix("/extensions-v2.json")
        .map(|prefix| format!("{prefix}/index.json{suffix}"))
}

/// Resolves the active catalog URL with precedence:
/// 1. `SHELLAX_EXT_URL` environment variable (when non-empty)
/// 2. `custom_url` setting (when non-empty)
/// 3. Built-in default [`CATALOG_URL`]
pub fn catalog_url(custom_url: Option<&str>) -> String {
    let env_url = std::env::var("SHELLAX_EXT_URL").ok();
    resolve_catalog_url(env_url.as_deref(), custom_url)
}

/// Pure helper implementing [`catalog_url`] precedence for deterministic testing.
pub fn resolve_catalog_url(env_url: Option<&str>, custom_url: Option<&str>) -> String {
    if let Some(u) = env_url.map(str::trim).filter(|s| !s.is_empty()) {
        return u.to_string();
    }
    if let Some(u) = custom_url.map(str::trim).filter(|s| !s.is_empty()) {
        return u.to_string();
    }
    CATALOG_URL.to_string()
}

fn sidecar_release_artifacts(
    id: &str,
    version: &str,
    bin_base: &str,
) -> BTreeMap<String, ArtifactSpec> {
    let mut map = BTreeMap::new();
    for &target in NATIVE_TARGETS {
        let entry = if target.contains("windows") {
            format!("{bin_base}.exe")
        } else {
            bin_base.to_string()
        };
        let rel_path = format!("ext-{id}-v{version}/{bin_base}-{target}.zip");
        map.insert(
            target.to_string(),
            ArtifactSpec {
                url: format!("{GITHUB_RELEASE_BASE}{rel_path}"),
                mirrors: vec![format!("{GITEE_RELEASE_BASE}{rel_path}")],
                size: 0,
                sha256: String::new(),
                entry,
            },
        );
    }
    map
}

fn wasm_release_artifacts(id: &str, version: &str) -> BTreeMap<String, ArtifactSpec> {
    let rel_path = format!("ext-{id}-v{version}/{id}.wasm");
    let mut map = BTreeMap::new();
    map.insert(
        TARGET_WASM32.to_string(),
        ArtifactSpec {
            url: format!("{GITHUB_RELEASE_BASE}{rel_path}"),
            mirrors: vec![format!("{GITEE_RELEASE_BASE}{rel_path}")],
            size: 0,
            sha256: String::new(),
            entry: "pack.wasm".to_string(),
        },
    );
    map
}

fn builtin_wasm_meta(id: &str) -> (&'static str, &'static str, &'static str) {
    match id {
        "lang-zh" => (
            "Chinese Language",
            "Pinyin conversion and Simplified/Traditional Chinese tools",
            "1.0.0",
        ),
        "worldtime" => (
            "World Time",
            "World clock and IANA timezone conversion tools",
            "1.0.0",
        ),
        "image" => (
            "Images & Barcodes",
            "QR code, barcode, image compression and watermark tools",
            "1.1.0",
        ),
        "pdf" => (
            "PDF Tools",
            "Merge, split, rotate, reorder, watermark and inspect PDF files",
            "1.1.0",
        ),
        "pdf-render" => (
            "PDF Rendering",
            "Render PDF pages to PNG/JPEG images offline",
            "1.0.0",
        ),
        _ => ("", "", "0.1.0"),
    }
}

/// Built-in catalog with all official packs (`win-ops`, `docker`, and the 5 WASM packs)
/// populated with official GitHub Releases URLs + Gitee mirrors so every pack supports
/// both online download (respecting the chosen [`ExtDataSource`]) and offline local import.
pub fn builtin_catalog() -> ExtCatalog {
    let mut extensions = vec![
        CatalogEntry {
            id: "win-ops".to_string(),
            name: "Windows Server Ops Suite".to_string(),
            description: "Embedded RDP, WinRM/PSRP remote management, and Windows Server operations suite".to_string(),
            kind: ExtKind::Sidecar,
            category: ExtCategory::Ops,
            version: "0.1.0".to_string(),
            protocol_api: PROTOCOL_API,
            min_app_version: Some("1.5.0".to_string()),
            max_app_version: None,
            sidebar_tool: Some("hosts".to_string()),
            presets: vec!["ops".to_string(), "full".to_string()],
            requires: Vec::new(),
            entry: "shellax-ext-winops".to_string(),
            url: String::new(),
            mirrors: Vec::new(),
            size: 0,
            sha256: String::new(),
            artifacts: sidecar_release_artifacts("win-ops", "0.1.0", "shellax-ext-winops"),
            tools: Vec::new(),
        },
        CatalogEntry {
            id: "docker".to_string(),
            name: "Docker Engine".to_string(),
            description: "Docker container, Compose, image, volume and network management sidecar".to_string(),
            kind: ExtKind::Sidecar,
            category: ExtCategory::DevOps,
            version: "0.1.0".to_string(),
            protocol_api: PROTOCOL_API,
            min_app_version: Some("1.5.0".to_string()),
            max_app_version: None,
            sidebar_tool: Some("docker".to_string()),
            presets: vec!["dev".to_string(), "full".to_string()],
            requires: Vec::new(),
            entry: "shellax-ext-docker".to_string(),
            url: String::new(),
            mirrors: Vec::new(),
            size: 0,
            sha256: String::new(),
            artifacts: sidecar_release_artifacts("docker", "0.1.0", "shellax-ext-docker"),
            tools: Vec::new(),
        },
    ];

    for &(id, cat, tools) in KNOWN {
        let (name, description, version) = builtin_wasm_meta(id);
        let rel_path = format!("ext-{id}-v{version}/{id}.wasm");
        let tool_list = tools
            .iter()
            .map(|t| IndexTool {
                id: (*t).to_string(),
                cat: cat.to_string(),
            })
            .collect();
        extensions.push(CatalogEntry {
            id: id.to_string(),
            name: name.to_string(),
            description: description.to_string(),
            kind: ExtKind::Wasm,
            category: ExtCategory::Toolbox,
            version: version.to_string(),
            protocol_api: ABI,
            min_app_version: Some("1.0.0".to_string()),
            max_app_version: None,
            sidebar_tool: Some("tools".to_string()),
            presets: vec!["full".to_string()],
            requires: Vec::new(),
            entry: "pack.wasm".to_string(),
            url: format!("{GITHUB_RELEASE_BASE}{rel_path}"),
            mirrors: vec![format!("{GITEE_RELEASE_BASE}{rel_path}")],
            size: 0,
            sha256: String::new(),
            artifacts: wasm_release_artifacts(id, version),
            tools: tool_list,
        });
    }

    let mut presets = BTreeMap::new();
    presets.insert(
        "base".to_string(),
        PresetSpec {
            sidebar: vec![
                "hosts".into(),
                "sftp".into(),
                "ports".into(),
                "tools".into(),
            ],
            packs: Vec::new(),
        },
    );
    presets.insert(
        "ops".to_string(),
        PresetSpec {
            sidebar: vec![
                "hosts".into(),
                "sftp".into(),
                "ports".into(),
                "tools".into(),
            ],
            packs: vec!["win-ops".into()],
        },
    );
    presets.insert(
        "dev".to_string(),
        PresetSpec {
            sidebar: vec![
                "hosts".into(),
                "agents".into(),
                "sftp".into(),
                "database".into(),
                "redis".into(),
                "docker".into(),
                "brew".into(),
                "ports".into(),
                "tools".into(),
            ],
            packs: vec!["docker".into()],
        },
    );
    presets.insert(
        "full".to_string(),
        PresetSpec {
            sidebar: vec![
                "hosts".into(),
                "agents".into(),
                "sftp".into(),
                "database".into(),
                "redis".into(),
                "docker".into(),
                "brew".into(),
                "ports".into(),
                "tools".into(),
            ],
            packs: vec![
                "win-ops".into(),
                "docker".into(),
                "lang-zh".into(),
                "worldtime".into(),
                "image".into(),
                "pdf".into(),
                "pdf-render".into(),
            ],
        },
    );

    ExtCatalog {
        schema_version: CATALOG_SCHEMA_VERSION,
        published_at: None,
        extensions,
        presets,
    }
}

/// Converts a legacy v1 [`Index`] into a v2 [`ExtCatalog`] (before merging with built-ins).
pub fn catalog_from_v1_index(idx: Index) -> ExtCatalog {
    let extensions = idx
        .packs
        .into_iter()
        .map(|p| {
            let mut artifacts = BTreeMap::new();
            artifacts.insert(
                TARGET_WASM32.to_string(),
                ArtifactSpec {
                    url: p.url.clone(),
                    mirrors: Vec::new(),
                    size: p.size,
                    sha256: p.sha256.clone(),
                    entry: "pack.wasm".to_string(),
                },
            );
            CatalogEntry {
                id: p.id,
                name: String::new(),
                description: String::new(),
                kind: ExtKind::Wasm,
                category: ExtCategory::Toolbox,
                version: p.version,
                protocol_api: ABI,
                min_app_version: None,
                max_app_version: None,
                sidebar_tool: Some("tools".to_string()),
                presets: Vec::new(),
                requires: Vec::new(),
                entry: "pack.wasm".to_string(),
                url: p.url,
                mirrors: Vec::new(),
                size: p.size,
                sha256: p.sha256,
                artifacts,
                tools: p.tools,
            }
        })
        .collect();
    ExtCatalog {
        schema_version: 1,
        published_at: None,
        extensions,
        presets: BTreeMap::new(),
    }
}

/// Parses either a v2 `extensions-v2.json` document or a legacy v1 `ext-index/index.json` document,
/// then merges the result with [`builtin_catalog()`] so official metadata is always complete.
pub fn parse_catalog_json(raw: &str) -> Result<ExtCatalog, String> {
    let val: serde_json::Value =
        serde_json::from_str(raw).map_err(|e| format!("invalid extension catalog JSON: {e}"))?;
    let obj = val
        .as_object()
        .ok_or_else(|| "extension catalog must be a JSON object".to_string())?;

    let parsed = if obj.contains_key("extensions")
        || obj
            .get("schema_version")
            .and_then(|v| v.as_u64())
            .is_some_and(|v| v >= 2)
    {
        serde_json::from_value::<ExtCatalog>(val)
            .map_err(|e| format!("invalid v2 extension catalog: {e}"))?
    } else if obj.contains_key("packs") {
        let v1: Index = serde_json::from_value(val)
            .map_err(|e| format!("invalid v1 extension index: {e}"))?;
        catalog_from_v1_index(v1)
    } else {
        return Err("unrecognized extension catalog format (expected 'extensions' or 'packs')".into());
    };

    Ok(merge_with_builtin(parsed))
}

/// Merges a parsed remote catalog over [`builtin_catalog()`]:
/// - Matching official pack IDs take remote version, URLs, mirrors, artifacts, hashes, and protocol fields,
///   while preserving built-in human metadata (`name`, `description`, `presets`, `tools`, `sidebar_tool`)
///   when omitted by the remote payload.
/// - Built-in official packs absent from the remote payload (e.g. sidecars when reading a v1 `index.json`)
///   are retained so the UI stays complete.
/// - Unknown third-party/new remote packs are appended in order.
pub fn merge_with_builtin(remote: ExtCatalog) -> ExtCatalog {
    let mut base = builtin_catalog();
    base.schema_version = remote.schema_version.max(CATALOG_SCHEMA_VERSION);
    if remote.published_at.is_some() {
        base.published_at = remote.published_at;
    }
    for (k, v) in remote.presets {
        base.presets.insert(k, v);
    }

    let mut by_id: BTreeMap<String, usize> = base
        .extensions
        .iter()
        .enumerate()
        .map(|(idx, e)| (e.id.clone(), idx))
        .collect();

    for mut entry in remote.extensions {
        if entry.id.trim().is_empty() {
            continue;
        }
        if let Some(&idx) = by_id.get(&entry.id) {
            let builtin = &base.extensions[idx];
            if entry.name.trim().is_empty() {
                entry.name = builtin.name.clone();
            }
            if entry.description.trim().is_empty() {
                entry.description = builtin.description.clone();
            }
            if entry.presets.is_empty() {
                entry.presets = builtin.presets.clone();
            }
            if entry.sidebar_tool.is_none() {
                entry.sidebar_tool = builtin.sidebar_tool.clone();
            }
            if entry.min_app_version.is_none() {
                entry.min_app_version = builtin.min_app_version.clone();
            }
            if entry.entry.trim().is_empty() {
                entry.entry = builtin.entry.clone();
            }
            if entry.tools.is_empty() {
                entry.tools = builtin.tools.clone();
            }
            if entry.version.trim().is_empty() {
                entry.version = builtin.version.clone();
            }
            // Backfill empty per-target `entry` names from built-in defaults if omitted by remote.
            for (target, art) in &mut entry.artifacts {
                if art.entry.trim().is_empty() {
                    if let Some(ba) = builtin.artifacts.get(target) {
                        art.entry = ba.entry.clone();
                    } else if entry.kind == ExtKind::Wasm {
                        art.entry = "pack.wasm".to_string();
                    } else {
                        art.entry = default_sidecar_entry_for(&entry.id, target);
                    }
                }
            }
            if entry.artifacts.is_empty() && entry.url.trim().is_empty() {
                entry.artifacts = builtin.artifacts.clone();
            }
            base.extensions[idx] = entry;
        } else {
            let idx = base.extensions.len();
            by_id.insert(entry.id.clone(), idx);
            base.extensions.push(entry);
        }
    }

    base
}

fn catalog_cache_path(user_dir: &Path) -> PathBuf {
    user_dir.join("extensions-v2.json")
}

/// Fetches the remote extension catalog (supports v2 JSON and falls back cleanly to v1 `index.json`),
/// merges with [`builtin_catalog()`], and caches it under `<data_dir>/extensions/extensions-v2.json`.
pub fn fetch_catalog(custom_url: Option<&str>) -> Result<ExtCatalog, String> {
    fetch_catalog_in(&extensions_dir(), custom_url)
}

/// Fetches the remote extension catalog for the given [`ExtDataSource`] (trying v2
/// `extensions-v2.json` first and seamlessly falling back to v1 `index.json` on the same source),
/// merges with [`builtin_catalog()`], and caches under `<data_dir>/extensions/extensions-v2.json`.
pub fn fetch_catalog_for_source(
    source: ExtDataSource,
    custom_url: Option<&str>,
) -> Result<ExtCatalog, String> {
    fetch_catalog_for_source_in(&extensions_dir(), source, custom_url)
}

/// Fetches text from a URL, bypassing system proxies for loopback addresses (local servers/tests)
/// and otherwise delegating to [`crate::updater::fetch_text`].
fn fetch_catalog_text(url: &str) -> Result<String, String> {
    validate_ext_url(url)?;
    if is_loopback_url(url) {
        let agent = ureq::AgentBuilder::new()
            .timeout_connect(std::time::Duration::from_secs(5))
            .timeout_read(std::time::Duration::from_secs(10))
            .build();
        let resp = agent
            .get(url)
            .call()
            .map_err(|e| match e {
                ureq::Error::Status(code, _) => format!("HTTP {code}"),
                ureq::Error::Transport(t) => t.to_string(),
            })?;
        return resp
            .into_string()
            .map_err(|e| format!("failed to read response body: {e}"));
    }
    crate::updater::fetch_text(url).map_err(|e| e.to_string())
}

fn is_loopback_authority(authority: &str) -> bool {
    if authority.is_empty() || authority.contains('@') {
        return false;
    }
    if let Some(after) = authority.strip_prefix("[::1]") {
        return after.is_empty()
            || after
                .strip_prefix(':')
                .is_some_and(|p| !p.is_empty() && p.bytes().all(|b| b.is_ascii_digit()));
    }
    let (host, port) = match authority.split_once(':') {
        Some((h, p)) => (h, Some(p)),
        None => (authority, None),
    };
    if let Some(p) = port {
        if p.is_empty() || !p.bytes().all(|b| b.is_ascii_digit()) {
            return false;
        }
    }
    host == "127.0.0.1" || host == "localhost"
}

pub(crate) fn is_loopback_url(url: &str) -> bool {
    let lower = url.trim().to_ascii_lowercase();
    let Some(rest) = lower.strip_prefix("http://") else {
        return false;
    };
    let authority = rest.split(['/', '?', '#']).next().unwrap_or("");
    is_loopback_authority(authority)
}

/// Validates an extension catalog or download URL (`ext_url` / `SHELLAX_EXT_URL` / artifact URLs).
/// Enforces `https://` for all non-loopback hosts, while permitting `http://` only on
/// `127.0.0.1`, `localhost`, or `[::1]` for local development and tests.
pub fn validate_ext_url(url: &str) -> Result<(), String> {
    let trimmed = url.trim();
    if trimmed.is_empty() || trimmed.chars().any(|c| c.is_control()) {
        return Err("extension URL must be non-empty and contain no control characters".into());
    }
    let lower = trimmed.to_ascii_lowercase();
    if let Some(rest) = lower.strip_prefix("https://") {
        let authority = rest.split(['/', '?', '#']).next().unwrap_or("");
        if authority.is_empty() || authority.starts_with(':') {
            return Err(format!("invalid extension URL '{trimmed}': missing host"));
        }
        return Ok(());
    }
    if lower.starts_with("http://") {
        if is_loopback_url(trimmed) {
            return Ok(());
        }
        return Err(format!(
            "insecure extension URL '{trimmed}': https:// is required for non-loopback hosts"
        ));
    }
    Err(format!(
        "unsupported extension URL scheme '{trimmed}': https:// is required"
    ))
}

/// Same as [`fetch_catalog`] with an explicit cache directory (for testing).
pub fn fetch_catalog_in(user_dir: &Path, custom_url: Option<&str>) -> Result<ExtCatalog, String> {
    let source = if custom_url.map(str::trim).is_some_and(|s| !s.is_empty()) {
        ExtDataSource::Custom
    } else {
        ExtDataSource::Github
    };
    fetch_catalog_for_source_in(user_dir, source, custom_url)
}

/// Same as [`fetch_catalog_for_source`] with an explicit cache directory (for testing).
pub fn fetch_catalog_for_source_in(
    user_dir: &Path,
    source: ExtDataSource,
    custom_url: Option<&str>,
) -> Result<ExtCatalog, String> {
    let url = catalog_url_for_source(source, custom_url);
    let body = match fetch_catalog_text(&url) {
        Ok(text) => text,
        Err(primary_err) => {
            if let Some(v1_url) = v1_fallback_url_for(&url) {
                fetch_catalog_text(&v1_url).map_err(|fallback_err| {
                    format!(
                        "failed to fetch catalog ({primary_err}); v1 fallback failed ({fallback_err})"
                    )
                })?
            } else if url == CATALOG_URL {
                fetch_catalog_text(INDEX_URL).map_err(|fallback_err| {
                    format!(
                        "failed to fetch catalog ({primary_err}); v1 fallback failed ({fallback_err})"
                    )
                })?
            } else {
                return Err(primary_err);
            }
        }
    };

    let catalog = parse_catalog_json(&body)?;
    if let Ok(bytes) = serde_json::to_vec_pretty(&catalog) {
        let _ = atomic_write_bytes(&catalog_cache_path(user_dir), &bytes);
    }
    Ok(catalog)
}

/// Reads and removes `<data_dir>/pending-extensions.json` (written by the Windows Base NSIS
/// installer when optional extensions are checked during setup). Supports both JSON array format
/// (`["win-ops", "pdf"]`) and object format (`{"extensions": [...]}` / `{"packs": [...]}`).
pub fn take_pending_extensions() -> Vec<String> {
    take_pending_extensions_in(&app_data_dir())
}

/// Testable implementation of [`take_pending_extensions`] reading from an explicit data directory.
pub fn take_pending_extensions_in(data_dir: &Path) -> Vec<String> {
    let path = data_dir.join("pending-extensions.json");
    let Ok(raw) = std::fs::read_to_string(&path) else {
        return Vec::new();
    };
    let _ = std::fs::remove_file(&path);

    let trimmed = raw.trim().trim_start_matches('\u{feff}');
    let ids: Vec<String> = if let Ok(list) = serde_json::from_str::<Vec<String>>(trimmed) {
        list
    } else if let Ok(val) = serde_json::from_str::<serde_json::Value>(trimmed) {
        val.get("extensions")
            .or_else(|| val.get("packs"))
            .and_then(|v| v.as_array())
            .map(|arr| {
                arr.iter()
                    .filter_map(|item| item.as_str().map(str::to_string))
                    .collect()
            })
            .unwrap_or_default()
    } else {
        Vec::new()
    };

    let mut out = Vec::new();
    for id in ids {
        let id = id.trim();
        if validate_ext_id(id).is_ok() && !out.iter().any(|existing| existing == id) {
            out.push(id.to_string());
        }
    }
    out
}

/// Loads the last cached catalog merged with built-ins, falling back directly to [`builtin_catalog()`].
pub fn cached_catalog() -> ExtCatalog {
    cached_catalog_in(&extensions_dir(), &legacy_ext_dir())
}

/// Loads cached catalog from explicit directories, falling back to [`builtin_catalog()`].
pub fn cached_catalog_in(user_dir: &Path, legacy_dir: &Path) -> ExtCatalog {
    for path in [
        catalog_cache_path(user_dir),
        user_dir.join("index.json"),
        legacy_dir.join("index.json"),
    ] {
        if let Ok(raw) = std::fs::read_to_string(&path) {
            if let Ok(cat) = parse_catalog_json(&raw) {
                return cat;
            }
        }
    }
    builtin_catalog()
}
