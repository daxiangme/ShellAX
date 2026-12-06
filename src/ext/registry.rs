//! Multi-source extension storage, atomic `registry.lock.json`, and sidecar binary resolution.
//!
//! Storage layout:
//! - User-installed (read-write): `<data_dir>/extensions/`
//!   - `packs/<id>/<version>/` (`ext-meta.json`, `manifest.json`, `pack.wasm` or sidecar binary)
//!   - `registry.lock.json` (written atomically via temp file + rename)
//!   - `staging/` (temporary downloads & extraction directories)
//!   - `extensions-v2.json` (cached catalog)
//! - Bundled (read-only):
//!   - `<exe_dir>/extensions` (Windows/Linux/portable)
//!   - `<App>.app/Contents/Resources/extensions` and `<App>.app/Contents/Helpers` (macOS)
//!   - `<prefix>/lib/shellax/extensions` (Linux FHS / AppImage)
//! - Legacy fallback (read-only scan): `<config_dir>/ext/<id>/`

use std::collections::BTreeMap;
use std::fs;
use std::io::Write;
use std::path::{Component, Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Mutex;

use serde::{Deserialize, Serialize};

use super::catalog::{
    builtin_catalog, current_target_triple, default_sidecar_entry_for, ExtCategory, ExtKind,
    ExtSource, PROTOCOL_API,
};
use super::{manifest_of, Installed, PackManifest};

pub const LOCK_VERSION: u32 = 2;
pub const LOCK_FILE_NAME: &str = "registry.lock.json";
pub const PACK_META_FILE_NAME: &str = "ext-meta.json";

pub(crate) static REGISTRY_MUTEX: Mutex<()> = Mutex::new(());
static TMP_NONCE: AtomicU64 = AtomicU64::new(1);

fn default_lock_version() -> u32 {
    LOCK_VERSION
}

fn default_protocol_api() -> u32 {
    PROTOCOL_API
}

/// Validates an extension identifier (ASCII alphanumeric, `-`, `_`; safe as a directory name).
pub fn validate_ext_id(id: &str) -> Result<(), String> {
    if id.is_empty() || id.len() > 64 {
        return Err(format!("invalid extension id '{id}': must be 1..=64 chars"));
    }
    let mut chars = id.chars();
    let first = chars.next().unwrap();
    if !first.is_ascii_alphanumeric() {
        return Err(format!(
            "invalid extension id '{id}': must start with ASCII letter or digit"
        ));
    }
    if !id
        .chars()
        .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_')
    {
        return Err(format!(
            "invalid extension id '{id}': only ASCII alphanumeric, '-', and '_' are allowed"
        ));
    }
    Ok(())
}

/// Validates a relative entrypoint path inside a pack directory (rejects `..` and absolute paths).
pub(crate) fn validate_relative_entry(entry: &str) -> Result<PathBuf, String> {
    if entry.trim().is_empty() {
        return Err("extension entry path must not be empty".into());
    }
    let normalized = entry.replace('\\', "/");
    if normalized.starts_with('/') {
        return Err(format!("extension entry must be relative: '{entry}'"));
    }
    let b = normalized.as_bytes();
    if b.len() >= 2 && b[0].is_ascii_alphabetic() && b[1] == b':' {
        return Err(format!("extension entry must not contain a drive prefix: '{entry}'"));
    }
    let mut clean = PathBuf::new();
    for comp in Path::new(&normalized).components() {
        match comp {
            Component::Normal(p) => clean.push(p),
            Component::CurDir => {}
            Component::ParentDir | Component::RootDir | Component::Prefix(_) => {
                return Err(format!("unsafe extension entry path: '{entry}'"));
            }
        }
    }
    if clean.as_os_str().is_empty() {
        return Err(format!("invalid extension entry path: '{entry}'"));
    }
    Ok(clean)
}

/// Returns a monotonically increasing nonce for unique temporary filenames.
pub(crate) fn next_nonce() -> u64 {
    TMP_NONCE.fetch_add(1, Ordering::Relaxed)
}

/// Atomically writes `bytes` to `path` via a unique sibling temp file + `rename`.
pub(crate) fn atomic_write_bytes(path: &Path, bytes: &[u8]) -> Result<(), String> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)
            .map_err(|e| format!("failed to create directory '{}': {e}", parent.display()))?;
    }
    let file_name = path
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("tmp");
    let tmp = path.with_file_name(format!(
        ".{file_name}.{}.{}.tmp",
        std::process::id(),
        next_nonce()
    ));

    let write_res = (|| -> std::io::Result<()> {
        let mut f = fs::File::create(&tmp)?;
        f.write_all(bytes)?;
        let _ = f.sync_all();
        Ok(())
    })();
    if let Err(e) = write_res {
        let _ = fs::remove_file(&tmp);
        return Err(format!("failed to write temp file '{}': {e}", tmp.display()));
    }

    // Retry rename briefly to tolerate transient antivirus / filesystem scanners on Windows.
    let mut last_err = None;
    for attempt in 0..4 {
        match fs::rename(&tmp, path) {
            Ok(()) => return Ok(()),
            Err(e) => {
                last_err = Some(e);
                if attempt < 3 {
                    std::thread::sleep(std::time::Duration::from_millis(25 * (attempt + 1)));
                }
            }
        }
    }
    let _ = fs::remove_file(&tmp);
    Err(format!(
        "failed to atomically replace '{}': {}",
        path.display(),
        last_err.unwrap()
    ))
}

