use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use russh::client;
use russh_sftp::protocol::StatusCode;
use shellax_host::guard::HostGuard;
use shellax_host::session_mgr::{CreateSessionOpts, SessionManager};
use shellax_host::sftp_server::AllowedDirsGuard;
use shellax_host::ssh_server::{generate_ephemeral_host_key, serve_ssh_stream, HostSshConfig};
use shellax_p2p::auth::{HostAuthGate, TrustedPeerStore};
use shellax_p2p_proto::peer::PeerId;

#[tokio::test]
async fn session_manager_survives_detach_and_reattaches_with_offset() {
    let mgr = SessionManager::new();
    let dir = tempfile::tempdir().unwrap();
    let ms = mgr
        .create_session(CreateSessionOpts {
            cwd: Some(dir.path().to_path_buf()),
            program: Some(if cfg!(windows) {
                "cmd.exe".into()
            } else {
                "/bin/sh".into()
            }),
            args: Vec::new(),
            cols: 80,
            rows: 24,
            ..Default::default()
        })
        .unwrap();

    let (snap1, off1, rx1) = ms.attach(None);
    assert!(snap1.is_empty() || off1 >= snap1.len() as u64);
    ms.write_input(b"echo HELLO_PERSIST\n");

    let mut collected = Vec::new();
    let mut rx1 = rx1;
    let deadline = tokio::time::Instant::now() + Duration::from_secs(4);
    while tokio::time::Instant::now() < deadline {
        if let Ok(Ok(chunk)) = tokio::time::timeout(Duration::from_millis(300), rx1.recv()).await {
            collected.extend_from_slice(&chunk.bytes);
            if String::from_utf8_lossy(&collected).contains("HELLO_PERSIST") {
                break;
            }
        }
    }
    assert!(
        String::from_utf8_lossy(&collected).contains("HELLO_PERSIST"),
        "got: {}",
        String::from_utf8_lossy(&collected)
    );

    // Detach subscriber completely! Process must stay alive.
    let (_, off_before_detach, _) = ms.attach(None);
    drop(rx1);
    tokio::time::sleep(Duration::from_millis(50)).await;
    assert!(ms.is_alive(), "PTY child must survive subscriber drop");

    // Emit more output while nobody is attached
    ms.write_input(b"echo AFTER_DETACH\n");
    tokio::time::sleep(Duration::from_millis(350)).await;
    assert!(ms.is_alive());

    // Reattach from off_before_detach -> only missing bytes are returned
    let (delta, off_after, mut rx2) = ms.attach(Some(off_before_detach));
    let mut delta_all = delta;
    if !String::from_utf8_lossy(&delta_all).contains("AFTER_DETACH") {
        let d2 = tokio::time::Instant::now() + Duration::from_secs(2);
        while tokio::time::Instant::now() < d2 {
            if let Ok(Ok(c)) = tokio::time::timeout(Duration::from_millis(200), rx2.recv()).await {
                delta_all.extend_from_slice(&c.bytes);
                if String::from_utf8_lossy(&delta_all).contains("AFTER_DETACH") {
                    break;
                }
            }
        }
    }
    assert!(off_after >= off_before_detach);
    assert!(
        String::from_utf8_lossy(&delta_all).contains("AFTER_DETACH"),
        "reattach missed AFTER_DETACH: {}",
        String::from_utf8_lossy(&delta_all)
    );

    mgr.kill(&ms.session_id).unwrap();
}

#[test]
fn sftp_allowed_dirs_blocks_traversal_and_symlink_escape() {
    let base = tempfile::tempdir().unwrap();
    let allowed = base.path().join("workspace");
    let secret = base.path().join("secret");
    std::fs::create_dir_all(&allowed).unwrap();
    std::fs::create_dir_all(&secret).unwrap();
    std::fs::write(allowed.join("ok.txt"), b"ok").unwrap();
    std::fs::write(secret.join("key.pem"), b"topsecret").unwrap();

    #[cfg(unix)]
    {
        std::os::unix::fs::symlink(secret.join("key.pem"), allowed.join("escape_link")).unwrap();
    }

    let guard = AllowedDirsGuard::new(std::slice::from_ref(&allowed));

    // Allowed file works
    let ok = guard.resolve_and_check(&allowed.join("ok.txt").display().to_string());
    assert!(ok.is_ok(), "expected allowed path to pass: {ok:?}");

    // New file inside allowed dir works
    let create_ok = guard.resolve_and_check(&allowed.join("sub/new.txt").display().to_string());
    assert!(create_ok.is_ok());

    // Traversal outside allowed dir is blocked
    let trav = allowed.join("../secret/key.pem").display().to_string();
    assert_eq!(
        guard.resolve_and_check(&trav),
        Err(StatusCode::PermissionDenied)
    );

    // Direct access to sibling outside allowed dir is blocked
    assert_eq!(
        guard.resolve_and_check(&secret.join("key.pem").display().to_string()),
        Err(StatusCode::PermissionDenied)
    );

    // Symlink pointing outside allowed dir is blocked
    #[cfg(unix)]
    {
        let link_path = allowed.join("escape_link").display().to_string();
        assert_eq!(
            guard.resolve_and_check(&link_path),
            Err(StatusCode::PermissionDenied)
        );
    }
}

