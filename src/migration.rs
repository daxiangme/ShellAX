#![allow(dead_code)]
//! Unified migration bundle (`.shellax-bundle`), zero-server E2EE sync orchestration,
//! cross-platform extension manifest restore, and local auto-backup management.

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::fs;
use std::io::Write;
use std::path::{Component, Path, PathBuf};

use anyhow::{anyhow, bail, Context, Result};
use chrono::Utc;
use serde::{Deserialize, Serialize};

use ssh_term_proto::credentials::{self, CredentialTemplate};
use ssh_term_proto::ext::{self, ExtSource};
use ssh_term_proto::forward;
use ssh_term_proto::hosts;
use ssh_term_proto::platform;
use ssh_term_proto::secrets::SecretStore;
use ssh_term_proto::snippets;
use ssh_term_proto::ssh;
use ssh_term_proto::sync_vault::bundle::{
    self, BackupEntry, BundleManifest, BundlePayload, BundledKey, ExtManifestEntry,
    MigrationBundle, VaultPayload,
};
use ssh_term_proto::sync_vault::transport::{self, SyncBackendKind, SyncBackendParams};

use crate::config::{
    self, plan_import_with_options, sanitize_proxy_url, ConflictPolicy, ImportModuleSelection,
    ImportPlan, Settings,
};

/// `SecretStore` key holding the WebDAV sync password.
pub const SYNC_WEBDAV_PASSWORD_KEY: &str = "sync:webdav:password";
/// `SecretStore` key holding the remembered E2EE sync master passphrase.
pub const SYNC_PASSPHRASE_KEY: &str = "sync:master:passphrase";
/// `SecretStore` key holding the outbound proxy password stripped from `ssh.proxy`.
pub const PROXY_PASSWORD_KEY: &str = "proxy:password";

/// Maximum file size allowed for bundled SSH private key files (256 KiB).
const MAX_PRIVATE_KEY_BYTES: u64 = 256 * 1024;
/// Maximum file size allowed for bundled extra text files (queries, themes, agents: 4 MiB).
const MAX_EXTRA_FILE_BYTES: u64 = 4 * 1024 * 1024;
/// Maximum number of automatic pre-import backups retained.
const AUTO_BACKUP_KEEP_MAX: usize = 10;
/// Maximum number of manual backups retained.
const MANUAL_BACKUP_KEEP_MAX: usize = 20;

// ---------------------------------------------------------------------------
// Export types & collection
// ---------------------------------------------------------------------------

/// Options controlling what is included when creating a migration or sync bundle.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ExportOptions {
    pub include_secrets: bool,
    pub include_private_keys: bool,
    pub include_extensions: bool,
    /// Snippets, forwards, context_menu, queries, themes/schemes, agents.
    pub include_extras: bool,
    pub include_known_hosts: bool,
}

impl Default for ExportOptions {
    fn default() -> Self {
        Self {
            include_secrets: true,
            include_private_keys: false,
            include_extensions: true,
            include_extras: true,
            include_known_hosts: false,
        }
    }
}

/// Returns `settings.sync.device_id` when non-empty, otherwise generates a fresh UUID v4.
pub fn ensure_device_id(settings: &Settings) -> String {
    let existing = settings.sync.device_id.trim();
    if !existing.is_empty() {
        existing.to_string()
    } else {
        uuid::Uuid::new_v4().to_string()
    }
}

/// Internal filesystem/secret context enabling hermetic unit testing without touching user dirs.
struct MigrationEnv<'a> {
    config_dir: PathBuf,
    data_dir: PathBuf,
    backups_dir: PathBuf,
    home_dir: Option<PathBuf>,
    secrets: Option<&'a SecretStore>,
}

impl<'a> MigrationEnv<'a> {
    fn live() -> Self {
        Self {
            config_dir: platform::config_dir(),
            data_dir: ext::app_data_dir(),
            backups_dir: bundle::default_backups_dir(),
            home_dir: current_home_dir(),
            secrets: ssh::SECRETS.get(),
        }
    }

    fn home_str(&self) -> Option<String> {
        self.home_dir
            .as_ref()
            .map(|p| p.to_string_lossy().to_string())
    }
}

fn current_home_dir() -> Option<PathBuf> {
    std::env::var_os("HOME")
        .filter(|s| !s.is_empty())
        .map(PathBuf::from)
        .or_else(|| {
            #[cfg(windows)]
            {
                std::env::var_os("USERPROFILE")
                    .filter(|s| !s.is_empty())
                    .map(PathBuf::from)
            }
            #[cfg(not(windows))]
            {
                None
            }
        })
}

/// Collects a portable `.shellax-bundle` from the current machine's configuration, extras,
/// installed extensions, and (when requested & passphrase provided) encrypted secrets/keys.
pub fn collect_bundle(
    settings: &Settings,
    opts: &ExportOptions,
    passphrase: Option<&str>,
) -> Result<MigrationBundle> {
    let env = MigrationEnv::live();
    let installed_exts = if opts.include_extensions {
        ext::list_installed()
    } else {
        Vec::new()
    };
    collect_bundle_in(settings, opts, passphrase, &env, &installed_exts)
}

fn collect_bundle_in(
    settings: &Settings,
    opts: &ExportOptions,
    passphrase: Option<&str>,
    env: &MigrationEnv<'_>,
    installed_exts: &[ext::InstalledExt],
) -> Result<MigrationBundle> {
    let need_vault = opts.include_secrets || opts.include_private_keys;
    let valid_passphrase = passphrase.filter(|p| !p.trim().is_empty());
    if need_vault && valid_passphrase.is_none() {
        bail!("a non-empty passphrase is required to encrypt secrets or private keys in a bundle");
    }

    let home_str = env.home_str();
    let home_ref = home_str.as_deref();

    // 1. Portable sanitized config.toml with home paths normalized to `~/...`
    let mut portable = settings.sanitized_for_export();
    for h in &mut portable.hosts {
        if let Some(ref p) = h.identity_file {
            if !p.trim().is_empty() {
                h.identity_file = Some(bundle::normalize_home_path_with_home(p, home_ref));
            }
        }
        if let Some(ref p) = h.cert {
            if !p.trim().is_empty() {
                h.cert = Some(bundle::normalize_home_path_with_home(p, home_ref));
            }
        }
    }
    for k in &mut portable.credentials.extra_keys {
        if !k.trim().is_empty() {
            *k = bundle::normalize_home_path_with_home(k, home_ref);
        }
    }
    if !portable.ssh.known_hosts.trim().is_empty() {
        portable.ssh.known_hosts =
            bundle::normalize_home_path_with_home(&portable.ssh.known_hosts, home_ref);
    }
    if !portable.ssh.ssh_config.trim().is_empty() {
        portable.ssh.ssh_config =
            bundle::normalize_home_path_with_home(&portable.ssh.ssh_config, home_ref);
    }

    let config_toml = portable.export_text()?;
    let mut payload = BundlePayload {
        config_toml: Some(config_toml),
        ..Default::default()
    };
    let mut modules = vec!["config".to_string()];

    // 2. Reusable credential templates (`<config_dir>/credentials.toml`)
    let mut loaded_templates: Vec<CredentialTemplate> = Vec::new();
    let cred_path = env.config_dir.join("credentials.toml");
    if let Some(raw_cred) = read_optional_text(&cred_path)? {
        if !raw_cred.trim().is_empty() {
            loaded_templates = parse_credentials_toml(&raw_cred).unwrap_or_default();
            let normalized = normalize_credentials_toml_with_home(&raw_cred, home_ref)
                .unwrap_or(raw_cred);
            payload.credentials_toml = Some(normalized);
            modules.push("credentials".to_string());
        }
    }

    // 3. Optional extras (snippets, context_menu, forwards, queries, themes/schemes, agents)
    if opts.include_extras {
        if let Some(raw) = read_optional_text(&env.config_dir.join("snippets.toml"))? {
            if !raw.trim().is_empty() {
                payload.snippets_toml = Some(raw);
                modules.push("snippets".to_string());
            }
        }
        if let Some(raw) = read_optional_text(&env.config_dir.join("context_menu.toml"))? {
            if !raw.trim().is_empty() {
                payload.context_menu_toml = Some(raw);
                modules.push("context_menu".to_string());
            }
        }
        if let Some(raw) = read_optional_text(&env.data_dir.join("forwards.toml"))? {
            if !raw.trim().is_empty() {
                payload.forwards_toml = Some(raw);
                modules.push("forwards".to_string());
            }
        }

        // Saved SQL queries `<config_dir>/queries/**` -> `"queries/<rel>"`
        collect_dir_recursive(
            &env.config_dir.join("queries"),
            "queries",
            &mut payload.queries,
        );
        if let Some(raw) = read_optional_text(&env.config_dir.join("db_queries.json"))? {
            if !raw.trim().is_empty() {
                payload.queries.insert("db_queries.json".to_string(), raw);
            }
        }
        if !payload.queries.is_empty() {
            modules.push("queries".to_string());
        }

        // User themes & terminal color schemes
        collect_dir_flat(
            &env.config_dir.join("themes"),
            Some("themes"),
            None,
            &mut payload.themes,
        );
        collect_dir_flat(
            &env.config_dir.join("schemes"),
            Some("schemes"),
            None,
            &mut payload.themes,
        );
        if !payload.themes.is_empty() {
            modules.push("themes".to_string());
        }

        // Custom agent manifests (`<data_dir>/agents/*.toml` -> `"<name>"`)
        collect_dir_flat(
            &env.data_dir.join("agents"),
            None,
            Some("toml"),
            &mut payload.agents,
        );
        if !payload.agents.is_empty() {
            modules.push("agents".to_string());
        }
    }

    // 4. Optional known_hosts
    if opts.include_known_hosts {
        let kh_path = bundle::expand_portable_path_with_home(
            &settings.ssh.known_hosts,
            env.home_dir.as_deref(),
        );
        if let Some(raw) = read_optional_text(&kh_path)? {
            if !raw.trim().is_empty() {
                payload.known_hosts = Some(raw);
                modules.push("known_hosts".to_string());
            }
        }
    }

    // 5. Installed extensions manifest
    if opts.include_extensions {
        let ext_source_pref = Some(settings.general.ext_source.as_str().to_string());
        let mut by_id: BTreeMap<String, ExtManifestEntry> = BTreeMap::new();
        for item in installed_exts {
            let source = match item.source {
                ExtSource::Bundled => "bundled",
                ExtSource::User => "online",
                ExtSource::Legacy => "offline",
            };
            by_id.entry(item.id.clone()).or_insert_with(|| ExtManifestEntry {
                id: item.id.clone(),
                kind: item.kind.as_str().to_string(),
                version: item.version.clone(),
                source: source.to_string(),
                ext_source_pref: ext_source_pref.clone(),
            });
        }
        payload.extensions = by_id.into_values().collect();
        if !payload.extensions.is_empty() {
            modules.push("extensions".to_string());
        }
    }

    let device_id = ensure_device_id(settings);
    let mut bundle_out = MigrationBundle::new(device_id, payload);

    // 6. Encrypted vault (secrets + optional private keys)
    if need_vault {
        let pw = valid_passphrase.expect("checked non-empty passphrase above");
        let vault_payload = collect_vault_payload(settings, opts, &loaded_templates, env);
        let has_keys = !vault_payload.private_keys.is_empty();
        bundle_out.encrypt_vault(&vault_payload, pw)?;
        modules.push("vault".to_string());
        if has_keys {
            modules.push("private_keys".to_string());
        }
    }

    bundle_out.manifest.modules = modules;
    Ok(bundle_out)
}