/// ShellAX application data directory (`$XDG_DATA_HOME/shellax`, `%LOCALAPPDATA%\shellax`, or `~/.local/share/shellax`).
pub fn app_data_dir() -> PathBuf {
    if let Some(p) = std::env::var_os("XDG_DATA_HOME").filter(|s| !s.is_empty()) {
        return PathBuf::from(p).join("shellax");
    }
    #[cfg(windows)]
    if let Some(p) = std::env::var_os("LOCALAPPDATA").filter(|s| !s.is_empty()) {
        return PathBuf::from(p).join("shellax");
    }
    PathBuf::from(std::env::var("HOME").unwrap_or_default())
        .join(".local/share")
        .join("shellax")
}

/// Primary v2 user extension directory: `<data_dir>/extensions`.
pub fn extensions_dir() -> PathBuf {
    app_data_dir().join("extensions")
}

/// Legacy v1 WASM extension directory: `<config_dir>/ext` (scanned read-only as fallback).
pub fn legacy_ext_dir() -> PathBuf {
    crate::platform::config_dir().join("ext")
}

/// Returns candidate read-only bundled extension directories derived from the running executable path.
pub fn bundled_ext_dirs() -> Vec<PathBuf> {
    let mut dirs = match std::env::current_exe() {
        Ok(exe) => {
            let mut out = bundled_dirs_from_exe(&exe);
            // Local cargo dev builds (`<repo>/target/{debug,release,dist}/shellax`):
            // auto-discover compiled sidecar binaries under `<repo>/extensions/win-ops/target/*`
            // so Full-mode dev testing matches packaged Full editions out of the box.
            if let Some(repo_root) = exe
                .parent()
                .filter(|p| {
                    p.file_name()
                        .and_then(|n| n.to_str())
                        .is_some_and(|n| matches!(n, "debug" | "release" | "dist"))
                })
                .and_then(|p| p.parent())
                .filter(|p| p.file_name().and_then(|n| n.to_str()) == Some("target"))
                .and_then(|p| p.parent())
            {
                for profile in ["release", "debug"] {
                    let dev_dir = repo_root
                        .join("extensions")
                        .join("win-ops")
                        .join("target")
                        .join(profile);
                    if dev_dir.is_dir() && !out.contains(&dev_dir) {
                        out.push(dev_dir);
                    }
                }
            }
            out
        }
        Err(_) => Vec::new(),
    };
    dirs.dedup();
    dirs
}

