//! Zero-server sync transports for `.shellax-bundle`:
//! - `LocalDir`: iCloud Drive / Dropbox / OneDrive / Syncthing / NAS folder
//! - `WebDav`: Nextcloud / OwnCloud / Synology / Nutstore / generic WebDAV over HTTP(S)
//! - `Git`: Private Git repository (GitHub / GitLab / Gitea / bare repo) via `git` CLI

use std::fmt;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::Duration;

use anyhow::{anyhow, bail, Context, Result};
use base64::Engine as _;
use serde::{Deserialize, Serialize};

use super::bundle::{atomic_write_private, expand_portable_path, MigrationBundle};

/// Fixed filename used across all sync backends.
pub const SYNC_FILENAME: &str = "shellax-sync.shellax-bundle";

/// Maximum accepted remote bundle size over HTTP/WebDAV (64 MiB).
const MAX_REMOTE_BUNDLE_BYTES: u64 = 64 * 1024 * 1024;

/// Supported zero-server sync backend kinds.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub enum SyncBackendKind {
    #[default]
    Off,
    LocalDir,
    WebDav,
    Git,
}

impl SyncBackendKind {
    /// Canonical lowercase identifier stored in config.
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::Off => "off",
            Self::LocalDir => "local_dir",
            Self::WebDav => "webdav",
            Self::Git => "git",
        }
    }

    /// Parses a config string into [`SyncBackendKind`] (defaults to [`Self::Off`]).
    #[allow(clippy::should_implement_trait)]
    pub fn from_str(s: &str) -> Self {
        match s.trim().to_ascii_lowercase().as_str() {
            "local_dir" | "localdir" | "local" => Self::LocalDir,
            "webdav" => Self::WebDav,
            "git" => Self::Git,
            _ => Self::Off,
        }
    }
}

/// Runtime parameters for a sync operation.
///
/// Intentionally does NOT implement `Serialize` so `webdav_password` (loaded from
/// `SecretStore` at runtime) can never be serialized to disk.
#[derive(Clone, Default)]
pub struct SyncBackendParams {
    pub kind: SyncBackendKind,
    pub local_dir: String,
    pub webdav_url: String,
    pub webdav_user: String,
    pub webdav_password: String,
    pub git_repo_url: String,
    pub git_branch: String,
    pub git_work_dir: PathBuf,
}

impl fmt::Debug for SyncBackendParams {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("SyncBackendParams")
            .field("kind", &self.kind)
            .field("local_dir", &self.local_dir)
            .field("webdav_url", &self.webdav_url)
            .field("webdav_user", &self.webdav_user)
            .field(
                "webdav_password",
                &if self.webdav_password.is_empty() {
                    ""
                } else {
                    "***"
                },
            )
            .field("git_repo_url", &self.git_repo_url)
            .field("git_branch", &self.git_branch)
            .field("git_work_dir", &self.git_work_dir)
            .finish()
    }
}

/// Verifies connectivity and write/read readiness for the configured backend.
pub fn test_connection(params: &SyncBackendParams) -> Result<String> {
    match params.kind {
        SyncBackendKind::Off => bail!("sync backend is disabled (off)"),
        SyncBackendKind::LocalDir => local_test_connection(params),
        SyncBackendKind::WebDav => webdav_test_connection(params),
        SyncBackendKind::Git => git_test_connection(params),
    }
}

/// Pulls the remote [`MigrationBundle`] and returns `Ok(None)` if no remote bundle exists yet,
/// or `Ok(Some((bundle, content_hash)))`.
pub fn pull_bundle(params: &SyncBackendParams) -> Result<Option<(MigrationBundle, String)>> {
    match params.kind {
        SyncBackendKind::Off => bail!("sync backend is disabled (off)"),
        SyncBackendKind::LocalDir => local_pull_bundle(params),
        SyncBackendKind::WebDav => webdav_pull_bundle(params),
        SyncBackendKind::Git => git_pull_bundle(params),
    }
}