fn collect_vault_payload(
    settings: &Settings,
    opts: &ExportOptions,
    templates: &[CredentialTemplate],
    env: &MigrationEnv<'_>,
) -> VaultPayload {
    let mut vault = VaultPayload::default();
    let home_str = env.home_str();
    let home_ref = home_str.as_deref();

    // Collect all referenced private key paths (used for both passphrases and private keys).
    let mut raw_key_paths: Vec<String> = Vec::new();
    for h in &settings.hosts {
        if let Some(ref k) = h.identity_file {
            if !k.trim().is_empty() {
                raw_key_paths.push(k.trim().to_string());
            }
        }
    }
    for tpl in templates {
        if let Some(ref k) = tpl.key_path {
            if !k.trim().is_empty() {
                raw_key_paths.push(k.trim().to_string());
            }
        }
    }
    for k in &settings.credentials.extra_keys {
        if !k.trim().is_empty() {
            raw_key_paths.push(k.trim().to_string());
        }
    }

    if opts.include_secrets {
        let all_hosts = settings.all_hosts();
        let known_hosts = settings.known_hosts_path();
        let ssh_opts = settings.ssh_opts();

        if let Some(store) = env.secrets {
            // Class 1: Host SSH/RDP/WinRM passwords
            for h in &settings.hosts {
                let tg = hosts::resolve(h, &known_hosts, &all_hosts, &ssh_opts);
                let key = tg.password_secret();
                if let Some((pw, _)) = store.get(&key) {
                    vault.secrets.insert(key, pw);
                }
            }

            // Class 2: Host / template / extra key passphrases (normalized + SHA-256 fingerprint)
            for raw_k in &raw_key_paths {
                let local_path =
                    bundle::expand_portable_path_with_home(raw_k, env.home_dir.as_deref());
                let store_key = ssh::passphrase_secret(&local_path);
                let found = store.get(&store_key).or_else(|| {
                    let tilde_path = hosts::expand_tilde(raw_k);
                    if tilde_path != local_path {
                        store.get(&ssh::passphrase_secret(&tilde_path))
                    } else {
                        None
                    }
                });
                if let Some((pp, _)) = found {
                    let norm = bundle::normalize_home_path_with_home(raw_k, home_ref);
                    vault
                        .secrets
                        .insert(format!("ssh-passphrase:{norm}"), pp.clone());
                    if let Ok(meta) = fs::metadata(&local_path) {
                        if meta.is_file() && meta.len() <= MAX_PRIVATE_KEY_BYTES {
                            if let Ok(bytes) = fs::read(&local_path) {
                                vault.passphrase_by_fp.insert(bundle::sha256_hex(&bytes), pp);
                            }
                        }
                    }
                }
            }

            // Class 3: Credential template secrets (`cred:<id>`)
            for tpl in templates {
                if tpl.id.trim().is_empty() {
                    continue;
                }
                let key = CredentialTemplate::secret_key_for(&tpl.id);
                if let Some((sec, _)) = store.get(&key) {
                    vault.secrets.insert(key, sec);
                }
            }

            // Class 4: Database passwords (`db:<id>:password`)
            for db in &settings.db {
                if db.id.trim().is_empty() {
                    continue;
                }
                let key = db.password_secret();
                if let Some((pw, _)) = store.get(&key) {
                    vault.secrets.insert(key, pw);
                }
            }

            // Class 5: Redis passwords (`redis:<id>:password`)
            for r in &settings.redis {
                if r.id.trim().is_empty() {
                    continue;
                }
                let key = r.password_secret();
                if let Some((pw, _)) = store.get(&key) {
                    vault.secrets.insert(key, pw);
                }
            }

            // Class 6: AI provider keys (`ai-provider:<id>`)
            for p in &settings.ai.providers {
                if p.id.trim().is_empty() {
                    continue;
                }
                let key = p.secret_name();
                if let Some((ak, _)) = store.get(&key) {
                    vault.secrets.insert(key, ak);
                }
            }
        }

        // Class 7: Outbound proxy password (inline from `ssh.proxy`, else existing `SecretStore` entry)
        if let Some(pw) = sanitize_proxy_url(&settings.ssh.proxy).1 {
            vault.secrets.insert(PROXY_PASSWORD_KEY.to_string(), pw);
        } else if let Some(store) = env.secrets {
            if let Some((pw, _)) = store.get(PROXY_PASSWORD_KEY) {
                vault.secrets.insert(PROXY_PASSWORD_KEY.to_string(), pw);
            }
        }
    }

    // Optional private key PEMs
    if opts.include_private_keys {
        let mut seen_paths: BTreeSet<PathBuf> = BTreeSet::new();
        let mut used_names: BTreeSet<String> = BTreeSet::new();
        for raw_k in &raw_key_paths {
            let local_path =
                bundle::expand_portable_path_with_home(raw_k, env.home_dir.as_deref());
            if !seen_paths.insert(local_path.clone()) {
                continue;
            }
            let Ok(meta) = fs::metadata(&local_path) else {
                continue;
            };
            if !meta.is_file() || meta.len() == 0 || meta.len() > MAX_PRIVATE_KEY_BYTES {
                continue;
            }
            let Ok(pem) = fs::read_to_string(&local_path) else {
                continue;
            };
            if pem.trim().is_empty() {
                continue;
            }
            let sha256_fp = bundle::sha256_hex(pem.as_bytes());
            let base_name = local_path
                .file_name()
                .and_then(|n| n.to_str())
                .map(str::trim)
                .filter(|n| !n.is_empty() && bundle::validate_safe_rel_path(n).is_ok())
                .map(String::from)
                .unwrap_or_else(|| format!("key-{}", &sha256_fp[..8]));

            let rel_name = if used_names.insert(base_name.clone()) {
                base_name
            } else {
                let unique = disambiguate_filename(&base_name, &sha256_fp[..8]);
                used_names.insert(unique.clone());
                unique
            };

            vault.private_keys.push(BundledKey {
                rel_name,
                pem,
                sha256_fp,
            });
        }
    }

    vault
}

// ---------------------------------------------------------------------------
// Credentials TOML normalization & policy-aware merge
// ---------------------------------------------------------------------------

#[derive(Debug, Default, Serialize, Deserialize)]
struct CredentialsTomlDoc {
    #[serde(default, alias = "templates")]
    credentials: Vec<CredentialTemplate>,
}

fn parse_credentials_toml(raw: &str) -> Result<Vec<CredentialTemplate>> {
    let doc: CredentialsTomlDoc =
        toml::from_str(raw).context("failed to parse credentials.toml")?;
    Ok(doc.credentials)
}

/// Normalizes `key_path` inside a `credentials.toml` document to portable `~/...` paths.
pub fn normalize_credentials_toml(raw: &str) -> Result<String> {
    let home = current_home_dir().map(|p| p.to_string_lossy().to_string());
    normalize_credentials_toml_with_home(raw, home.as_deref())
}

/// Testable core of [`normalize_credentials_toml`] with an explicit home directory string.
pub fn normalize_credentials_toml_with_home(raw: &str, home: Option<&str>) -> Result<String> {
    let mut templates = parse_credentials_toml(raw)?;
    for tpl in &mut templates {
        if let Some(ref kp) = tpl.key_path {
            if !kp.trim().is_empty() {
                tpl.key_path = Some(bundle::normalize_home_path_with_home(kp, home));
            }
        }
    }
    let body = toml::to_string_pretty(&CredentialsTomlDoc {
        credentials: templates,
    })
    .context("failed to serialize normalized credentials.toml")?;
    Ok(body)
}

/// Merges incoming `credentials.toml` templates into optional local `credentials.toml`
/// matching by `id` and applying `policy`.
pub fn merge_credentials_toml(
    local_raw: Option<&str>,
    incoming_raw: &str,
    policy: ConflictPolicy,
) -> Result<Vec<CredentialTemplate>> {
    let local = match local_raw {
        Some(raw) if !raw.trim().is_empty() => parse_credentials_toml(raw)?,
        _ => Vec::new(),
    };
    let incoming = parse_credentials_toml(incoming_raw)?;
    Ok(merge_credential_templates(&local, &incoming, policy))
}

fn merge_credential_templates(
    local: &[CredentialTemplate],
    incoming: &[CredentialTemplate],
    policy: ConflictPolicy,
) -> Vec<CredentialTemplate> {
    let mut out = Vec::new();
    let mut used = vec![false; local.len()];

    for inc in incoming {
        let inc_id = inc.id.trim();
        let match_idx = if !inc_id.is_empty() {
            local
                .iter()
                .enumerate()
                .position(|(idx, t)| !used[idx] && t.id.trim() == inc_id)
        } else {
            local
                .iter()
                .enumerate()
                .position(|(idx, t)| !used[idx] && t.name == inc.name)
        };

        if let Some(i) = match_idx {
            used[i] = true;
            match policy {
                ConflictPolicy::MergeKeepLocal => {
                    out.push(overlay_credential(&local[i], inc));
                }
                ConflictPolicy::OverwriteIncoming => {
                    out.push(inc.clone());
                }
                ConflictPolicy::SkipExisting => {
                    out.push(local[i].clone());
                }
            }
        } else {
            out.push(inc.clone());
        }
    }

    for (i, tpl) in local.iter().enumerate() {
        if !used[i] {
            out.push(tpl.clone());
        }
    }
    out
}

fn overlay_credential(
    local: &CredentialTemplate,
    incoming: &CredentialTemplate,
) -> CredentialTemplate {
    let pick_str = |loc: &str, inc: &str| {
        if !inc.trim().is_empty() {
            inc.to_string()
        } else {
            loc.to_string()
        }
    };
    let pick_opt = |loc: &Option<String>, inc: &Option<String>| {
        inc.as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(String::from)
            .or_else(|| loc.clone())
    };
    CredentialTemplate {
        id: pick_str(&local.id, &incoming.id),
        name: pick_str(&local.name, &incoming.name),
        username: pick_str(&local.username, &incoming.username),
        domain: pick_opt(&local.domain, &incoming.domain),
        kind: incoming.kind,
        key_path: pick_opt(&local.key_path, &incoming.key_path),
        note: pick_str(&local.note, &incoming.note),
    }
}

// ---------------------------------------------------------------------------
// Preview & Apply
// ---------------------------------------------------------------------------

/// High-level summary of a bundle prior to applying it.
pub struct BundlePreview {
    pub manifest: BundleManifest,
    pub is_legacy_toml: bool,
    pub vault_locked: bool,
    pub config_plan: Option<ImportPlan>,
    pub credentials_count: usize,
    pub snippets_present: bool,
    pub forwards_present: bool,
    pub context_menu_present: bool,
    pub queries_count: usize,
    pub themes_count: usize,
    pub agents_count: usize,
    pub secrets_count: usize,
    pub private_keys_count: usize,
    pub total_extensions: usize,
    pub missing_extensions: Vec<String>,
}

