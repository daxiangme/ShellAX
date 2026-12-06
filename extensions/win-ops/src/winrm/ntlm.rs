//! Pure-Rust NTLMv2 HTTP authentication & WinRM SPNEGO message encryption (`[MS-WSMV]` 2.2.9.1)
//! powered by `sspi::Ntlm`.

use anyhow::{anyhow, bail, Context, Result};
use base64::Engine as _;
use sspi::{
    AuthIdentity, BufferType, ClientRequestFlags, CredentialUse, DataRepresentation,
    EncryptionFlags, Ntlm, SecurityBuffer, SecurityBufferRef, SecurityStatus, Sspi, SspiImpl,
    Username,
};

pub const ENCRYPTED_BOUNDARY: &str = "Encrypted Boundary";
pub const SPNEGO_PROTOCOL: &str = "application/HTTP-SPNEGO-session-encrypted";

/// Client-side NTLMv2 authentication and message sealing context bound to one WinRM HTTP socket.
pub struct NtlmHttpContext {
    ntlm: Ntlm,
    cred_handle: <Ntlm as SspiImpl>::CredentialsHandle,
    target_spn: String,
    authenticated: bool,
}

impl NtlmHttpContext {
    pub fn new(
        username: &str,
        password: &str,
        domain: Option<&str>,
        target_host: &str,
    ) -> Result<Self> {
        let mut ntlm = Ntlm::new();

        let clean_domain = domain.map(str::trim).filter(|s| !s.is_empty());
        let parsed_user = if let Some(d) = clean_domain {
            // If user passed "DOMAIN\\user", strip duplicate prefix.
            let raw_user = username
                .split_once('\\')
                .map(|(_, u)| u)
                .unwrap_or(username);
            Username::new(raw_user, Some(d))
                .map_err(|e| anyhow!("invalid NTLM username/domain: {e}"))?
        } else if let Some((d, u)) = username.split_once('\\') {
            Username::new(u, Some(d)).map_err(|e| anyhow!("invalid NTLM DOMAIN\\user: {e}"))?
        } else {
            Username::parse(username).map_err(|e| anyhow!("invalid NTLM username: {e}"))?
        };

        let identity = AuthIdentity {
            username: parsed_user,
            password: password.to_string().into(),
        };

        let acq = ntlm
            .acquire_credentials_handle()
            .with_credential_use(CredentialUse::Outbound)
            .with_auth_data(&identity)
            .execute(&mut ntlm)
            .map_err(|e| anyhow!("NTLM acquire_credentials_handle failed: {e}"))?;

        Ok(Self {
            ntlm,
            cred_handle: acq.credentials_handle,
            target_spn: format!("HTTP/{target_host}"),
            authenticated: false,
        })
    }

    pub fn is_authenticated(&self) -> bool {
        self.authenticated
    }

    /// Generate NTLM Type 1 (Negotiate) token as Base64.
    pub fn create_negotiate_b64(&mut self) -> Result<String> {
        let mut output = vec![SecurityBuffer::new(Vec::new(), BufferType::Token)];
        let flags = ClientRequestFlags::CONFIDENTIALITY
            | ClientRequestFlags::INTEGRITY
            | ClientRequestFlags::REPLAY_DETECT
            | ClientRequestFlags::SEQUENCE_DETECT
            | ClientRequestFlags::ALLOCATE_MEMORY;

        let mut builder = self
            .ntlm
            .initialize_security_context()
            .with_credentials_handle(&mut self.cred_handle)
            .with_context_requirements(flags)
            .with_target_data_representation(DataRepresentation::Native)
            .with_target_name(&self.target_spn)
            .with_output(&mut output);

        let result = self
            .ntlm
            .initialize_security_context_impl(&mut builder)
            .map_err(|e| anyhow!("NTLM Type1 negotiate failed: {e}"))?
            .resolve_to_result()
            .map_err(|e| anyhow!("NTLM Type1 resolve failed: {e}"))?;

        if matches!(
            result.status,
            SecurityStatus::CompleteAndContinue | SecurityStatus::CompleteNeeded
        ) {
            self.ntlm
                .complete_auth_token(&mut output)
                .map_err(|e| anyhow!("NTLM Type1 complete_auth_token failed: {e}"))?;
        }

        let token = &output[0].buffer;
        if token.is_empty() {
            bail!("NTLM Type1 negotiate produced empty token");
        }
        Ok(base64::engine::general_purpose::STANDARD.encode(token))
    }