/// Pure helper computing candidate bundled extension directories for any executable path:
/// - `<exe_dir>/extensions` (Windows install dir, portable zip, dev builds)
/// - `<App>.app/Contents/Resources/extensions` and `<App>.app/Contents/Helpers` (macOS app bundles)
/// - `<prefix>/lib/shellax/extensions` (Linux FHS / AppImage when exe is in `.../bin/`)
pub fn bundled_dirs_from_exe(exe_path: &Path) -> Vec<PathBuf> {
    let mut dirs = Vec::new();
    let Some(exe_dir) = exe_path.parent() else {
        return dirs;
    };

    // Standard sibling extensions/ dir beside the binary.
    dirs.push(exe_dir.join("extensions"));

    // macOS .app bundle: <App>.app/Contents/MacOS/<bin>
    let is_macos_bundle_dir = exe_dir
        .file_name()
        .is_some_and(|n| n.eq_ignore_ascii_case("MacOS"))
        && exe_dir
            .parent()
            .and_then(|p| p.file_name())
            .is_some_and(|n| n.eq_ignore_ascii_case("Contents"));
    if is_macos_bundle_dir {
        if let Some(contents) = exe_dir.parent() {
            dirs.push(contents.join("Resources").join("extensions"));
            dirs.push(contents.join("Helpers"));
        }
    }

    // Linux FHS / AppImage: <prefix>/bin/shellax -> <prefix>/lib/shellax/extensions
    if exe_dir.file_name().is_some_and(|n| n == "bin") {
        if let Some(prefix) = exe_dir.parent() {
            dirs.push(prefix.join("lib").join("shellax").join("extensions"));
        }
    }

    let mut dedup = Vec::with_capacity(dirs.len());
    for d in dirs {
        if !dedup.contains(&d) {
            dedup.push(d);
        }
    }
    dedup
}

/// Encapsulates all storage locations used by the extension registry (injectable for tests).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct StorageRoots {
    pub user_dir: PathBuf,
    pub legacy_dir: PathBuf,
    pub bundled_dirs: Vec<PathBuf>,
}

impl StorageRoots {
    pub fn default_paths() -> Self {
        Self {
            user_dir: extensions_dir(),
            legacy_dir: legacy_ext_dir(),
            bundled_dirs: bundled_ext_dirs(),
        }
    }

    pub fn packs_dir(&self) -> PathBuf {
        self.user_dir.join("packs")
    }

    pub fn staging_dir(&self) -> PathBuf {
        self.user_dir.join("staging")
    }

    pub fn lock_path(&self) -> PathBuf {
        self.user_dir.join(LOCK_FILE_NAME)
    }
}

/// Atomic lockfile stored at `<data_dir>/extensions/registry.lock.json`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct RegistryLock {
    #[serde(default = "default_lock_version")]
    pub version: u32,
    #[serde(default)]
    pub installed: BTreeMap<String, LockedExt>,
    /// Directories queued for deferred removal when a running binary locked files during uninstall/upgrade.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub pending_delete: Vec<PathBuf>,
}

impl Default for RegistryLock {
    fn default() -> Self {
        Self {
            version: LOCK_VERSION,
            installed: BTreeMap::new(),
            pending_delete: Vec::new(),
        }
    }
}

/// Record for an active user-installed extension inside `registry.lock.json`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct LockedExt {
    pub id: String,
    pub version: String,
    #[serde(default)]
    pub kind: ExtKind,
    #[serde(default)]
    pub category: ExtCategory,
    #[serde(default = "default_protocol_api")]
    pub protocol_api: u32,
    /// Relative entrypoint path inside `packs/<id>/<version>/`.
    pub entry: String,
    #[serde(default)]
    pub sha256: String,
    #[serde(default)]
    pub size: u64,
    #[serde(default)]
    pub installed_at: i64,
}

/// Metadata file (`ext-meta.json`) persisted inside each v2 pack directory (and optional in bundled packs).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct PackMeta {
    pub id: String,
    pub version: String,
    #[serde(default)]
    pub kind: ExtKind,
    #[serde(default)]
    pub category: ExtCategory,
    #[serde(default = "default_protocol_api")]
    pub protocol_api: u32,
    pub entry: String,
    #[serde(default)]
    pub sha256: String,
    #[serde(default)]
    pub size: u64,
    #[serde(default)]
    pub installed_at: i64,
}

