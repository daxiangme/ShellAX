//! Reusable credential templates (`<config_dir>/credentials.toml`) with secret storage
//! in [`SecretStore`] under key `"cred:<id>"` (passwords or private-key passphrases).
//!
//! Plaintext secrets are NEVER persisted to `credentials.toml`. Hosts reference a template
//! via `HostEntry::credential_id` and transparently inherit username, domain, private key
//! path, and stored secret when not explicitly overridden on the host entry.

use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

use serde::{Deserialize, Serialize};

use crate::ext::sidecar_rpc::WinRmTarget;
use crate::hosts::{expand_tilde, HostEntry};
use crate::secrets::SecretStore;
use crate::ssh::SshTarget;

static TMP_NONCE: AtomicU64 = AtomicU64::new(1);

/// Authentication kind for a reusable [`CredentialTemplate`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CredentialKind {
    #[default]
    Password,
    #[serde(alias = "privatekey", alias = "key")]
    PrivateKey,
}

impl CredentialKind {
    pub const ALL: [CredentialKind; 2] = [CredentialKind::Password, CredentialKind::PrivateKey];

    pub fn as_str(self) -> &'static str {
        match self {
            CredentialKind::Password => "password",
            CredentialKind::PrivateKey => "private_key",
        }
    }
}

/// Reusable credential metadata stored in `<config_dir>/credentials.toml`.
/// The corresponding secret (password or key passphrase) lives in [`SecretStore`]
/// under key `"cred:<id>"`.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct CredentialTemplate {
    pub id: String,
    pub name: String,
    pub username: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub domain: Option<String>,
    #[serde(default)]
    pub kind: CredentialKind,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub key_path: Option<String>,
    #[serde(default)]
    pub note: String,
}

impl CredentialTemplate {
    /// Key used in [`SecretStore`] for this template's password or key passphrase.
    pub fn secret_key(&self) -> String {
        Self::secret_key_for(&self.id)
    }

    /// Computes the [`SecretStore`] key `"cred:<id>"` for a credential template ID.
    pub fn secret_key_for(id: &str) -> String {
        format!("cred:{}", id.trim())
    }

    /// Returns `DOMAIN\username` when `domain` is present and `username` is unqualified,
    /// otherwise returns `username`.
    pub fn effective_username(&self) -> String {
        let user = self.username.trim();
        match self
            .domain
            .as_deref()
            .map(str::trim)
            .filter(|d| !d.is_empty())
        {
            Some(dom) if !user.is_empty() && !user.contains('\\') && !user.contains('@') => {
                format!("{dom}\\{user}")
            }
            _ => user.to_string(),
        }
    }
}

#[derive(Debug, Default, Serialize, Deserialize)]
struct CredentialsFile {
    #[serde(default, alias = "templates")]
    credentials: Vec<CredentialTemplate>,
}

/// Default path to `<config_dir>/credentials.toml`.
pub fn credentials_path() -> PathBuf {
    crate::platform::config_dir().join("credentials.toml")
}

/// Loads all credential templates from `<config_dir>/credentials.toml` (empty if absent).
pub fn load_templates() -> Vec<CredentialTemplate> {
    load_templates_from(&credentials_path()).unwrap_or_default()
}

/// Loads credential templates from an explicit TOML path (returns empty `Vec` if file does not exist).
pub fn load_templates_from(path: &Path) -> Result<Vec<CredentialTemplate>, String> {
    match fs::read_to_string(path) {
        Ok(raw) => {
            let parsed: CredentialsFile = toml::from_str(&raw)
                .map_err(|e| format!("failed to parse '{}': {e}", path.display()))?;
            Ok(parsed.credentials)
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(Vec::new()),
        Err(e) => Err(format!("failed to read '{}': {e}", path.display())),
    }
}

/// Atomically persists credential templates to `<config_dir>/credentials.toml`.
pub fn save_templates(templates: &[CredentialTemplate]) -> Result<(), String> {
    save_templates_to(&credentials_path(), templates)
}

/// Atomically persists credential templates to an explicit path via temp file + rename.
pub fn save_templates_to(path: &Path, templates: &[CredentialTemplate]) -> Result<(), String> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)
            .map_err(|e| format!("failed to create dir '{}': {e}", parent.display()))?;
    }
    let file = CredentialsFile {
        credentials: templates.to_vec(),
    };
    let body = toml::to_string_pretty(&file)
        .map_err(|e| format!("failed to serialize credentials.toml: {e}"))?;
    let content = format!("# ShellAX reusable credential templates (secrets stored in keychain/encrypted store)\n{body}");

    let fname = path
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("credentials.toml");
    let nonce = TMP_NONCE.fetch_add(1, Ordering::Relaxed);
    let tmp = path.with_file_name(format!(".{fname}.{}.{nonce}.tmp", std::process::id()));

    let write_res = (|| -> std::io::Result<()> {
        let mut opts = fs::OpenOptions::new();
        opts.create(true).write(true).truncate(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            opts.mode(0o600);
        }
        let mut f = opts.open(&tmp)?;
        f.write_all(content.as_bytes())?;
        let _ = f.sync_all();
        Ok(())
    })();
    if let Err(e) = write_res {
        let _ = fs::remove_file(&tmp);
        return Err(format!("failed to write temp credentials file: {e}"));
    }

    fs::rename(&tmp, path).map_err(|e| {
        let _ = fs::remove_file(&tmp);
        format!("failed to replace '{}': {e}", path.display())
    })
}