/// Pushes `bundle` to the configured remote backend and returns its `content_hash`.
pub fn push_bundle(params: &SyncBackendParams, bundle: &MigrationBundle) -> Result<String> {
    match params.kind {
        SyncBackendKind::Off => bail!("sync backend is disabled (off)"),
        SyncBackendKind::LocalDir => local_push_bundle(params, bundle),
        SyncBackendKind::WebDav => webdav_push_bundle(params, bundle),
        SyncBackendKind::Git => git_push_bundle(params, bundle),
    }
}

// ---------------------------------------------------------------------------
// LocalDir backend
// ---------------------------------------------------------------------------

fn resolve_local_dir(params: &SyncBackendParams) -> Result<PathBuf> {
    let raw = params.local_dir.trim();
    if raw.is_empty() {
        bail!("local sync directory path must not be empty");
    }
    Ok(expand_portable_path(raw))
}

fn local_test_connection(params: &SyncBackendParams) -> Result<String> {
    let dir = resolve_local_dir(params)?;
    std::fs::create_dir_all(&dir)
        .with_context(|| format!("cannot create local sync directory: {}", dir.display()))?;

    let probe = dir.join(format!(".shellax-sync-probe-{}.tmp", uuid::Uuid::new_v4()));
    std::fs::write(&probe, b"ok")
        .with_context(|| format!("local sync directory is not writable: {}", dir.display()))?;
    let _ = std::fs::remove_file(&probe);

    Ok(format!("Local directory ready: {}", dir.display()))
}

fn local_pull_bundle(params: &SyncBackendParams) -> Result<Option<(MigrationBundle, String)>> {
    let dir = resolve_local_dir(params)?;
    let path = dir.join(SYNC_FILENAME);
    let text = match std::fs::read_to_string(&path) {
        Ok(s) => s,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(e) => {
            return Err(e)
                .with_context(|| format!("failed to read sync bundle at {}", path.display()))
        }
    };
    let bundle = MigrationBundle::from_json(&text)
        .with_context(|| format!("invalid sync bundle at {}", path.display()))?;
    let hash = bundle.content_hash();
    Ok(Some((bundle, hash)))
}

fn local_push_bundle(params: &SyncBackendParams, bundle: &MigrationBundle) -> Result<String> {
    let dir = resolve_local_dir(params)?;
    std::fs::create_dir_all(&dir)
        .with_context(|| format!("failed to create local sync directory {}", dir.display()))?;
    let pretty = bundle.to_pretty_json()?;
    let hash = bundle.content_hash();
    let dest = dir.join(SYNC_FILENAME);
    atomic_write_private(&dest, pretty.as_bytes())?;
    Ok(hash)
}

// ---------------------------------------------------------------------------
// WebDAV backend
// ---------------------------------------------------------------------------

fn normalize_webdav_urls(raw: &str) -> Result<(String, String)> {
    let trimmed = raw.trim();
    let lower = trimmed.to_ascii_lowercase();
    if !(lower.starts_with("http://") || lower.starts_with("https://")) {
        bail!("WebDAV URL must start with http:// or https://");
    }
    let base = trimmed.trim_end_matches('/');
    if base.eq_ignore_ascii_case("http:") || base.eq_ignore_ascii_case("https:") {
        bail!("WebDAV URL is missing host");
    }
    let dir_url = format!("{base}/");
    let file_url = format!("{base}/{SYNC_FILENAME}");
    Ok((dir_url, file_url))
}

fn webdav_agent() -> ureq::Agent {
    ureq::AgentBuilder::new()
        .timeout_connect(Duration::from_secs(15))
        .timeout_read(Duration::from_secs(30))
        .timeout_write(Duration::from_secs(30))
        .build()
}

