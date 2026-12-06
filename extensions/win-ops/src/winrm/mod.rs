//! Pure-Rust WinRM / WS-Man client and structured Windows Server Ops queries.

pub mod http;
pub mod ntlm;
pub mod soap;

use std::time::{Duration, Instant};

use anyhow::{anyhow, bail, Context, Result};
use base64::Engine as _;
use serde::Deserialize;
use tracing::{debug, warn};

use crate::protocol::{
    MessageEncryption, WinDisk, WinEventRow, WinIisInfo, WinIisPool, WinIisSite, WinProcess,
    WinRmAuth, WinRmConnParams, WinRmExecParams, WinRmExecResult, WinRmShell, WinRmTestResult,
    WinService, WinStats, WinTaskRow,
};
use http::Http1Conn;
use ntlm::{basic_auth_header, offers_basic_auth, parse_ntlm_challenge, NtlmHttpContext};
use soap::{
    build_command_xml, build_create_shell_xml, build_delete_shell_xml, build_receive_xml,
    build_signal_xml, parse_command_response, parse_create_shell_response, parse_receive_response,
    parse_soap_fault, SIGNAL_TERMINATE, SOAP_CONTENT_TYPE,
};

const WSMAN_PATH: &str = "/wsman";
const RECEIVE_POLL_TIMEOUT_SECS: u64 = 15;
/// Maximum bytes captured per stream (stdout / stderr) in a single WinRM command execution.
pub const MAX_WINRM_OUTPUT_BYTES: usize = 8 * 1024 * 1024;
const OUTPUT_TRUNCATED_MARKER: &[u8] = b"\n[output truncated: exceeded 8 MB limit]\n";