struct TestClientHandler;
impl client::Handler for TestClientHandler {
    type Error = anyhow::Error;
    async fn check_server_key(
        &mut self,
        _server_public_key: &russh::keys::PublicKeyOrCertificate,
    ) -> anyhow::Result<bool> {
        Ok(true)
    }
}

#[tokio::test]
async fn embedded_ssh_and_sftp_over_duplex_stream() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(dir.path().join("hello_sftp.txt"), b"data123").unwrap();

    let host_key = generate_ephemeral_host_key();
    let gate = HostAuthGate::new(PeerId([0x01; 32]), TrustedPeerStore::in_memory(), None);
    gate.set_host_enabled(true);
    let guard = HostGuard::new(gate.clone());
    let sessions = SessionManager::new();

    // 1. Wrong ephemeral token fails authentication
    {
        let (server_io, client_io) = tokio::io::duplex(256 * 1024);
        let cfg = HostSshConfig {
            expected_token: "right-token".into(),
            sessions: sessions.clone(),
            allowed_dirs: vec![dir.path().to_path_buf()],
            guard: guard.clone(),
            allow_shell: true,
            allow_sftp: true,
            allow_forward: true,
        };
        tokio::spawn(serve_ssh_stream(server_io, host_key.clone(), cfg));

        let mut h = client::connect_stream(Arc::new(client::Config::default()), client_io, TestClientHandler)
            .await
            .unwrap();
        let auth_res = h.authenticate_password("shellax", "wrong-token").await.unwrap();
        assert!(!auth_res.success());
    }

    // 2. Correct ephemeral token succeeds: exec + sftp listing over single SSH connection
    let (server_io, client_io) = tokio::io::duplex(512 * 1024);
    let cfg = HostSshConfig {
        expected_token: "ephemeral-secret-42".into(),
        sessions: sessions.clone(),
        allowed_dirs: vec![dir.path().to_path_buf()],
        guard,
        allow_shell: true,
        allow_sftp: true,
        allow_forward: true,
    };
    tokio::spawn(serve_ssh_stream(server_io, host_key, cfg));

    let mut h = client::connect_stream(Arc::new(client::Config::default()), client_io, TestClientHandler)
        .await
        .unwrap();
    assert!(h
        .authenticate_password("shellax", "ephemeral-secret-42")
        .await
        .unwrap()
        .success());

    // Exec command
    let mut ch = h.channel_open_session().await.unwrap();
    ch.exec(true, "echo P2P_SSH_OK").await.unwrap();
    let mut out = Vec::new();
    while let Some(msg) = ch.wait().await {
        match msg {
            russh::ChannelMsg::Data { data } => out.extend_from_slice(&data),
            russh::ChannelMsg::Eof | russh::ChannelMsg::Close => break,
            _ => {}
        }
    }
    assert!(
        String::from_utf8_lossy(&out).contains("P2P_SSH_OK"),
        "exec output: {}",
        String::from_utf8_lossy(&out)
    );

    // SFTP subsystem listing
    let sftp_ch = h.channel_open_session().await.unwrap();
    sftp_ch.request_subsystem(true, "sftp").await.unwrap();
    let sftp = russh_sftp::client::SftpSession::new(sftp_ch.into_stream())
        .await
        .unwrap();
    let entries = sftp.read_dir(dir.path().display().to_string()).await.unwrap();
    let names: Vec<String> = entries.map(|e| e.file_name()).collect();
    assert!(names.iter().any(|n| n == "hello_sftp.txt"), "entries: {names:?}");

    // Traversal over SFTP is denied
    let outside: PathBuf = dir.path().join("../outside");
    let err = sftp.metadata(outside.display().to_string()).await;
    assert!(err.is_err(), "expected traversal over SFTP to fail");

    let _ = sftp.close().await;
    let _ = h
        .disconnect(russh::Disconnect::ByApplication, "done", "en")
        .await;
}