    /// Process server NTLM Type 2 (Challenge) Base64 token and produce Type 3 (Authenticate) Base64 token.
    pub fn process_challenge_b64(&mut self, challenge_b64: &str) -> Result<String> {
        let challenge_bytes = base64::engine::general_purpose::STANDARD
            .decode(challenge_b64.trim())
            .context("decode base64 NTLM Type2 challenge")?;

        let mut input = vec![SecurityBuffer::new(challenge_bytes, BufferType::Token)];
        let mut output = vec![SecurityBuffer::new(Vec::new(), BufferType::Token)];
        let flags = ClientRequestFlags::CONFIDENTIALITY
            | ClientRequestFlags::INTEGRITY
            | ClientRequestFlags::REPLAY_DETECT
            | ClientRequestFlags::SEQUENCE_DETECT
            | ClientRequestFlags::ALLOCATE_MEMORY;

        let mut builder = self
            .ntlm
            .initialize_security_context()
            .with_credentials_handle(&mut self.cred_handle)
            .with_context_requirements(flags)
            .with_target_data_representation(DataRepresentation::Native)
            .with_target_name(&self.target_spn)
            .with_input(&mut input)
            .with_output(&mut output);

        let result = self
            .ntlm
            .initialize_security_context_impl(&mut builder)
            .map_err(|e| anyhow!("NTLM Type3 authenticate failed: {e}"))?
            .resolve_to_result()
            .map_err(|e| anyhow!("NTLM Type3 resolve failed: {e}"))?;

        if matches!(
            result.status,
            SecurityStatus::CompleteAndContinue | SecurityStatus::CompleteNeeded
        ) {
            self.ntlm
                .complete_auth_token(&mut output)
                .map_err(|e| anyhow!("NTLM Type3 complete_auth_token failed: {e}"))?;
        }

        let token = &output[0].buffer;
        if token.is_empty() {
            bail!("NTLM Type3 authenticate produced empty token");
        }
        self.authenticated = true;
        Ok(base64::engine::general_purpose::STANDARD.encode(token))
    }

    /// Wrap a SOAP XML payload into a WinRM `multipart/encrypted` HTTP body (`[MS-WSMV]` 2.2.9.1).
    pub fn seal_soap_message(&mut self, soap_xml: &[u8]) -> Result<(String, Vec<u8>)> {
        let mut sig = vec![0u8; sspi::ntlm::SIGNATURE_SIZE];
        let mut ciphertext = soap_xml.to_vec();
        let mut buffers = [
            SecurityBufferRef::token_buf(&mut sig),
            SecurityBufferRef::data_buf(&mut ciphertext),
        ];

        self.ntlm
            .encrypt_message(EncryptionFlags::empty(), &mut buffers)
            .map_err(|e| anyhow!("NTLM encrypt_message failed: {e}"))?;

        let content_type = format!(
            "multipart/encrypted;protocol=\"{SPNEGO_PROTOCOL}\";boundary=\"{ENCRYPTED_BOUNDARY}\""
        );

        let mut body = Vec::with_capacity(256 + 4 + sig.len() + ciphertext.len());
        body.extend_from_slice(format!("--{ENCRYPTED_BOUNDARY}\r\n").as_bytes());
        body.extend_from_slice(format!("\tContent-Type: {SPNEGO_PROTOCOL}\r\n").as_bytes());
        body.extend_from_slice(
            format!(
                "\tOriginalContent: type=application/soap+xml;charset=UTF-8;Length={}\r\n",
                soap_xml.len()
            )
            .as_bytes(),
        );
        body.extend_from_slice(format!("--{ENCRYPTED_BOUNDARY}\r\n").as_bytes());
        body.extend_from_slice(b"\tContent-Type: application/octet-stream\r\n");
        body.extend_from_slice(&(sig.len() as u32).to_le_bytes());
        body.extend_from_slice(&sig);
        body.extend_from_slice(&ciphertext);
        body.extend_from_slice(format!("--{ENCRYPTED_BOUNDARY}--\r\n").as_bytes());

        Ok((content_type, body))
    }

