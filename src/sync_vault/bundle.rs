//! Unified `.shellax-bundle` migration envelope, cross-OS path normalization,
//! strict path-traversal validation, and atomic auto-backup management.

use std::collections::BTreeMap;
use std::path::{Component, Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use anyhow::{anyhow, bail, Context, Result};
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use super::crypto::{decrypt_json, encrypt_json, EncryptedVault};

/// Bundle format tag stored in `manifest.format`.
pub const BUNDLE_FORMAT: &str = "shellax-bundle";
/// Current supported bundle schema version.
pub const BUNDLE_VERSION: u32 = 1;
/// Associated authenticated data (AAD) binding encrypted vault payloads to v1 bundles.
pub const BUNDLE_AAD: &[u8] = b"shellax-bundle-v1";

/// Metadata describing a migration or sync bundle.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct BundleManifest {
    pub format: String,
    pub version: u32,
    /// RFC 3339 UTC creation timestamp.
    pub created_at: String,
    pub app_version: String,
    pub source_os: String,
    pub device_id: String,
    pub has_vault: bool,
    pub has_private_keys: bool,
    pub ext_count: usize,
    pub modules: Vec<String>,
}

/// Extension manifest entry carried in a bundle so target machines can reinstall extensions.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct ExtManifestEntry {
    pub id: String,
    pub kind: String,
    pub version: String,
    /// Origin such as `"online"`, `"offline"`, or `"bundled"`.
    pub source: String,
    pub ext_source_pref: Option<String>,
}

/// Cleartext (non-secret) configuration and data carried in a bundle.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct BundlePayload {
    pub config_toml: Option<String>,
    pub credentials_toml: Option<String>,
    pub snippets_toml: Option<String>,
    pub forwards_toml: Option<String>,
    pub context_menu_toml: Option<String>,
    /// Relative paths such as `"saved/foo.sql"` or `"db_queries.json"`.
    pub queries: BTreeMap<String, String>,
    /// Relative paths such as `"themes/my.toml"` or `"schemes/my.toml"`.
    pub themes: BTreeMap<String, String>,
    /// Relative filenames such as `"custom.toml"`.
    pub agents: BTreeMap<String, String>,
    pub extensions: Vec<ExtManifestEntry>,
    pub known_hosts: Option<String>,
}

/// Private SSH key stored inside the encrypted [`VaultPayload`].
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct BundledKey {
    /// Single filename or safe relative path under `~/.ssh/`.
    pub rel_name: String,
    pub pem: String,
    pub sha256_fp: String,
}

/// Sensitive payload that is ONLY ever stored encrypted inside [`MigrationBundle::vault`].
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct VaultPayload {
    /// Secret store keys -> values (with normalized `ssh-passphrase:~/...` keys).
    pub secrets: BTreeMap<String, String>,
    /// Optional SHA-256 key fingerprint -> passphrase for cross-OS matching.
    pub passphrase_by_fp: BTreeMap<String, String>,
    pub private_keys: Vec<BundledKey>,
}

/// Top-level `.shellax-bundle` JSON envelope.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MigrationBundle {
    pub manifest: BundleManifest,
    #[serde(default)]
    pub payload: BundlePayload,
    #[serde(default)]
    pub vault: Option<EncryptedVault>,
}

impl MigrationBundle {
    /// Creates a new bundle populated with standard manifest metadata for the current host.
    pub fn new(device_id: impl Into<String>, payload: BundlePayload) -> Self {
        let ext_count = payload.extensions.len();
        Self {
            manifest: BundleManifest {
                format: BUNDLE_FORMAT.to_string(),
                version: BUNDLE_VERSION,
                created_at: Utc::now().to_rfc3339(),
                app_version: env!("CARGO_PKG_VERSION").to_string(),
                source_os: std::env::consts::OS.to_string(),
                device_id: device_id.into(),
                has_vault: false,
                has_private_keys: false,
                ext_count,
                modules: Vec::new(),
            },
            payload,
            vault: None,
        }
    }

    /// Encrypts `vault_payload` with `passphrase` and attaches it to this bundle.
    pub fn encrypt_vault(&mut self, vault_payload: &VaultPayload, passphrase: &str) -> Result<()> {
        let encrypted = encrypt_json(vault_payload, passphrase, BUNDLE_AAD)?;
        self.manifest.has_vault = true;
        self.manifest.has_private_keys = !vault_payload.private_keys.is_empty();
        self.vault = Some(encrypted);
        Ok(())
    }