fn append_capped(buf: &mut Vec<u8>, chunk: &[u8], limit: usize, truncated: &mut bool) {
    if buf.len() >= limit {
        if !chunk.is_empty() {
            *truncated = true;
        }
        return;
    }
    let rem = limit - buf.len();
    if chunk.len() > rem {
        buf.extend_from_slice(&chunk[..rem]);
        *truncated = true;
    } else {
        buf.extend_from_slice(chunk);
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ActiveAuth {
    None,
    Basic,
    Ntlm { encrypt_messages: bool },
}

/// Stateful WS-Man HTTP/HTTPS client bound to a single persistent HTTP/1.1 connection.
pub struct WinRmClient {
    conn: WinRmConnParams,
    http: Http1Conn,
    active_auth: ActiveAuth,
    ntlm: Option<NtlmHttpContext>,
    timeout: Duration,
}

impl WinRmClient {
    pub fn new(conn: WinRmConnParams, default_timeout_secs: u64) -> Result<Self> {
        conn.validate()?;
        let tls = conn.effective_tls();
        let port = conn.effective_port();
        let timeout = Duration::from_secs(conn.effective_timeout_secs(default_timeout_secs));
        let http = Http1Conn::new(conn.host.clone(), port, tls, conn.insecure_tls);
        Ok(Self {
            conn,
            http,
            active_auth: ActiveAuth::None,
            ntlm: None,
            timeout,
        })
    }

    fn endpoint_url(&self) -> String {
        self.http.endpoint_url(WSMAN_PATH)
    }

    fn should_encrypt_ntlm(&self) -> bool {
        match self.conn.message_encryption {
            MessageEncryption::Always => true,
            MessageEncryption::Never => false,
            // Over HTTP (5985), Windows WinRM requires SPNEGO/NTLM message encryption by default;
            // over HTTPS (5986), TLS already encrypts the channel.
            MessageEncryption::Auto => !self.conn.effective_tls(),
        }
    }

    /// Execute a SOAP exchange over the persistent HTTP/1.1 connection, performing Basic or NTLMv2
    /// authentication transparently (and re-authenticating if the server closes the socket).
    pub async fn send_soap(&mut self, soap_xml: &str) -> Result<String> {
        // First request (or re-auth after connection drop).
        for attempt in 0..2 {
            if !self.http.is_connected() && matches!(self.active_auth, ActiveAuth::Ntlm { .. }) {
                self.active_auth = ActiveAuth::None;
                self.ntlm = None;
            }

            let resp = match self.active_auth {
                ActiveAuth::None => match self.conn.auth {
                    WinRmAuth::Basic => {
                        self.active_auth = ActiveAuth::Basic;
                        self.send_basic(soap_xml).await?
                    }
                    WinRmAuth::Ntlm => self.authenticate_ntlm_and_send(soap_xml, false).await?,
                    WinRmAuth::Auto => {
                        // Never silently downgrade Auto -> Basic over plaintext HTTP (tls == false);
                        // only allow automatic Basic fallback when protected by TLS, or when the
                        // caller explicitly configured `auth = "basic"`.
                        let allow_basic_fallback = self.conn.effective_tls();
                        self.authenticate_ntlm_and_send(soap_xml, allow_basic_fallback)
                            .await?
                    }
                },
                ActiveAuth::Basic => self.send_basic(soap_xml).await?,
                ActiveAuth::Ntlm { encrypt_messages } => {
                    self.send_ntlm_authenticated(soap_xml, encrypt_messages)
                        .await?
                }
            };

            if resp.status == 401 && attempt == 0 {
                debug!("WinRM server returned 401 on established connection; re-authenticating");
                self.http.close();
                self.active_auth = ActiveAuth::None;
                self.ntlm = None;
                continue;
            }

            return self.decode_soap_response(resp);
        }

        bail!("WinRM authentication failed (401 Unauthorized)")
    }

    async fn send_basic(&mut self, soap_xml: &str) -> Result<http::HttpResponse> {
        let auth = basic_auth_header(
            &self.conn.username,
            &self.conn.password,
            self.conn.domain.as_deref(),
        );
        self.http
            .post(
                WSMAN_PATH,
                &[
                    ("Authorization", auth.as_str()),
                    ("Content-Type", SOAP_CONTENT_TYPE),
                ],
                soap_xml.as_bytes(),
                self.timeout,
            )
            .await
    }

    async fn authenticate_ntlm_and_send(
        &mut self,
        soap_xml: &str,
        allow_basic_fallback: bool,
    ) -> Result<http::HttpResponse> {
        let mut ctx = NtlmHttpContext::new(
            &self.conn.username,
            &self.conn.password,
            self.conn.domain.as_deref(),
            &self.conn.host,
        )?;
        let type1_b64 = ctx.create_negotiate_b64()?;
        let auth_t1 = format!("NTLM {type1_b64}");

        // Step 1: Send NTLM Type 1 (Negotiate) with empty body to obtain Type 2 challenge.
        let r1 = self
            .http
            .post(
                WSMAN_PATH,
                &[("Authorization", auth_t1.as_str())],
                &[],
                self.timeout,
            )
            .await?;

        if r1.status != 401 {
            // Unlikely, unless server allowed anonymous or rejected early.
            return Ok(r1);
        }

        let www_auth = r1.headers_all("WWW-Authenticate");
        let challenge_b64 = match parse_ntlm_challenge(&www_auth) {
            Some(Some(tok)) => tok.to_string(),
            _ => {
                if offers_basic_auth(&www_auth) {
                    if allow_basic_fallback {
                        debug!("WinRM server advertised Basic without NTLM; falling back to Basic auth");
                        self.active_auth = ActiveAuth::Basic;
                        return self.send_basic(soap_xml).await;
                    }
                    if self.conn.auth == WinRmAuth::Auto && !self.conn.effective_tls() {
                        bail!(
                            "refusing to downgrade WinRM Auto authentication to cleartext Basic over HTTP; enable TLS (HTTPS) or explicitly select Basic authentication"
                        );
                    }
                }
                bail!(
                    "WinRM server did not return an NTLM Type2 challenge (WWW-Authenticate: {:?})",
                    www_auth
                );
            }
        };

        // Step 2: Compute NTLM Type 3 (Authenticate) token.
        let type3_b64 = ctx.process_challenge_b64(&challenge_b64)?;
        let auth_t3 = format!("NTLM {type3_b64}");
        let want_encrypt = self.should_encrypt_ntlm();

        // Step 3: Send Type 3 with the SOAP message (sealed if HTTP+NTLM encryption is active).
        let (resp, used_encrypt) = if want_encrypt {
            let (ct, body) = ctx.seal_soap_message(soap_xml.as_bytes())?;
            let r = self
                .http
                .post(
                    WSMAN_PATH,
                    &[
                        ("Authorization", auth_t3.as_str()),
                        ("Content-Type", ct.as_str()),
                    ],
                    &body,
                    self.timeout,
                )
                .await?;
            // If a non-Windows mock or unencrypted-only endpoint rejects multipart/encrypted (415),
            // retry cleanly in plaintext mode when MessageEncryption::Auto is selected.
            if r.status == 415 && self.conn.message_encryption == MessageEncryption::Auto {
                debug!("WinRM endpoint returned 415 for multipart/encrypted; retrying plain SOAP over NTLM");
                self.http.close();
                let mut plain_ctx = NtlmHttpContext::new(
                    &self.conn.username,
                    &self.conn.password,
                    self.conn.domain.as_deref(),
                    &self.conn.host,
                )?;
                let t1 = format!("NTLM {}", plain_ctx.create_negotiate_b64()?);
                let rr1 = self
                    .http
                    .post(WSMAN_PATH, &[("Authorization", t1.as_str())], &[], self.timeout)
                    .await?;
                let www2 = rr1.headers_all("WWW-Authenticate");
                let ch2 = match parse_ntlm_challenge(&www2) {
                    Some(Some(t)) => t.to_string(),
                    _ => bail!("WinRM NTLM retry failed to receive Type2 challenge"),
                };
                let t3 = format!("NTLM {}", plain_ctx.process_challenge_b64(&ch2)?);
                let rr2 = self
                    .http
                    .post(
                        WSMAN_PATH,
                        &[
                            ("Authorization", t3.as_str()),
                            ("Content-Type", SOAP_CONTENT_TYPE),
                        ],
                        soap_xml.as_bytes(),
                        self.timeout,
                    )
                    .await?;
                ctx = plain_ctx;
                (rr2, false)
            } else {
                (r, true)
            }
        } else {
            let r = self
                .http
                .post(
                    WSMAN_PATH,
                    &[
                        ("Authorization", auth_t3.as_str()),
                        ("Content-Type", SOAP_CONTENT_TYPE),
                    ],
                    soap_xml.as_bytes(),
                    self.timeout,
                )
                .await?;
            (r, false)
        };

        if resp.status == 401 {
            let www = resp.headers_all("WWW-Authenticate");
            if offers_basic_auth(&www) {
                if allow_basic_fallback {
                    debug!("NTLM returned 401; falling back to Basic auth");
                    self.http.close();
                    self.active_auth = ActiveAuth::Basic;
                    return self.send_basic(soap_xml).await;
                }
                if self.conn.auth == WinRmAuth::Auto && !self.conn.effective_tls() {
                    bail!(
                        "refusing to downgrade WinRM Auto authentication to cleartext Basic over HTTP after NTLM 401; enable TLS (HTTPS) or explicitly select Basic authentication"
                    );
                }
            }
            bail!("WinRM NTLM authentication rejected (401 Unauthorized)");
        }

        self.active_auth = ActiveAuth::Ntlm {
            encrypt_messages: used_encrypt,
        };
        self.ntlm = Some(ctx);
        Ok(resp)
    }

    async fn send_ntlm_authenticated(
        &mut self,
        soap_xml: &str,
        encrypt_messages: bool,
    ) -> Result<http::HttpResponse> {
        if encrypt_messages {
            let ctx = self
                .ntlm
                .as_mut()
                .ok_or_else(|| anyhow!("missing NTLM context for encrypted WinRM request"))?;
            let (ct, body) = ctx.seal_soap_message(soap_xml.as_bytes())?;
            self.http
                .post(WSMAN_PATH, &[("Content-Type", ct.as_str())], &body, self.timeout)
                .await
        } else {
            self.http
                .post(
                    WSMAN_PATH,
                    &[("Content-Type", SOAP_CONTENT_TYPE)],
                    soap_xml.as_bytes(),
                    self.timeout,
                )
                .await
        }
    }

    fn decode_soap_response(&mut self, resp: http::HttpResponse) -> Result<String> {
        let ct = resp.header("Content-Type").unwrap_or("").to_string();
        let raw_xml = if ct.to_ascii_lowercase().starts_with("multipart/encrypted") {
            let ctx = self
                .ntlm
                .as_mut()
                .ok_or_else(|| anyhow!("received encrypted WinRM response without NTLM context"))?;
            let decrypted = ctx.unseal_soap_message(&ct, &resp.body)?;
            String::from_utf8_lossy(&decrypted).into_owned()
        } else {
            String::from_utf8_lossy(&resp.body).into_owned()
        };

        if resp.status >= 400 && parse_soap_fault(&raw_xml).is_none() {
            let snippet = raw_xml.trim().chars().take(300).collect::<String>();
            if snippet.is_empty() {
                bail!("WinRM HTTP error {}", resp.status);
            }
            bail!("WinRM HTTP {}: {snippet}", resp.status);
        }

        Ok(raw_xml)
    }

    /// Run a command through the full WS-Man shell lifecycle:
    /// `CreateShell` -> `ExecuteCommand` -> loop `Receive` -> `DeleteShell` (always cleaned up!).
    pub async fn run_command(
        &mut self,
        command: &str,
        arguments: &[&str],
        skip_cmd_shell: bool,
    ) -> Result<WinRmExecResult> {
        let start = Instant::now();
        let deadline = start + self.timeout;
        let url = self.endpoint_url();

        // 1. CreateShell
        let create_xml = build_create_shell_xml(&url, self.timeout.as_secs().min(60));
        let create_resp = self
            .send_soap(&create_xml)
            .await
            .context("WinRM CreateShell failed")?;
        let shell_id = parse_create_shell_response(&create_resp)?;

        // 2. Execute + Receive inside a closure/block so DeleteShell ALWAYS runs afterward.
        let exec_res = self
            .exec_in_shell(&url, &shell_id, command, arguments, skip_cmd_shell, deadline)
            .await;

        // 3. Always DeleteShell so we never leak Windows WinRS shells.
        let delete_xml = build_delete_shell_xml(&url, &shell_id);
        if let Err(e) = self.send_soap(&delete_xml).await {
            warn!(shell_id = %shell_id, "WinRM DeleteShell cleanup failed: {e:#}");
        }

        let (stdout_bytes, stderr_bytes, exit_code) = exec_res?;
        let stdout = String::from_utf8_lossy(&stdout_bytes).into_owned();
        let stderr = clean_ps_stderr(&String::from_utf8_lossy(&stderr_bytes));

        Ok(WinRmExecResult {
            stdout,
            stderr,
            exit_code,
            duration_ms: start.elapsed().as_millis() as u64,
        })
    }

    async fn exec_in_shell(
        &mut self,
        url: &str,
        shell_id: &str,
        command: &str,
        arguments: &[&str],
        skip_cmd_shell: bool,
        deadline: Instant,
    ) -> Result<(Vec<u8>, Vec<u8>, i32)> {
        let rem = deadline
            .saturating_duration_since(Instant::now())
            .as_secs()
            .clamp(1, 60);
        let cmd_xml = build_command_xml(url, shell_id, command, arguments, skip_cmd_shell, rem);
        let cmd_resp = self
            .send_soap(&cmd_xml)
            .await
            .context("WinRM ExecuteCommand failed")?;
        let command_id = parse_command_response(&cmd_resp)?;

        let mut stdout = Vec::new();
        let mut stderr = Vec::new();
        let mut stdout_truncated = false;
        let mut stderr_truncated = false;
        let mut exit_code = 0i32;

        loop {
            let remaining = deadline.saturating_duration_since(Instant::now());
            if remaining.is_zero() {
                // Best-effort terminate signal before DeleteShell.
                let sig = build_signal_xml(url, shell_id, &command_id, SIGNAL_TERMINATE);
                let _ = self.send_soap(&sig).await;
                bail!(
                    "WinRM command timed out after {}s",
                    self.timeout.as_secs()
                );
            }

            let op_secs = remaining.as_secs().clamp(1, RECEIVE_POLL_TIMEOUT_SECS);
            let recv_xml = build_receive_xml(url, shell_id, &command_id, op_secs);
            let recv_resp = self
                .send_soap(&recv_xml)
                .await
                .context("WinRM Receive failed")?;

            if let Some(fault) = parse_soap_fault(&recv_resp) {
                if fault.is_operation_timeout {
                    // Normal WS-Man poll timeout while command is still running; retry until deadline.
                    continue;
                }
                bail!("WinRM Receive fault: {}", fault.reason);
            }

            let outcome = parse_receive_response(&recv_resp)?;
            append_capped(
                &mut stdout,
                &outcome.stdout,
                MAX_WINRM_OUTPUT_BYTES,
                &mut stdout_truncated,
            );
            append_capped(
                &mut stderr,
                &outcome.stderr,
                MAX_WINRM_OUTPUT_BYTES,
                &mut stderr_truncated,
            );
            if let Some(code) = outcome.exit_code {
                exit_code = code;
            }
            if outcome.done {
                break;
            }
        }

        if stdout_truncated {
            stdout.extend_from_slice(OUTPUT_TRUNCATED_MARKER);
        }
        if stderr_truncated {
            stderr.extend_from_slice(OUTPUT_TRUNCATED_MARKER);
        }

        // Send terminate signal per MS-WSMV hygiene to release the command resource cleanly.
        let sig = build_signal_xml(url, shell_id, &command_id, SIGNAL_TERMINATE);
        let _ = self.send_soap(&sig).await;

        Ok((stdout, stderr, exit_code))
    }

    /// Run a PowerShell script via UTF-16LE Base64 `-EncodedCommand` with UTF-8 output encoding.
    pub async fn run_powershell(&mut self, script: &str) -> Result<WinRmExecResult> {
        let encoded = encode_powershell_script(script);
        self.run_command(
            "powershell.exe",
            &[
                "-NoProfile",
                "-NonInteractive",
                "-ExecutionPolicy",
                "Bypass",
                "-OutputFormat",
                "Text",
                "-EncodedCommand",
                &encoded,
            ],
            true,
        )
        .await
    }
}

/// Encode a PowerShell script as UTF-16LE Base64 with UTF-8 output & silenced progress stream.
pub fn encode_powershell_script(script: &str) -> String {
    let wrapped = format!(
        "$ProgressPreference='SilentlyContinue';\
         [Console]::OutputEncoding=[System.Text.Encoding]::UTF8;\
         $OutputEncoding=[System.Text.Encoding]::UTF8;\
         {script}"
    );
    let bytes: Vec<u8> = wrapped
        .encode_utf16()
        .flat_map(u16::to_le_bytes)
        .collect();
    base64::engine::general_purpose::STANDARD.encode(bytes)
}

/// Strip noisy PowerShell `#< CLIXML` progress blocks from stderr when they contain no real errors.
pub fn clean_ps_stderr(raw: &str) -> String {
    let trimmed = raw.trim();
    if !trimmed.starts_with("#< CLIXML") {
        return raw.to_string();
    }
    // Extract <S S="Error">...</S> text if any; otherwise suppress progress-only CLIXML.
    let mut errors = Vec::new();
    let mut rest = trimmed;
    while let Some(pos) = rest.find("S=\"Error\">") {
        let after = &rest[pos + 10..];
        if let Some(end) = after.find("</S>") {
            let chunk = after[..end]
                .replace("_x000D__x000A_", "\n")
                .replace("&lt;", "<")
                .replace("&gt;", ">")
                .replace("&amp;", "&");
            errors.push(chunk);
            rest = &after[end + 4..];
        } else {
            break;
        }
    }
    errors.join("").trim().to_string()
}

// ---------- High-level RPC entrypoints ----------

pub async fn test_connection(conn: &WinRmConnParams) -> Result<WinRmTestResult> {
    let t0 = Instant::now();
    let mut client = WinRmClient::new(conn.clone(), 15)?;
    let script = r#"$os=Get-CimInstance Win32_OperatingSystem;@{hostname=$env:COMPUTERNAME;os_caption=[string]$os.Caption;ps_version=$PSVersionTable.PSVersion.ToString()}|ConvertTo-Json -Compress"#;
    let res = client.run_powershell(script).await?;
    let latency_ms = t0.elapsed().as_millis() as u64;

    if res.exit_code != 0 && find_json_payload(&res.stdout).is_none() {
        bail!(
            "WinRM test command failed (exit {}): {}",
            res.exit_code,
            non_empty_or(&res.stderr, &res.stdout)
        );
    }

    #[derive(Deserialize)]
    struct TestJson {
        #[serde(default)]
        hostname: String,
        #[serde(default)]
        os_caption: String,
        #[serde(default)]
        ps_version: String,
    }

    let json_str = find_json_payload(&res.stdout)
        .ok_or_else(|| anyhow!("WinRM test returned non-JSON output: {}", res.stdout.trim()))?;
    let parsed: TestJson = serde_json::from_str(json_str)
        .with_context(|| format!("parse winrm.test JSON: {json_str}"))?;

    Ok(WinRmTestResult {
        hostname: parsed.hostname,
        os_caption: parsed.os_caption,
        ps_version: parsed.ps_version,
        latency_ms,
    })
}

pub async fn exec_command(params: &WinRmExecParams) -> Result<WinRmExecResult> {
    if params.command.trim().is_empty() {
        bail!("winrm.exec command must not be empty");
    }
    let mut client = WinRmClient::new(params.conn.clone(), 60)?;
    match params.shell {
        WinRmShell::PowerShell => client.run_powershell(&params.command).await,
        WinRmShell::Cmd => client.run_command(&params.command, &[], false).await,
    }
}

const WIN_STATS_SCRIPT: &str = r#"$os=Get-CimInstance Win32_OperatingSystem;$cs=Get-CimInstance Win32_ComputerSystem;$cpu=(Get-CimInstance Win32_Processor|Measure-Object -Property LoadPercentage -Average).Average;$up=[int][math]::Max(0,((Get-Date)-$os.LastBootUpTime).TotalSeconds);$st=[uint64][math]::Max(0,[int64]$os.TotalVirtualMemorySize-[int64]$os.TotalVisibleMemorySize);$sf=[uint64][math]::Max(0,[int64]$os.FreeVirtualMemory-[int64]$os.FreePhysicalMemory);$disks=@(Get-CimInstance Win32_LogicalDisk -Filter 'DriveType=3'|ForEach-Object{$sz=[uint64][math]::Floor($_.Size/1024);$fr=[uint64][math]::Floor($_.FreeSpace/1024);$u=$sz-$fr;@{mount=$_.DeviceID;size_kb=$sz;used_kb=$u;pct=$(if($sz -gt 0){[int][math]::Round($u*100/$sz)}else{0})}});@{cpu=$cpu;cpus=[int]$cs.NumberOfLogicalProcessors;mem_total_kb=[uint64]$os.TotalVisibleMemorySize;mem_avail_kb=[uint64]$os.FreePhysicalMemory;swap_total_kb=$st;swap_free_kb=$sf;uptime_secs=$up;disks=$disks}|ConvertTo-Json -Compress -Depth 4"#;

pub async fn fetch_stats(conn: &WinRmConnParams) -> Result<WinStats> {
    let mut client = WinRmClient::new(conn.clone(), 20)?;
    let res = client.run_powershell(WIN_STATS_SCRIPT).await?;
    parse_win_stats_json(&res.stdout)
        .with_context(|| format!("parse winrm.stats output (exit {}): {}", res.exit_code, non_empty_or(&res.stderr, &res.stdout)))
}

pub async fn fetch_processes(conn: &WinRmConnParams, limit: u32) -> Result<Vec<WinProcess>> {
    let cap = limit.clamp(1, 500);
    let script = format!(
        r#"$mem=(Get-CimInstance Win32_OperatingSystem).TotalVisibleMemorySize;@(Get-Process|Sort-Object -Property CPU -Descending|Select-Object -First {cap}|ForEach-Object{{$rss=[uint64][math]::Floor($_.WorkingSet64/1024);$mp=if($mem -gt 0){{[math]::Round($rss*100/$mem,1)}}else{{0}};@{{pid=[uint32]$_.Id;user='-';cpu=[math]::Round([double]($_.CPU),1);mem=$mp;rss_kb=$rss;comm=$_.ProcessName}}}})|ConvertTo-Json -Compress"#
    );
    let mut client = WinRmClient::new(conn.clone(), 20)?;
    let res = client.run_powershell(&script).await?;
    parse_win_processes_json(&res.stdout)
        .with_context(|| format!("parse winrm.processes output (exit {}): {}", res.exit_code, non_empty_or(&res.stderr, &res.stdout)))
}

const WIN_SERVICES_SCRIPT: &str = r#"@(Get-Service|Select-Object -First 200|ForEach-Object{$st=$_.Status.ToString().ToLower();@{unit=$_.Name;load=$_.StartType.ToString().ToLower();active=$(if($st -eq 'running'){'active'}else{'inactive'});sub=$st;desc=$_.DisplayName}})|ConvertTo-Json -Compress"#;

pub async fn fetch_services(conn: &WinRmConnParams) -> Result<Vec<WinService>> {
    let mut client = WinRmClient::new(conn.clone(), 20)?;
    let res = client.run_powershell(WIN_SERVICES_SCRIPT).await?;
    parse_win_services_json(&res.stdout)
        .with_context(|| format!("parse winrm.services output (exit {}): {}", res.exit_code, non_empty_or(&res.stderr, &res.stdout)))
}

pub async fn fetch_events(
    conn: &WinRmConnParams,
    log_name: &str,
    level: Option<&str>,
    max_events: u32,
) -> Result<Vec<WinEventRow>> {
    let clean_log = validate_log_name(log_name)?;
    let max = max_events.clamp(1, 500);
    let level_filter = match level.map(str::trim).filter(|s| !s.is_empty()) {
        Some(l) => {
            let num = parse_event_level(l)?;
            format!(";Level={num}")
        }
        None => String::new(),
    };
    let script = format!(
        r#"try{{$ev=Get-WinEvent -FilterHashtable @{{LogName='{clean_log}'{level_filter}}} -MaxEvents {max} -ErrorAction Stop;@($ev|ForEach-Object{{$msg=if($_.Message){{$_.Message.Trim()}}else{{''}};if($msg.Length -gt 400){{$msg=$msg.Substring(0,400)}};@{{time=$_.TimeCreated.ToString('yyyy-MM-dd HH:mm:ss');level=[string]$_.LevelDisplayName;provider=[string]$_.ProviderName;id=[uint32]$_.Id;message=$msg}}}})|ConvertTo-Json -Compress}}catch{{'[]'}}"#
    );
    let mut client = WinRmClient::new(conn.clone(), 25)?;
    let res = client.run_powershell(&script).await?;
    parse_win_events_json(&res.stdout)
        .with_context(|| format!("parse winrm.events output (exit {}): {}", res.exit_code, non_empty_or(&res.stderr, &res.stdout)))
}

const WIN_TASKS_SCRIPT: &str = r#"try{@(Get-ScheduledTask|Select-Object -First 200|ForEach-Object{$info=$null;try{$info=Get-ScheduledTaskInfo -TaskName $_.TaskName -TaskPath $_.TaskPath -ErrorAction SilentlyContinue}catch{};$lr=if($info -and $info.LastRunTime -and $info.LastRunTime.Year -gt 1999){$info.LastRunTime.ToString('yyyy-MM-dd HH:mm:ss')}else{''};$nr=if($info -and $info.NextRunTime -and $info.NextRunTime.Year -gt 1999){$info.NextRunTime.ToString('yyyy-MM-dd HH:mm:ss')}else{''};$lres=if($info){[int64]$info.LastTaskResult}else{0};@{name=[string]$_.TaskName;path=[string]$_.TaskPath;state=[string]$_.State;last_run=$lr;next_run=$nr;last_result=$lres}})|ConvertTo-Json -Compress}catch{'[]'}"#;

pub async fn fetch_tasks(conn: &WinRmConnParams) -> Result<Vec<WinTaskRow>> {
    let mut client = WinRmClient::new(conn.clone(), 30)?;
    let res = client.run_powershell(WIN_TASKS_SCRIPT).await?;
    parse_win_tasks_json(&res.stdout)
        .with_context(|| format!("parse winrm.tasks output (exit {}): {}", res.exit_code, non_empty_or(&res.stderr, &res.stdout)))
}

const WIN_IIS_SCRIPT: &str = r#"if(-not (Get-Module -ListAvailable -Name WebAdministration)){@{available=$false;sites=@();app_pools=@()}|ConvertTo-Json -Compress;exit 0};try{Import-Module WebAdministration -ErrorAction Stop;$sites=@(Get-Website|ForEach-Object{$b=@($_.Bindings.Collection|ForEach-Object{$_.protocol+'://'+$_.bindingInformation}) -join ', ';@{name=[string]$_.Name;id=[uint32]$_.Id;state=[string]$_.State;bindings=$b;app_pool=[string]$_.applicationPool}});$pools=@(Get-ChildItem IIS:\AppPools|ForEach-Object{@{name=[string]$_.Name;state=[string]$_.State;runtime=[string]$_.managedRuntimeVersion}});@{available=$true;sites=$sites;app_pools=$pools}|ConvertTo-Json -Compress -Depth 4}catch{@{available=$false;sites=@();app_pools=@()}|ConvertTo-Json -Compress}"#;

pub async fn fetch_iis(conn: &WinRmConnParams) -> Result<WinIisInfo> {
    let mut client = WinRmClient::new(conn.clone(), 25)?;
    let res = client.run_powershell(WIN_IIS_SCRIPT).await?;
    parse_win_iis_json(&res.stdout)
        .with_context(|| format!("parse winrm.iis output (exit {}): {}", res.exit_code, non_empty_or(&res.stderr, &res.stdout)))
}

// ---------- Tolerant PowerShell JSON parsers ----------

fn non_empty_or<'a>(primary: &'a str, fallback: &'a str) -> &'a str {
    let p = primary.trim();
    if !p.is_empty() {
        p
    } else {
        fallback.trim()
    }
}

fn validate_log_name(name: &str) -> Result<String> {
    let trimmed = name.trim();
    if trimmed.is_empty() || trimmed.len() > 128 {
        bail!("invalid Windows Event Log name");
    }
    if !trimmed
        .chars()
        .all(|c| c.is_ascii_alphanumeric() || " -_/.:".contains(c))
    {
        bail!("invalid characters in Windows Event Log name '{trimmed}'");
    }
    Ok(trimmed.to_string())
}

fn parse_event_level(level: &str) -> Result<u8> {
    if let Ok(n) = level.parse::<u8>() {
        if (1..=5).contains(&n) {
            return Ok(n);
        }
    }
    match level.to_ascii_lowercase().as_str() {
        "critical" | "crit" => Ok(1),
        "error" | "err" => Ok(2),
        "warning" | "warn" => Ok(3),
        "information" | "info" => Ok(4),
        "verbose" | "debug" => Ok(5),
        _ => bail!("invalid event log level '{level}' (expected Critical/Error/Warning/Information/Verbose or 1..5)"),
    }
}

fn find_json_payload(out: &str) -> Option<&str> {
    let t = out.trim().trim_start_matches('\u{feff}');
    if t.starts_with('{') || t.starts_with('[') {
        return Some(t);
    }
    for line in t.lines() {
        let l = line.trim();
        if l.starts_with('{') || l.starts_with('[') {
            return Some(l);
        }
    }
    None
}

fn deserialize_one_or_many<'de, D, T>(deserializer: D) -> std::result::Result<Vec<T>, D::Error>
where
    D: serde::Deserializer<'de>,
    T: Deserialize<'de>,
{
    #[derive(Deserialize)]
    #[serde(untagged)]
    enum OneOrMany<T> {
        Many(Vec<T>),
        One(T),
        Null,
    }
    match Option::<OneOrMany<T>>::deserialize(deserializer)? {
        Some(OneOrMany::Many(v)) => Ok(v),
        Some(OneOrMany::One(x)) => Ok(vec![x]),
        Some(OneOrMany::Null) | None => Ok(Vec::new()),
    }
}

fn parse_json_array<T: for<'de> Deserialize<'de>>(out: &str) -> Result<Vec<T>> {
    let trimmed = out.trim().trim_start_matches('\u{feff}');
    if trimmed.is_empty() || trimmed == "null" {
        return Ok(Vec::new());
    }
    let json = find_json_payload(trimmed)
        .ok_or_else(|| anyhow!("expected JSON array/object payload"))?;
    if json.starts_with('[') {
        Ok(serde_json::from_str(json)?)
    } else if json.starts_with('{') {
        Ok(vec![serde_json::from_str(json)?])
    } else {
        bail!("unexpected JSON token")
    }
}

pub fn parse_win_stats_json(out: &str) -> Result<WinStats> {
    #[derive(Deserialize)]
    struct DiskRaw {
        #[serde(alias = "DeviceID")]
        mount: String,
        #[serde(default)]
        size_kb: u64,
        #[serde(default)]
        used_kb: u64,
        #[serde(default)]
        pct: u8,
    }
    #[derive(Deserialize)]
    struct StatsRaw {
        #[serde(default)]
        cpu: Option<f32>,
        #[serde(default)]
        cpus: u32,
        #[serde(default)]
        mem_total_kb: u64,
        #[serde(default)]
        mem_avail_kb: u64,
        #[serde(default)]
        swap_total_kb: u64,
        #[serde(default)]
        swap_free_kb: u64,
        #[serde(default)]
        uptime_secs: u64,
        #[serde(default, deserialize_with = "deserialize_one_or_many")]
        disks: Vec<DiskRaw>,
    }

    let json = find_json_payload(out).ok_or_else(|| anyhow!("missing JSON object in stats output"))?;
    let raw: StatsRaw = serde_json::from_str(json)?;
    Ok(WinStats {
        cpu: raw.cpu.map(|v| v.clamp(0.0, 100.0)),
        cpus: raw.cpus,
        mem_total_kb: raw.mem_total_kb,
        mem_avail_kb: raw.mem_avail_kb,
        swap_total_kb: raw.swap_total_kb,
        swap_free_kb: raw.swap_free_kb,
        uptime_secs: raw.uptime_secs,
        disks: raw
            .disks
            .into_iter()
            .map(|d| WinDisk {
                mount: d.mount,
                size_kb: d.size_kb,
                used_kb: d.used_kb,
                pct: d.pct.min(100),
            })
            .collect(),
    })
}

pub fn parse_win_processes_json(out: &str) -> Result<Vec<WinProcess>> {
    #[derive(Deserialize)]
    struct ProcRaw {
        #[serde(alias = "Id")]
        pid: u32,
        #[serde(default)]
        user: String,
        #[serde(default, alias = "CPU")]
        cpu: Option<f32>,
        #[serde(default)]
        mem: Option<f32>,
        #[serde(default)]
        rss_kb: u64,
        #[serde(alias = "ProcessName")]
        comm: String,
    }
    let rows: Vec<ProcRaw> = parse_json_array(out)?;
    Ok(rows
        .into_iter()
        .map(|r| WinProcess {
            pid: r.pid,
            user: if r.user.trim().is_empty() {
                "-".to_string()
            } else {
                r.user
            },
            cpu: r.cpu.unwrap_or(0.0),
            mem: r.mem.unwrap_or(0.0),
            rss_kb: r.rss_kb,
            comm: r.comm,
        })
        .collect())
}

pub fn parse_win_services_json(out: &str) -> Result<Vec<WinService>> {
    #[derive(Deserialize)]
    struct SvcRaw {
        #[serde(alias = "Name")]
        unit: String,
        #[serde(default, alias = "StartType")]
        load: String,
        #[serde(default)]
        active: String,
        #[serde(default, alias = "Status")]
        sub: String,
        #[serde(default, alias = "DisplayName")]
        desc: String,
    }
    let rows: Vec<SvcRaw> = parse_json_array(out)?;
    Ok(rows
        .into_iter()
        .map(|r| {
            let sub = if r.sub.is_empty() {
                "unknown".to_string()
            } else {
                r.sub.to_ascii_lowercase()
            };
            let active = if !r.active.is_empty() {
                r.active
            } else if sub == "running" {
                "active".to_string()
            } else {
                "inactive".to_string()
            };
            WinService {
                unit: r.unit,
                load: r.load,
                active,
                sub,
                desc: r.desc,
            }
        })
        .collect())
}

pub fn parse_win_events_json(out: &str) -> Result<Vec<WinEventRow>> {
    #[derive(Deserialize)]
    struct EventRaw {
        #[serde(default)]
        time: String,
        #[serde(default)]
        level: String,
        #[serde(default)]
        provider: String,
        #[serde(default)]
        id: u32,
        #[serde(default)]
        message: String,
    }
    let rows: Vec<EventRaw> = parse_json_array(out)?;
    Ok(rows
        .into_iter()
        .map(|r| WinEventRow {
            time: r.time,
            level: r.level,
            provider: r.provider,
            id: r.id,
            message: r.message,
        })
        .collect())
}

pub fn parse_win_tasks_json(out: &str) -> Result<Vec<WinTaskRow>> {
    #[derive(Deserialize)]
    #[serde(untagged)]
    enum IntOrStr {
        Int(i64),
        Str(String),
    }
    impl IntOrStr {
        fn as_i64(&self) -> i64 {
            match self {
                IntOrStr::Int(n) => *n,
                IntOrStr::Str(s) => s.trim().parse::<i64>().unwrap_or(0),
            }
        }
    }
    #[derive(Deserialize)]
    struct TaskRaw {
        #[serde(default)]
        name: String,
        #[serde(default)]
        path: String,
        #[serde(default)]
        state: String,
        #[serde(default)]
        last_run: String,
        #[serde(default)]
        next_run: String,
        #[serde(default)]
        last_result: Option<IntOrStr>,
    }
    let rows: Vec<TaskRaw> = parse_json_array(out)?;
    Ok(rows
        .into_iter()
        .map(|r| WinTaskRow {
            name: r.name,
            path: r.path,
            state: r.state,
            last_run: r.last_run,
            next_run: r.next_run,
            last_result: r.last_result.as_ref().map_or(0, IntOrStr::as_i64),
        })
        .collect())
}

pub fn parse_win_iis_json(out: &str) -> Result<WinIisInfo> {
    #[derive(Deserialize)]
    struct SiteRaw {
        #[serde(default)]
        name: String,
        #[serde(default)]
        id: u64,
        #[serde(default)]
        state: String,
        #[serde(default)]
        bindings: String,
        #[serde(default)]
        app_pool: String,
    }
    #[derive(Deserialize)]
    struct PoolRaw {
        #[serde(default)]
        name: String,
        #[serde(default)]
        state: String,
        #[serde(default)]
        runtime: String,
    }
    #[derive(Deserialize)]
    struct IisRaw {
        #[serde(default)]
        available: bool,
        #[serde(default, deserialize_with = "deserialize_one_or_many")]
        sites: Vec<SiteRaw>,
        #[serde(default, deserialize_with = "deserialize_one_or_many")]
        app_pools: Vec<PoolRaw>,
    }
    let json = find_json_payload(out).ok_or_else(|| anyhow!("missing JSON object in IIS output"))?;
    let raw: IisRaw = serde_json::from_str(json)?;
    Ok(WinIisInfo {
        available: raw.available,
        sites: raw
            .sites
            .into_iter()
            .map(|s| WinIisSite {
                name: s.name,
                id: s.id,
                state: s.state,
                bindings: s.bindings,
                app_pool: s.app_pool,
            })
            .collect(),
        app_pools: raw
            .app_pools
            .into_iter()
            .map(|p| WinIisPool {
                name: p.name,
                state: p.state,
                runtime: p.runtime,
            })
            .collect(),
    })
}