#[tokio::test]
async fn direct_pty_lossless_offset_resume_across_reconnect() {
    use shellax_host::direct_pty::{
        serve_direct_pty_stream, DirectPtyAttachReq, DirectPtyClient, DirectPtyEvent,
    };

    let sessions = SessionManager::new();
    let dir = tempfile::tempdir().unwrap();
    let sh = if cfg!(windows) {
        "cmd.exe".to_string()
    } else {
        "/bin/sh".to_string()
    };

    // Connection 1: attach, send FIRST_MARKER, record offset, detach cleanly.
    let (s1, c1) = tokio::io::duplex(64 * 1024);
    let sess1 = sessions.clone();
    let h1 = tokio::spawn(serve_direct_pty_stream(s1, sess1));
    let mut client1 = DirectPtyClient::connect(
        c1,
        DirectPtyAttachReq {
            session_id: None,
            since_offset: None,
            cols: 80,
            rows: 24,
            cwd: Some(dir.path().display().to_string()),
            program: Some(sh.clone()),
            args: Vec::new(),
        },
    )
    .await
    .unwrap();
    let sid = client1.attached.session_id.clone();
    client1
        .write_input(b"printf 'ONE_%s\\n' 'DONE'\n")
        .await
        .unwrap();

    let mut seen1 = Vec::new();
    let dl1 = tokio::time::Instant::now() + Duration::from_secs(4);
    while tokio::time::Instant::now() < dl1 {
        match tokio::time::timeout(Duration::from_millis(300), client1.next_event()).await {
            Ok(Ok(Some(DirectPtyEvent::Output { bytes, .. }))) => {
                seen1.extend_from_slice(&bytes);
                if String::from_utf8_lossy(&seen1).contains("ONE_DONE") {
                    break;
                }
            }
            _ => continue,
        }
    }
    assert!(String::from_utf8_lossy(&seen1).contains("ONE_DONE"));
    let resume_off = client1.last_offset();
    client1.detach().await.unwrap();
    drop(client1);
    let _ = h1.await;

    // Emit TWO_DONE while detached!
    let ms = sessions.get(&sid).unwrap();
    assert!(ms.is_alive());
    ms.write_input(b"printf 'TWO_%s\\n' 'DONE'\n");
    tokio::time::sleep(Duration::from_millis(350)).await;

    // Connection 2: reconnect with since_offset = resume_off -> only delta arrives.
    let (s2, c2) = tokio::io::duplex(64 * 1024);
    let sess2 = sessions.clone();
    let h2 = tokio::spawn(serve_direct_pty_stream(s2, sess2));
    let mut client2 = DirectPtyClient::connect(
        c2,
        DirectPtyAttachReq {
            session_id: Some(sid.clone()),
            since_offset: Some(resume_off),
            cols: 80,
            rows: 24,
            cwd: None,
            program: None,
            args: Vec::new(),
        },
    )
    .await
    .unwrap();

    let mut seen2 = Vec::new();
    let dl2 = tokio::time::Instant::now() + Duration::from_secs(3);
    while tokio::time::Instant::now() < dl2 {
        match tokio::time::timeout(Duration::from_millis(250), client2.next_event()).await {
            Ok(Ok(Some(DirectPtyEvent::Output { offset, bytes }))) => {
                assert!(offset >= resume_off);
                seen2.extend_from_slice(&bytes);
                if String::from_utf8_lossy(&seen2).contains("TWO_DONE") {
                    break;
                }
            }
            _ => continue,
        }
    }
    let text2 = String::from_utf8_lossy(&seen2);
    assert!(text2.contains("TWO_DONE"), "got: {text2}");
    assert!(
        !text2.contains("ONE_DONE"),
        "offset resume must NOT duplicate pre-detach output: {text2}"
    );
    client2.detach().await.unwrap();
    let _ = h2.await;
    sessions.kill(&sid).unwrap();
}