/// Unified descriptor for an installed extension returned by [`list_installed`].
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct InstalledExt {
    pub id: String,
    pub version: String,
    pub kind: ExtKind,
    pub category: ExtCategory,
    pub source: ExtSource,
    /// Directory containing this extension installation.
    pub path: PathBuf,
    /// Absolute path to the executable binary (sidecar) or `.wasm` module.
    pub entry_path: PathBuf,
    /// Size of the installed pack in bytes.
    pub size: u64,
    #[serde(default)]
    pub sha256: String,
    #[serde(default = "default_protocol_api")]
    pub protocol_api: u32,
}

/// Reads `registry.lock.json` from `user_dir`, returning an empty lock if absent or unreadable.
pub fn read_lock(user_dir: &Path) -> RegistryLock {
    let path = user_dir.join(LOCK_FILE_NAME);
    let Ok(bytes) = fs::read(&path) else {
        return RegistryLock::default();
    };
    serde_json::from_slice(&bytes).unwrap_or_default()
}

/// Atomically writes `registry.lock.json` in `user_dir` via temp file + rename.
pub fn write_lock_atomic(user_dir: &Path, lock: &RegistryLock) -> Result<(), String> {
    let bytes = serde_json::to_vec_pretty(lock)
        .map_err(|e| format!("failed to serialize registry lock: {e}"))?;
    atomic_write_bytes(&user_dir.join(LOCK_FILE_NAME), &bytes)
}

pub(crate) fn compute_dir_size(path: &Path) -> u64 {
    if path.is_file() {
        return fs::metadata(path).map(|m| m.len()).unwrap_or(0);
    }
    let mut total = 0u64;
    let Ok(rd) = fs::read_dir(path) else {
        return 0;
    };
    for entry in rd.flatten() {
        let p = entry.path();
        if p.is_dir() {
            total = total.saturating_add(compute_dir_size(&p));
        } else if let Ok(meta) = entry.metadata() {
            total = total.saturating_add(meta.len());
        }
    }
    total
}

fn infer_category(id: &str, kind: ExtKind) -> ExtCategory {
    if let Some(entry) = builtin_catalog().find(id) {
        return entry.category;
    }
    match kind {
        ExtKind::Wasm => ExtCategory::Toolbox,
        ExtKind::Sidecar => ExtCategory::Ops,
    }
}

/// Lists all active installed extensions across User (`data_dir/extensions/`), Bundled read-only
/// directories, and Legacy (`config_dir/ext/`) fallback, with precedence `User > Bundled > Legacy`.
pub fn list_installed() -> Vec<InstalledExt> {
    let mut list = list_installed_in(&StorageRoots::default_paths());
    // Docker engine (`src/dock`) is currently compiled directly into the Full binary;
    // surface it accurately as Bundled until extracted into an external sidecar.
    if crate::update::detect_edition() == crate::update::Edition::Full
        && !list.iter().any(|e| e.id == "docker")
    {
        let exe = std::env::current_exe().unwrap_or_default();
        list.push(InstalledExt {
            id: "docker".to_string(),
            version: crate::update::CURRENT.to_string(),
            kind: ExtKind::Sidecar,
            category: ExtCategory::DevOps,
            source: ExtSource::Bundled,
            path: exe.parent().map(Path::to_path_buf).unwrap_or_default(),
            entry_path: exe,
            size: 0,
            sha256: String::new(),
            protocol_api: PROTOCOL_API,
        });
        list.sort_by(|a, b| a.id.cmp(&b.id));
    }
    list
}

/// Same as [`list_installed`] using explicit [`StorageRoots`] (ideal for isolated tests).
pub fn list_installed_in(roots: &StorageRoots) -> Vec<InstalledExt> {
    // Opportunistically clean up any previously locked directories queued for deletion.
    super::install::cleanup_pending_deletes_in(&roots.user_dir);

    let mut found: BTreeMap<String, InstalledExt> = BTreeMap::new();

    // 1. User-installed extensions under `<data_dir>/extensions/`
    scan_user_dir(&roots.user_dir, &mut found);

    // 2. Bundled read-only extensions beside the executable / app bundle
    for dir in &roots.bundled_dirs {
        scan_bundled_dir(dir, &mut found);
    }

    // 3. Legacy read-only fallback under `<config_dir>/ext/`
    scan_legacy_dir(&roots.legacy_dir, &mut found);

    found.into_values().collect()
}