fn basic_auth_header(user: &str, password: &str) -> Option<String> {
    if user.is_empty() && password.is_empty() {
        return None;
    }
    let token = base64::engine::general_purpose::STANDARD.encode(format!("{user}:{password}"));
    Some(format!("Basic {token}"))
}

fn apply_auth(req: ureq::Request, params: &SyncBackendParams) -> ureq::Request {
    if let Some(auth) = basic_auth_header(&params.webdav_user, &params.webdav_password) {
        req.set("Authorization", &auth)
    } else {
        req
    }
}

fn map_webdav_status_err(action: &str, code: u16) -> anyhow::Error {
    match code {
        401 => anyhow!("WebDAV {action} failed (HTTP 401 Unauthorized): check username/password"),
        403 => anyhow!("WebDAV {action} failed (HTTP 403 Forbidden): access denied"),
        _ => anyhow!("WebDAV {action} failed (HTTP {code})"),
    }
}

fn webdav_test_connection(params: &SyncBackendParams) -> Result<String> {
    let (dir_url, file_url) = normalize_webdav_urls(&params.webdav_url)?;
    let agent = webdav_agent();

    let res = apply_auth(agent.request("OPTIONS", &dir_url), params).call();
    let status = match res {
        Ok(resp) => resp.status(),
        Err(ureq::Error::Status(code @ (405 | 501), _)) => {
            // Some minimal WebDAV endpoints do not support OPTIONS; fall back to GET on target file.
            match apply_auth(agent.get(&file_url), params).call() {
                Ok(resp) => resp.status(),
                Err(ureq::Error::Status(c, _)) => c,
                Err(ureq::Error::Transport(t)) => {
                    return Err(anyhow!("WebDAV connection error (after OPTIONS {code}): {t}"))
                }
            }
        }
        Err(ureq::Error::Status(code, _)) => code,
        Err(ureq::Error::Transport(t)) => return Err(anyhow!("WebDAV connection error: {t}")),
    };

    match status {
        200 | 204 | 207 | 404 => Ok(format!("WebDAV reachable (HTTP {status})")),
        code => Err(map_webdav_status_err("connection test", code)),
    }
}

fn webdav_pull_bundle(params: &SyncBackendParams) -> Result<Option<(MigrationBundle, String)>> {
    let (_dir_url, file_url) = normalize_webdav_urls(&params.webdav_url)?;
    let agent = webdav_agent();

    let resp = match apply_auth(agent.get(&file_url), params).call() {
        Ok(r) => r,
        Err(ureq::Error::Status(404, _)) => return Ok(None),
        Err(ureq::Error::Status(code, _)) => return Err(map_webdav_status_err("pull", code)),
        Err(ureq::Error::Transport(t)) => return Err(anyhow!("WebDAV pull network error: {t}")),
    };

    let mut buf = Vec::new();
    resp.into_reader()
        .take(MAX_REMOTE_BUNDLE_BYTES + 1)
        .read_to_end(&mut buf)
        .context("failed to read WebDAV response body")?;
    if buf.len() as u64 > MAX_REMOTE_BUNDLE_BYTES {
        bail!("remote WebDAV sync bundle exceeds {MAX_REMOTE_BUNDLE_BYTES} bytes limit");
    }

    let text = String::from_utf8(buf).context("remote WebDAV sync bundle is not valid UTF-8")?;
    let bundle = MigrationBundle::from_json(&text).context("invalid remote WebDAV sync bundle")?;
    let hash = bundle.content_hash();
    Ok(Some((bundle, hash)))
}

fn webdav_put_once(
    agent: &ureq::Agent,
    file_url: &str,
    params: &SyncBackendParams,
    body: &[u8],
) -> std::result::Result<u16, ureq::Error> {
    let req = apply_auth(agent.put(file_url), params).set("Content-Type", "application/json");
    req.send_bytes(body).map(|r| r.status())
}