#[tokio::test]
async fn agent_rpc_workbench_history_resume_git_and_approvals() {
    use shellax_host::agent_rpc::{
        serve_agent_rpc_stream, AgentRpcClient, DefaultWorkbenchProvider, ResumeAgentParams,
    };
    use shellax_p2p_proto::rpc::{ApprovalDecisionWire, ApprovalPush};
    use shellax_p2p_proto::signaling::HostCapabilities;

    let dir = tempfile::tempdir().unwrap();
    // Initialize a tiny git repo with 1 commit for git.log_snapshot.
    let status = std::process::Command::new("git")
        .args(["init"])
        .current_dir(dir.path())
        .status()
        .unwrap();
    assert!(status.success());
    let _ = std::process::Command::new("git")
        .args(["config", "user.email", "test@shellax.local"])
        .current_dir(dir.path())
        .status();
    let _ = std::process::Command::new("git")
        .args(["config", "user.name", "ShellAX Test"])
        .current_dir(dir.path())
        .status();
    std::fs::write(dir.path().join("README.md"), b"# demo\n").unwrap();
    let _ = std::process::Command::new("git")
        .args(["add", "."])
        .current_dir(dir.path())
        .status();
    let _ = std::process::Command::new("git")
        .args(["commit", "-m", "init repo"])
        .current_dir(dir.path())
        .status();

    let provider = Arc::new(DefaultWorkbenchProvider::new());
    let approval_rx = provider.push_test_approval(ApprovalPush {
        approval_id: 99,
        principal: "claude".into(),
        host: "WorkStation".into(),
        command: "git push origin main".into(),
        risk: "R3".into(),
        reason: "remote push requires approval".into(),
    });

    let sessions = SessionManager::new();
    let (srv, cli) = tokio::io::duplex(128 * 1024);
    let prov_dyn: Arc<dyn shellax_host::agent_rpc::HostWorkbenchProvider> = provider.clone();
    tokio::spawn(serve_agent_rpc_stream(
        srv,
        sessions.clone(),
        prov_dyn,
        "TestHost".into(),
        HostCapabilities::default(),
    ));

    let (cli_r, cli_w) = tokio::io::split(cli);
    let rpc = AgentRpcClient::from_split(cli_r, cli_w);

    let caps = rpc.capabilities().await.unwrap();
    assert_eq!(caps.alias, "TestHost");

    let hist = rpc.scan_history().await.unwrap();
    assert!(hist.is_empty());

    // Metacharacter injection in session_id MUST be rejected.
    let bad = rpc
        .resume_agent(ResumeAgentParams {
            agent_id: "claude".into(),
            session_id: "abc; rm -rf /".into(),
            cwd: None,
            title: None,
            cols: None,
            rows: None,
            defer_start: false,
        })
        .await;
    assert!(bad.is_err());

    let git = rpc
        .git_log_snapshot(&dir.path().display().to_string(), 5)
        .await
        .unwrap();
    let commits = git.get("commits").and_then(|v| v.as_array()).unwrap();
    assert_eq!(commits.len(), 1);
    assert_eq!(
        commits[0].get("subject").and_then(|v| v.as_str()),
        Some("init repo")
    );

    let pending = rpc.pending_approvals().await.unwrap();
    assert_eq!(pending.len(), 1);
    assert_eq!(pending[0].approval_id, 99);

    rpc.resolve_approval(99, ApprovalDecisionWire::Once)
        .await
        .unwrap();
    assert_eq!(approval_rx.await.unwrap(), ApprovalDecisionWire::Once);
}

struct ResumeShellProvider(shellax_host::agent_rpc::DefaultWorkbenchProvider);

impl shellax_host::agent_rpc::HostWorkbenchProvider for ResumeShellProvider {
    fn scan_history(&self) -> anyhow::Result<Vec<shellax_host::agent_rpc::RemoteHistoryEntry>> {
        self.0.scan_history()
    }
    fn build_resume_argv(&self, _agent_id: &str, session_id: &str) -> anyhow::Result<Vec<String>> {
        shellax_host::agent_rpc::validate_safe_session_id(session_id)?;
        #[cfg(windows)]
        {
            Ok(vec!["cmd.exe".into(), "/C".into(), "echo RESUMED_DEFERRED".into()])
        }
        #[cfg(not(windows))]
        {
            Ok(vec![
                "/bin/sh".into(),
                "-c".into(),
                "stty size; echo RESUMED_DEFERRED".into(),
            ])
        }
    }
    fn git_log_snapshot(&self, cwd: &str, limit: usize) -> anyhow::Result<serde_json::Value> {
        self.0.git_log_snapshot(cwd, limit)
    }
    fn create_task_worktree(&self, repo_dir: &str, task_name: &str) -> anyhow::Result<serde_json::Value> {
        self.0.create_task_worktree(repo_dir, task_name)
    }
    fn finish_task_worktree(&self, worktree_dir: &str, remove_branch: bool) -> anyhow::Result<serde_json::Value> {
        self.0.finish_task_worktree(worktree_dir, remove_branch)
    }
    fn context_quota(&self, agent_id: &str) -> anyhow::Result<serde_json::Value> {
        self.0.context_quota(agent_id)
    }
    fn pending_approvals(&self) -> Vec<shellax_p2p_proto::rpc::ApprovalPush> {
        self.0.pending_approvals()
    }
    fn resolve_approval(
        &self,
        approval_id: u64,
        decision: shellax_p2p_proto::rpc::ApprovalDecisionWire,
    ) -> anyhow::Result<()> {
        self.0.resolve_approval(approval_id, decision)
    }
}