    /// Decrypt a WinRM `multipart/encrypted` HTTP response body back into SOAP XML bytes.
    pub fn unseal_soap_message(&mut self, content_type: &str, body: &[u8]) -> Result<Vec<u8>> {
        let boundary = extract_boundary(content_type).unwrap_or(ENCRYPTED_BOUNDARY);
        let delim = format!("--{boundary}");
        let delim_bytes = delim.as_bytes();

        let parts = split_bytes(body, delim_bytes);
        let mut expected_len: Option<usize> = None;
        let mut sealed_payload: Option<&[u8]> = None;

        for part in parts {
            // Skip empty preamble and closing "--" epilogue.
            if part.is_empty() || part.starts_with(b"--") {
                continue;
            }
            let part = strip_leading_crlf(part);
            if let Ok(text) = std::str::from_utf8(part) {
                if text
                    .to_ascii_lowercase()
                    .contains("originalcontent:")
                {
                    if let Some(len) = extract_original_length(text) {
                        expected_len = Some(len);
                    }
                }
            }
            if let Some(octets) = extract_octet_stream_part(part) {
                sealed_payload = Some(octets);
            }
        }

        let raw = sealed_payload
            .ok_or_else(|| anyhow!("WinRM multipart/encrypted response missing octet-stream part"))?;
        if raw.len() < 4 {
            bail!("WinRM encrypted payload too short (< 4 bytes)");
        }
        let sig_len = u32::from_le_bytes(raw[..4].try_into().unwrap()) as usize;
        if 4 + sig_len > raw.len() {
            bail!("WinRM encrypted signature length ({sig_len}) exceeds payload");
        }
        let mut sig = raw[4..4 + sig_len].to_vec();
        let rest = &raw[4 + sig_len..];

        let mut ciphertext = if let Some(orig_len) = expected_len {
            if rest.len() < orig_len {
                bail!(
                    "WinRM encrypted ciphertext shorter than OriginalContent Length ({} < {})",
                    rest.len(),
                    orig_len
                );
            }
            rest[..orig_len].to_vec()
        } else {
            // Strip optional CRLF right before the closing boundary when OriginalContent wasn't sent.
            let trimmed = rest
                .strip_suffix(b"\r\n")
                .or_else(|| rest.strip_suffix(b"\n"))
                .unwrap_or(rest);
            trimmed.to_vec()
        };

        let mut buffers = [
            SecurityBufferRef::token_buf(&mut sig),
            SecurityBufferRef::data_buf(&mut ciphertext),
        ];

        self.ntlm
            .decrypt_message(&mut buffers)
            .map_err(|e| anyhow!("NTLM decrypt_message failed: {e}"))?;

        Ok(ciphertext)
    }
}

/// Parse `WWW-Authenticate` header(s) to extract an NTLM challenge token if present.
/// Supports both `NTLM <b64>` and comma-separated challenges.
pub fn parse_ntlm_challenge<'a>(www_auth_headers: &[&'a str]) -> Option<Option<&'a str>> {
    let mut ntlm_offered = false;
    for header in www_auth_headers {
        for segment in header.split(',') {
            let s = segment.trim();
            if s.eq_ignore_ascii_case("NTLM") {
                ntlm_offered = true;
            } else if s.len() > 5 && s[..5].eq_ignore_ascii_case("NTLM ") {
                let tok = s[5..].trim();
                if !tok.is_empty() {
                    return Some(Some(tok));
                }
                ntlm_offered = true;
            }
        }
    }
    if ntlm_offered {
        Some(None)
    } else {
        None
    }
}