/// Complete validated import plan ready for [`apply_bundle`].
pub struct BundleImportPlan {
    pub preview: BundlePreview,
    pub bundle: MigrationBundle,
    pub decrypted_vault: Option<VaultPayload>,
    pub policy: ConflictPolicy,
    pub selection: ImportModuleSelection,
}

/// Summary returned after [`apply_bundle`] finishes restoring selected modules.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct BundleApplyReport {
    pub backup_path: Option<PathBuf>,
    pub hosts_added: usize,
    pub hosts_updated: usize,
    pub secrets_restored: usize,
    pub keys_restored: usize,
    pub missing_extensions: Vec<String>,
}

/// Parses an import file on disk, auto-detecting `.shellax-bundle` JSON vs legacy `.toml`.
///
/// Returns `(bundle, is_legacy_toml)`.
pub fn parse_import_file(path: &Path) -> Result<(MigrationBundle, bool)> {
    let raw = fs::read_to_string(path)
        .with_context(|| format!("failed to read import file '{}'", path.display()))?;
    parse_import_text(&raw)
}

fn parse_import_text(raw: &str) -> Result<(MigrationBundle, bool)> {
    if bundle::is_bundle_text(raw) {
        let parsed = MigrationBundle::from_json(raw)?;
        return Ok((parsed, false));
    }
    // Validate legacy TOML before wrapping it into a minimal bundle.
    Settings::parse(raw).context("failed to parse legacy TOML settings file")?;
    let payload = BundlePayload {
        config_toml: Some(raw.to_string()),
        ..Default::default()
    };
    let mut wrapped = MigrationBundle::new("legacy-toml", payload);
    wrapped.manifest.modules = vec!["config".to_string()];
    Ok((wrapped, true))
}

/// Computes a dry-run preview and import plan for `bundle` against `current` settings.
pub fn preview_bundle(
    current: &Settings,
    bundle: MigrationBundle,
    is_legacy_toml: bool,
    passphrase: Option<&str>,
    policy: ConflictPolicy,
    sel: ImportModuleSelection,
) -> Result<BundleImportPlan> {
    let installed_ids: HashSet<String> = ext::list_installed().into_iter().map(|e| e.id).collect();
    preview_bundle_with_installed(
        current,
        bundle,
        is_legacy_toml,
        passphrase,
        policy,
        sel,
        &installed_ids,
    )
}

fn preview_bundle_with_installed(
    current: &Settings,
    bundle: MigrationBundle,
    is_legacy_toml: bool,
    passphrase: Option<&str>,
    policy: ConflictPolicy,
    sel: ImportModuleSelection,
    installed_ids: &HashSet<String>,
) -> Result<BundleImportPlan> {
    let config_plan = match &bundle.payload.config_toml {
        Some(cfg_toml) if !cfg_toml.trim().is_empty() => {
            let incoming =
                Settings::parse(cfg_toml).context("failed to parse config.toml inside bundle")?;
            Some(plan_import_with_options(current, &incoming, policy, &sel))
        }
        _ => None,
    };

    let (vault_locked, decrypted_vault) = if bundle.vault.is_some() {
        match passphrase.filter(|p| !p.trim().is_empty()) {
            Some(pw) => {
                let vp = bundle.decrypt_vault(pw)?;
                (false, vp)
            }
            None => (true, None),
        }
    } else {
        (false, None)
    };

    let credentials_count = bundle
        .payload
        .credentials_toml
        .as_deref()
        .filter(|s| !s.trim().is_empty())
        .and_then(|s| parse_credentials_toml(s).ok())
        .map(|v| v.len())
        .unwrap_or(0);

    let snippets_present = bundle
        .payload
        .snippets_toml
        .as_deref()
        .is_some_and(|s| !s.trim().is_empty());
    let forwards_present = bundle
        .payload
        .forwards_toml
        .as_deref()
        .is_some_and(|s| !s.trim().is_empty());
    let context_menu_present = bundle
        .payload
        .context_menu_toml
        .as_deref()
        .is_some_and(|s| !s.trim().is_empty());

    let secrets_count = decrypted_vault.as_ref().map(|v| v.secrets.len()).unwrap_or(0);
    let private_keys_count = decrypted_vault
        .as_ref()
        .map(|v| v.private_keys.len())
        .unwrap_or(0);

    let total_extensions = bundle.payload.extensions.len();
    let mut missing_extensions = Vec::new();
    let mut seen_missing = HashSet::new();
    for entry in &bundle.payload.extensions {
        let id = entry.id.trim();
        if !id.is_empty() && !installed_ids.contains(id) && seen_missing.insert(id.to_string()) {
            missing_extensions.push(id.to_string());
        }
    }

    let preview = BundlePreview {
        manifest: bundle.manifest.clone(),
        is_legacy_toml,
        vault_locked,
        config_plan,
        credentials_count,
        snippets_present,
        forwards_present,
        context_menu_present,
        queries_count: bundle.payload.queries.len(),
        themes_count: bundle.payload.themes.len(),
        agents_count: bundle.payload.agents.len(),
        secrets_count,
        private_keys_count,
        total_extensions,
        missing_extensions,
    };

    Ok(BundleImportPlan {
        preview,
        bundle,
        decrypted_vault,
        policy,
        selection: sel,
    })
}

/// Applies a prepared [`BundleImportPlan`] to the local machine:
/// 1. Writes an automatic pre-import backup (retaining latest 10).
/// 2. Restores selected private keys (handling collisions without clobbering, `0o600` on Unix).
/// 3. Applies merged `Settings` via `config::update` (re-attaching restored proxy password when applicable).
/// 4. Restores selected modules (`credentials.toml`, snippets, forwards, context_menu, queries, themes, agents, known_hosts).
/// 5. Restores decrypted secrets into `SecretStore` (re-expanding normalized `ssh-passphrase:~/...` keys).
pub fn apply_bundle(plan: BundleImportPlan) -> Result<BundleApplyReport> {
    let env = MigrationEnv::live();
    let current = (*config::get()).clone();
    let mut committed_settings: Option<Settings> = None;

    let report = apply_bundle_in(plan, &current, &env, |next| {
        committed_settings = Some(next.clone());
        if let Some(err) = config::update(|s| *s = next) {
            bail!("{err}");
        }
        Ok(())
    })?;

    Ok(report)
}