/// Reads the secret stored for credential template `id` from `secrets`.
pub fn get_template_secret(id: &str, secrets: &SecretStore) -> Option<String> {
    let key = CredentialTemplate::secret_key_for(id);
    secrets.get(&key).map(|(s, _)| s)
}

/// Stores or replaces the secret for credential template `id` in `secrets`.
pub fn set_template_secret(id: &str, secret: &str, secrets: &SecretStore) -> Result<(), String> {
    if id.trim().is_empty() {
        return Err("credential template id must not be empty".into());
    }
    let key = CredentialTemplate::secret_key_for(id);
    secrets
        .set(&key, secret)
        .map(|_| ())
        .map_err(|e| format!("failed to store credential secret: {e:#}"))
}

/// Deletes any stored secret for credential template `id`.
pub fn delete_template_secret(id: &str, secrets: &SecretStore) {
    if !id.trim().is_empty() {
        secrets.delete(&CredentialTemplate::secret_key_for(id));
    }
}

/// Inserts or updates a [`CredentialTemplate`] (assigning a UUID v4 `id` when empty)
/// and optionally stores `secret` in `secrets` under `"cred:<id>"`.
pub fn upsert_template(
    templates: &mut Vec<CredentialTemplate>,
    mut tpl: CredentialTemplate,
    secret: Option<&str>,
    secrets: Option<&SecretStore>,
) -> Result<CredentialTemplate, String> {
    tpl.name = tpl.name.trim().to_string();
    tpl.username = tpl.username.trim().to_string();
    if tpl.name.is_empty() {
        return Err("credential template name must not be empty".into());
    }
    if tpl.id.trim().is_empty() {
        tpl.id = uuid::Uuid::new_v4().to_string();
    } else {
        tpl.id = tpl.id.trim().to_string();
    }
    tpl.domain = tpl
        .domain
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string);
    tpl.key_path = tpl
        .key_path
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string);

    if let (Some(sec), Some(store)) = (secret.filter(|s| !s.is_empty()), secrets) {
        set_template_secret(&tpl.id, sec, store)?;
    }

    if let Some(existing) = templates.iter_mut().find(|t| t.id == tpl.id) {
        *existing = tpl.clone();
    } else {
        templates.push(tpl.clone());
    }
    Ok(tpl)
}

/// Deletes a [`CredentialTemplate`] by `id` and removes its secret from `secrets` (if provided).
/// Returns `true` if a template with `id` was removed.
pub fn delete_template(
    templates: &mut Vec<CredentialTemplate>,
    id: &str,
    secrets: Option<&SecretStore>,
) -> bool {
    let before = templates.len();
    templates.retain(|t| t.id != id);
    let removed = templates.len() != before;
    if let Some(store) = secrets {
        delete_template_secret(id, store);
    }
    removed
}

/// Effective credentials resolved for a [`HostEntry`] after merging its referenced
/// [`CredentialTemplate`] and any secret stored in [`SecretStore`].
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ResolvedHostCredentials {
    pub username: Option<String>,
    pub domain: Option<String>,
    pub kind: Option<CredentialKind>,
    pub key_path: Option<String>,
    pub password: Option<String>,
    pub passphrase: Option<String>,
    pub template_id: Option<String>,
    pub template_name: Option<String>,
}