    /// Decrypts the attached vault using `passphrase`, returning `Ok(None)` if no vault is present.
    pub fn decrypt_vault(&self, passphrase: &str) -> Result<Option<VaultPayload>> {
        match &self.vault {
            None => Ok(None),
            Some(v) => decrypt_json(v, passphrase, BUNDLE_AAD).map(Some),
        }
    }

    /// Serializes the bundle to pretty-printed JSON.
    pub fn to_pretty_json(&self) -> Result<String> {
        serde_json::to_string_pretty(self).context("failed to serialize migration bundle")
    }

    /// Parses and validates a `.shellax-bundle` JSON string.
    pub fn from_json(s: &str) -> Result<Self> {
        let trimmed = s.trim_start_matches('\u{feff}').trim();
        let bundle: Self =
            serde_json::from_str(trimmed).context("failed to parse migration bundle JSON")?;
        if bundle.manifest.format != BUNDLE_FORMAT {
            bail!(
                "unsupported bundle format '{}': expected '{BUNDLE_FORMAT}'",
                bundle.manifest.format
            );
        }
        if bundle.manifest.version == 0 || bundle.manifest.version > BUNDLE_VERSION {
            bail!(
                "unsupported bundle version {}: maximum supported version is {BUNDLE_VERSION}",
                bundle.manifest.version
            );
        }
        Ok(bundle)
    }

    /// Computes a deterministic SHA-256 hex digest over the bundle's canonical compact JSON.
    pub fn content_hash(&self) -> String {
        let canonical = serde_json::to_vec(self).unwrap_or_default();
        sha256_hex(&canonical)
    }
}

#[derive(Deserialize)]
struct BundleEnvelopeProbe {
    manifest: BundleManifestProbe,
}

#[derive(Deserialize)]
struct BundleManifestProbe {
    format: String,
}

/// Fast check for whether `s` looks like a `.shellax-bundle` JSON envelope rather than legacy TOML.
pub fn is_bundle_text(s: &str) -> bool {
    let trimmed = s.trim_start_matches('\u{feff}').trim_start();
    if !trimmed.starts_with('{') {
        return false;
    }
    serde_json::from_str::<BundleEnvelopeProbe>(trimmed)
        .map(|p| p.manifest.format == BUNDLE_FORMAT)
        .unwrap_or(false)
}

/// Computes lowercase SHA-256 hex digest of `bytes`.
pub fn sha256_hex(bytes: &[u8]) -> String {
    let digest = Sha256::digest(bytes);
    hex::encode(digest)
}

fn current_home_dir() -> Option<String> {
    std::env::var("HOME")
        .ok()
        .filter(|s| !s.is_empty())
        .or_else(|| {
            #[cfg(windows)]
            {
                std::env::var("USERPROFILE").ok().filter(|s| !s.is_empty())
            }
            #[cfg(not(windows))]
            {
                None
            }
        })
}

/// Replaces the current user's `$HOME` prefix with `~/` and converts `\` to `/`.
pub fn normalize_home_path(raw: &str) -> String {
    let home = current_home_dir();
    normalize_home_path_with_home(raw, home.as_deref())
}

/// Testable core of [`normalize_home_path`] with an explicit home directory string.
pub fn normalize_home_path_with_home(raw: &str, home: Option<&str>) -> String {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return String::new();
    }
    let normalized = trimmed.replace('\\', "/");

    if let Some(h) = home {
        let norm_home = h.trim().replace('\\', "/");
        let norm_home = norm_home.trim_end_matches('/');
        if !norm_home.is_empty() {
            let is_windows_drive = norm_home.len() >= 2
                && norm_home.as_bytes()[0].is_ascii_alphabetic()
                && norm_home.as_bytes()[1] == b':';

            let matches_prefix = if is_windows_drive {
                normalized
                    .get(..norm_home.len())
                    .map(|p| p.eq_ignore_ascii_case(norm_home))
                    .unwrap_or(false)
            } else {
                normalized.starts_with(norm_home)
            };

            if matches_prefix {
                let rest = &normalized[norm_home.len()..];
                if rest.is_empty() || rest == "/" {
                    return "~".to_string();
                }
                if let Some(after_slash) = rest.strip_prefix('/') {
                    return format!("~/{after_slash}");
                }
            }
        }
    }

    normalized
}

/// Expands a portable `~/` (or `~`) path to the target machine's home directory.
pub fn expand_portable_path(raw: &str) -> PathBuf {
    let home = current_home_dir().map(PathBuf::from);
    expand_portable_path_with_home(raw, home.as_deref())
}