fn apply_bundle_in<F>(
    plan: BundleImportPlan,
    current_settings: &Settings,
    env: &MigrationEnv<'_>,
    mut save_settings: F,
) -> Result<BundleApplyReport>
where
    F: FnMut(Settings) -> Result<()>,
{
    let BundleImportPlan {
        preview,
        bundle,
        decrypted_vault,
        policy,
        selection,
    } = plan;

    // Step 1: Automatic pre-import backup (config + extras, no secrets so no passphrase needed).
    let backup_opts = ExportOptions {
        include_secrets: false,
        include_private_keys: false,
        include_extensions: true,
        include_extras: true,
        include_known_hosts: false,
    };
    let backup_path = collect_bundle_in(current_settings, &backup_opts, None, env, &[])
        .and_then(|b| b.to_pretty_json())
        .and_then(|pretty| {
            bundle::write_backup_file(
                &env.backups_dir,
                "auto-pre-import",
                "shellax-bundle",
                pretty.as_bytes(),
                AUTO_BACKUP_KEEP_MAX,
            )
        })
        .ok();

    let home_str = env.home_str();
    let home_ref = home_str.as_deref();

    // Restore private keys before writing config/credentials/secrets so collision renames
    // can update host identity_file, credential key_path, and passphrase secret keys.
    let mut key_renames: HashMap<String, String> = HashMap::new();
    let mut restored_by_fp: HashMap<String, PathBuf> = HashMap::new();
    let mut keys_restored = 0usize;

    if selection.private_keys {
        if let Some(ref vault) = decrypted_vault {
            if !vault.private_keys.is_empty() {
                let ssh_dir = env
                    .home_dir
                    .clone()
                    .unwrap_or_else(|| env.config_dir.clone())
                    .join(".ssh");
                ensure_dir_private(&ssh_dir)?;

                for bk in &vault.private_keys {
                    let safe_rel = bundle::validate_safe_rel_path(&bk.rel_name)
                        .with_context(|| format!("unsafe private key path '{}'", bk.rel_name))?;
                    let orig_target = ssh_dir.join(&safe_rel);
                    let orig_norm = format!("~/.ssh/{}", path_to_unix(&safe_rel));

                    if orig_target.exists() {
                        let existing_bytes = fs::read(&orig_target).unwrap_or_default();
                        let same = existing_bytes == bk.pem.as_bytes()
                            || (!bk.sha256_fp.is_empty()
                                && bundle::sha256_hex(&existing_bytes) == bk.sha256_fp);
                        if same {
                            if !bk.sha256_fp.is_empty() {
                                restored_by_fp.insert(bk.sha256_fp.clone(), orig_target);
                            }
                            continue;
                        }
                        // Collision with different content: write to `<stem>-imported.<ext>`
                        let alt_rel = find_non_colliding_rel(&ssh_dir, &safe_rel);
                        let alt_target = ssh_dir.join(&alt_rel);
                        atomic_write_file(&alt_target, bk.pem.as_bytes(), true)?;
                        let alt_norm = format!("~/.ssh/{}", path_to_unix(&alt_rel));
                        key_renames.insert(orig_norm, alt_norm);
                        if !bk.sha256_fp.is_empty() {
                            restored_by_fp.insert(bk.sha256_fp.clone(), alt_target);
                        }
                        keys_restored += 1;
                    } else {
                        atomic_write_file(&orig_target, bk.pem.as_bytes(), true)?;
                        if !bk.sha256_fp.is_empty() {
                            restored_by_fp.insert(bk.sha256_fp.clone(), orig_target);
                        }
                        keys_restored += 1;
                    }
                }
            }
        }
    }

    // Step 2: Apply merged `Settings` (with key_rename updates & proxy password re-attachment)
    let mut hosts_added = 0usize;
    let mut hosts_updated = 0usize;
    let mut final_hosts_for_fp = current_settings.hosts.clone();

    if let Some(cfg_plan) = preview.config_plan {
        hosts_added = cfg_plan.added_hosts;
        hosts_updated = cfg_plan.updated_hosts;
        let mut next = cfg_plan.next;

        // Update any renamed private key paths on hosts.
        if !key_renames.is_empty() {
            for h in &mut next.hosts {
                if let Some(ref kp) = h.identity_file {
                    let norm = bundle::normalize_home_path_with_home(kp, home_ref);
                    if let Some(renamed) = key_renames.get(&norm) {
                        h.identity_file = Some(renamed.clone());
                    }
                }
            }
        }

        // Re-attach proxy password from decrypted vault if `ssh.proxy` carries a user without
        // a password (e.g. restored from sanitized bundle on a new machine).
        if selection.preferences && selection.secrets {
            if let Some(proxy_pw) = decrypted_vault
                .as_ref()
                .and_then(|v| v.secrets.get(PROXY_PASSWORD_KEY))
                .filter(|pw| !pw.is_empty())
            {
                if !next.ssh.proxy.trim().is_empty()
                    && sanitize_proxy_url(&next.ssh.proxy).1.is_none()
                {
                    if let Some(reattached) = reattach_proxy_password(&next.ssh.proxy, proxy_pw) {
                        next.ssh.proxy = reattached;
                    }
                }
            }
        }

        final_hosts_for_fp = next.hosts.clone();
        save_settings(next)?;
    }

    // Step 3: Restore selected modules
    let mut restored_templates: Vec<CredentialTemplate> = Vec::new();
    if selection.credentials {
        if let Some(ref inc_cred) = bundle.payload.credentials_toml {
            if !inc_cred.trim().is_empty() {
                let cred_path = env.config_dir.join("credentials.toml");
                let local_raw = read_optional_text(&cred_path)?;
                let mut merged = merge_credentials_toml(local_raw.as_deref(), inc_cred, policy)?;
                for tpl in &mut merged {
                    if let Some(ref kp) = tpl.key_path {
                        let norm = bundle::normalize_home_path_with_home(kp, home_ref);
                        let effective = key_renames
                            .get(&norm)
                            .map(String::as_str)
                            .unwrap_or(kp.as_str());
                        if effective == "~"
                            || effective.starts_with("~/")
                            || effective.starts_with("~\\")
                        {
                            let expanded = bundle::expand_portable_path_with_home(
                                effective,
                                env.home_dir.as_deref(),
                            );
                            tpl.key_path = Some(expanded.to_string_lossy().to_string());
                        } else if key_renames.contains_key(&norm) {
                            tpl.key_path = Some(effective.to_string());
                        }
                    }
                }
                credentials::save_templates_to(&cred_path, &merged)
                    .map_err(|e| anyhow!("failed to save credentials.toml: {e}"))?;
                config::bump_credentials_generation();
                restored_templates = merged;
            }
        }
    }

    if selection.snippets {
        if let Some(ref inc_snip) = bundle.payload.snippets_toml {
            if !inc_snip.trim().is_empty() {
                restore_snippets(&env.config_dir.join("snippets.toml"), inc_snip, policy)?;
            }
        }
    }

    if selection.forwards {
        if let Some(ref inc_fwd) = bundle.payload.forwards_toml {
            if !inc_fwd.trim().is_empty() {
                restore_forwards(&env.data_dir.join("forwards.toml"), inc_fwd, policy)?;
            }
        }
    }

    if selection.preferences {
        if let Some(ref inc_ctx) = bundle.payload.context_menu_toml {
            if !inc_ctx.trim().is_empty() {
                let dest = env.config_dir.join("context_menu.toml");
                if !(policy == ConflictPolicy::SkipExisting && dest.exists()) {
                    atomic_write_file(&dest, inc_ctx.as_bytes(), false)?;
                }
            }
        }
        for (rel_str, content) in &bundle.payload.agents {
            let safe_rel = bundle::validate_safe_rel_path(rel_str)
                .with_context(|| format!("unsafe agent manifest path '{rel_str}'"))?;
            let dest = env.data_dir.join("agents").join(safe_rel);
            if policy == ConflictPolicy::SkipExisting && dest.exists() {
                continue;
            }
            atomic_write_file(&dest, content.as_bytes(), false)?;
        }
    }

    if selection.queries {
        for (rel_str, content) in &bundle.payload.queries {
            let safe_rel = bundle::validate_safe_rel_path(rel_str)
                .with_context(|| format!("unsafe query path '{rel_str}'"))?;
            // Defense-in-depth: allow only `queries/**` or `db_queries.json`.
            let allowed = rel_str == "db_queries.json"
                || safe_rel
                    .components()
                    .next()
                    .is_some_and(|c| c == Component::Normal("queries".as_ref()));
            if !allowed {
                bail!("unexpected query target path outside queries/: '{rel_str}'");
            }
            let dest = env.config_dir.join(safe_rel);
            if policy == ConflictPolicy::SkipExisting && dest.exists() {
                continue;
            }
            atomic_write_file(&dest, content.as_bytes(), false)?;
        }
    }

    if selection.themes {
        for (rel_str, content) in &bundle.payload.themes {
            let safe_rel = bundle::validate_safe_rel_path(rel_str)
                .with_context(|| format!("unsafe theme path '{rel_str}'"))?;
            let allowed = safe_rel.components().next().is_some_and(|c| {
                c == Component::Normal("themes".as_ref())
                    || c == Component::Normal("schemes".as_ref())
            });
            if !allowed {
                bail!("unexpected theme target path outside themes/ or schemes/: '{rel_str}'");
            }
            let dest = env.config_dir.join(safe_rel);
            if policy == ConflictPolicy::SkipExisting && dest.exists() {
                continue;
            }
            atomic_write_file(&dest, content.as_bytes(), false)?;
        }
    }

    if selection.hosts {
        if let Some(ref inc_kh) = bundle.payload.known_hosts {
            if !inc_kh.trim().is_empty() {
                let kh_path = bundle::expand_portable_path_with_home(
                    &current_settings.ssh.known_hosts,
                    env.home_dir.as_deref(),
                );
                merge_known_hosts(&kh_path, inc_kh)?;
            }
        }
    }

    // Step 4: Restore secrets into `SecretStore`
    let mut secrets_restored = 0usize;
    if selection.secrets {
        if let (Some(vault), Some(store)) = (&decrypted_vault, env.secrets) {
            let mut restored_keys_set: HashSet<String> = HashSet::new();

            for (k, v) in &vault.secrets {
                let target_key = if let Some(norm_path) = k.strip_prefix("ssh-passphrase:") {
                    let effective = key_renames
                        .get(norm_path)
                        .map(String::as_str)
                        .unwrap_or(norm_path);
                    let expanded = bundle::expand_portable_path_with_home(
                        effective,
                        env.home_dir.as_deref(),
                    );
                    ssh::passphrase_secret(&expanded)
                } else {
                    k.clone()
                };

                if policy == ConflictPolicy::SkipExisting && store.get(&target_key).is_some() {
                    continue;
                }
                if store.set(&target_key, v).is_ok() {
                    restored_keys_set.insert(target_key);
                    secrets_restored += 1;
                }
            }

            // Cross-OS passphrase matching by SHA-256 fingerprint for restored or existing local keys.
            if !vault.passphrase_by_fp.is_empty() {
                for (fp, path) in &restored_by_fp {
                    if let Some(pp) = vault.passphrase_by_fp.get(fp) {
                        let target_key = ssh::passphrase_secret(path);
                        if !restored_keys_set.contains(&target_key)
                            && !(policy == ConflictPolicy::SkipExisting
                                && store.get(&target_key).is_some())
                            && store.set(&target_key, pp).is_ok()
                        {
                            restored_keys_set.insert(target_key);
                            secrets_restored += 1;
                        }
                    }
                }
                // Also match any existing local key files referenced by hosts/credentials.
                let mut candidate_paths: Vec<PathBuf> = Vec::new();
                for h in &final_hosts_for_fp {
                    if let Some(ref kp) = h.identity_file {
                        if !kp.trim().is_empty() {
                            candidate_paths.push(bundle::expand_portable_path_with_home(
                                kp,
                                env.home_dir.as_deref(),
                            ));
                        }
                    }
                }
                for tpl in &restored_templates {
                    if let Some(ref kp) = tpl.key_path {
                        if !kp.trim().is_empty() {
                            candidate_paths.push(bundle::expand_portable_path_with_home(
                                kp,
                                env.home_dir.as_deref(),
                            ));
                        }
                    }
                }
                for path in candidate_paths {
                    let Ok(meta) = fs::metadata(&path) else {
                        continue;
                    };
                    if !meta.is_file() || meta.len() > MAX_PRIVATE_KEY_BYTES {
                        continue;
                    }
                    let Ok(bytes) = fs::read(&path) else {
                        continue;
                    };
                    let fp = bundle::sha256_hex(&bytes);
                    if let Some(pp) = vault.passphrase_by_fp.get(&fp) {
                        let target_key = ssh::passphrase_secret(&path);
                        if !restored_keys_set.contains(&target_key)
                            && !(policy == ConflictPolicy::SkipExisting
                                && store.get(&target_key).is_some())
                            && store.set(&target_key, pp).is_ok()
                        {
                            restored_keys_set.insert(target_key);
                            secrets_restored += 1;
                        }
                    }
                }
            }
        }
    }

    let missing_extensions = if selection.extensions {
        preview.missing_extensions
    } else {
        Vec::new()
    };

    Ok(BundleApplyReport {
        backup_path,
        hosts_added,
        hosts_updated,
        secrets_restored,
        keys_restored,
        missing_extensions,
    })
}

// ---------------------------------------------------------------------------
// E2EE Sync Orchestration
// ---------------------------------------------------------------------------

/// Result summary returned by [`sync_now`].
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct SyncNowReport {
    pub pulled: bool,
    pub pushed: bool,
    pub missing_extensions: Vec<String>,
    pub hosts_added: usize,
    pub hosts_updated: usize,
    pub secrets_restored: usize,
}

/// Constructs runtime [`SyncBackendParams`] from `Settings` and `SecretStore`.
pub fn sync_params_from_settings(s: &Settings) -> SyncBackendParams {
    sync_params_from_settings_in(s, &ext::app_data_dir(), ssh::SECRETS.get())
}

fn sync_params_from_settings_in(
    s: &Settings,
    data_dir: &Path,
    secrets: Option<&SecretStore>,
) -> SyncBackendParams {
    let webdav_password = secrets
        .and_then(|st| st.get(SYNC_WEBDAV_PASSWORD_KEY))
        .map(|(pw, _)| pw)
        .unwrap_or_default();
    let git_branch = if s.sync.git_branch.trim().is_empty() {
        "main".to_string()
    } else {
        s.sync.git_branch.trim().to_string()
    };
    SyncBackendParams {
        kind: SyncBackendKind::from_str(&s.sync.kind),
        local_dir: s.sync.local_dir.clone(),
        webdav_url: s.sync.webdav_url.clone(),
        webdav_user: s.sync.webdav_user.clone(),
        webdav_password,
        git_repo_url: s.sync.git_repo_url.clone(),
        git_branch,
        git_work_dir: data_dir.join("sync-git-repo"),
    }
}

/// Tests connectivity and readiness of the configured sync backend.
pub fn test_sync_connection(s: &Settings) -> Result<String> {
    let params = sync_params_from_settings(s);
    transport::test_connection(&params)
}

fn resolve_sync_passphrase(explicit: Option<&str>, secrets: Option<&SecretStore>) -> Option<String> {
    if let Some(pw) = explicit.filter(|p| !p.trim().is_empty()) {
        return Some(pw.to_string());
    }
    secrets
        .and_then(|st| st.get(SYNC_PASSPHRASE_KEY))
        .map(|(pw, _)| pw)
        .filter(|p| !p.trim().is_empty())
}

fn sync_export_options(s: &Settings) -> ExportOptions {
    ExportOptions {
        include_secrets: s.sync.include_secrets,
        include_private_keys: s.sync.include_private_keys,
        include_extensions: true,
        include_extras: true,
        include_known_hosts: false,
    }
}