#[tokio::test]
async fn deferred_agent_resume_spawns_on_ssh_attach_with_exact_pty_size() {
    use shellax_host::agent_rpc::{serve_agent_rpc_stream, AgentRpcClient, ResumeAgentParams};
    use shellax_p2p_proto::signaling::HostCapabilities;

    let dir = tempfile::tempdir().unwrap();
    let sessions = SessionManager::new();
    let (srv_rpc, cli_rpc) = tokio::io::duplex(128 * 1024);
    let prov: Arc<dyn shellax_host::agent_rpc::HostWorkbenchProvider> =
        Arc::new(ResumeShellProvider(shellax_host::agent_rpc::DefaultWorkbenchProvider::new()));
    tokio::spawn(serve_agent_rpc_stream(
        srv_rpc,
        sessions.clone(),
        prov,
        "TestHost".into(),
        HostCapabilities::default(),
    ));
    let (cli_r, cli_w) = tokio::io::split(cli_rpc);
    let rpc = AgentRpcClient::from_split(cli_r, cli_w);

    let meta = rpc
        .resume_agent(ResumeAgentParams {
            agent_id: "agy".into(),
            session_id: "orig-conv-42".into(),
            cwd: Some(dir.path().display().to_string()),
            title: Some("Conv 42".into()),
            cols: Some(141),
            rows: Some(43),
            defer_start: true,
        })
        .await
        .unwrap();

    assert_eq!(meta.orig_session_id.as_deref(), Some("orig-conv-42"));
    let ms = sessions.get(&meta.session_id).unwrap();
    assert!(!ms.is_started(), "deferred session must wait for SSH attach");

    let host_key = generate_ephemeral_host_key();
    let gate = HostAuthGate::new(PeerId([0x02; 32]), TrustedPeerStore::in_memory(), None);
    gate.set_host_enabled(true);
    let guard = HostGuard::new(gate);
    let (server_io, client_io) = tokio::io::duplex(256 * 1024);
    tokio::spawn(serve_ssh_stream(
        server_io,
        host_key,
        HostSshConfig {
            expected_token: "tok-defer".into(),
            sessions: sessions.clone(),
            allowed_dirs: vec![dir.path().to_path_buf()],
            guard,
            allow_shell: true,
            allow_sftp: false,
            allow_forward: false,
        },
    ));

    let mut h = client::connect_stream(Arc::new(client::Config::default()), client_io, TestClientHandler)
        .await
        .unwrap();
    assert!(h
        .authenticate_password("shellax", "tok-defer")
        .await
        .unwrap()
        .success());

    let mut ch = h.channel_open_session().await.unwrap();
    ch.set_env(false, "SHELLAX_SESSION", meta.session_id.clone())
        .await
        .unwrap();
    ch.request_pty(false, "xterm-256color", 141, 43, 0, 0, &[])
        .await
        .unwrap();
    ch.request_shell(false).await.unwrap();

    let mut out = Vec::new();
    let dl = tokio::time::Instant::now() + Duration::from_secs(4);
    while tokio::time::Instant::now() < dl {
        match tokio::time::timeout(Duration::from_millis(250), ch.wait()).await {
            Ok(Some(russh::ChannelMsg::Data { data })) => {
                out.extend_from_slice(&data);
                if String::from_utf8_lossy(&out).contains("RESUMED_DEFERRED") {
                    tokio::time::sleep(Duration::from_millis(40)).await;
                    break;
                }
            }
            Ok(Some(russh::ChannelMsg::Eof | russh::ChannelMsg::Close)) | Ok(None) => break,
            _ => continue,
        }
    }
    let text = String::from_utf8_lossy(&out);
    assert_eq!(text.matches("RESUMED_DEFERRED").count(), 1, "got: {text}");
    #[cfg(not(windows))]
    assert!(text.contains("43 141"), "expected 43x141 stty size, got: {text}");
    assert!(ms.is_started());

    let _ = h.disconnect(russh::Disconnect::ByApplication, "done", "en").await;
    let _ = sessions.kill(&meta.session_id);
}