fn webdav_push_bundle(params: &SyncBackendParams, bundle: &MigrationBundle) -> Result<String> {
    let (dir_url, file_url) = normalize_webdav_urls(&params.webdav_url)?;
    let agent = webdav_agent();
    let pretty = bundle.to_pretty_json()?;
    let hash = bundle.content_hash();

    let status = match webdav_put_once(&agent, &file_url, params, pretty.as_bytes()) {
        Ok(s) => s,
        Err(ureq::Error::Status(404 | 409, _)) => {
            // Parent collection may not exist yet: try MKCOL once, then retry PUT.
            let _ = apply_auth(agent.request("MKCOL", &dir_url), params).call();
            match webdav_put_once(&agent, &file_url, params, pretty.as_bytes()) {
                Ok(s) => s,
                Err(ureq::Error::Status(code, _)) => {
                    return Err(map_webdav_status_err("push", code))
                }
                Err(ureq::Error::Transport(t)) => {
                    return Err(anyhow!("WebDAV push network error: {t}"))
                }
            }
        }
        Err(ureq::Error::Status(code, _)) => return Err(map_webdav_status_err("push", code)),
        Err(ureq::Error::Transport(t)) => return Err(anyhow!("WebDAV push network error: {t}")),
    };

    match status {
        200 | 201 | 204 => Ok(hash),
        code => Err(map_webdav_status_err("push", code)),
    }
}

// ---------------------------------------------------------------------------
// Git backend
// ---------------------------------------------------------------------------

fn validate_git_params(params: &SyncBackendParams) -> Result<(String, String)> {
    let repo_url = params.git_repo_url.trim();
    if repo_url.is_empty() {
        bail!("Git repository URL must not be empty");
    }
    if repo_url.starts_with('-') {
        bail!("invalid Git repository URL: must not start with '-'");
    }
    let branch = if params.git_branch.trim().is_empty() {
        "main"
    } else {
        params.git_branch.trim()
    };
    if branch.starts_with('-')
        || branch.contains("..")
        || branch.chars().any(|c| c.is_whitespace() || c.is_control())
    {
        bail!("invalid Git branch name: {branch}");
    }
    Ok((repo_url.to_string(), branch.to_string()))
}

fn git_cmd(cwd: Option<&Path>) -> Command {
    let mut cmd = Command::new("git");
    cmd.env("GIT_TERMINAL_PROMPT", "0")
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    if let Some(dir) = cwd {
        cmd.current_dir(dir);
    }
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        cmd.creation_flags(CREATE_NO_WINDOW);
    }
    cmd
}

struct GitOutput {
    success: bool,
    stdout: String,
    stderr: String,
}

fn run_git(cwd: Option<&Path>, args: &[&str]) -> Result<GitOutput> {
    let out = git_cmd(cwd)
        .args(args)
        .output()
        .with_context(|| format!("failed to execute git {}", args.join(" ")))?;
    Ok(GitOutput {
        success: out.status.success(),
        stdout: String::from_utf8_lossy(&out.stdout).to_string(),
        stderr: String::from_utf8_lossy(&out.stderr).to_string(),
    })
}

fn run_git_ok(cwd: Option<&Path>, args: &[&str]) -> Result<String> {
    let res = run_git(cwd, args)?;
    if !res.success {
        let detail = if !res.stderr.trim().is_empty() {
            res.stderr.trim()
        } else {
            res.stdout.trim()
        };
        bail!("git {} failed: {detail}", args.join(" "));
    }
    Ok(res.stdout)
}

fn git_test_connection(params: &SyncBackendParams) -> Result<String> {
    let (repo_url, branch) = validate_git_params(params)?;
    let stdout = run_git_ok(None, &["ls-remote", "--", &repo_url])?;
    let branch_ref = format!("refs/heads/{branch}");
    if stdout.lines().any(|l| l.ends_with(&branch_ref)) {
        Ok(format!("Git repository reachable (branch '{branch}' found)"))
    } else if stdout.trim().is_empty() {
        Ok("Git repository reachable (empty repository)".to_string())
    } else {
        Ok(format!(
            "Git repository reachable (branch '{branch}' will be created on first push)"
        ))
    }
}