fn split_domain_user(raw: &str) -> (Option<String>, String) {
    let trimmed = raw.trim();
    if let Some((dom, user)) = trimmed.split_once('\\') {
        if !dom.is_empty() && !user.is_empty() {
            return (Some(dom.to_string()), user.to_string());
        }
    }
    (None, trimmed.to_string())
}

/// Resolves effective host credentials by overlaying explicit fields on `host` over its
/// referenced [`CredentialTemplate`] (`host.credential_id`), fetching secrets from `secrets`.
pub fn resolve_host_credentials(
    host: &HostEntry,
    templates: &[CredentialTemplate],
    secrets: Option<&SecretStore>,
) -> ResolvedHostCredentials {
    let tpl = host
        .credential_id
        .as_deref()
        .map(str::trim)
        .filter(|id| !id.is_empty())
        .and_then(|id| templates.iter().find(|t| t.id == id));

    let host_user_raw = host
        .user
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty());
    let host_key = host
        .identity_file
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string);

    let (host_dom, host_user) = match host_user_raw {
        Some(u) => {
            let (d, name) = split_domain_user(u);
            (d, Some(name))
        }
        None => (None, None),
    };

    let Some(tpl) = tpl else {
        return ResolvedHostCredentials {
            username: host_user,
            domain: host_dom,
            kind: None,
            key_path: host_key,
            password: None,
            passphrase: None,
            template_id: None,
            template_name: None,
        };
    };

    let (tpl_dom_inline, tpl_user_name) = split_domain_user(&tpl.username);
    let tpl_user = (!tpl_user_name.is_empty()).then_some(tpl_user_name);
    let tpl_dom = tpl
        .domain
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
        .or(tpl_dom_inline);

    let username = host_user.or(tpl_user);
    let domain = host_dom.or(tpl_dom);
    let key_path = host_key.or_else(|| {
        (tpl.kind == CredentialKind::PrivateKey)
            .then(|| {
                tpl.key_path
                    .as_deref()
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(str::to_string)
            })
            .flatten()
    });

    let secret = secrets.and_then(|s| get_template_secret(&tpl.id, s));
    let (password, passphrase) = match tpl.kind {
        CredentialKind::Password => (secret, None),
        CredentialKind::PrivateKey => (None, secret),
    };

    ResolvedHostCredentials {
        username,
        domain,
        kind: Some(tpl.kind),
        key_path,
        password,
        passphrase,
        template_id: Some(tpl.id.clone()),
        template_name: Some(tpl.name.clone()),
    }
}

/// Applies resolved credential template fields onto an [`SshTarget`] in place:
/// - Inherits username when `host.user` was unset
/// - Prepends template private key when `host.identity_file` was unset
/// - Populates `password_override` or `passphrase_override` from the template's stored secret
pub fn apply_credentials_to_target(
    host: &HostEntry,
    target: &mut SshTarget,
    templates: &[CredentialTemplate],
    secrets: Option<&SecretStore>,
) -> ResolvedHostCredentials {
    let resolved = resolve_host_credentials(host, templates, secrets);
    let host_has_user = host
        .user
        .as_deref()
        .map(str::trim)
        .is_some_and(|s| !s.is_empty());
    if !host_has_user {
        if let Some(u) = &resolved.username {
            target.user = match &resolved.domain {
                Some(d) if host.is_windows() && !u.contains('\\') && !u.contains('@') => {
                    format!("{d}\\{u}")
                }
                _ => u.clone(),
            };
        }
    }

    let host_has_key = host
        .identity_file
        .as_deref()
        .map(str::trim)
        .is_some_and(|s| !s.is_empty());
    if !host_has_key {
        if let Some(kp) = &resolved.key_path {
            let expanded = expand_tilde(kp);
            target.keys.retain(|existing| existing != &expanded);
            target.keys.insert(0, expanded);
        }
    }

    if target.password_override.is_none() {
        if let Some(pw) = &resolved.password {
            target.password_override = Some(pw.clone());
        }
    }
    if target.passphrase_override.is_none() {
        if let Some(pp) = &resolved.passphrase {
            target.passphrase_override = Some(pp.clone());
        }
    }

    // Ensure explicit `target.auth` lists include the template's authentication kind
    // (e.g. a host created with default `auth = "password"` referencing a PrivateKey template).
    let auth_trimmed = target.auth.trim();
    if !auth_trimmed.is_empty()
        && !matches!(auth_trimmed, "auto" | "auto-noagent")
    {
        let methods: Vec<&str> = auth_trimmed
            .split(',')
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .collect();
        match resolved.kind {
            Some(CredentialKind::PrivateKey) if resolved.key_path.is_some() => {
                if !methods.iter().any(|m| m.eq_ignore_ascii_case("key")) {
                    target.auth = format!("key,{auth_trimmed}");
                }
            }
            Some(CredentialKind::Password) if resolved.password.is_some() => {
                if !methods
                    .iter()
                    .any(|m| m.eq_ignore_ascii_case("password") || m.eq_ignore_ascii_case("kbd"))
                {
                    target.auth = format!("password,{auth_trimmed}");
                }
            }
            _ => {}
        }
    }

    resolved
}