/// Testable core of [`expand_portable_path`] with an explicit home directory.
pub fn expand_portable_path_with_home(raw: &str, home: Option<&Path>) -> PathBuf {
    let trimmed = raw.trim();
    if let Some(home_dir) = home {
        if trimmed == "~" {
            return home_dir.to_path_buf();
        }
        if let Some(rest) = trimmed
            .strip_prefix("~/")
            .or_else(|| trimmed.strip_prefix("~\\"))
        {
            let mut out = home_dir.to_path_buf();
            for seg in rest.split(['/', '\\']) {
                if !seg.is_empty() {
                    out.push(seg);
                }
            }
            return out;
        }
    }
    PathBuf::from(trimmed)
}

/// Strict path-traversal guard for relative paths restored from bundles
/// (`queries`, `themes`, `agents`, `private_keys`).
///
/// Rejects empty paths, null bytes, absolute paths (Unix `/` or Windows `\` / UNC),
/// Windows drive prefixes or colons (`C:\...`, `foo:bar`), and any `.` or `..` segments.
pub fn validate_safe_rel_path(rel: &str) -> Result<PathBuf> {
    if rel.is_empty() {
        bail!("relative path must not be empty");
    }
    if rel.bytes().any(|b| b == 0 || b < 0x20) {
        bail!("relative path contains invalid control or NUL byte");
    }
    if rel.starts_with('/') || rel.starts_with('\\') {
        bail!("absolute path is not allowed: {rel}");
    }
    if rel.len() >= 2 && rel.as_bytes()[0].is_ascii_alphabetic() && rel.as_bytes()[1] == b':' {
        bail!("drive-prefixed path is not allowed: {rel}");
    }

    let mut out = PathBuf::new();
    for seg in rel.split(['/', '\\']) {
        if seg.is_empty() {
            bail!("empty path segment (leading, trailing, or duplicate separator) in: {rel}");
        }
        if seg == "." || seg == ".." {
            bail!("path traversal segment '{seg}' is not allowed in: {rel}");
        }
        if seg.contains(':') {
            bail!("colon character is not allowed in relative path: {rel}");
        }
        out.push(seg);
    }

    if out.as_os_str().is_empty() || out.is_absolute() {
        bail!("invalid relative path: {rel}");
    }
    for comp in out.components() {
        match comp {
            Component::Normal(_) => {}
            _ => bail!("unsafe path component in: {rel}"),
        }
    }

    Ok(out)
}

/// Default ShellAX auto-backup directory (`<data_dir>/backups`).
pub fn default_backups_dir() -> PathBuf {
    let base = std::env::var_os("XDG_DATA_HOME")
        .map(PathBuf::from)
        .unwrap_or_else(|| {
            #[cfg(windows)]
            if let Some(p) = std::env::var_os("LOCALAPPDATA") {
                return PathBuf::from(p);
            }
            PathBuf::from(std::env::var("HOME").unwrap_or_default()).join(".local/share")
        });
    base.join("shellax").join("backups")
}

/// Metadata entry returned by [`list_backups`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BackupEntry {
    pub path: PathBuf,
    pub filename: String,
    pub created_at: String,
    pub size_bytes: u64,
}

/// Atomically writes `bytes` to `dest` (write temp file in same dir, set 0600 on Unix, rename).
pub(crate) fn atomic_write_private(dest: &Path, bytes: &[u8]) -> Result<()> {
    let parent = dest
        .parent()
        .ok_or_else(|| anyhow!("target path has no parent directory: {}", dest.display()))?;
    std::fs::create_dir_all(parent)
        .with_context(|| format!("failed to create directory {}", parent.display()))?;

    let fname = dest
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("file");
    let tmp = parent.join(format!(".{fname}.{}.tmp", uuid::Uuid::new_v4()));

    {
        use std::io::Write;
        let mut opts = std::fs::OpenOptions::new();
        opts.create_new(true).write(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            opts.mode(0o600);
        }
        let mut file = opts
            .open(&tmp)
            .with_context(|| format!("failed to create temp file {}", tmp.display()))?;
        if let Err(e) = file.write_all(bytes).and_then(|_| file.sync_all()) {
            let _ = std::fs::remove_file(&tmp);
            return Err(e).with_context(|| format!("failed to write temp file {}", tmp.display()));
        }
    }

    if let Err(e) = std::fs::rename(&tmp, dest) {
        let _ = std::fs::remove_file(&tmp);
        return Err(e).with_context(|| format!("failed to move temp file to {}", dest.display()));
    }
    Ok(())
}