fn ensure_git_work_dir(params: &SyncBackendParams, repo_url: &str) -> Result<PathBuf> {
    if params.git_work_dir.as_os_str().is_empty() {
        bail!("git_work_dir must not be empty");
    }
    let work_dir = params.git_work_dir.clone();
    if work_dir.join(".git").exists() {
        let current = run_git(Some(&work_dir), &["remote", "get-url", "origin"])?;
        if current.success && current.stdout.trim() != repo_url {
            run_git_ok(
                Some(&work_dir),
                &["remote", "set-url", "origin", repo_url],
            )?;
        } else if !current.success {
            run_git_ok(Some(&work_dir), &["remote", "add", "origin", repo_url])?;
        }
        return Ok(work_dir);
    }

    if let Some(parent) = work_dir.parent() {
        std::fs::create_dir_all(parent).with_context(|| {
            format!(
                "failed to create parent directory for git work dir: {}",
                parent.display()
            )
        })?;
    }
    let work_dir_str = work_dir
        .to_str()
        .ok_or_else(|| anyhow!("git_work_dir contains non-UTF-8 characters"))?;
    run_git_ok(None, &["clone", "--", repo_url, work_dir_str])?;
    Ok(work_dir)
}

fn remote_branch_exists(work_dir: &Path, branch: &str) -> Result<bool> {
    let refspec = format!("refs/heads/{branch}");
    let out = run_git_ok(Some(work_dir), &["ls-remote", "--heads", "origin", &refspec])?;
    Ok(!out.trim().is_empty())
}

fn git_pull_bundle(params: &SyncBackendParams) -> Result<Option<(MigrationBundle, String)>> {
    let (repo_url, branch) = validate_git_params(params)?;
    let work_dir = ensure_git_work_dir(params, &repo_url)?;

    if !remote_branch_exists(&work_dir, &branch)? {
        return Ok(None);
    }

    run_git_ok(Some(&work_dir), &["fetch", "origin", &branch])?;
    run_git_ok(
        Some(&work_dir),
        &["checkout", "-B", &branch, "FETCH_HEAD"],
    )?;

    let file_path = work_dir.join(SYNC_FILENAME);
    let text = match std::fs::read_to_string(&file_path) {
        Ok(s) => s,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(e) => {
            return Err(e)
                .with_context(|| format!("failed to read {}", file_path.display()))
        }
    };
    let bundle = MigrationBundle::from_json(&text)
        .with_context(|| format!("invalid sync bundle in git repo at {}", file_path.display()))?;
    let hash = bundle.content_hash();
    Ok(Some((bundle, hash)))
}