/// Builds a [`WinRmTarget`] for `host` using resolved credential templates (falling back to
/// per-host saved SSH password in `secrets` when no template password is present).
pub fn resolve_winrm_target(
    host: &HostEntry,
    templates: &[CredentialTemplate],
    secrets: Option<&SecretStore>,
) -> WinRmTarget {
    let resolved = resolve_host_credentials(host, templates, secrets);
    let username = resolved.username.unwrap_or_else(|| {
        std::env::var("USER")
            .or_else(|_| std::env::var("USERNAME"))
            .unwrap_or_default()
    });
    let password = resolved.password.or_else(|| {
        let store = secrets?;
        let key = format!("ssh-password:{}@{}:{}", username, host.host, host.port.unwrap_or(22));
        store.get(&key).map(|(p, _)| p)
    }).unwrap_or_default();
    WinRmTarget::from_host(host, username, password, resolved.domain)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::hosts::{to_target, HostOs};

    fn unique_dir(tag: &str) -> PathBuf {
        let n = TMP_NONCE.fetch_add(1, Ordering::Relaxed);
        let d = std::env::temp_dir().join(format!("shellax-cred-{tag}-{}-{n}", std::process::id()));
        let _ = fs::remove_dir_all(&d);
        fs::create_dir_all(&d).unwrap();
        d
    }

    #[test]
    fn credential_templates_crud_persistence_and_secrets_isolation() {
        let dir = unique_dir("crud");
        let path = dir.join("credentials.toml");
        let store = SecretStore::file_only(&dir);

        let mut list = load_templates_from(&path).unwrap();
        assert!(list.is_empty());

        // Create Password template
        let win_admin = upsert_template(
            &mut list,
            CredentialTemplate {
                id: String::new(),
                name: "Prod AD Admin".into(),
                username: "Administrator".into(),
                domain: Some("CORP".into()),
                kind: CredentialKind::Password,
                key_path: None,
                note: "Windows domain admin".into(),
            },
            Some("S3cr3t-Win-Pass!"),
            Some(&store),
        )
        .unwrap();
        assert!(!win_admin.id.is_empty());
        assert_eq!(win_admin.effective_username(), r"CORP\Administrator");

        // Create PrivateKey template
        let linux_key = upsert_template(
            &mut list,
            CredentialTemplate {
                id: "linux-deploy".into(),
                name: "Linux Deploy Key".into(),
                username: "deploy".into(),
                domain: None,
                kind: CredentialKind::PrivateKey,
                key_path: Some("~/.ssh/prod_ed25519".into()),
                note: "Shared deploy key".into(),
            },
            Some("key-passphrase-99"),
            Some(&store),
        )
        .unwrap();
        assert_eq!(linux_key.id, "linux-deploy");

        save_templates_to(&path, &list).unwrap();

        // Plaintext secrets must NEVER leak into credentials.toml
        let raw_toml = fs::read_to_string(&path).unwrap();
        assert!(!raw_toml.contains("S3cr3t-Win-Pass"));
        assert!(!raw_toml.contains("key-passphrase-99"));

        // Reload round-trip
        let reloaded = load_templates_from(&path).unwrap();
        assert_eq!(reloaded, list);
        assert_eq!(
            get_template_secret(&win_admin.id, &store).as_deref(),
            Some("S3cr3t-Win-Pass!")
        );
        assert_eq!(
            get_template_secret("linux-deploy", &store).as_deref(),
            Some("key-passphrase-99")
        );

        // Update existing template without overwriting secret when None passed
        let mut updated = win_admin.clone();
        updated.note = "Updated note".into();
        upsert_template(&mut list, updated, None, Some(&store)).unwrap();
        assert_eq!(list.len(), 2);
        assert_eq!(
            get_template_secret(&win_admin.id, &store).as_deref(),
            Some("S3cr3t-Win-Pass!")
        );

        // Delete removes both entry and stored secret
        assert!(delete_template(&mut list, &win_admin.id, Some(&store)));
        assert!(!delete_template(&mut list, &win_admin.id, Some(&store)));
        assert_eq!(list.len(), 1);
        assert!(get_template_secret(&win_admin.id, &store).is_none());

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn resolve_host_credentials_inherits_and_respects_host_overrides() {
        let dir = unique_dir("resolve");
        let store = SecretStore::file_only(&dir);
        let mut templates = Vec::new();

        let win_tpl = upsert_template(
            &mut templates,
            CredentialTemplate {
                id: "win-ad".into(),
                name: "AD Admin".into(),
                username: "Administrator".into(),
                domain: Some("CORP".into()),
                kind: CredentialKind::Password,
                key_path: None,
                note: String::new(),
            },
            Some("AD-Pass-2026"),
            Some(&store),
        )
        .unwrap();

        let key_tpl = upsert_template(
            &mut templates,
            CredentialTemplate {
                id: "ops-key".into(),
                name: "Ops Key".into(),
                username: "ops".into(),
                domain: None,
                kind: CredentialKind::PrivateKey,
                key_path: Some("~/.ssh/ops_id_ed25519".into()),
                note: String::new(),
            },
            Some("ops-passphrase"),
            Some(&store),
        )
        .unwrap();

        // 1. Windows host referencing password template inherits username/domain/password
        let win_host = HostEntry {
            name: "win-dc01".into(),
            host: "10.0.1.10".into(),
            os: Some(HostOs::Windows),
            winrm_port: Some(5986),
            winrm_tls: Some(true),
            credential_id: Some(win_tpl.id.clone()),
            ..Default::default()
        };
        let r = resolve_host_credentials(&win_host, &templates, Some(&store));
        assert_eq!(r.username.as_deref(), Some("Administrator"));
        assert_eq!(r.domain.as_deref(), Some("CORP"));
        assert_eq!(r.password.as_deref(), Some("AD-Pass-2026"));
        assert_eq!(r.passphrase, None);
        assert_eq!(r.template_name.as_deref(), Some("AD Admin"));

        let mut ssh_t = to_target(&win_host, Path::new("/kh"));
        apply_credentials_to_target(&win_host, &mut ssh_t, &templates, Some(&store));
        assert_eq!(ssh_t.user, r"CORP\Administrator");
        assert_eq!(ssh_t.password_override.as_deref(), Some("AD-Pass-2026"));

        let winrm = resolve_winrm_target(&win_host, &templates, Some(&store));
        assert_eq!(winrm.host, "10.0.1.10");
        assert_eq!(winrm.port, 5986);
        assert!(winrm.tls);
        assert_eq!(winrm.username, "Administrator");
        assert_eq!(winrm.domain.as_deref(), Some("CORP"));
        assert_eq!(winrm.password, "AD-Pass-2026");

        // 2. Linux host referencing key template with explicit user override keeps host user, inherits key & passphrase
        let linux_host = HostEntry {
            name: "app-01".into(),
            host: "10.0.2.20".into(),
            user: Some("custom-user".into()),
            credential_id: Some(key_tpl.id.clone()),
            ..Default::default()
        };
        let r2 = resolve_host_credentials(&linux_host, &templates, Some(&store));
        assert_eq!(r2.username.as_deref(), Some("custom-user"));
        assert_eq!(r2.key_path.as_deref(), Some("~/.ssh/ops_id_ed25519"));
        assert_eq!(r2.passphrase.as_deref(), Some("ops-passphrase"));
        assert_eq!(r2.password, None);

        let mut ssh_t2 = to_target(&linux_host, Path::new("/kh"));
        ssh_t2.auth = "password".into();
        apply_credentials_to_target(&linux_host, &mut ssh_t2, &templates, Some(&store));
        assert_eq!(ssh_t2.user, "custom-user");
        assert!(ssh_t2.keys[0].ends_with("ops_id_ed25519"));
        assert_eq!(ssh_t2.passphrase_override.as_deref(), Some("ops-passphrase"));
        assert_eq!(ssh_t2.auth, "key,password");

        // 3. Explicit key-only host referencing password template prepends password auth
        let mut ssh_t3 = to_target(&win_host, Path::new("/kh"));
        ssh_t3.auth = "key".into();
        apply_credentials_to_target(&win_host, &mut ssh_t3, &templates, Some(&store));
        assert_eq!(ssh_t3.auth, "password,key");

        let _ = fs::remove_dir_all(&dir);
    }
}