/// Collects a sync bundle according to `s.sync`, pushes it to the configured backend, and
/// updates `sync.last_sync_at`, `sync.last_sync_hash`, and `sync.device_id`.
pub fn sync_push(s: &Settings, passphrase: Option<&str>) -> Result<String> {
    let env = MigrationEnv::live();
    let installed = ext::list_installed();
    let device_id = ensure_device_id(s);
    let eff_pass = resolve_sync_passphrase(passphrase, env.secrets);
    let opts = sync_export_options(s);

    let mut bundle = collect_bundle_in(s, &opts, eff_pass.as_deref(), &env, &installed)?;
    bundle.manifest.device_id = device_id.clone();

    let params = sync_params_from_settings_in(s, &env.data_dir, env.secrets);
    let hash = transport::push_bundle(&params, &bundle)?;

    let now = Utc::now().to_rfc3339();
    let _ = config::update(|cfg| {
        cfg.sync.device_id = device_id.clone();
        cfg.sync.last_sync_at = now.clone();
        cfg.sync.last_sync_hash = hash.clone();
    });
    Ok(hash)
}

/// Pulls the remote sync bundle (if any) and builds a dry-run [`BundleImportPlan`].
pub fn sync_pull_preview(
    s: &Settings,
    passphrase: Option<&str>,
    policy: ConflictPolicy,
) -> Result<Option<BundleImportPlan>> {
    let env = MigrationEnv::live();
    let installed_ids: HashSet<String> = ext::list_installed().into_iter().map(|e| e.id).collect();
    let params = sync_params_from_settings_in(s, &env.data_dir, env.secrets);
    let Some((remote_bundle, _hash)) = transport::pull_bundle(&params)? else {
        return Ok(None);
    };
    let eff_pass = resolve_sync_passphrase(passphrase, env.secrets);
    let plan = preview_bundle_with_installed(
        s,
        remote_bundle,
        false,
        eff_pass.as_deref(),
        policy,
        ImportModuleSelection::all(),
        &installed_ids,
    )?;
    Ok(Some(plan))
}

/// Runs a full bidirectional E2EE sync cycle:
/// 1. Pulls remote bundle if present; if its hash differs from `last_sync_hash`, merges &
///    applies it locally (creating an automatic pre-import backup first).
/// 2. Re-collects local state and pushes back if remote was empty or local state differs
///    from remote.
/// 3. Persists updated `device_id`, `last_sync_at`, and `last_sync_hash`.
pub fn sync_now(
    s: &Settings,
    passphrase: Option<&str>,
    policy: ConflictPolicy,
) -> Result<SyncNowReport> {
    let env = MigrationEnv::live();
    let installed = ext::list_installed();
    let mut working = s.clone();
    sync_now_in(
        &mut working,
        passphrase,
        policy,
        &env,
        &installed,
        |next| {
            if let Some(err) = config::update(|cfg| *cfg = next) {
                bail!("{err}");
            }
            Ok(())
        },
        |device_id, ts, hash| {
            let _ = config::update(|cfg| {
                cfg.sync.device_id = device_id.to_string();
                cfg.sync.last_sync_at = ts.to_string();
                cfg.sync.last_sync_hash = hash.to_string();
            });
        },
    )
}

fn sync_now_in<FSave, FMeta>(
    settings: &mut Settings,
    passphrase: Option<&str>,
    policy: ConflictPolicy,
    env: &MigrationEnv<'_>,
    installed_exts: &[ext::InstalledExt],
    mut save_settings: FSave,
    mut update_sync_meta: FMeta,
) -> Result<SyncNowReport>
where
    FSave: FnMut(Settings) -> Result<()>,
    FMeta: FnMut(&str, &str, &str),
{
    let params = sync_params_from_settings_in(settings, &env.data_dir, env.secrets);
    let eff_pass = resolve_sync_passphrase(passphrase, env.secrets);
    let device_id = ensure_device_id(settings);
    let installed_ids: HashSet<String> = installed_exts.iter().map(|e| e.id.clone()).collect();

    let remote = transport::pull_bundle(&params)?;
    let mut report = SyncNowReport::default();

    let mut remote_payload_ref: Option<BundlePayload> = None;
    let mut remote_vault_ref: Option<Option<VaultPayload>> = None;
    let mut remote_hash_ref: Option<String> = None;

    if let Some((remote_bundle, remote_hash)) = remote {
        remote_hash_ref = Some(remote_hash.clone());
        remote_payload_ref = Some(remote_bundle.payload.clone());

        if remote_hash != settings.sync.last_sync_hash {
            let plan = preview_bundle_with_installed(
                settings,
                remote_bundle,
                false,
                eff_pass.as_deref(),
                policy,
                ImportModuleSelection::all(),
                &installed_ids,
            )?;
            if plan.preview.vault_locked {
                bail!("remote sync bundle contains an encrypted vault; a sync passphrase is required");
            }
            remote_vault_ref = Some(plan.decrypted_vault.clone());

            let mut applied_settings: Option<Settings> = None;
            let apply_res = apply_bundle_in(plan, settings, env, |next| {
                applied_settings = Some(next.clone());
                save_settings(next)
            })?;
            if let Some(next) = applied_settings {
                *settings = next;
            }
            report.pulled = true;
            report.hosts_added = apply_res.hosts_added;
            report.hosts_updated = apply_res.hosts_updated;
            report.secrets_restored = apply_res.secrets_restored;
            report.missing_extensions = apply_res.missing_extensions;
        } else {
            // Remote hash matches last sync; decrypt remote vault (if any) only to check local drift.
            let decoded = if remote_bundle.vault.is_some() {
                eff_pass
                    .as_deref()
                    .and_then(|pw| remote_bundle.decrypt_vault(pw).ok().flatten())
            } else {
                None
            };
            remote_vault_ref = Some(decoded);
        }
    }

    // Re-collect current local state after any pull/apply.
    let opts = sync_export_options(settings);
    let mut local_bundle =
        collect_bundle_in(settings, &opts, eff_pass.as_deref(), env, installed_exts)?;
    local_bundle.manifest.device_id = device_id.clone();

    // Preserve remote-only extensions in the union manifest so a fresh machine that has not
    // yet installed missing extensions does not wipe the remote extension list on push.
    if let Some(ref rem_payload) = remote_payload_ref {
        if !rem_payload.extensions.is_empty() {
            let mut merged_exts: BTreeMap<String, ExtManifestEntry> = BTreeMap::new();
            for entry in &rem_payload.extensions {
                let id = entry.id.trim();
                if !id.is_empty() {
                    merged_exts.insert(id.to_string(), entry.clone());
                }
            }
            for entry in &local_bundle.payload.extensions {
                let id = entry.id.trim();
                if !id.is_empty() {
                    merged_exts.insert(id.to_string(), entry.clone());
                }
            }
            local_bundle.payload.extensions = merged_exts.into_values().collect();
            local_bundle.manifest.ext_count = local_bundle.payload.extensions.len();
            if !local_bundle.payload.extensions.is_empty()
                && !local_bundle
                    .manifest
                    .modules
                    .iter()
                    .any(|m| m == "extensions")
            {
                local_bundle.manifest.modules.push("extensions".to_string());
            }
        }
    }

    let local_vault = if local_bundle.vault.is_some() {
        eff_pass
            .as_deref()
            .and_then(|pw| local_bundle.decrypt_vault(pw).ok().flatten())
    } else {
        None
    };

    let should_push = match (&remote_payload_ref, &remote_vault_ref) {
        (None, _) => true,
        (Some(rem_payload), Some(rem_vault)) => {
            *rem_payload != local_bundle.payload || *rem_vault != local_vault
        }
        (Some(rem_payload), None) => *rem_payload != local_bundle.payload,
    };

    let final_hash = if should_push {
        let h = transport::push_bundle(&params, &local_bundle)?;
        report.pushed = true;
        h
    } else {
        remote_hash_ref.unwrap_or_else(|| local_bundle.content_hash())
    };

    let now = Utc::now().to_rfc3339();
    settings.sync.device_id = device_id.clone();
    settings.sync.last_sync_at = now.clone();
    settings.sync.last_sync_hash = final_hash.clone();
    update_sync_meta(&device_id, &now, &final_hash);

    Ok(report)
}

// ---------------------------------------------------------------------------
// Auto-Backup Convenience Helpers
// ---------------------------------------------------------------------------

/// Creates a timestamped manual backup `.shellax-bundle` in `<data_dir>/backups/`.
/// When a non-empty `passphrase` is provided, secrets are included and encrypted.
pub fn create_manual_backup(s: &Settings, passphrase: Option<&str>) -> Result<PathBuf> {
    let has_pass = passphrase.is_some_and(|p| !p.trim().is_empty());
    let opts = ExportOptions {
        include_secrets: has_pass,
        include_private_keys: false,
        include_extensions: true,
        include_extras: true,
        include_known_hosts: false,
    };
    let bundle = collect_bundle(s, &opts, passphrase)?;
    let pretty = bundle.to_pretty_json()?;
    bundle::write_backup_file(
        &bundle::default_backups_dir(),
        "manual-backup",
        "shellax-bundle",
        pretty.as_bytes(),
        MANUAL_BACKUP_KEEP_MAX,
    )
}

/// Lists local backup files in `<data_dir>/backups/`, ordered newest first.
pub fn list_local_backups() -> Vec<BackupEntry> {
    bundle::list_backups(&bundle::default_backups_dir())
}

// ---------------------------------------------------------------------------
// Internal helpers
// ---------------------------------------------------------------------------

fn read_optional_text(path: &Path) -> Result<Option<String>> {
    match fs::read_to_string(path) {
        Ok(s) => Ok(Some(s)),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(e).with_context(|| format!("failed to read '{}'", path.display())),
    }
}

fn collect_dir_flat(
    dir: &Path,
    key_prefix: Option<&str>,
    ext_filter: Option<&str>,
    out: &mut BTreeMap<String, String>,
) {
    let Ok(rd) = fs::read_dir(dir) else {
        return;
    };
    for entry in rd.flatten() {
        let path = entry.path();
        let Ok(meta) = entry.metadata() else {
            continue;
        };
        if !meta.is_file() || meta.len() > MAX_EXTRA_FILE_BYTES {
            continue;
        }
        let Some(name) = path.file_name().and_then(|n| n.to_str()) else {
            continue;
        };
        if name.starts_with('.') || name.ends_with(".tmp") {
            continue;
        }
        if let Some(ext) = ext_filter {
            let matches_ext = path
                .extension()
                .and_then(|e| e.to_str())
                .is_some_and(|e| e.eq_ignore_ascii_case(ext));
            if !matches_ext {
                continue;
            }
        }
        let Ok(text) = fs::read_to_string(&path) else {
            continue;
        };
        let key = match key_prefix {
            Some(prefix) => format!("{prefix}/{name}"),
            None => name.to_string(),
        };
        if bundle::validate_safe_rel_path(&key).is_ok() {
            out.insert(key, text);
        }
    }
}