/// Atomically writes a timestamped backup file into `dir` and prunes the oldest matching
/// backups so at most `keep_max` remain (when `keep_max > 0`).
pub fn write_backup_file(
    dir: &Path,
    prefix: &str,
    ext: &str,
    bytes: &[u8],
    keep_max: usize,
) -> Result<PathBuf> {
    std::fs::create_dir_all(dir)
        .with_context(|| format!("failed to create backups directory {}", dir.display()))?;

    let clean_prefix = prefix.trim().trim_end_matches('-');
    let clean_ext = ext.trim().trim_start_matches('.');
    if clean_prefix.is_empty() {
        bail!("backup prefix must not be empty");
    }
    if clean_ext.is_empty() {
        bail!("backup extension must not be empty");
    }

    let stamp = Utc::now().format("%Y%m%dT%H%M%S%3fZ").to_string();
    let mut candidate = dir.join(format!("{clean_prefix}-{stamp}.{clean_ext}"));
    let mut seq = 1u32;
    while candidate.exists() {
        candidate = dir.join(format!("{clean_prefix}-{stamp}-{seq:02}.{clean_ext}"));
        seq += 1;
    }

    atomic_write_private(&candidate, bytes)?;

    if keep_max > 0 {
        let prefix_tag = format!("{clean_prefix}-");
        let ext_tag = format!(".{clean_ext}");
        let matching: Vec<BackupEntry> = list_backups(dir)
            .into_iter()
            .filter(|e| e.filename.starts_with(&prefix_tag) && e.filename.ends_with(&ext_tag))
            .collect();

        for old in matching.into_iter().skip(keep_max) {
            let _ = std::fs::remove_file(&old.path);
        }
    }

    Ok(candidate)
}

fn system_time_to_rfc3339(st: SystemTime) -> String {
    match st.duration_since(UNIX_EPOCH) {
        Ok(dur) => DateTime::<Utc>::from_timestamp(dur.as_secs() as i64, dur.subsec_nanos())
            .map(|dt| dt.to_rfc3339())
            .unwrap_or_default(),
        Err(_) => String::new(),
    }
}