/// Returns the active installed extension matching `id`, if any.
pub fn find_installed(id: &str) -> Option<InstalledExt> {
    if validate_ext_id(id).is_err() {
        return None;
    }
    list_installed().into_iter().find(|e| e.id == id)
}

/// Returns true if an extension with `id` is installed from any source.
pub fn is_installed(id: &str) -> bool {
    find_installed(id).is_some()
}

/// Resolves the active executable binary path for a sidecar extension (checking User then Bundled).
pub fn resolve_sidecar_binary(id: &str) -> Option<PathBuf> {
    resolve_sidecar_binary_in(&StorageRoots::default_paths(), id)
}

/// Same as [`resolve_sidecar_binary`] using explicit [`StorageRoots`].
pub fn resolve_sidecar_binary_in(roots: &StorageRoots, id: &str) -> Option<PathBuf> {
    if validate_ext_id(id).is_err() {
        return None;
    }
    list_installed_in(roots)
        .into_iter()
        .find(|e| e.id == id && e.kind == ExtKind::Sidecar && e.entry_path.is_file())
        .map(|e| e.entry_path)
}

fn scan_user_dir(user_dir: &Path, out: &mut BTreeMap<String, InstalledExt>) {
    let lock_path = user_dir.join(LOCK_FILE_NAME);
    let packs_dir = user_dir.join("packs");

    if lock_path.is_file() {
        let lock = read_lock(user_dir);
        for (id, locked) in lock.installed {
            if validate_ext_id(&id).is_err() {
                continue;
            }
            let Ok(rel_entry) = validate_relative_entry(&locked.entry) else {
                continue;
            };
            let pack_dir = packs_dir.join(&id).join(&locked.version);
            let entry_path = pack_dir.join(&rel_entry);
            if !entry_path.is_file() {
                continue;
            }
            let size = if locked.size > 0 {
                locked.size
            } else {
                compute_dir_size(&pack_dir)
            };
            out.insert(
                id.clone(),
                InstalledExt {
                    id,
                    version: locked.version,
                    kind: locked.kind,
                    category: locked.category,
                    source: ExtSource::User,
                    path: pack_dir,
                    entry_path,
                    size,
                    sha256: locked.sha256,
                    protocol_api: locked.protocol_api,
                },
            );
        }
        return;
    }

    // Fallback self-healing scan when `registry.lock.json` does not exist yet
    // (e.g., pack directories were pre-populated manually).
    let Ok(rd) = fs::read_dir(&packs_dir) else {
        return;
    };
    for e in rd.flatten() {
        let id_dir = e.path();
        if !id_dir.is_dir() {
            continue;
        }
        let Some(id) = id_dir.file_name().and_then(|n| n.to_str()) else {
            continue;
        };
        if validate_ext_id(id).is_err() || out.contains_key(id) {
            continue;
        }
        if let Some(ext) = scan_versioned_pack_dir(id, &id_dir, ExtSource::User) {
            out.insert(ext.id.clone(), ext);
        }
    }
}