fn collect_dir_recursive(root: &Path, prefix: &str, out: &mut BTreeMap<String, String>) {
    fn walk(base: &Path, dir: &Path, prefix: &str, out: &mut BTreeMap<String, String>) {
        let Ok(rd) = fs::read_dir(dir) else {
            return;
        };
        for entry in rd.flatten() {
            let path = entry.path();
            let Some(name) = path.file_name().and_then(|n| n.to_str()) else {
                continue;
            };
            if name.starts_with('.') || name.ends_with(".tmp") {
                continue;
            }
            let Ok(meta) = entry.metadata() else {
                continue;
            };
            if meta.is_dir() {
                walk(base, &path, prefix, out);
            } else if meta.is_file() && meta.len() <= MAX_EXTRA_FILE_BYTES {
                let Ok(rel) = path.strip_prefix(base) else {
                    continue;
                };
                let rel_unix = path_to_unix(rel);
                if rel_unix.is_empty() {
                    continue;
                }
                let key = format!("{prefix}/{rel_unix}");
                if bundle::validate_safe_rel_path(&key).is_err() {
                    continue;
                }
                if let Ok(text) = fs::read_to_string(&path) {
                    out.insert(key, text);
                }
            }
        }
    }
    if root.is_dir() {
        walk(root, root, prefix, out);
    }
}

fn path_to_unix(p: &Path) -> String {
    p.components()
        .filter_map(|c| match c {
            Component::Normal(s) => s.to_str(),
            _ => None,
        })
        .collect::<Vec<_>>()
        .join("/")
}

fn disambiguate_filename(name: &str, suffix: &str) -> String {
    if let Some((stem, ext)) = name.rsplit_once('.') {
        if !stem.is_empty() && !ext.is_empty() {
            return format!("{stem}-{suffix}.{ext}");
        }
    }
    format!("{name}-{suffix}")
}

fn find_non_colliding_rel(base_dir: &Path, orig_rel: &Path) -> PathBuf {
    let parent = orig_rel.parent().unwrap_or_else(|| Path::new(""));
    let file_name = orig_rel
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("key");

    let first = parent.join(disambiguate_filename(file_name, "imported"));
    if !base_dir.join(&first).exists() {
        return first;
    }
    for n in 2..1000u32 {
        let candidate = parent.join(disambiguate_filename(file_name, &format!("imported-{n}")));
        if !base_dir.join(&candidate).exists() {
            return candidate;
        }
    }
    parent.join(disambiguate_filename(
        file_name,
        &format!("imported-{}", &uuid::Uuid::new_v4().to_string()[..8]),
    ))
}

fn ensure_dir_private(dir: &Path) -> Result<()> {
    fs::create_dir_all(dir)
        .with_context(|| format!("failed to create directory '{}'", dir.display()))?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = fs::set_permissions(dir, fs::Permissions::from_mode(0o700));
    }
    Ok(())
}

fn atomic_write_file(dest: &Path, bytes: &[u8], private_mode: bool) -> Result<()> {
    let parent = dest
        .parent()
        .ok_or_else(|| anyhow!("target path has no parent directory: {}", dest.display()))?;
    fs::create_dir_all(parent)
        .with_context(|| format!("failed to create directory '{}'", parent.display()))?;

    let fname = dest
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("file");
    let tmp = parent.join(format!(".{fname}.{}.tmp", uuid::Uuid::new_v4()));

    {
        let mut opts = fs::OpenOptions::new();
        opts.create_new(true).write(true);
        #[cfg(unix)]
        if private_mode {
            use std::os::unix::fs::OpenOptionsExt;
            opts.mode(0o600);
        }
        let mut f = opts
            .open(&tmp)
            .with_context(|| format!("failed to create temp file '{}'", tmp.display()))?;
        if let Err(e) = f.write_all(bytes).and_then(|_| f.sync_all()) {
            let _ = fs::remove_file(&tmp);
            return Err(e).with_context(|| format!("failed to write '{}'", tmp.display()));
        }
    }

    #[cfg(unix)]
    if private_mode {
        use std::os::unix::fs::PermissionsExt;
        let _ = fs::set_permissions(&tmp, fs::Permissions::from_mode(0o600));
    }

    if let Err(e) = fs::rename(&tmp, dest) {
        let _ = fs::remove_file(&tmp);
        return Err(e).with_context(|| format!("failed to replace '{}'", dest.display()));
    }
    Ok(())
}

/// Re-attaches a proxy password to a sanitized proxy URL (`scheme://user@host:port`).
fn reattach_proxy_password(sanitized_url: &str, password: &str) -> Option<String> {
    let trimmed = sanitized_url.trim();
    if trimmed.is_empty() || password.is_empty() {
        return None;
    }
    let (scheme, after_scheme) = trimmed.split_once("://")?;
    let (authority, suffix) = match after_scheme.find('/') {
        Some(idx) => (&after_scheme[..idx], &after_scheme[idx..]),
        None => (after_scheme, ""),
    };
    let (userinfo, hostport) = authority.rsplit_once('@')?;
    if userinfo.is_empty() || userinfo.contains(':') {
        return None;
    }
    Some(format!("{scheme}://{userinfo}:{password}@{hostport}{suffix}"))
}

#[derive(Default, Deserialize)]
struct SnippetsTomlDoc {
    #[serde(default)]
    snippets: Vec<snippets::Snippet>,
}

fn restore_snippets(dest: &Path, incoming_raw: &str, policy: ConflictPolicy) -> Result<()> {
    let Ok(inc_doc) = toml::from_str::<SnippetsTomlDoc>(incoming_raw) else {
        if !(policy == ConflictPolicy::SkipExisting && dest.exists()) {
            atomic_write_file(dest, incoming_raw.as_bytes(), false)?;
        }
        return Ok(());
    };
    let local = snippets::load_from(dest);
    let mut out = Vec::new();
    let mut used = vec![false; local.len()];

    for inc in &inc_doc.snippets {
        if let Some(i) = local
            .iter()
            .enumerate()
            .position(|(idx, s)| !used[idx] && s.id == inc.id)
        {
            used[i] = true;
            match policy {
                ConflictPolicy::MergeKeepLocal => {
                    let mut m = local[i].clone();
                    if !inc.name.trim().is_empty() {
                        m.name = inc.name.clone();
                    }
                    if !inc.group.trim().is_empty() {
                        m.group = inc.group.clone();
                    }
                    if !inc.note.trim().is_empty() {
                        m.note = inc.note.clone();
                    }
                    if !inc.body.trim().is_empty() {
                        m.body = inc.body.clone();
                    }
                    out.push(m);
                }
                ConflictPolicy::OverwriteIncoming => out.push(inc.clone()),
                ConflictPolicy::SkipExisting => out.push(local[i].clone()),
            }
        } else {
            out.push(inc.clone());
        }
    }
    for (i, s) in local.into_iter().enumerate() {
        if !used[i] {
            out.push(s);
        }
    }
    snippets::save_to(dest, &out).map_err(|e| anyhow!("failed to save snippets.toml: {e}"))
}

#[derive(Default, Deserialize)]
struct ForwardsTomlDoc {
    #[serde(default)]
    forward: Vec<forward::Spec>,
}

fn forward_key(f: &forward::Spec) -> String {
    format!(
        "{}|{:?}|{}|{}|{}|{}",
        f.host.trim(),
        f.kind,
        f.bind_addr.trim(),
        f.bind_port,
        f.dest_host.trim(),
        f.dest_port
    )
}

fn restore_forwards(dest: &Path, incoming_raw: &str, policy: ConflictPolicy) -> Result<()> {
    let Ok(inc_doc) = toml::from_str::<ForwardsTomlDoc>(incoming_raw) else {
        if !(policy == ConflictPolicy::SkipExisting && dest.exists()) {
            atomic_write_file(dest, incoming_raw.as_bytes(), false)?;
        }
        return Ok(());
    };
    let local = forward::load(dest);
    let mut out = Vec::new();
    let mut used = vec![false; local.len()];

    for inc in &inc_doc.forward {
        let k = forward_key(inc);
        if let Some(i) = local
            .iter()
            .enumerate()
            .position(|(idx, f)| !used[idx] && forward_key(f) == k)
        {
            used[i] = true;
            match policy {
                ConflictPolicy::OverwriteIncoming => out.push(inc.clone()),
                ConflictPolicy::MergeKeepLocal | ConflictPolicy::SkipExisting => {
                    out.push(local[i].clone());
                }
            }
        } else {
            out.push(inc.clone());
        }
    }
    for (i, f) in local.into_iter().enumerate() {
        if !used[i] {
            out.push(f);
        }
    }
    forward::save(dest, &out).context("failed to save forwards.toml")
}

fn merge_known_hosts(dest: &Path, incoming_raw: &str) -> Result<()> {
    let existing = read_optional_text(dest)?.unwrap_or_default();
    let mut seen: HashSet<String> = existing
        .lines()
        .map(str::trim)
        .filter(|l| !l.is_empty() && !l.starts_with('#'))
        .map(String::from)
        .collect();

    let mut merged = existing;
    if !merged.is_empty() && !merged.ends_with('\n') {
        merged.push('\n');
    }
    for line in incoming_raw.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() || trimmed.starts_with('#') {
            continue;
        }
        if seen.insert(trimmed.to_string()) {
            merged.push_str(trimmed);
            merged.push('\n');
        }
    }
    atomic_write_file(dest, merged.as_bytes(), true)
}

