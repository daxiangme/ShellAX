//! Comprehensive unit & loopback integration tests for `shellax-ext-winops`.

use std::io::Write as _;
use std::process::{Command, Stdio};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use base64::Engine as _;
use ironrdp_graphics::image_processing::PixelFormat;
use ironrdp_input::Database as InputDatabase;
use ironrdp_pdu::geometry::{ExclusiveRectangle, InclusiveRectangle};
use ironrdp_session::image::DecodedImage;
use ironrdp_session::ActiveStageBuilder;
use serde_json::json;
use shellax_ext_winops::init_crypto_provider;
use shellax_ext_winops::protocol::{
    decode_zlib_bgra, encode_zlib_bgra, Manifest, MessageEncryption, PingResult, PushEvent,
    RdpConnectParams, RdpFrameData, RdpInputParams, RpcResponse, WinRmAuth, WinRmConnParams,
    WinRmExecParams, WinRmShell, FRAME_ENCODING_ZLIB_BGRA, MANIFEST_JSON,
};
use shellax_ext_winops::rdp::session::{
    build_frame_event_data, build_frame_event_data_async, normalize_desktop_size,
    translate_input_operations,
};
use shellax_ext_winops::rdp::RdpManager;
use shellax_ext_winops::rpc::{channel_sink, serve_ndjson, MAX_QUEUED_RDP_FRAMES};
use shellax_ext_winops::winrm;
use shellax_ext_winops::winrm::ntlm::{
    basic_auth_header, ENCRYPTED_BOUNDARY, SPNEGO_PROTOCOL,
};
use shellax_ext_winops::winrm::soap::SOAP_CONTENT_TYPE;
use sspi::{
    AuthIdentity, BufferType, CredentialUse, DataRepresentation, EncryptionFlags, Ntlm,
    SecurityBuffer, SecurityBufferRef, SecurityStatus, ServerRequestFlags, Sspi, SspiImpl,
    Username,
};
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
use tokio::net::{TcpListener, TcpStream};

// ---------- 1. Manifest, CLI, and NDJSON JSON-RPC ----------

#[test]
fn manifest_matches_exact_spec() {
    let expected = r#"{"id":"win-ops","name":"Windows Server & Ops Suite","version":"0.1.0","kind":"sidecar","protocol_api":1,"capabilities":["rdp","winrm","win-ops"]}"#;
    assert_eq!(MANIFEST_JSON, expected);

    let parsed: Manifest = serde_json::from_str(MANIFEST_JSON).expect("valid manifest JSON");
    assert_eq!(parsed, Manifest::current());
}