fn git_push_bundle(params: &SyncBackendParams, bundle: &MigrationBundle) -> Result<String> {
    let (repo_url, branch) = validate_git_params(params)?;
    let work_dir = ensure_git_work_dir(params, &repo_url)?;

    let has_remote_branch = remote_branch_exists(&work_dir, &branch)?;
    if has_remote_branch {
        run_git_ok(Some(&work_dir), &["fetch", "origin", &branch])?;
        run_git_ok(
            Some(&work_dir),
            &["checkout", "-B", &branch, "FETCH_HEAD"],
        )?;
    } else {
        // Empty repo or new branch: switch/create branch cleanly.
        let head_exists = run_git(Some(&work_dir), &["rev-parse", "--verify", "HEAD"])?.success;
        if head_exists {
            run_git_ok(Some(&work_dir), &["checkout", "--orphan", &branch])?;
            let _ = run_git(Some(&work_dir), &["rm", "-rf", "--ignore-unmatch", "."]);
        } else {
            run_git_ok(Some(&work_dir), &["checkout", "-B", &branch])?;
        }
    }

    let pretty = bundle.to_pretty_json()?;
    let hash = bundle.content_hash();
    let file_path = work_dir.join(SYNC_FILENAME);
    atomic_write_private(&file_path, pretty.as_bytes())?;

    run_git_ok(Some(&work_dir), &["add", "--", SYNC_FILENAME])?;
    let status = run_git_ok(
        Some(&work_dir),
        &["status", "--porcelain", "--", SYNC_FILENAME],
    )?;

    if status.trim().is_empty() && has_remote_branch {
        return Ok(hash);
    }

    let has_user_name = !run_git(Some(&work_dir), &["config", "--get", "user.name"])?
        .stdout
        .trim()
        .is_empty();
    let has_user_email = !run_git(Some(&work_dir), &["config", "--get", "user.email"])?
        .stdout
        .trim()
        .is_empty();

    let mut commit_args: Vec<&str> = vec!["-c", "commit.gpgsign=false"];
    if !has_user_name {
        commit_args.extend(["-c", "user.name=ShellAX Sync"]);
    }
    if !has_user_email {
        commit_args.extend(["-c", "user.email=sync@shellax.local"]);
    }
    let short_hash = &hash[..hash.len().min(12)];
    let msg = format!("sync: update shellax bundle ({short_hash})");
    commit_args.extend(["commit", "-m", &msg]);

    run_git_ok(Some(&work_dir), &commit_args)?;
    run_git_ok(Some(&work_dir), &["push", "-u", "origin", &branch])?;

    Ok(hash)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::sync_vault::bundle::{BundlePayload, MigrationBundle, VaultPayload};
    use std::io::{BufRead, BufReader, Write};
    use std::net::TcpListener;
    use std::sync::{Arc, Mutex};
    use std::thread;

    fn temp_dir(tag: &str) -> PathBuf {
        let p = std::env::temp_dir().join(format!(
            "shellax-sync-transport-{tag}-{}-{}",
            std::process::id(),
            uuid::Uuid::new_v4()
        ));
        std::fs::create_dir_all(&p).unwrap();
        p
    }

    fn sample_bundle(tag: &str) -> MigrationBundle {
        let mut payload = BundlePayload {
            config_toml: Some(format!("[general]\nlanguage = \"{tag}\"\n")),
            ..Default::default()
        };
        payload
            .queries
            .insert("saved/test.sql".into(), format!("SELECT '{tag}';"));
        let mut b = MigrationBundle::new("test-device", payload);
        let mut vp = VaultPayload::default();
        vp.secrets.insert("api_key".into(), format!("secret-{tag}"));
        b.encrypt_vault(&vp, "sync-test-pass").unwrap();
        b
    }

    #[test]
    fn backend_kind_roundtrip() {
        for (kind, s) in [
            (SyncBackendKind::Off, "off"),
            (SyncBackendKind::LocalDir, "local_dir"),
            (SyncBackendKind::WebDav, "webdav"),
            (SyncBackendKind::Git, "git"),
        ] {
            assert_eq!(kind.as_str(), s);
            assert_eq!(SyncBackendKind::from_str(s), kind);
        }
        assert_eq!(SyncBackendKind::from_str(""), SyncBackendKind::Off);
        assert_eq!(SyncBackendKind::from_str("unknown"), SyncBackendKind::Off);
    }

    #[test]
    fn debug_redacts_webdav_password() {
        let p = SyncBackendParams {
            kind: SyncBackendKind::WebDav,
            webdav_password: "super-secret-password".into(),
            ..Default::default()
        };
        let dbg = format!("{p:?}");
        assert!(!dbg.contains("super-secret-password"));
        assert!(dbg.contains("***"));
    }

    #[test]
    fn local_dir_test_push_pull_roundtrip() {
        let dir = temp_dir("local");
        let params = SyncBackendParams {
            kind: SyncBackendKind::LocalDir,
            local_dir: dir.to_string_lossy().to_string(),
            ..Default::default()
        };

        let msg = test_connection(&params).unwrap();
        assert!(msg.contains("ready"));
        assert!(pull_bundle(&params).unwrap().is_none());

        let bundle = sample_bundle("en");
        let pushed_hash = push_bundle(&params, &bundle).unwrap();
        assert_eq!(pushed_hash, bundle.content_hash());

        let (pulled, pulled_hash) = pull_bundle(&params).unwrap().unwrap();
        assert_eq!(pulled_hash, pushed_hash);
        assert_eq!(pulled, bundle);

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn webdav_mock_server_auth_404_mkcol_push_pull() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();

        let expected_auth = format!(
            "Basic {}",
            base64::engine::general_purpose::STANDARD.encode("alice:s3cr3t")
        );

        #[derive(Default)]
        struct ServerState {
            dir_created: bool,
            file_body: Option<Vec<u8>>,
        }
        let state = Arc::new(Mutex::new(ServerState::default()));
        let state_srv = Arc::clone(&state);
        let expected_auth_srv = expected_auth.clone();

        // Spawn mock HTTP/WebDAV server handling up to 10 requests.
        let handle = thread::spawn(move || {
            for _ in 0..7 {
                let Ok((mut stream, _)) = listener.accept() else {
                    break;
                };
                let mut reader = BufReader::new(stream.try_clone().unwrap());
                let mut request_line = String::new();
                if reader.read_line(&mut request_line).unwrap_or(0) == 0 {
                    continue;
                }
                let parts: Vec<&str> = request_line.split_whitespace().collect();
                if parts.len() < 2 {
                    continue;
                }
                let method = parts[0].to_string();
                let path = parts[1].to_string();

                let mut auth_header: Option<String> = None;
                let mut content_len: usize = 0;
                loop {
                    let mut line = String::new();
                    if reader.read_line(&mut line).unwrap_or(0) == 0 {
                        break;
                    }
                    let trimmed = line.trim();
                    if trimmed.is_empty() {
                        break;
                    }
                    if let Some((k, v)) = trimmed.split_once(':') {
                        if k.eq_ignore_ascii_case("Authorization") {
                            auth_header = Some(v.trim().to_string());
                        } else if k.eq_ignore_ascii_case("Content-Length") {
                            content_len = v.trim().parse().unwrap_or(0);
                        }
                    }
                }

                let mut body = vec![0u8; content_len];
                if content_len > 0 {
                    let _ = reader.read_exact(&mut body);
                }

                if auth_header.as_deref() != Some(expected_auth_srv.as_str()) {
                    let _ = write!(
                        stream,
                        "HTTP/1.1 401 Unauthorized\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
                    );
                    continue;
                }

                let mut st = state_srv.lock().unwrap();
                match method.as_str() {
                    "OPTIONS" => {
                        let _ = write!(
                            stream,
                            "HTTP/1.1 200 OK\r\nDAV: 1, 2\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
                        );
                    }
                    "MKCOL" => {
                        st.dir_created = true;
                        let _ = write!(
                            stream,
                            "HTTP/1.1 201 Created\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
                        );
                    }
                    "PUT" => {
                        if !st.dir_created {
                            let _ = write!(
                                stream,
                                "HTTP/1.1 409 Conflict\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
                            );
                        } else {
                            assert!(path.ends_with(SYNC_FILENAME));
                            st.file_body = Some(body);
                            let _ = write!(
                                stream,
                                "HTTP/1.1 201 Created\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
                            );
                        }
                    }
                    "GET" => {
                        if let Some(ref stored) = st.file_body {
                            let _ = write!(
                                stream,
                                "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                                stored.len()
                            );
                            let _ = stream.write_all(stored);
                        } else {
                            let _ = write!(
                                stream,
                                "HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
                            );
                        }
                    }
                    _ => {
                        let _ = write!(
                            stream,
                            "HTTP/1.1 405 Method Not Allowed\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
                        );
                    }
                }
            }
        });

        let base_url = format!("http://{addr}/dav/shellax");

        // 1. Wrong password -> 401
        let bad_params = SyncBackendParams {
            kind: SyncBackendKind::WebDav,
            webdav_url: base_url.clone(),
            webdav_user: "alice".into(),
            webdav_password: "wrong".into(),
            ..Default::default()
        };
        let err = test_connection(&bad_params).unwrap_err();
        assert!(err.to_string().contains("401"), "unexpected error: {err}");

        // 2. Valid credentials -> OPTIONS 200
        let params = SyncBackendParams {
            kind: SyncBackendKind::WebDav,
            webdav_url: base_url,
            webdav_user: "alice".into(),
            webdav_password: "s3cr3t".into(),
            ..Default::default()
        };
        let ok_msg = test_connection(&params).unwrap();
        assert!(ok_msg.contains("200"));

        // 3. Initial pull -> 404 -> Ok(None)
        assert!(pull_bundle(&params).unwrap().is_none());

        // 4. Push triggers 409 -> MKCOL -> retry PUT 201 (3 requests)
        let bundle = sample_bundle("webdav");
        let pushed_hash = push_bundle(&params, &bundle).unwrap();
        assert_eq!(pushed_hash, bundle.content_hash());

        // 5. Pull returns pushed bundle (1 request)
        let (pulled, pulled_hash) = pull_bundle(&params).unwrap().unwrap();
        assert_eq!(pulled_hash, pushed_hash);
        assert_eq!(pulled, bundle);

        handle.join().unwrap();
    }

    #[test]
    fn git_bare_repo_push_pull_roundtrip() {
        // Ensure git is available in test environment.
        let root = temp_dir("git");
        let bare = root.join("remote.git");
        let work_a = root.join("work_a");
        let work_b = root.join("work_b");

        run_git_ok(None, &["init", "--bare", bare.to_str().unwrap()]).unwrap();

        let params_a = SyncBackendParams {
            kind: SyncBackendKind::Git,
            git_repo_url: bare.to_string_lossy().to_string(),
            git_branch: "main".into(),
            git_work_dir: work_a,
            ..Default::default()
        };

        // Test connection against empty bare repo.
        let conn = test_connection(&params_a).unwrap();
        assert!(conn.contains("reachable"));

        // Pull from empty bare repo -> None.
        assert!(pull_bundle(&params_a).unwrap().is_none());

        // Push initial bundle from device A.
        let b1 = sample_bundle("git-v1");
        let h1 = push_bundle(&params_a, &b1).unwrap();
        assert_eq!(h1, b1.content_hash());

        // Idempotent second push of identical bundle succeeds without error.
        let h1_again = push_bundle(&params_a, &b1).unwrap();
        assert_eq!(h1_again, h1);

        // Pull from device B (fresh clone).
        let params_b = SyncBackendParams {
            kind: SyncBackendKind::Git,
            git_repo_url: bare.to_string_lossy().to_string(),
            git_branch: "main".into(),
            git_work_dir: work_b,
            ..Default::default()
        };
        let (pulled_b, pulled_hash_b) = pull_bundle(&params_b).unwrap().unwrap();
        assert_eq!(pulled_hash_b, h1);
        assert_eq!(pulled_b, b1);

        // Push updated bundle from device B, then pull on device A.
        let b2 = sample_bundle("git-v2");
        let h2 = push_bundle(&params_b, &b2).unwrap();
        assert_ne!(h2, h1);

        let (pulled_a, pulled_hash_a) = pull_bundle(&params_a).unwrap().unwrap();
        assert_eq!(pulled_hash_a, h2);
        assert_eq!(pulled_a, b2);

        let _ = std::fs::remove_dir_all(&root);
    }
}