#[cfg(not(windows))]
#[tokio::test]
async fn ssh_reattach_deduplicates_output_and_strips_queries() {
    let dir = tempfile::tempdir().unwrap();
    let sessions = SessionManager::new();
    let ms = sessions
        .create_session(CreateSessionOpts {
            cwd: Some(dir.path().to_path_buf()),
            program: Some("/bin/sh".into()),
            args: vec![
                "-c".into(),
                "printf '\\033[?2026$p\\033]11;?\\007\\033[>cREADY_MARKER\\r\\n'; read line; printf 'GOT:%s\\r\\n' \"$line\"".into(),
            ],
            agent_kind: Some("agy".into()),
            cols: 100,
            rows: 30,
            ..Default::default()
        })
        .unwrap();

    let dl_ready = tokio::time::Instant::now() + Duration::from_secs(3);
    while tokio::time::Instant::now() < dl_ready {
        let (snap, _, _) = ms.attach(None);
        if String::from_utf8_lossy(&snap).contains("READY_MARKER") {
            break;
        }
        tokio::time::sleep(Duration::from_millis(15)).await;
    }

    let host_key = generate_ephemeral_host_key();
    let gate = HostAuthGate::new(PeerId([0x03; 32]), TrustedPeerStore::in_memory(), None);
    gate.set_host_enabled(true);
    let guard = HostGuard::new(gate);
    let (server_io, client_io) = tokio::io::duplex(256 * 1024);
    tokio::spawn(serve_ssh_stream(
        server_io,
        host_key,
        HostSshConfig {
            expected_token: "tok-reattach".into(),
            sessions: sessions.clone(),
            allowed_dirs: vec![dir.path().to_path_buf()],
            guard,
            allow_shell: true,
            allow_sftp: false,
            allow_forward: false,
        },
    ));

    let mut h = client::connect_stream(Arc::new(client::Config::default()), client_io, TestClientHandler)
        .await
        .unwrap();
    assert!(h
        .authenticate_password("shellax", "tok-reattach")
        .await
        .unwrap()
        .success());

    let mut ch = h.channel_open_session().await.unwrap();
    ch.set_env(false, "SHELLAX_SESSION", ms.session_id.clone())
        .await
        .unwrap();
    ch.request_pty(false, "xterm-256color", 100, 30, 0, 0, &[])
        .await
        .unwrap();
    ch.request_shell(false).await.unwrap();
    ch.data(&b"LIVE_OK\n"[..]).await.unwrap();

    let mut out = Vec::new();
    let dl = tokio::time::Instant::now() + Duration::from_secs(4);
    while tokio::time::Instant::now() < dl {
        match tokio::time::timeout(Duration::from_millis(250), ch.wait()).await {
            Ok(Some(russh::ChannelMsg::Data { data })) => {
                out.extend_from_slice(&data);
                if String::from_utf8_lossy(&out).contains("GOT:LIVE_OK") {
                    tokio::time::sleep(Duration::from_millis(40)).await;
                    break;
                }
            }
            Ok(Some(russh::ChannelMsg::Eof | russh::ChannelMsg::Close)) | Ok(None) => break,
            _ => continue,
        }
    }

    let text = String::from_utf8_lossy(&out);
    assert_eq!(text.matches("READY_MARKER").count(), 1, "got: {text}");
    assert!(text.contains("GOT:LIVE_OK"), "got: {text}");
    assert!(!text.contains("\x1b[?2026$p"), "stale DECRQM leaked: {text:?}");
    assert!(!text.contains("\x1b]11;?"), "stale OSC 11 query leaked: {text:?}");
    assert!(!text.contains("\x1b[>c"), "stale DA2 query leaked: {text:?}");

    let _ = h.disconnect(russh::Disconnect::ByApplication, "done", "en").await;
    let _ = sessions.kill(&ms.session_id);
}