#[test]
fn binary_cli_manifest_and_rpc_smoke() {
    let bin = env!("CARGO_BIN_EXE_shellax-ext-winops");

    // 1. `--manifest` prints exact compact JSON and exits 0.
    let out = Command::new(bin)
        .arg("--manifest")
        .output()
        .expect("spawn shellax-ext-winops --manifest");
    assert!(out.status.success(), "stderr: {}", String::from_utf8_lossy(&out.stderr));
    let stdout = String::from_utf8(out.stdout).expect("utf8 stdout");
    assert_eq!(stdout.trim(), MANIFEST_JSON);

    // 2. Default mode: NDJSON ping + unknown + shutdown over real stdin/stdout pipes.
    let mut child = Command::new(bin)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("spawn shellax-ext-winops");

    {
        let stdin = child.stdin.as_mut().expect("child stdin");
        writeln!(stdin, r#"{{"id":1,"method":"ping","params":{{}}}}"#).unwrap();
        writeln!(stdin, r#"{{"id":2,"method":"no.such.method","params":{{}}}}"#).unwrap();
        writeln!(stdin, r#"{{"id":3,"method":"shutdown","params":{{}}}}"#).unwrap();
        stdin.flush().unwrap();
    }

    let output = child.wait_with_output().expect("wait for sidecar exit");
    assert!(
        output.status.success(),
        "sidecar failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    let raw = String::from_utf8(output.stdout).expect("utf8 stdout");
    let responses: Vec<RpcResponse> = raw
        .lines()
        .filter(|l| !l.trim().is_empty())
        .map(|l| serde_json::from_str(l).expect("valid RpcResponse"))
        .collect();

    assert_eq!(responses.len(), 3, "expected ping, unknown, and shutdown responses: {responses:?}");
    let ping = responses.iter().find(|r| r.id == 1).expect("ping response");
    assert!(ping.ok);
    let ping_res: PingResult = serde_json::from_value(ping.result.clone().unwrap()).unwrap();
    assert_eq!(ping_res, PingResult::current());

    let unknown = responses.iter().find(|r| r.id == 2).expect("unknown method response");
    assert!(!unknown.ok);
    assert!(unknown.error.as_deref().unwrap_or("").contains("unknown method"));

    let shutdown = responses.iter().find(|r| r.id == 3).expect("shutdown response");
    assert!(shutdown.ok);
}

#[tokio::test]
async fn rpc_ping_unknown_malformed_and_shutdown() {
    let (mut client_tx, server_rx) = tokio::io::duplex(8192);
    let (server_tx, client_rx) = tokio::io::duplex(8192);

    let srv = tokio::spawn(async move { serve_ndjson(BufReader::new(server_rx), server_tx).await });

    let mut reader = BufReader::new(client_rx);
    let mut line = String::new();

    // Ping
    client_tx
        .write_all(b"{\"id\":10,\"method\":\"ping\"}\n")
        .await
        .unwrap();
    line.clear();
    reader.read_line(&mut line).await.unwrap();
    let r: RpcResponse = serde_json::from_str(line.trim()).unwrap();
    assert_eq!(r.id, 10);
    assert!(r.ok);
    assert_eq!(
        serde_json::from_value::<PingResult>(r.result.unwrap()).unwrap(),
        PingResult::current()
    );

    // Malformed JSON
    client_tx.write_all(b"{not valid json\n").await.unwrap();
    line.clear();
    reader.read_line(&mut line).await.unwrap();
    let r: RpcResponse = serde_json::from_str(line.trim()).unwrap();
    assert_eq!(r.id, 0);
    assert!(!r.ok);
    assert!(r.error.unwrap().contains("invalid JSON"));

    // Unknown method
    client_tx
        .write_all(b"{\"id\":11,\"method\":\"does.not.exist\",\"params\":{}}\n")
        .await
        .unwrap();
    line.clear();
    reader.read_line(&mut line).await.unwrap();
    let r: RpcResponse = serde_json::from_str(line.trim()).unwrap();
    assert_eq!(r.id, 11);
    assert!(!r.ok);
    assert!(r.error.unwrap().contains("unknown method"));

    // Graceful shutdown
    client_tx
        .write_all(b"{\"id\":12,\"method\":\"shutdown\",\"params\":{}}\n")
        .await
        .unwrap();
    line.clear();
    reader.read_line(&mut line).await.unwrap();
    let r: RpcResponse = serde_json::from_str(line.trim()).unwrap();
    assert_eq!(r.id, 12);
    assert!(r.ok);
    assert_eq!(r.result.unwrap(), json!({ "shutdown": true }));

    srv.await.unwrap().unwrap();
}

#[tokio::test]
async fn rpc_clean_exit_on_stdin_eof() {
    let (mut client_tx, server_rx) = tokio::io::duplex(4096);
    let (server_tx, client_rx) = tokio::io::duplex(4096);

    let srv = tokio::spawn(async move { serve_ndjson(BufReader::new(server_rx), server_tx).await });

    client_tx
        .write_all(b"{\"id\":1,\"method\":\"ping\",\"params\":{}}\n")
        .await
        .unwrap();
    drop(client_tx); // Close stdin immediately -> EOF

    let mut out = String::new();
    let mut rx = client_rx;
    rx.read_to_string(&mut out).await.unwrap();

    srv.await.unwrap().unwrap();
    let r: RpcResponse = serde_json::from_str(out.trim()).unwrap();
    assert_eq!(r.id, 1);
    assert!(r.ok);
}

// ---------- 2. Loopback Mock WinRM HTTP/1.1 SOAP Server ----------

#[derive(Debug, Clone, Copy)]
enum MockAuthMode {
    BasicOnly,
    NtlmEncrypted,
}

#[derive(Debug, Default)]
struct MockWinRmLog {
    actions: Vec<String>,
    shell_ids_deleted: Vec<String>,
    last_command: Option<String>,
    used_encrypted_requests: usize,
    ntlm_authenticated: bool,
    basic_authenticated: bool,
}

struct MockWinRmBehavior {
    auth_mode: MockAuthMode,
    username: String,
    password: String,
    domain: Option<String>,
    stdout_chunks: Vec<String>,
    stderr_chunks: Vec<String>,
    exit_code: i32,
    inject_receive_timeout_once: bool,
    use_chunked_final_receive: bool,
    fail_on_command: bool,
}

async fn spawn_mock_winrm_server(
    behavior: MockWinRmBehavior,
) -> (u16, Arc<Mutex<MockWinRmLog>>) {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    let log = Arc::new(Mutex::new(MockWinRmLog::default()));
    let log_clone = Arc::clone(&log);
    let behavior = Arc::new(behavior);

    tokio::spawn(async move {
        while let Ok((stream, _)) = listener.accept().await {
            let b = Arc::clone(&behavior);
            let l = Arc::clone(&log_clone);
            tokio::spawn(async move {
                let _ = handle_mock_winrm_conn(stream, b, l).await;
            });
        }
    });

    (port, log)
}

async fn read_mock_http_request(
    reader: &mut BufReader<TcpStream>,
) -> Option<(String, Vec<(String, String)>, Vec<u8>)> {
    let mut req_line = String::new();
    let n = reader.read_line(&mut req_line).await.ok()?;
    if n == 0 {
        return None;
    }
    let mut headers = Vec::new();
    let mut content_len = 0usize;
    loop {
        let mut line = String::new();
        let hn = reader.read_line(&mut line).await.ok()?;
        if hn == 0 {
            return None;
        }
        let trimmed = line.trim_end_matches(['\r', '\n']);
        if trimmed.is_empty() {
            break;
        }
        if let Some((k, v)) = trimmed.split_once(':') {
            let k = k.trim().to_string();
            let v = v.trim().to_string();
            if k.eq_ignore_ascii_case("content-length") {
                content_len = v.parse().unwrap_or(0);
            }
            headers.push((k, v));
        }
    }
    let mut body = vec![0u8; content_len];
    if content_len > 0 {
        reader.read_exact(&mut body).await.ok()?;
    }
    Some((req_line, headers, body))
}

fn find_header<'a>(headers: &'a [(String, String)], name: &str) -> Option<&'a str> {
    headers
        .iter()
        .find(|(k, _)| k.eq_ignore_ascii_case(name))
        .map(|(_, v)| v.as_str())
}

fn extract_soap_action(xml: &str) -> String {
    if let Some(start) = xml.find("Action") {
        let rest = &xml[start..];
        if let Some(gt) = rest.find('>') {
            let after = &rest[gt + 1..];
            if let Some(end) = after.find('<') {
                return after[..end].trim().to_string();
            }
        }
    }
    String::new()
}

fn extract_xml_tag_text(xml: &str, tag_suffix: &str) -> Option<String> {
    let needle = format!("{tag_suffix}>");
    let start = xml.find(&needle)?;
    let after = &xml[start + needle.len()..];
    let end = after.find('<')?;
    Some(after[..end].trim().to_string())
}

fn server_unseal_multipart(ntlm: &mut Ntlm, body: &[u8]) -> Result<String, String> {
    let marker = b"application/octet-stream\r\n";
    let pos = body
        .windows(marker.len())
        .position(|w| w == marker)
        .ok_or_else(|| "missing octet-stream marker".to_string())?;
    let after = &body[pos + marker.len()..];
    let end_marker = format!("--{ENCRYPTED_BOUNDARY}--");
    let end_pos = after
        .windows(end_marker.len())
        .position(|w| w == end_marker.as_bytes())
        .ok_or_else(|| "missing closing boundary".to_string())?;
    let raw = &after[..end_pos];
    if raw.len() < 4 {
        return Err("sealed payload too short".into());
    }
    let sig_len = u32::from_le_bytes(raw[..4].try_into().unwrap()) as usize;
    let mut sig = raw[4..4 + sig_len].to_vec();
    let mut data = raw[4 + sig_len..].to_vec();
    let mut bufs = [
        SecurityBufferRef::token_buf(&mut sig),
        SecurityBufferRef::data_buf(&mut data),
    ];
    ntlm.decrypt_message(&mut bufs)
        .map_err(|e| format!("server decrypt_message failed: {e}"))?;
    Ok(String::from_utf8_lossy(&data).into_owned())
}

fn server_seal_multipart(ntlm: &mut Ntlm, soap_xml: &str) -> (String, Vec<u8>) {
    let plain = soap_xml.as_bytes();
    let mut sig = vec![0u8; sspi::ntlm::SIGNATURE_SIZE];
    let mut data = plain.to_vec();
    let mut bufs = [
        SecurityBufferRef::token_buf(&mut sig),
        SecurityBufferRef::data_buf(&mut data),
    ];
    ntlm.encrypt_message(EncryptionFlags::empty(), &mut bufs)
        .expect("server encrypt_message");
    let ct = format!(
        "multipart/encrypted;protocol=\"{SPNEGO_PROTOCOL}\";boundary=\"{ENCRYPTED_BOUNDARY}\""
    );
    let mut body = Vec::new();
    body.extend_from_slice(format!("--{ENCRYPTED_BOUNDARY}\r\n").as_bytes());
    body.extend_from_slice(format!("\tContent-Type: {SPNEGO_PROTOCOL}\r\n").as_bytes());
    body.extend_from_slice(
        format!(
            "\tOriginalContent: type=application/soap+xml;charset=UTF-8;Length={}\r\n",
            plain.len()
        )
        .as_bytes(),
    );
    body.extend_from_slice(format!("--{ENCRYPTED_BOUNDARY}\r\n").as_bytes());
    body.extend_from_slice(b"\tContent-Type: application/octet-stream\r\n");
    body.extend_from_slice(&(sig.len() as u32).to_le_bytes());
    body.extend_from_slice(&sig);
    body.extend_from_slice(&data);
    body.extend_from_slice(format!("--{ENCRYPTED_BOUNDARY}--\r\n").as_bytes());
    (ct, body)
}

async fn write_http_resp(
    stream: &mut TcpStream,
    status: u16,
    reason: &str,
    headers: &[(&str, &str)],
    body: &[u8],
    chunked: bool,
) -> std::io::Result<()> {
    let mut buf = format!("HTTP/1.1 {status} {reason}\r\nConnection: Keep-Alive\r\n").into_bytes();
    for (k, v) in headers {
        buf.extend_from_slice(format!("{k}: {v}\r\n").as_bytes());
    }
    if chunked {
        buf.extend_from_slice(b"Transfer-Encoding: chunked\r\n\r\n");
        let mid = body.len() / 2;
        if mid > 0 {
            buf.extend_from_slice(format!("{:x}\r\n", mid).as_bytes());
            buf.extend_from_slice(&body[..mid]);
            buf.extend_from_slice(b"\r\n");
        }
        let rem = body.len() - mid;
        if rem > 0 {
            buf.extend_from_slice(format!("{:x}\r\n", rem).as_bytes());
            buf.extend_from_slice(&body[mid..]);
            buf.extend_from_slice(b"\r\n");
        }
        buf.extend_from_slice(b"0\r\n\r\n");
    } else {
        buf.extend_from_slice(format!("Content-Length: {}\r\n\r\n", body.len()).as_bytes());
        buf.extend_from_slice(body);
    }
    stream.write_all(&buf).await?;
    stream.flush().await
}

async fn handle_mock_winrm_conn(
    stream: TcpStream,
    behavior: Arc<MockWinRmBehavior>,
    log: Arc<Mutex<MockWinRmLog>>,
) -> Result<(), String> {
    let mut reader = BufReader::new(stream);
    let mut ntlm_server: Option<(Ntlm, <Ntlm as SspiImpl>::CredentialsHandle)> = None;
    let mut ntlm_authed = false;
    let mut receive_calls = 0usize;
    let mut injected_timeout = false;

    while let Some((_req_line, headers, body)) = read_mock_http_request(&mut reader).await {
        let auth_hdr = find_header(&headers, "Authorization").map(ToOwned::to_owned);
        let ct_hdr = find_header(&headers, "Content-Type")
            .unwrap_or("")
            .to_string();

        match behavior.auth_mode {
            MockAuthMode::BasicOnly => {
                let expected = basic_auth_header(
                    &behavior.username,
                    &behavior.password,
                    behavior.domain.as_deref(),
                );
                if auth_hdr.as_deref() != Some(expected.as_str()) {
                    let _ = write_http_resp(
                        reader.get_mut(),
                        401,
                        "Unauthorized",
                        &[("WWW-Authenticate", "Basic realm=\"WinRM\"")],
                        &[],
                        false,
                    )
                    .await;
                    continue;
                }
                log.lock().unwrap().basic_authenticated = true;
            }
            MockAuthMode::NtlmEncrypted => {
                if !ntlm_authed {
                    let Some(auth) = auth_hdr.as_deref() else {
                        let _ = write_http_resp(
                            reader.get_mut(),
                            401,
                            "Unauthorized",
                            &[("WWW-Authenticate", "NTLM")],
                            &[],
                            false,
                        )
                        .await;
                        continue;
                    };
                    let Some(tok_b64) = auth.strip_prefix("NTLM ") else {
                        let _ = write_http_resp(
                            reader.get_mut(),
                            401,
                            "Unauthorized",
                            &[("WWW-Authenticate", "NTLM")],
                            &[],
                            false,
                        )
                        .await;
                        continue;
                    };
                    let tok_bytes = base64::engine::general_purpose::STANDARD
                        .decode(tok_b64.trim())
                        .map_err(|e| e.to_string())?;

                    if ntlm_server.is_none() {
                        let mut srv = Ntlm::new();
                        let uname = Username::new(&behavior.username, behavior.domain.as_deref())
                            .map_err(|e| e.to_string())?;
                        let identity = AuthIdentity {
                            username: uname,
                            password: behavior.password.clone().into(),
                        };
                        let acq = srv
                            .acquire_credentials_handle()
                            .with_credential_use(CredentialUse::Inbound)
                            .with_auth_data(&identity)
                            .execute(&mut srv)
                            .map_err(|e| e.to_string())?;
                        ntlm_server = Some((srv, acq.credentials_handle));
                    }

                    let (srv, cred) = ntlm_server.as_mut().unwrap();
                    let mut in_buf = vec![SecurityBuffer::new(tok_bytes, BufferType::Token)];
                    let mut out_buf = vec![SecurityBuffer::new(Vec::new(), BufferType::Token)];
                    let builder = srv
                        .accept_security_context()
                        .with_credentials_handle(cred)
                        .with_context_requirements(ServerRequestFlags::ALLOCATE_MEMORY)
                        .with_target_data_representation(DataRepresentation::Native)
                        .with_input(&mut in_buf)
                        .with_output(&mut out_buf);
                    let res = srv
                        .accept_security_context_impl(builder)
                        .map_err(|e| e.to_string())?
                        .resolve_to_result()
                        .map_err(|e| e.to_string())?;

                    if res.status == SecurityStatus::ContinueNeeded {
                        let chal_b64 =
                            base64::engine::general_purpose::STANDARD.encode(&out_buf[0].buffer);
                        let www = format!("NTLM {chal_b64}");
                        let _ = write_http_resp(
                            reader.get_mut(),
                            401,
                            "Unauthorized",
                            &[("WWW-Authenticate", www.as_str())],
                            &[],
                            false,
                        )
                        .await;
                        continue;
                    }
                    ntlm_authed = true;
                    log.lock().unwrap().ntlm_authenticated = true;
                }
            }
        }

        // Unseal body if multipart/encrypted.
        let soap_req = if ct_hdr.to_ascii_lowercase().starts_with("multipart/encrypted") {
            log.lock().unwrap().used_encrypted_requests += 1;
            let (srv, _) = ntlm_server.as_mut().unwrap();
            server_unseal_multipart(srv, &body)?
        } else {
            String::from_utf8_lossy(&body).into_owned()
        };

        let action = extract_soap_action(&soap_req);
        log.lock().unwrap().actions.push(action.clone());

        let mut status = 200u16;
        let mut use_chunked = false;
        let soap_resp = if action.ends_with("/Create") {
            r#"<s:Envelope xmlns:s="http://www.w3.org/2003/05/soap-envelope" xmlns:rsp="http://schemas.microsoft.com/wbem/wsman/1/windows/shell"><s:Body><rsp:Shell><rsp:ShellId>SHELL-TEST-1234</rsp:ShellId></rsp:Shell></s:Body></s:Envelope>"#.to_string()
        } else if action.ends_with("/Command") {
            if let Some(cmd) = extract_xml_tag_text(&soap_req, "Command") {
                log.lock().unwrap().last_command = Some(cmd);
            }
            if behavior.fail_on_command {
                status = 500;
                r#"<s:Envelope xmlns:s="http://www.w3.org/2003/05/soap-envelope" xmlns:f="http://schemas.microsoft.com/wbem/wsman/1/wsmanfault"><s:Body><s:Fault><s:Code><s:Value>s:Receiver</s:Value></s:Code><s:Reason><s:Text>Access is denied</s:Text></s:Reason><s:Detail><f:WSManFault Code="5"><f:Message>Access is denied on command</f:Message></f:WSManFault></s:Detail></s:Fault></s:Body></s:Envelope>"#.to_string()
            } else {
                r#"<s:Envelope xmlns:s="http://www.w3.org/2003/05/soap-envelope" xmlns:rsp="http://schemas.microsoft.com/wbem/wsman/1/windows/shell"><s:Body><rsp:CommandResponse><rsp:CommandId>CMD-9999</rsp:CommandId></rsp:CommandResponse></s:Body></s:Envelope>"#.to_string()
            }
        } else if action.ends_with("/Receive") {
            if behavior.inject_receive_timeout_once && !injected_timeout && receive_calls == 1 {
                injected_timeout = true;
                status = 500;
                r#"<s:Envelope xmlns:s="http://www.w3.org/2003/05/soap-envelope" xmlns:w="http://schemas.dmtf.org/wbem/wsman/1/wsman.xsd" xmlns:f="http://schemas.microsoft.com/wbem/wsman/1/wsmanfault"><s:Body><s:Fault><s:Code><s:Value>s:Receiver</s:Value><s:Subcode><s:Value>w:TimedOut</s:Value></s:Subcode></s:Code><s:Reason><s:Text>The WS-Management service cannot complete the operation within the time specified in OperationTimeout.</s:Text></s:Reason><s:Detail><f:WSManFault Code="2150858793"/></s:Detail></s:Fault></s:Body></s:Envelope>"#.to_string()
            } else {
                let idx = receive_calls;
                receive_calls += 1;
                let total_steps = behavior
                    .stdout_chunks
                    .len()
                    .max(behavior.stderr_chunks.len())
                    .max(1);
                let is_last = idx + 1 >= total_steps;
                let mut streams = String::new();
                if let Some(out) = behavior.stdout_chunks.get(idx) {
                    let b64 = base64::engine::general_purpose::STANDARD.encode(out.as_bytes());
                    streams.push_str(&format!(
                        r#"<rsp:Stream Name="stdout" CommandId="CMD-9999">{b64}</rsp:Stream>"#
                    ));
                }
                if let Some(err) = behavior.stderr_chunks.get(idx) {
                    let b64 = base64::engine::general_purpose::STANDARD.encode(err.as_bytes());
                    streams.push_str(&format!(
                        r#"<rsp:Stream Name="stderr" CommandId="CMD-9999">{b64}</rsp:Stream>"#
                    ));
                }
                if is_last {
                    use_chunked = behavior.use_chunked_final_receive;
                    format!(
                        r#"<s:Envelope xmlns:s="http://www.w3.org/2003/05/soap-envelope" xmlns:rsp="http://schemas.microsoft.com/wbem/wsman/1/windows/shell"><s:Body><rsp:ReceiveResponse>{streams}<rsp:CommandState CommandId="CMD-9999" State="http://schemas.microsoft.com/wbem/wsman/1/windows/shell/CommandState/Done"><rsp:ExitCode>{}</rsp:ExitCode></rsp:CommandState></rsp:ReceiveResponse></s:Body></s:Envelope>"#,
                        behavior.exit_code
                    )
                } else {
                    format!(
                        r#"<s:Envelope xmlns:s="http://www.w3.org/2003/05/soap-envelope" xmlns:rsp="http://schemas.microsoft.com/wbem/wsman/1/windows/shell"><s:Body><rsp:ReceiveResponse>{streams}<rsp:CommandState CommandId="CMD-9999" State="http://schemas.microsoft.com/wbem/wsman/1/windows/shell/CommandState/Running"/></rsp:ReceiveResponse></s:Body></s:Envelope>"#
                    )
                }
            }
        } else if action.ends_with("/Signal") {
            r#"<s:Envelope xmlns:s="http://www.w3.org/2003/05/soap-envelope" xmlns:rsp="http://schemas.microsoft.com/wbem/wsman/1/windows/shell"><s:Body><rsp:SignalResponse/></s:Body></s:Envelope>"#.to_string()
        } else if action.ends_with("/Delete") {
            if let Some(sid) = extract_xml_tag_text(&soap_req, "Selector Name=\"ShellId\"") {
                log.lock().unwrap().shell_ids_deleted.push(sid);
            }
            r#"<s:Envelope xmlns:s="http://www.w3.org/2003/05/soap-envelope"><s:Body/></s:Envelope>"#.to_string()
        } else {
            status = 400;
            "unknown action".to_string()
        };

        let reason = if status == 200 { "OK" } else { "Internal Server Error" };
        if matches!(behavior.auth_mode, MockAuthMode::NtlmEncrypted) && ntlm_authed {
            let (srv, _) = ntlm_server.as_mut().unwrap();
            let (ct, enc_body) = server_seal_multipart(srv, &soap_resp);
            let _ = write_http_resp(
                reader.get_mut(),
                status,
                reason,
                &[("Content-Type", ct.as_str())],
                &enc_body,
                false,
            )
            .await;
        } else {
            let _ = write_http_resp(
                reader.get_mut(),
                status,
                reason,
                &[("Content-Type", SOAP_CONTENT_TYPE)],
                soap_resp.as_bytes(),
                use_chunked,
            )
            .await;
        }
    }

    Ok(())
}

#[tokio::test]
async fn winrm_loopback_basic_full_lifecycle_chunked_and_timeout_retry() {
    init_crypto_provider();
    let (port, log) = spawn_mock_winrm_server(MockWinRmBehavior {
        auth_mode: MockAuthMode::BasicOnly,
        username: "Administrator".into(),
        password: "secret!".into(),
        domain: None,
        stdout_chunks: vec!["hello ".into(), "windows!".into()],
        stderr_chunks: vec!["warn-line\n".into()],
        exit_code: 42,
        inject_receive_timeout_once: true,
        use_chunked_final_receive: true,
        fail_on_command: false,
    })
    .await;

    let exec = WinRmExecParams {
        conn: WinRmConnParams {
            host: "127.0.0.1".into(),
            port: Some(port),
            tls: Some(false),
            insecure_tls: false,
            username: "Administrator".into(),
            password: "secret!".into(),
            domain: None,
            auth: WinRmAuth::Basic,
            timeout_secs: Some(15),
            message_encryption: MessageEncryption::Auto,
        },
        command: "Write-Output 'hello'".into(),
        shell: WinRmShell::PowerShell,
    };

    let res = winrm::exec_command(&exec).await.expect("winrm.exec ok");
    assert_eq!(res.stdout, "hello windows!");
    assert_eq!(res.stderr, "warn-line\n");
    assert_eq!(res.exit_code, 42);

    let g = log.lock().unwrap();
    assert!(g.basic_authenticated);
    assert_eq!(g.last_command.as_deref(), Some("powershell.exe"));
    assert_eq!(g.shell_ids_deleted, vec!["SHELL-TEST-1234"]);
    assert!(g.actions.iter().any(|a| a.ends_with("/Create")));
    assert!(g.actions.iter().any(|a| a.ends_with("/Command")));
    assert_eq!(
        g.actions.iter().filter(|a| a.ends_with("/Receive")).count(),
        3,
        "expected chunk1 + TimedOut retry + final Done"
    );
    assert!(g.actions.iter().any(|a| a.ends_with("/Delete")));
}

#[tokio::test]
async fn winrm_loopback_ntlmv2_encrypted_soap_and_ops_rpcs() {
    init_crypto_provider();

    // Test real cryptographic NTLMv2 Type1/Type2/Type3 handshake + SPNEGO multipart/encrypted SOAP
    // for winrm.test, winrm.stats, winrm.iis (unavailable).
    let (port_test, log_test) = spawn_mock_winrm_server(MockWinRmBehavior {
        auth_mode: MockAuthMode::NtlmEncrypted,
        username: "opsadmin".into(),
        password: "S3cure!Password".into(),
        domain: Some("CORP".into()),
        stdout_chunks: vec![
            r#"{"hostname":"WIN-PROD-01","os_caption":"Microsoft Windows Server 2022 Standard","ps_version":"5.1.20348.2400"}"#.into(),
        ],
        stderr_chunks: vec![],
        exit_code: 0,
        inject_receive_timeout_once: false,
        use_chunked_final_receive: false,
        fail_on_command: false,
    })
    .await;

    let conn = WinRmConnParams {
        host: "127.0.0.1".into(),
        port: Some(port_test),
        tls: Some(false),
        insecure_tls: false,
        username: "opsadmin".into(),
        password: "S3cure!Password".into(),
        domain: Some("CORP".into()),
        auth: WinRmAuth::Ntlm,
        timeout_secs: Some(15),
        message_encryption: MessageEncryption::Auto,
    };

    let test_res = winrm::test_connection(&conn).await.expect("winrm.test over NTLMv2");
    assert_eq!(test_res.hostname, "WIN-PROD-01");
    assert_eq!(test_res.os_caption, "Microsoft Windows Server 2022 Standard");
    assert_eq!(test_res.ps_version, "5.1.20348.2400");

    {
        let g = log_test.lock().unwrap();
        assert!(g.ntlm_authenticated);
        assert!(g.used_encrypted_requests >= 4, "Create/Command/Receive/Signal/Delete should be SPNEGO-sealed");
        assert_eq!(g.shell_ids_deleted, vec!["SHELL-TEST-1234"]);
    }

    // Also test winrm.iis graceful fallback when WebAdministration is absent.
    let (port_iis, _) = spawn_mock_winrm_server(MockWinRmBehavior {
        auth_mode: MockAuthMode::NtlmEncrypted,
        username: "opsadmin".into(),
        password: "S3cure!Password".into(),
        domain: Some("CORP".into()),
        stdout_chunks: vec![r#"{"available":false,"sites":[],"app_pools":[]}"#.into()],
        stderr_chunks: vec![],
        exit_code: 0,
        inject_receive_timeout_once: false,
        use_chunked_final_receive: false,
        fail_on_command: false,
    })
    .await;

    let mut conn_iis = conn.clone();
    conn_iis.port = Some(port_iis);
    let iis = winrm::fetch_iis(&conn_iis).await.expect("winrm.iis ok");
    assert!(!iis.available);
    assert!(iis.sites.is_empty());
    assert!(iis.app_pools.is_empty());
}

#[tokio::test]
async fn winrm_loopback_auto_auth_blocks_cleartext_basic_downgrade_over_http() {
    init_crypto_provider();
    let (port, log) = spawn_mock_winrm_server(MockWinRmBehavior {
        auth_mode: MockAuthMode::BasicOnly,
        username: "admin".into(),
        password: "pw".into(),
        domain: None,
        stdout_chunks: vec![r#"{"cpu":22.5,"cpus":4,"mem_total_kb":8388608,"mem_avail_kb":4194304,"swap_total_kb":1048576,"swap_free_kb":1048576,"uptime_secs":3600,"disks":{"mount":"C:","size_kb":100000,"used_kb":40000,"pct":40}}"#.into()],
        stderr_chunks: vec![],
        exit_code: 0,
        inject_receive_timeout_once: false,
        use_chunked_final_receive: false,
        fail_on_command: false,
    })
    .await;

    // 1. Auto auth over plaintext HTTP MUST refuse silent Basic downgrade
    let auto_conn = WinRmConnParams {
        host: "127.0.0.1".into(),
        port: Some(port),
        tls: Some(false),
        insecure_tls: false,
        username: "admin".into(),
        password: "pw".into(),
        domain: None,
        auth: WinRmAuth::Auto,
        timeout_secs: Some(10),
        message_encryption: MessageEncryption::Auto,
    };
    let err = winrm::fetch_stats(&auto_conn)
        .await
        .expect_err("Auto over plaintext HTTP must refuse Basic downgrade");
    let msg = format!("{err:#}");
    assert!(
        msg.contains("downgrade") || msg.contains("Basic"),
        "unexpected error: {msg}"
    );
    assert!(
        !log.lock().unwrap().basic_authenticated,
        "credentials must NOT be sent via Basic auth on Auto+HTTP"
    );

    // 2. Explicit Basic auth over plaintext HTTP still succeeds when deliberately configured
    let explicit_basic = WinRmConnParams {
        auth: WinRmAuth::Basic,
        ..auto_conn
    };
    let stats = winrm::fetch_stats(&explicit_basic)
        .await
        .expect("explicit Basic auth should still succeed");
    assert_eq!(stats.cpu, Some(22.5));
    assert_eq!(stats.cpus, 4);
    assert_eq!(stats.disks.len(), 1);
    assert_eq!(stats.disks[0].mount, "C:");
    assert!(log.lock().unwrap().basic_authenticated);
}

#[tokio::test]
async fn winrm_always_deletes_shell_on_command_fault() {
    init_crypto_provider();
    let (port, log) = spawn_mock_winrm_server(MockWinRmBehavior {
        auth_mode: MockAuthMode::BasicOnly,
        username: "admin".into(),
        password: "pw".into(),
        domain: None,
        stdout_chunks: vec![],
        stderr_chunks: vec![],
        exit_code: 1,
        inject_receive_timeout_once: false,
        use_chunked_final_receive: false,
        fail_on_command: true,
    })
    .await;

    let exec = WinRmExecParams {
        conn: WinRmConnParams {
            host: "127.0.0.1".into(),
            port: Some(port),
            tls: Some(false),
            insecure_tls: false,
            username: "admin".into(),
            password: "pw".into(),
            domain: None,
            auth: WinRmAuth::Basic,
            timeout_secs: Some(10),
            message_encryption: MessageEncryption::Auto,
        },
        command: "whoami".into(),
        shell: WinRmShell::Cmd,
    };

    let err = winrm::exec_command(&exec).await.unwrap_err();
    assert!(format!("{err:#}").contains("Access is denied"));
    assert_eq!(
        log.lock().unwrap().shell_ids_deleted,
        vec!["SHELL-TEST-1234"],
        "DeleteShell MUST run even when ExecuteCommand returns a SOAP fault"
    );
}

#[test]
fn winrm_parsers_handle_single_item_arrays_and_clixml() {
    let procs = winrm::parse_win_processes_json(
        r#"{"pid":4242,"user":"-","cpu":12.3,"mem":1.5,"rss_kb":65536,"comm":"w3wp"}"#,
    )
    .unwrap();
    assert_eq!(procs.len(), 1);
    assert_eq!(procs[0].pid, 4242);
    assert_eq!(procs[0].comm, "w3wp");

    let svcs = winrm::parse_win_services_json(
        r#"[{"unit":"WinRM","load":"automatic","active":"active","sub":"running","desc":"Windows Remote Management"}]"#,
    )
    .unwrap();
    assert_eq!(svcs.len(), 1);
    assert_eq!(svcs[0].unit, "WinRM");

    let evts = winrm::parse_win_events_json(
        r#"{"time":"2026-12-05 12:00:00","level":"Error","provider":"Service Control Manager","id":7031,"message":"Service crashed"}"#,
    )
    .unwrap();
    assert_eq!(evts.len(), 1);
    assert_eq!(evts[0].id, 7031);

    let tasks = winrm::parse_win_tasks_json(
        r#"{"name":"Backup","path":"\\Ops\\","state":"Ready","last_run":"2026-12-05 01:00:00","next_run":"2026-12-06 01:00:00","last_result":0}"#,
    )
    .unwrap();
    assert_eq!(tasks.len(), 1);
    assert_eq!(tasks[0].name, "Backup");
    assert_eq!(tasks[0].last_result, 0);

    let iis = winrm::parse_win_iis_json(
        r#"{"available":true,"sites":{"name":"Default Web Site","id":1,"state":"Started","bindings":"http://*:80:","app_pool":"DefaultAppPool"},"app_pools":{"name":"DefaultAppPool","state":"Started","runtime":"v4.0"}}"#,
    )
    .unwrap();
    assert!(iis.available);
    assert_eq!(iis.sites.len(), 1);
    assert_eq!(iis.app_pools.len(), 1);

    // Progress-only CLIXML noise becomes empty; error CLIXML extracts readable error text.
    assert_eq!(
        winrm::clean_ps_stderr("#< CLIXML\n<Objs><Obj S=\"progress\">preparing</Obj></Objs>"),
        ""
    );
    assert_eq!(
        winrm::clean_ps_stderr(
            "#< CLIXML\n<Objs><S S=\"Error\">Boom &amp; fail_x000D__x000A_</S></Objs>"
        ),
        "Boom & fail"
    );
}

// ---------- 3. RDP Framebuffer zlib_bgra & Input Translation & Session Manager ----------

#[test]
fn rdp_frame_zlib_bgra_roundtrip_and_subrect_extraction() {
    // 1. Direct encode/decode round-trip.
    let raw_bgra: Vec<u8> = (0..(16 * 12 * 4)).map(|i| (i * 37 % 251) as u8).collect();
    let encoded = encode_zlib_bgra(&raw_bgra).expect("zlib_bgra encode");
    let decoded = decode_zlib_bgra(&encoded).expect("zlib_bgra decode");
    assert_eq!(decoded, raw_bgra);

    // 2. Sub-rectangle extraction from DecodedImage(BgrA32) updated via ActiveStage::composite_rgba32.
    let mut img = DecodedImage::new(PixelFormat::BgrA32, 16, 12);
    let mut stage = ActiveStageBuilder {
        static_channels: Default::default(),
        user_channel_id: 1001,
        io_channel_id: 1003,
        message_channel_id: None,
        share_id: 1,
        compression_type: None,
        enable_server_pointer: false,
        pointer_software_rendering: false,
    }
    .build();
    // Paint a 4x3 RGBA block at (2, 3)..(6, 6) with deterministic distinct colors.
    let mut rgba_block = Vec::with_capacity(4 * 3 * 4);
    for y in 0..3u8 {
        for x in 0..4u8 {
            rgba_block.extend_from_slice(&[10 + x * 20, 100 + y * 30, 200 - x * 10, 255]);
        }
    }
    let paint_rect = InclusiveRectangle {
        left: 2,
        top: 3,
        right: 5,
        bottom: 5,
    };
    let dirty = stage
        .composite_rgba32(
            &mut img,
            [(
                ExclusiveRectangle {
                    left: 2,
                    top: 3,
                    right: 6,
                    bottom: 6,
                },
                rgba_block,
            )],
        )
        .expect("composite_rgba32")
        .expect("dirty rect");
    assert_eq!(dirty, paint_rect);

    let frame: RdpFrameData = build_frame_event_data(&img, &paint_rect)
        .expect("build_frame_event_data")
        .expect("rect inside bounds");
    assert_eq!((frame.x, frame.y, frame.w, frame.h), (2, 3, 4, 3));
    assert_eq!((frame.fb_w, frame.fb_h), (16, 12));
    assert_eq!(frame.encoding, FRAME_ENCODING_ZLIB_BGRA);

    let unpacked = decode_zlib_bgra(&frame.data_b64).expect("inflate frame");
    assert_eq!(unpacked.len(), 4 * 3 * 4);
    // Verify RGBA -> BGRA channel order inside the tightly-packed sub-rectangle.
    assert_eq!(&unpacked[0..4], &[200, 100, 10, 255]);
    assert_eq!(&unpacked[4..8], &[190, 100, 30, 255]);

    // Out-of-bounds rectangle returns None without panicking.
    let oob = InclusiveRectangle {
        left: 30,
        top: 30,
        right: 35,
        bottom: 35,
    };
    assert!(build_frame_event_data(&img, &oob).unwrap().is_none());
}

#[test]
fn rdp_input_translation_and_desktop_size_normalization() {
    assert_eq!(normalize_desktop_size(100, 100), (200, 200));
    assert_eq!(normalize_desktop_size(1281, 720), (1280, 720));

    let mut db = InputDatabase::new();

    // Key press + release (extended via 0xE000 prefix).
    let ops = translate_input_operations(&RdpInputParams {
        session_id: "s1".into(),
        kind: "key".into(),
        scancode: Some(0xE053),
        extended: None,
        pressed: Some(true),
        text: None,
        ch: None,
        codepoint: None,
        x: None,
        y: None,
        button: None,
        delta: None,
        horizontal: None,
    })
    .unwrap();
    assert_eq!(db.apply(ops).len(), 1);

    // Unicode string sends press+release per character.
    let ops = translate_input_operations(&RdpInputParams {
        session_id: "s1".into(),
        kind: "unicode".into(),
        scancode: None,
        extended: None,
        pressed: None,
        text: Some("Hi中".into()),
        ch: None,
        codepoint: None,
        x: None,
        y: None,
        button: None,
        delta: None,
        horizontal: None,
    })
    .unwrap();
    assert_eq!(ops.len(), 6);
    assert_eq!(db.apply(ops).len(), 6);

    // Mouse move + button click + wheel.
    let ops = translate_input_operations(&RdpInputParams {
        session_id: "s1".into(),
        kind: "mouse_button".into(),
        scancode: None,
        extended: None,
        pressed: Some(true),
        text: None,
        ch: None,
        codepoint: None,
        x: Some(320),
        y: Some(240),
        button: Some(json!("right")),
        delta: None,
        horizontal: None,
    })
    .unwrap();
    assert_eq!(db.apply(ops).len(), 2);

    let ops = translate_input_operations(&RdpInputParams {
        session_id: "s1".into(),
        kind: "wheel".into(),
        scancode: None,
        extended: None,
        pressed: None,
        text: None,
        ch: None,
        codepoint: None,
        x: None,
        y: None,
        button: None,
        delta: Some(120),
        horizontal: Some(true),
    })
    .unwrap();
    assert_eq!(db.apply(ops).len(), 1);

    // Ctrl+Alt+Del produces 6 FastPath keyboard events cleanly.
    let ops = translate_input_operations(&RdpInputParams {
        session_id: "s1".into(),
        kind: "ctrl_alt_del".into(),
        scancode: None,
        extended: None,
        pressed: None,
        text: None,
        ch: None,
        codepoint: None,
        x: None,
        y: None,
        button: None,
        delta: None,
        horizontal: None,
    })
    .unwrap();
    assert_eq!(ops.len(), 6);
    assert!(db.apply(ops).len() >= 6);

    // Invalid kind returns clean error.
    let bad = translate_input_operations(&RdpInputParams {
        session_id: "s1".into(),
        kind: "teleport".into(),
        scancode: None,
        extended: None,
        pressed: None,
        text: None,
        ch: None,
        codepoint: None,
        x: None,
        y: None,
        button: None,
        delta: None,
        horizontal: None,
    });
    assert!(bad.is_err());
}

#[tokio::test]
async fn rdp_manager_invalid_endpoint_emits_error_and_closed_without_panicking() {
    init_crypto_provider();
    let (sink, mut rx) = channel_sink();
    let mgr = RdpManager::new(sink);

    // Validation errors fail synchronously without spawning.
    assert!(
        mgr.connect(RdpConnectParams {
            session_id: None,
            host: "".into(),
            port: 3389,
            username: "admin".into(),
            password: "pw".into(),
            domain: None,
            width: 1280,
            height: 800,
            insecure_tls: true,
        })
        .await
        .is_err()
    );

    // Disconnect / input on unknown session never panics.
    assert!(!mgr.disconnect("missing-session").await.unwrap().disconnected);
    assert!(
        mgr.send_input(RdpInputParams {
            session_id: "missing-session".into(),
            kind: "ctrl_alt_del".into(),
            scancode: None,
            extended: None,
            pressed: None,
            text: None,
            ch: None,
            codepoint: None,
            x: None,
            y: None,
            button: None,
            delta: None,
            horizontal: None,
        })
        .await
        .is_err()
    );

    // Obtain a guaranteed-closed loopback port by binding and dropping a listener.
    let closed_port = {
        let l = TcpListener::bind("127.0.0.1:0").await.unwrap();
        l.local_addr().unwrap().port()
    };

    let res = mgr
        .connect(RdpConnectParams {
            session_id: Some("bad-endpoint".into()),
            host: "127.0.0.1".into(),
            port: closed_port,
            username: "Administrator".into(),
            password: "secret".into(),
            domain: None,
            width: 1281,
            height: 720,
            insecure_tls: true,
        })
        .await
        .expect("connect returns session_id immediately");
    assert_eq!(res.session_id, "bad-endpoint");
    assert_eq!((res.width, res.height), (1280, 720));

    let mut events = Vec::new();
    for _ in 0..2 {
        let raw = tokio::time::timeout(Duration::from_secs(5), rx.recv())
            .await
            .expect("timed out waiting for rdp error/closed event")
            .expect("channel closed prematurely");
        let evt: PushEvent = serde_json::from_str(&raw).expect("valid PushEvent");
        events.push(evt);
    }

    assert_eq!(events[0].event, "rdp.error");
    assert_eq!(events[0].session_id, "bad-endpoint");
    assert!(!events[0].data["message"].as_str().unwrap_or("").is_empty());
    assert_eq!(events[1].event, "rdp.closed");
    assert_eq!(events[1].session_id, "bad-endpoint");
    assert_eq!(mgr.active_session_count(), 0);
}

#[tokio::test]
async fn rdp_manager_handles_garbage_tcp_peer_cleanly() {
    init_crypto_provider();
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    tokio::spawn(async move {
        if let Ok((mut s, _)) = listener.accept().await {
            let _ = s.write_all(b"NOT-AN-RDP-SERVER\r\n").await;
            let _ = s.shutdown().await;
        }
    });

    let (sink, mut rx) = channel_sink();
    let mgr = RdpManager::new(sink);
    let res = mgr
        .connect(RdpConnectParams {
            session_id: Some("bad-peer".into()),
            host: "127.0.0.1".into(),
            port,
            username: "Administrator".into(),
            password: "secret".into(),
            domain: None,
            width: 1024,
            height: 768,
            insecure_tls: true,
        })
        .await
        .unwrap();
    assert_eq!(res.session_id, "bad-peer");

    let e1: PushEvent = serde_json::from_str(
        &tokio::time::timeout(Duration::from_secs(5), rx.recv())
            .await
            .unwrap()
            .unwrap(),
    )
    .unwrap();
    let e2: PushEvent = serde_json::from_str(
        &tokio::time::timeout(Duration::from_secs(5), rx.recv())
            .await
            .unwrap()
            .unwrap(),
    )
    .unwrap();
    assert_eq!(e1.event, "rdp.error");
    assert_eq!(e2.event, "rdp.closed");
    assert_eq!(mgr.active_session_count(), 0);
}

#[tokio::test]
async fn rpc_end_to_end_winrm_over_ndjson() {
    init_crypto_provider();
    let (port, _log) = spawn_mock_winrm_server(MockWinRmBehavior {
        auth_mode: MockAuthMode::NtlmEncrypted,
        username: "admin".into(),
        password: "secret".into(),
        domain: Some("LAB".into()),
        stdout_chunks: vec![
            r#"[{"name":"DefaultTask","path":"\\","state":"Ready","last_run":"2026-12-05 00:00:00","next_run":"2026-12-06 00:00:00","last_result":0}]"#.into(),
        ],
        stderr_chunks: vec![],
        exit_code: 0,
        inject_receive_timeout_once: false,
        use_chunked_final_receive: false,
        fail_on_command: false,
    })
    .await;

    let (mut client_tx, server_rx) = tokio::io::duplex(16384);
    let (server_tx, client_rx) = tokio::io::duplex(16384);
    let srv = tokio::spawn(async move { serve_ndjson(BufReader::new(server_rx), server_tx).await });

    let req = json!({
        "id": 77,
        "method": "winrm.tasks",
        "params": {
            "host": "127.0.0.1",
            "port": port,
            "tls": false,
            "username": "admin",
            "password": "secret",
            "domain": "LAB",
            "auth": "ntlm",
            "timeout_secs": 15
        }
    });
    client_tx
        .write_all(format!("{req}\n").as_bytes())
        .await
        .unwrap();

    let mut reader = BufReader::new(client_rx);
    let mut line = String::new();
    reader.read_line(&mut line).await.unwrap();
    let resp: RpcResponse = serde_json::from_str(line.trim()).unwrap();
    assert_eq!(resp.id, 77);
    assert!(resp.ok, "unexpected error: {:?}", resp.error);
    let tasks = resp.result.unwrap();
    assert_eq!(tasks.as_array().unwrap().len(), 1);
    assert_eq!(tasks[0]["name"], "DefaultTask");
    assert_eq!(tasks[0]["last_result"], 0);

    client_tx
        .write_all(b"{\"id\":78,\"method\":\"shutdown\",\"params\":{}}\n")
        .await
        .unwrap();
    line.clear();
    reader.read_line(&mut line).await.unwrap();
    let shut: RpcResponse = serde_json::from_str(line.trim()).unwrap();
    assert_eq!(shut.id, 78);
    assert!(shut.ok);

    srv.await.unwrap().unwrap();
}

#[tokio::test]
async fn winrm_host_crlf_rejected_and_rdp_frame_async_and_bounded_queue() {
    // 1. Reject CR/LF/control/whitespace in WinRM host to prevent HTTP header CRLF injection
    for bad_host in [
        "127.0.0.1\r\nX-Injected: yes",
        "127.0.0.1\nEvil: 1",
        "127.0.0.1\0",
        "host with space",
    ] {
        let p = WinRmConnParams {
            host: bad_host.into(),
            port: Some(5985),
            tls: Some(false),
            insecure_tls: false,
            username: "admin".into(),
            password: "pw".into(),
            domain: None,
            auth: WinRmAuth::Ntlm,
            timeout_secs: Some(5),
            message_encryption: MessageEncryption::Auto,
        };
        assert!(
            p.validate().is_err(),
            "host '{bad_host:?}' must fail validation"
        );
    }

    // 2. build_frame_event_data_async (spawn_blocking) matches build_frame_event_data
    let img = DecodedImage::new(PixelFormat::BgrA32, 8, 4);
    let paint_rect = InclusiveRectangle {
        left: 0,
        top: 0,
        right: 3,
        bottom: 1,
    };
    let sync_frame = build_frame_event_data(&img, &paint_rect).unwrap().unwrap();
    let async_frame = build_frame_event_data_async(&img, &paint_rect)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(sync_frame, async_frame);
    assert_eq!(decode_zlib_bgra(&async_frame.data_b64).unwrap().len(), 4 * 2 * 4);

    // 3. OutboundSink drops oldest superseded frames under backpressure (strictly bounded)
    //    while preserving RPC responses.
    let (sink, mut rx) = channel_sink();
    let mut dropped_any = false;
    for seq in 0..(MAX_QUEUED_RDP_FRAMES * 4) {
        let evt = PushEvent::new("rdp.frame", "s1", json!({ "seq": seq }));
        if sink.send_frame_event(&evt) {
            dropped_any = true;
        }
        assert!(sink.queued_frame_count() <= MAX_QUEUED_RDP_FRAMES);
    }
    assert!(
        dropped_any,
        "burst exceeding MAX_QUEUED_RDP_FRAMES must evict superseded frames"
    );
    sink.send_response(&RpcResponse::ok(99, json!({ "pong": true })));

    let mut saw_resp = false;
    let mut frame_count = 0usize;
    let mut last_seq = None;
    let deadline = tokio::time::Instant::now() + Duration::from_secs(2);
    while tokio::time::Instant::now() < deadline {
        match tokio::time::timeout(Duration::from_millis(50), rx.recv()).await {
            Ok(Some(line)) => {
                let v: serde_json::Value = serde_json::from_str(&line).unwrap();
                if v.get("id").and_then(|x| x.as_u64()) == Some(99) {
                    saw_resp = true;
                } else if v.get("event").and_then(|x| x.as_str()) == Some("rdp.frame") {
                    frame_count += 1;
                    last_seq = v["data"]["seq"].as_u64();
                }
            }
            _ => break,
        }
    }
    assert!(saw_resp, "control RpcResponse must never be dropped");
    assert!(frame_count <= MAX_QUEUED_RDP_FRAMES + 1);
    assert_eq!(
        last_seq,
        Some((MAX_QUEUED_RDP_FRAMES * 4 - 1) as u64),
        "newest frame must be preserved when oldest superseded frames are evicted"
    );
}