/// Check if any `WWW-Authenticate` header advertises `Basic` auth.
pub fn offers_basic_auth(www_auth_headers: &[&str]) -> bool {
    www_auth_headers.iter().any(|h| {
        h.split(',').any(|seg| {
            let s = seg.trim();
            s.eq_ignore_ascii_case("basic")
                || (s.len() > 6 && s[..6].eq_ignore_ascii_case("basic "))
        })
    })
}

/// Build an HTTP `Authorization: Basic ...` header value.
pub fn basic_auth_header(username: &str, password: &str, domain: Option<&str>) -> String {
    let user = match domain.map(str::trim).filter(|s| !s.is_empty()) {
        Some(d) if !username.contains('\\') && !username.contains('@') => {
            format!("{d}\\{username}")
        }
        _ => username.to_string(),
    };
    let raw = format!("{user}:{password}");
    format!(
        "Basic {}",
        base64::engine::general_purpose::STANDARD.encode(raw.as_bytes())
    )
}

fn extract_boundary(content_type: &str) -> Option<&str> {
    for param in content_type.split(';') {
        let p = param.trim();
        if p.len() > 9 && p[..9].eq_ignore_ascii_case("boundary=") {
            let val = p[9..].trim().trim_matches('"');
            if !val.is_empty() {
                return Some(val);
            }
        }
    }
    None
}

fn extract_original_length(part_text: &str) -> Option<usize> {
    for line in part_text.lines() {
        let lower = line.to_ascii_lowercase();
        if let Some(pos) = lower.find("length=") {
            let rest = &line[pos + 7..];
            let digits: String = rest.chars().take_while(|c| c.is_ascii_digit()).collect();
            if let Ok(n) = digits.parse::<usize>() {
                return Some(n);
            }
        }
    }
    None
}

fn strip_leading_crlf(bytes: &[u8]) -> &[u8] {
    if let Some(rest) = bytes.strip_prefix(b"\r\n") {
        rest
    } else if let Some(rest) = bytes.strip_prefix(b"\n") {
        rest
    } else {
        bytes
    }
}

fn extract_octet_stream_part(part: &[u8]) -> Option<&[u8]> {
    // Look for the Content-Type: application/octet-stream line; MS-WSMV puts binary payload right
    // after the line ending (no mandatory blank line, though we also tolerate an extra CRLF).
    let line_end = part.iter().position(|&b| b == b'\n')?;
    let header_line = std::str::from_utf8(&part[..line_end]).ok()?;
    if !header_line
        .to_ascii_lowercase()
        .contains("application/octet-stream")
    {
        return None;
    }
    let after = &part[line_end + 1..];
    // If an HTTP proxy/server inserted a standard MIME blank line before the binary payload, skip it
    // ONLY when the remaining bytes start with "\r\n" AND aren't valid 4-byte length header.
    // Standard MS-WSMV starts directly with `[u32 LE sig_len]` (typically `[0x10, 0x00, 0x00, 0x00]`),
    // which never starts with `\r\n` (`0x0D, 0x0A`).
    let payload = if let Some(rest) = after.strip_prefix(b"\r\n") {
        rest
    } else if let Some(rest) = after.strip_prefix(b"\n") {
        rest
    } else {
        after
    };
    Some(payload)
}

fn split_bytes<'a>(haystack: &'a [u8], needle: &[u8]) -> Vec<&'a [u8]> {
    if needle.is_empty() {
        return vec![haystack];
    }
    let mut parts = Vec::new();
    let mut start = 0usize;
    let mut i = 0usize;
    while i + needle.len() <= haystack.len() {
        if &haystack[i..i + needle.len()] == needle {
            parts.push(&haystack[start..i]);
            i += needle.len();
            start = i;
        } else {
            i += 1;
        }
    }
    parts.push(&haystack[start..]);
    parts
}