/// Lists regular backup files in `dir`, ordered newest first.
pub fn list_backups(dir: &Path) -> Vec<BackupEntry> {
    let Ok(rd) = std::fs::read_dir(dir) else {
        return Vec::new();
    };

    let mut items: Vec<(u128, BackupEntry)> = Vec::new();
    for entry in rd.flatten() {
        let path = entry.path();
        let Ok(meta) = entry.metadata() else {
            continue;
        };
        if !meta.is_file() {
            continue;
        }
        let Some(filename) = path.file_name().and_then(|n| n.to_str()).map(String::from) else {
            continue;
        };
        if filename.starts_with('.') || filename.ends_with(".tmp") {
            continue;
        }
        let modified = meta.modified().unwrap_or(UNIX_EPOCH);
        let mtime_nanos = modified
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0);
        let created_at = system_time_to_rfc3339(modified);
        items.push((
            mtime_nanos,
            BackupEntry {
                path,
                filename,
                created_at,
                size_bytes: meta.len(),
            },
        ));
    }

    // Sort newest first: compare filename timestamp ordering cleanly when mtimes tie,
    // and prefer newer mtime first (tie-breaking on filename descending).
    items.sort_by(|a, b| {
        b.0.cmp(&a.0)
            .then_with(|| b.1.filename.cmp(&a.1.filename))
    });

    items.into_iter().map(|(_, entry)| entry).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_dir(tag: &str) -> PathBuf {
        let p = std::env::temp_dir().join(format!(
            "shellax-sync-vault-{tag}-{}-{}",
            std::process::id(),
            uuid::Uuid::new_v4()
        ));
        std::fs::create_dir_all(&p).unwrap();
        p
    }

    #[test]
    fn bundle_roundtrip_hash_and_detection() {
        let mut payload = BundlePayload {
            config_toml: Some("[general]\nlanguage = \"en\"\n".to_string()),
            ..Default::default()
        };
        payload
            .queries
            .insert("saved/hello.sql".to_string(), "SELECT 1;".to_string());
        payload.extensions.push(ExtManifestEntry {
            id: "winops".to_string(),
            kind: "sidecar".to_string(),
            version: "1.0.0".to_string(),
            source: "online".to_string(),
            ext_source_pref: None,
        });

        let mut bundle = MigrationBundle::new("dev-1", payload);
        bundle.manifest.modules = vec!["hosts".into(), "queries".into()];

        let mut vp = VaultPayload::default();
        vp.secrets
            .insert("ssh-passphrase:~/.ssh/id_ed25519".into(), "key-pass".into());
        bundle.encrypt_vault(&vp, "master-passphrase").unwrap();
        assert!(bundle.manifest.has_vault);
        assert!(!bundle.manifest.has_private_keys);

        let pretty = bundle.to_pretty_json().unwrap();
        assert!(is_bundle_text(&pretty));
        assert!(!is_bundle_text("[general]\nlanguage = \"en\"\n"));
        assert!(!is_bundle_text("{\"not_a_bundle\": true}"));

        let parsed = MigrationBundle::from_json(&pretty).unwrap();
        assert_eq!(parsed, bundle);
        assert_eq!(parsed.content_hash(), bundle.content_hash());

        let decrypted = parsed.decrypt_vault("master-passphrase").unwrap().unwrap();
        assert_eq!(decrypted, vp);
    }

    #[test]
    fn bundle_rejects_bad_format_or_future_version() {
        let bundle = MigrationBundle::new("dev-1", BundlePayload::default());
        let mut bad_fmt = bundle.clone();
        bad_fmt.manifest.format = "other-app".into();
        assert!(MigrationBundle::from_json(&bad_fmt.to_pretty_json().unwrap()).is_err());

        let mut future_ver = bundle;
        future_ver.manifest.version = BUNDLE_VERSION + 1;
        assert!(MigrationBundle::from_json(&future_ver.to_pretty_json().unwrap()).is_err());
    }

    #[test]
    fn cross_os_home_path_normalization_and_expansion() {
        // Unix home normalization
        assert_eq!(
            normalize_home_path_with_home("/Users/alice/.ssh/id_ed25519", Some("/Users/alice")),
            "~/.ssh/id_ed25519"
        );
        // Must not partially match sibling username
        assert_eq!(
            normalize_home_path_with_home("/Users/alice2/.ssh/id_ed25519", Some("/Users/alice")),
            "/Users/alice2/.ssh/id_ed25519"
        );
        // Windows home normalization (case-insensitive drive/prefix + backslash conversion)
        assert_eq!(
            normalize_home_path_with_home(
                r"C:\Users\Alice\.ssh\id_ed25519",
                Some(r"c:\users\alice")
            ),
            "~/.ssh/id_ed25519"
        );
        // Already tilde-prefixed with Windows backslashes
        assert_eq!(
            normalize_home_path_with_home(r"~\.ssh\prod_key", Some(r"C:\Users\Alice")),
            "~/.ssh/prod_key"
        );

        // Expansion onto Unix target home
        let expanded =
            expand_portable_path_with_home("~/.ssh/id_ed25519", Some(Path::new("/home/bob")));
        assert_eq!(expanded, PathBuf::from("/home/bob/.ssh/id_ed25519"));
    }

    #[test]
    fn validate_safe_rel_path_rejects_traversal_and_absolute() {
        let bad_cases = [
            "",
            "../evil",
            "../evil.sql",
            "/etc/passwd",
            "\\Windows\\System32\\cmd.exe",
            "a/../b",
            "a\\..\\b",
            "C:\\evil",
            "C:/evil",
            "c:relative",
            "foo:ads",
            "a//b",
            "a/./b",
            ".",
            "..",
            "a/b/",
            "bad\0name",
        ];
        for bad in bad_cases {
            assert!(
                validate_safe_rel_path(bad).is_err(),
                "expected '{bad}' to be rejected"
            );
        }

        assert_eq!(
            validate_safe_rel_path("saved/foo.sql").unwrap(),
            PathBuf::from("saved").join("foo.sql")
        );
        assert_eq!(
            validate_safe_rel_path("id_ed25519").unwrap(),
            PathBuf::from("id_ed25519")
        );
        assert_eq!(
            validate_safe_rel_path("themes/my-dark.toml").unwrap(),
            PathBuf::from("themes").join("my-dark.toml")
        );
    }

    #[test]
    fn backup_write_list_and_prune() {
        let dir = temp_dir("backups");
        for i in 0..5 {
            let p = write_backup_file(
                &dir,
                "pre-import",
                "shellax-bundle",
                format!("backup-{i}").as_bytes(),
                3,
            )
            .unwrap();
            assert!(p.exists());
            // Tiny sleep so timestamps / filenames advance strictly.
            std::thread::sleep(std::time::Duration::from_millis(5));
        }

        let listed = list_backups(&dir);
        assert_eq!(listed.len(), 3);
        // Newest first
        assert_eq!(std::fs::read_to_string(&listed[0].path).unwrap(), "backup-4");
        assert_eq!(std::fs::read_to_string(&listed[1].path).unwrap(), "backup-3");
        assert_eq!(std::fs::read_to_string(&listed[2].path).unwrap(), "backup-2");

        let _ = std::fs::remove_dir_all(&dir);
    }
}