pub(crate) fn scan_bundled_dir(dir: &Path, out: &mut BTreeMap<String, InstalledExt>) {
    let Ok(rd) = fs::read_dir(dir) else {
        return;
    };

    for e in rd.flatten() {
        let p = e.path();
        let Some(name) = p.file_name().and_then(|n| n.to_str()) else {
            continue;
        };

        if p.is_dir() {
            if validate_ext_id(name).is_err() || out.contains_key(name) {
                continue;
            }
            if let Some(ext) = scan_single_pack_dir(name, &p, ExtSource::Bundled) {
                out.insert(ext.id.clone(), ext);
            } else if let Some(ext) = scan_versioned_pack_dir(name, &p, ExtSource::Bundled) {
                out.insert(ext.id.clone(), ext);
            }
        } else if p.is_file() {
            // Direct sidecar binary inside Contents/Helpers/ or <exe_dir>/extensions/
            // following naming convention `shellax-ext-<id>[.exe]`.
            let lower = name.to_ascii_lowercase();
            if let Some(rest) = lower.strip_prefix("shellax-ext-") {
                let raw_id = rest.strip_suffix(".exe").unwrap_or(rest);
                let id = canonicalize_sidecar_id(raw_id);
                if validate_ext_id(&id).is_ok() && !out.contains_key(&id) {
                    let size = fs::metadata(&p).map(|m| m.len()).unwrap_or(0);
                    out.insert(
                        id.clone(),
                        InstalledExt {
                            category: infer_category(&id, ExtKind::Sidecar),
                            id,
                            version: crate::update::CURRENT.to_string(),
                            kind: ExtKind::Sidecar,
                            source: ExtSource::Bundled,
                            path: dir.to_path_buf(),
                            entry_path: p,
                            size,
                            sha256: String::new(),
                            protocol_api: PROTOCOL_API,
                        },
                    );
                }
            }
        }
    }
}

fn scan_single_pack_dir(
    expected_id: &str,
    dir: &Path,
    source: ExtSource,
) -> Option<InstalledExt> {
    // 1. Check `ext-meta.json`
    let meta_path = dir.join(PACK_META_FILE_NAME);
    if let Ok(bytes) = fs::read(&meta_path) {
        if let Ok(meta) = serde_json::from_slice::<PackMeta>(&bytes) {
            if validate_ext_id(&meta.id).is_ok() {
                if let Ok(rel) = validate_relative_entry(&meta.entry) {
                    let entry_path = dir.join(&rel);
                    if entry_path.is_file() {
                        let size = if meta.size > 0 {
                            meta.size
                        } else {
                            compute_dir_size(dir)
                        };
                        return Some(InstalledExt {
                            id: meta.id,
                            version: meta.version,
                            kind: meta.kind,
                            category: meta.category,
                            source,
                            path: dir.to_path_buf(),
                            entry_path,
                            size,
                            sha256: meta.sha256,
                            protocol_api: meta.protocol_api,
                        });
                    }
                }
            }
        }
    }

    // 2. Check WASM pack (`pack.wasm` + `manifest.json`)
    let wasm = dir.join("pack.wasm");
    if wasm.is_file() {
        let mf_path = dir.join("manifest.json");
        let manifest = fs::read(&mf_path)
            .ok()
            .and_then(|b| serde_json::from_slice::<PackManifest>(&b).ok());
        let (id, version, abi) = if let Some(m) = manifest {
            (m.id, m.version, m.abi.max(1))
        } else {
            (expected_id.to_string(), "0.0.0".to_string(), super::ABI)
        };
        if validate_ext_id(&id).is_ok() {
            let size = fs::metadata(&wasm).map(|m| m.len()).unwrap_or(0);
            return Some(InstalledExt {
                id,
                version,
                kind: ExtKind::Wasm,
                category: ExtCategory::Toolbox,
                source,
                path: dir.to_path_buf(),
                entry_path: wasm,
                size,
                sha256: String::new(),
                protocol_api: abi,
            });
        }
    }

    // 3. Check bare sidecar executable in a bundled/helpers directory
    let target = current_target_triple();
    let default_bin = default_sidecar_entry_for(expected_id, target);
    let compact = expected_id.replace('-', "");
    let mut candidate_names = vec![
        default_bin,
        format!("shellax-ext-{expected_id}"),
        format!("shellax-ext-{expected_id}.exe"),
        expected_id.to_string(),
        format!("{expected_id}.exe"),
    ];
    if compact != expected_id {
        candidate_names.push(format!("shellax-ext-{compact}"));
        candidate_names.push(format!("shellax-ext-{compact}.exe"));
        candidate_names.push(compact.clone());
        candidate_names.push(format!("{compact}.exe"));
    }
    for cand in &candidate_names {
        let p = dir.join(cand);
        if p.is_file() {
            let size = fs::metadata(&p).map(|m| m.len()).unwrap_or(0);
            return Some(InstalledExt {
                id: expected_id.to_string(),
                version: crate::update::CURRENT.to_string(),
                kind: ExtKind::Sidecar,
                category: infer_category(expected_id, ExtKind::Sidecar),
                source,
                path: dir.to_path_buf(),
                entry_path: p,
                size,
                sha256: String::new(),
                protocol_api: PROTOCOL_API,
            });
        }
    }

    None
}