// ---------------------------------------------------------------------------
// Unit tests
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;
    use ssh_term_proto::credentials::CredentialKind;
    use ssh_term_proto::ext::{ExtCategory, ExtKind, InstalledExt};
    use ssh_term_proto::hosts::HostEntry;

    fn temp_dir(tag: &str) -> PathBuf {
        let p = std::env::temp_dir().join(format!(
            "shellax-migration-test-{tag}-{}-{}",
            std::process::id(),
            uuid::Uuid::new_v4()
        ));
        fs::create_dir_all(&p).unwrap();
        p
    }

    fn make_env<'a>(root: &Path, secrets: Option<&'a SecretStore>) -> MigrationEnv<'a> {
        let config_dir = root.join("config");
        let data_dir = root.join("data");
        let backups_dir = data_dir.join("backups");
        let home_dir = root.join("home");
        fs::create_dir_all(&config_dir).unwrap();
        fs::create_dir_all(&data_dir).unwrap();
        fs::create_dir_all(&home_dir).unwrap();
        MigrationEnv {
            config_dir,
            data_dir,
            backups_dir,
            home_dir: Some(home_dir),
            secrets,
        }
    }

    #[test]
    fn parse_import_file_detects_bundle_and_legacy_toml() {
        let dir = temp_dir("parse-import");

        // 1. Legacy TOML
        let legacy_path = dir.join("old-settings.toml");
        let legacy_toml = "[general]\nlanguage = \"en\"\n[[hosts]]\nname = \"web\"\nhost = \"10.0.0.5\"\n";
        fs::write(&legacy_path, legacy_toml).unwrap();

        let (legacy_bundle, is_legacy) = parse_import_file(&legacy_path).unwrap();
        assert!(is_legacy);
        assert_eq!(
            legacy_bundle.payload.config_toml.as_deref(),
            Some(legacy_toml)
        );
        assert!(legacy_bundle.vault.is_none());

        // 2. Unified `.shellax-bundle`
        let bundle_path = dir.join("export.shellax-bundle");
        let mut payload = BundlePayload {
            config_toml: Some("[general]\nlanguage = \"zh-CN\"\n".to_string()),
            ..Default::default()
        };
        payload.extensions.push(ExtManifestEntry {
            id: "win-ops".into(),
            kind: "sidecar".into(),
            version: "1.0.0".into(),
            source: "online".into(),
            ext_source_pref: Some("github".into()),
        });
        let b = MigrationBundle::new("dev-parse", payload);
        fs::write(&bundle_path, b.to_pretty_json().unwrap()).unwrap();

        let (parsed, is_legacy2) = parse_import_file(&bundle_path).unwrap();
        assert!(!is_legacy2);
        assert_eq!(parsed.manifest.device_id, "dev-parse");
        assert_eq!(parsed.payload.extensions.len(), 1);

        // 3. Invalid file fails cleanly
        let bad_path = dir.join("garbage.toml");
        fs::write(&bad_path, "not valid = [toml").unwrap();
        assert!(parse_import_file(&bad_path).is_err());

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn preview_bundle_vault_lock_decryption_and_missing_extensions() {
        let mut payload = BundlePayload {
            config_toml: Some("[[hosts]]\nname = \"db-box\"\nhost = \"10.2.3.4\"\n".into()),
            snippets_toml: Some("[[snippets]]\nid = \"1\"\nname = \"ls\"\nbody = \"ls -la\"\n".into()),
            ..Default::default()
        };
        payload
            .queries
            .insert("queries/db1/main.sql".into(), "SELECT 1;".into());
        payload
            .themes
            .insert("themes/custom.toml".into(), "name = \"Custom\"".into());
        payload.extensions = vec![
            ExtManifestEntry {
                id: "win-ops".into(),
                kind: "sidecar".into(),
                version: "1.0.0".into(),
                source: "bundled".into(),
                ext_source_pref: Some("github".into()),
            },
            ExtManifestEntry {
                id: "jwt-tools".into(),
                kind: "wasm".into(),
                version: "0.2.0".into(),
                source: "online".into(),
                ext_source_pref: Some("github".into()),
            },
            ExtManifestEntry {
                id: "already-here".into(),
                kind: "wasm".into(),
                version: "0.1.0".into(),
                source: "online".into(),
                ext_source_pref: Some("github".into()),
            },
        ];

        let mut bundle = MigrationBundle::new("src-dev", payload);
        let mut vp = VaultPayload::default();
        vp.secrets
            .insert("ssh-password:root@10.2.3.4:22".into(), "s3cr3t".into());
        vp.private_keys.push(BundledKey {
            rel_name: "id_ed25519".into(),
            pem: "-----BEGIN OPENSSH PRIVATE KEY-----\nTEST\n-----END OPENSSH PRIVATE KEY-----\n"
                .into(),
            sha256_fp: bundle::sha256_hex(b"test"),
        });
        bundle.encrypt_vault(&vp, "vault-pass-123").unwrap();

        let current = Settings::default();
        let installed: HashSet<String> = ["already-here".to_string()].into_iter().collect();

        // Without passphrase -> vault is locked, counts are 0, missing_extensions still computed
        let locked_plan = preview_bundle_with_installed(
            &current,
            bundle.clone(),
            false,
            None,
            ConflictPolicy::MergeKeepLocal,
            ImportModuleSelection::all(),
            &installed,
        )
        .unwrap();
        assert!(locked_plan.preview.vault_locked);
        assert!(locked_plan.decrypted_vault.is_none());
        assert_eq!(locked_plan.preview.secrets_count, 0);
        assert_eq!(locked_plan.preview.private_keys_count, 0);
        assert_eq!(locked_plan.preview.total_extensions, 3);
        assert_eq!(
            locked_plan.preview.missing_extensions,
            vec!["win-ops".to_string(), "jwt-tools".to_string()]
        );
        assert!(locked_plan.preview.snippets_present);
        assert_eq!(locked_plan.preview.queries_count, 1);
        assert_eq!(locked_plan.preview.themes_count, 1);

        // Wrong passphrase -> error
        assert!(preview_bundle_with_installed(
            &current,
            bundle.clone(),
            false,
            Some("wrong-pass"),
            ConflictPolicy::MergeKeepLocal,
            ImportModuleSelection::all(),
            &installed,
        )
        .is_err());

        // Correct passphrase -> unlocked with secret & private key counts
        let unlocked = preview_bundle_with_installed(
            &current,
            bundle,
            false,
            Some("vault-pass-123"),
            ConflictPolicy::MergeKeepLocal,
            ImportModuleSelection::all(),
            &installed,
        )
        .unwrap();
        assert!(!unlocked.preview.vault_locked);
        assert!(unlocked.decrypted_vault.is_some());
        assert_eq!(unlocked.preview.secrets_count, 1);
        assert_eq!(unlocked.preview.private_keys_count, 1);
        assert_eq!(unlocked.preview.config_plan.as_ref().unwrap().added_hosts, 1);
    }

    #[test]
    fn normalize_and_merge_credentials_toml_policies() {
        let raw_incoming = r#"
[[credentials]]
id = "cred-1"
name = "Prod Key"
username = "deploy"
kind = "private_key"
key_path = "/Users/alice/.ssh/prod_ed25519"
note = "Updated note"

[[credentials]]
id = "cred-2"
name = "Win Admin"
username = "Administrator"
domain = "CORP"
kind = "password"
note = "New template"
"#;

        let normalized =
            normalize_credentials_toml_with_home(raw_incoming, Some("/Users/alice")).unwrap();
        assert!(
            normalized.contains("~/.ssh/prod_ed25519"),
            "expected home path to be normalized: {normalized}"
        );
        assert!(!normalized.contains("/Users/alice"));

        let local_raw = r#"
[[credentials]]
id = "cred-1"
name = "Local Prod Key"
username = "local-deploy"
domain = "LOCALDOM"
kind = "private_key"
key_path = "~/.ssh/local_key"
note = "Local note"

[[credentials]]
id = "cred-local-only"
name = "Only Local"
username = "bob"
kind = "password"
"#;

        // MergeKeepLocal: overlays non-empty incoming fields, preserves local-only domain & local-only item
        let merged =
            merge_credentials_toml(Some(local_raw), &normalized, ConflictPolicy::MergeKeepLocal)
                .unwrap();
        assert_eq!(merged.len(), 3);
        let c1 = merged.iter().find(|t| t.id == "cred-1").unwrap();
        assert_eq!(c1.username, "deploy");
        assert_eq!(c1.domain.as_deref(), Some("LOCALDOM"));
        assert_eq!(c1.key_path.as_deref(), Some("~/.ssh/prod_ed25519"));
        assert!(merged.iter().any(|t| t.id == "cred-2"));
        assert!(merged.iter().any(|t| t.id == "cred-local-only"));

        // OverwriteIncoming: replaces matching item completely (clears local domain), keeps local-only
        let overwritten = merge_credentials_toml(
            Some(local_raw),
            &normalized,
            ConflictPolicy::OverwriteIncoming,
        )
        .unwrap();
        assert_eq!(overwritten.len(), 3);
        let c1_ow = overwritten.iter().find(|t| t.id == "cred-1").unwrap();
        assert_eq!(c1_ow.username, "deploy");
        assert_eq!(c1_ow.domain, None);
        assert!(overwritten.iter().any(|t| t.id == "cred-local-only"));

        // SkipExisting: preserves matching local item completely unchanged, adds new cred-2
        let skipped =
            merge_credentials_toml(Some(local_raw), &normalized, ConflictPolicy::SkipExisting)
                .unwrap();
        assert_eq!(skipped.len(), 3);
        let c1_sk = skipped.iter().find(|t| t.id == "cred-1").unwrap();
        assert_eq!(c1_sk.name, "Local Prod Key");
        assert_eq!(c1_sk.username, "local-deploy");
        assert_eq!(c1_sk.key_path.as_deref(), Some("~/.ssh/local_key"));
        assert!(skipped.iter().any(|t| t.id == "cred-2"));
    }

    #[test]
    fn collect_requires_passphrase_when_secrets_enabled() {
        let root = temp_dir("req-pass");
        let store = SecretStore::file_only(root.join("secrets"));
        let env = make_env(&root, Some(&store));
        let s = Settings::default();
        let opts = ExportOptions {
            include_secrets: true,
            ..Default::default()
        };
        let err = collect_bundle_in(&s, &opts, None, &env, &[]).unwrap_err();
        assert!(err.to_string().contains("passphrase"));
        let err2 = collect_bundle_in(&s, &opts, Some("   "), &env, &[]).unwrap_err();
        assert!(err2.to_string().contains("passphrase"));
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn local_dir_sync_now_end_to_end_roundtrip() {
        let root = temp_dir("sync-e2e");
        let sync_folder = root.join("cloud-sync");
        fs::create_dir_all(&sync_folder).unwrap();

        // Machine A setup
        let machine_a = root.join("machine_a");
        let store_a = SecretStore::file_only(machine_a.join("secrets"));
        let env_a = make_env(&machine_a, Some(&store_a));
        let key_a_path = env_a.home_dir.as_ref().unwrap().join(".ssh").join("deploy_ed25519");
        fs::create_dir_all(key_a_path.parent().unwrap()).unwrap();
        let pem_a = "-----BEGIN OPENSSH PRIVATE KEY-----\nMACHINE-A-KEY\n-----END OPENSSH PRIVATE KEY-----\n";
        fs::write(&key_a_path, pem_a).unwrap();

        let mut settings_a = Settings::default();
        settings_a.sync.kind = "local_dir".into();
        settings_a.sync.local_dir = sync_folder.to_string_lossy().to_string();
        settings_a.sync.include_secrets = true;
        settings_a.sync.include_private_keys = true;
        settings_a.ssh.proxy = "socks5://alice:proxy-pw@127.0.0.1:1080".into();
        settings_a.hosts.push(HostEntry {
            name: "prod-api".into(),
            host: "10.10.0.1".into(),
            user: Some("deploy".into()),
            identity_file: Some(key_a_path.to_string_lossy().to_string()),
            credential_id: Some("tpl-a".into()),
            ..Default::default()
        });
        settings_a.ai.providers.push(ssh_term_proto::ai::Provider {
            id: "openai-1".into(),
            name: "OpenAI".into(),
            ..Default::default()
        });

        // Populate secrets & extras on Machine A
        store_a
            .set("ssh-password:deploy@10.10.0.1:22", "host-pw-A")
            .unwrap();
        store_a
            .set(&ssh::passphrase_secret(&key_a_path), "key-pass-A")
            .unwrap();
        store_a.set("cred:tpl-a", "tpl-secret-A").unwrap();
        store_a.set("ai-provider:openai-1", "sk-openai-A").unwrap();

        credentials::save_templates_to(
            &env_a.config_dir.join("credentials.toml"),
            &[CredentialTemplate {
                id: "tpl-a".into(),
                name: "Deploy Cred".into(),
                username: "deploy".into(),
                domain: None,
                kind: CredentialKind::PrivateKey,
                key_path: Some(key_a_path.to_string_lossy().to_string()),
                note: "from A".into(),
            }],
        )
        .unwrap();
        fs::write(
            env_a.config_dir.join("snippets.toml"),
            "[[snippets]]\nid = \"s1\"\nname = \"uptime\"\nbody = \"uptime\"\n",
        )
        .unwrap();
        fs::create_dir_all(env_a.config_dir.join("queries/db1")).unwrap();
        fs::write(
            env_a.config_dir.join("queries/db1/check.sql"),
            "SELECT now();",
        )
        .unwrap();

        let exts_a = vec![InstalledExt {
            id: "win-ops".into(),
            version: "1.2.0".into(),
            kind: ExtKind::Sidecar,
            category: ExtCategory::Ops,
            source: ExtSource::User,
            path: PathBuf::from("/fake/win-ops"),
            entry_path: PathBuf::from("/fake/win-ops/bin"),
            size: 100,
            sha256: String::new(),
            protocol_api: 1,
        }];

        // Machine A runs sync_now (remote empty -> pushes)
        let rep_a = sync_now_in(
            &mut settings_a,
            Some("sync-master-pass"),
            ConflictPolicy::MergeKeepLocal,
            &env_a,
            &exts_a,
            |_| Ok(()),
            |_, _, _| {},
        )
        .unwrap();
        assert!(!rep_a.pulled);
        assert!(rep_a.pushed);
        assert!(!settings_a.sync.last_sync_hash.is_empty());

        // Verify pushed bundle does NOT contain plaintext proxy password or host secret
        let params_check = SyncBackendParams {
            kind: SyncBackendKind::LocalDir,
            local_dir: sync_folder.to_string_lossy().to_string(),
            ..Default::default()
        };
        let (remote_bundle, remote_hash) = transport::pull_bundle(&params_check).unwrap().unwrap();
        assert_eq!(remote_hash, settings_a.sync.last_sync_hash);
        let raw_json = remote_bundle.to_pretty_json().unwrap();
        assert!(!raw_json.contains("proxy-pw"));
        assert!(!raw_json.contains("host-pw-A"));
        assert!(!raw_json.contains("MACHINE-A-KEY"));
        assert!(remote_bundle
            .payload
            .config_toml
            .as_deref()
            .unwrap()
            .contains("~/.ssh/deploy_ed25519"));

        // Machine B setup (fresh machine with its own local host & colliding key file!)
        let machine_b = root.join("machine_b");
        let store_b = SecretStore::file_only(machine_b.join("secrets"));
        let env_b = make_env(&machine_b, Some(&store_b));
        let key_b_existing = env_b.home_dir.as_ref().unwrap().join(".ssh").join("deploy_ed25519");
        fs::create_dir_all(key_b_existing.parent().unwrap()).unwrap();
        fs::write(&key_b_existing, "DIFFERENT-LOCAL-KEY-ON-B").unwrap();

        let mut settings_b = Settings::default();
        settings_b.sync.kind = "local_dir".into();
        settings_b.sync.local_dir = sync_folder.to_string_lossy().to_string();
        settings_b.sync.include_secrets = true;
        settings_b.sync.include_private_keys = true;
        settings_b.hosts.push(HostEntry {
            name: "local-b".into(),
            host: "10.20.0.2".into(),
            user: Some("ops".into()),
            ..Default::default()
        });

        // Machine B runs sync_now -> pulls A's bundle, renames colliding key, restores secrets & extras, pushes merged state
        let rep_b = sync_now_in(
            &mut settings_b,
            Some("sync-master-pass"),
            ConflictPolicy::MergeKeepLocal,
            &env_b,
            &[],
            |_| Ok(()),
            |_, _, _| {},
        )
        .unwrap();
        assert!(rep_b.pulled);
        assert!(rep_b.pushed);
        assert_eq!(rep_b.hosts_added, 1);
        assert_eq!(rep_b.missing_extensions, vec!["win-ops".to_string()]);
        assert!(rep_b.secrets_restored >= 4);

        // Both hosts exist on Machine B and proxy password was re-attached
        assert_eq!(settings_b.hosts.len(), 2);
        assert_eq!(settings_b.ssh.proxy, "socks5://alice:proxy-pw@127.0.0.1:1080");

        // Colliding key on B was NOT overwritten; imported key saved as deploy_ed25519-imported
        assert_eq!(
            fs::read_to_string(&key_b_existing).unwrap(),
            "DIFFERENT-LOCAL-KEY-ON-B"
        );
        let renamed_key_b = env_b
            .home_dir
            .as_ref()
            .unwrap()
            .join(".ssh")
            .join("deploy_ed25519-imported");
        assert_eq!(fs::read_to_string(&renamed_key_b).unwrap(), pem_a);
        let prod_host_b = settings_b
            .hosts
            .iter()
            .find(|h| h.name == "prod-api")
            .unwrap();
        assert_eq!(
            prod_host_b.identity_file.as_deref(),
            Some("~/.ssh/deploy_ed25519-imported")
        );

        // Secrets on B were restored (including re-expanded passphrase for renamed key!)
        assert_eq!(
            store_b.get("ssh-password:deploy@10.10.0.1:22").map(|x| x.0),
            Some("host-pw-A".into())
        );
        assert_eq!(
            store_b.get("cred:tpl-a").map(|x| x.0),
            Some("tpl-secret-A".into())
        );
        assert_eq!(
            store_b.get("ai-provider:openai-1").map(|x| x.0),
            Some("sk-openai-A".into())
        );
        assert_eq!(
            store_b.get(&ssh::passphrase_secret(&renamed_key_b)).map(|x| x.0),
            Some("key-pass-A".into())
        );

        // Restored extras on B + pre-import auto-backup created
        assert!(env_b.config_dir.join("queries/db1/check.sql").exists());
        assert!(env_b.config_dir.join("snippets.toml").exists());
        assert_eq!(bundle::list_backups(&env_b.backups_dir).len(), 1);

        // Remote bundle MUST still retain `"win-ops"` after fresh Machine B pushed merged state
        let (remote_after_b, _) = transport::pull_bundle(&params_check).unwrap().unwrap();
        assert!(
            remote_after_b
                .payload
                .extensions
                .iter()
                .any(|e| e.id == "win-ops"),
            "fresh machine sync_now must not wipe remote extensions manifest"
        );
        assert_eq!(remote_after_b.manifest.ext_count, 1);

        // Running sync_now a second time on Machine B with no changes is a clean no-op
        let rep_b2 = sync_now_in(
            &mut settings_b,
            Some("sync-master-pass"),
            ConflictPolicy::MergeKeepLocal,
            &env_b,
            &[],
            |_| Ok(()),
            |_, _, _| {},
        )
        .unwrap();
        assert!(!rep_b2.pulled);
        assert!(!rep_b2.pushed);

        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn apply_bundle_rejects_path_traversal_and_sets_private_key_mode() {
        let root = temp_dir("security");
        let store = SecretStore::file_only(root.join("secrets"));
        let env = make_env(&root, Some(&store));
        let current = Settings::default();

        // 1. Path traversal in queries must be rejected
        let mut bad_payload = BundlePayload::default();
        bad_payload
            .queries
            .insert("queries/../../evil.sql".into(), "DROP TABLE x;".into());
        let bad_bundle = MigrationBundle::new("evil-dev", bad_payload);
        let plan = preview_bundle_with_installed(
            &current,
            bad_bundle,
            false,
            None,
            ConflictPolicy::MergeKeepLocal,
            ImportModuleSelection::all(),
            &HashSet::new(),
        )
        .unwrap();
        assert!(apply_bundle_in(plan, &current, &env, |_| Ok(())).is_err());

        // 2. Path outside themes/ or schemes/ in payload.themes must be rejected
        let mut bad_theme_payload = BundlePayload::default();
        bad_theme_payload
            .themes
            .insert("config.toml".into(), "[general]\n".into());
        let bad_theme_bundle = MigrationBundle::new("evil-dev", bad_theme_payload);
        let plan2 = preview_bundle_with_installed(
            &current,
            bad_theme_bundle,
            false,
            None,
            ConflictPolicy::MergeKeepLocal,
            ImportModuleSelection::all(),
            &HashSet::new(),
        )
        .unwrap();
        assert!(apply_bundle_in(plan2, &current, &env, |_| Ok(())).is_err());

        // 3. Restored private key gets 0600 permissions on Unix, and db/redis secrets restore cleanly
        let mut ok_bundle = MigrationBundle::new("good-dev", BundlePayload::default());
        let mut vp = VaultPayload::default();
        vp.secrets.insert("db:db1:password".into(), "db-pw-1".into());
        vp.secrets
            .insert("redis:rd1:password".into(), "redis-pw-1".into());
        vp.private_keys.push(BundledKey {
            rel_name: "ops_id_ed25519".into(),
            pem: "-----BEGIN OPENSSH PRIVATE KEY-----\nOK\n-----END OPENSSH PRIVATE KEY-----\n"
                .into(),
            sha256_fp: bundle::sha256_hex(
                b"-----BEGIN OPENSSH PRIVATE KEY-----\nOK\n-----END OPENSSH PRIVATE KEY-----\n",
            ),
        });
        ok_bundle.encrypt_vault(&vp, "strong-pass").unwrap();
        let plan3 = preview_bundle_with_installed(
            &current,
            ok_bundle,
            false,
            Some("strong-pass"),
            ConflictPolicy::MergeKeepLocal,
            ImportModuleSelection::all(),
            &HashSet::new(),
        )
        .unwrap();
        let rep = apply_bundle_in(plan3, &current, &env, |_| Ok(())).unwrap();
        assert_eq!(rep.keys_restored, 1);
        assert_eq!(rep.secrets_restored, 2);
        assert_eq!(
            store.get("db:db1:password").map(|x| x.0),
            Some("db-pw-1".into())
        );
        assert_eq!(
            store.get("redis:rd1:password").map(|x| x.0),
            Some("redis-pw-1".into())
        );

        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let key_path = env
                .home_dir
                .as_ref()
                .unwrap()
                .join(".ssh")
                .join("ops_id_ed25519");
            let mode = fs::metadata(&key_path).unwrap().permissions().mode() & 0o777;
            assert_eq!(mode, 0o600, "private key must have 0600 permissions");
        }

        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn sync_params_loads_webdav_password_from_secret_store() {
        let root = temp_dir("sync-params");
        let store = SecretStore::file_only(root.join("secrets"));
        store
            .set(SYNC_WEBDAV_PASSWORD_KEY, "dav-secret-pw")
            .unwrap();

        let mut s = Settings::default();
        s.sync.kind = "webdav".into();
        s.sync.webdav_url = "https://dav.example.com/shellax".into();
        s.sync.webdav_user = "alice".into();
        s.sync.git_branch = String::new();

        let params = sync_params_from_settings_in(&s, &root, Some(&store));
        assert_eq!(params.kind, SyncBackendKind::WebDav);
        assert_eq!(params.webdav_user, "alice");
        assert_eq!(params.webdav_password, "dav-secret-pw");
        assert_eq!(params.git_branch, "main");
        assert_eq!(params.git_work_dir, root.join("sync-git-repo"));

        let _ = fs::remove_dir_all(&root);
    }
}