fn canonicalize_sidecar_id(raw: &str) -> String {
    let raw_compact = raw.replace('-', "");
    for entry in super::catalog::builtin_catalog().extensions {
        if entry.id == raw || entry.id.replace('-', "") == raw_compact {
            return entry.id;
        }
    }
    raw.to_string()
}

fn scan_versioned_pack_dir(id: &str, id_dir: &Path, source: ExtSource) -> Option<InstalledExt> {
    let rd = fs::read_dir(id_dir).ok()?;
    let mut best: Option<InstalledExt> = None;
    for entry in rd.flatten() {
        let ver_dir = entry.path();
        if !ver_dir.is_dir() {
            continue;
        }
        let Some(candidate) = scan_single_pack_dir(id, &ver_dir, source) else {
            continue;
        };
        let replace = match &best {
            None => true,
            Some(cur) => crate::update::is_newer(&candidate.version, &cur.version),
        };
        if replace {
            best = Some(candidate);
        }
    }
    best
}

fn scan_legacy_dir(legacy_dir: &Path, out: &mut BTreeMap<String, InstalledExt>) {
    let Ok(rd) = fs::read_dir(legacy_dir) else {
        return;
    };
    for e in rd.flatten() {
        let p = e.path();
        if !p.is_dir() {
            continue;
        }
        let mf = p.join("manifest.json");
        let wasm = p.join("pack.wasm");
        if !wasm.is_file() {
            continue;
        }
        let Some(m) = fs::read(&mf)
            .ok()
            .and_then(|b| serde_json::from_slice::<PackManifest>(&b).ok())
        else {
            continue;
        };
        if validate_ext_id(&m.id).is_err() || out.contains_key(&m.id) {
            continue;
        }
        let size = fs::metadata(&wasm).map(|meta| meta.len()).unwrap_or(0);
        out.insert(
            m.id.clone(),
            InstalledExt {
                id: m.id,
                version: m.version,
                kind: ExtKind::Wasm,
                category: ExtCategory::Toolbox,
                source: ExtSource::Legacy,
                path: p,
                entry_path: wasm,
                size,
                sha256: String::new(),
                protocol_api: m.abi.max(1),
            },
        );
    }
}

/// Scans all active WASM packs across User, Bundled, and Legacy roots for the WASM tool runner.
/// When `refresh_manifests` is true, regenerates `manifest.json` in the active UI language for
/// writable user/legacy packs (never mutating read-only bundled directories).
pub(crate) fn scan_wasm_packs_in(roots: &StorageRoots, refresh_manifests: bool) -> Vec<Installed> {
    let mut out = Vec::new();
    for ext in list_installed_in(roots) {
        if ext.kind != ExtKind::Wasm || !ext.entry_path.is_file() {
            continue;
        }
        let mf_path = ext.path.join("manifest.json");
        let cached = fs::read(&mf_path)
            .ok()
            .and_then(|b| serde_json::from_slice::<PackManifest>(&b).ok());

        let manifest = if refresh_manifests || cached.is_none() {
            let live = fs::read(&ext.entry_path)
                .ok()
                .and_then(|b| manifest_of(&b).ok());
            match (live, cached) {
                (Some(m), prev) => {
                    // Never mutate bundled read-only directories (e.g. macOS .app code signature!).
                    if ext.source != ExtSource::Bundled && prev.as_ref() != Some(&m) {
                        if let Ok(bytes) = serde_json::to_vec_pretty(&m) {
                            let _ = atomic_write_bytes(&mf_path, &bytes);
                        }
                    }
                    Some(m)
                }
                (None, prev) => prev,
            }
        } else {
            cached
        };

        if let Some(m) = manifest {
            out.push(Installed {
                manifest: m,
                wasm: ext.entry_path,
            });
        }
    }
    out.sort_by(|a, b| a.manifest.id.cmp(&b.manifest.id));
    out
}
