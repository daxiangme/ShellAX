//! Dedicated single-connection persistent HTTP/1.1 Keep-Alive client over TCP or Rustls TLS.
//!
//! NTLM over HTTP is connection-oriented (bound to a single TCP/TLS socket), so using an explicit
//! persistent HTTP/1.1 transport avoids connection-pool rotation and accidental HTTP/2 upgrades.

use std::sync::Arc;
use std::time::Duration;

use anyhow::{anyhow, bail, Context, Result};
use tokio::io::{AsyncBufReadExt, AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt, BufReader};
use tokio::net::TcpStream;
use tokio_rustls::rustls::pki_types::ServerName;
use tokio_rustls::TlsConnector;

const MAX_RESPONSE_BODY: usize = 64 * 1024 * 1024; // 64 MiB safety limit
const MAX_HEADER_LINES: usize = 256;

#[derive(Debug, Clone)]
pub struct HttpResponse {
    pub status: u16,
    pub headers: Vec<(String, String)>,
    pub body: Vec<u8>,
    pub connection_close: bool,
}

impl HttpResponse {
    /// Return the first header value matching `name` (case-insensitive).
    pub fn header(&self, name: &str) -> Option<&str> {
        self.headers
            .iter()
            .find(|(k, _)| k.eq_ignore_ascii_case(name))
            .map(|(_, v)| v.as_str())
    }

    /// Return all header values matching `name` (case-insensitive).
    pub fn headers_all<'a>(&'a self, name: &'a str) -> Vec<&'a str> {
        self.headers
            .iter()
            .filter(|(k, _)| k.eq_ignore_ascii_case(name))
            .map(|(_, v)| v.as_str())
            .collect()
    }
}

enum Stream {
    Plain(BufReader<TcpStream>),
    Tls(Box<BufReader<tokio_rustls::client::TlsStream<TcpStream>>>),
}

impl Stream {
    async fn write_all_flush(&mut self, bytes: &[u8]) -> std::io::Result<()> {
        match self {
            Stream::Plain(r) => {
                r.get_mut().write_all(bytes).await?;
                r.get_mut().flush().await
            }
            Stream::Tls(r) => {
                r.get_mut().write_all(bytes).await?;
                r.get_mut().flush().await
            }
        }
    }

    async fn read_response(&mut self) -> Result<HttpResponse> {
        match self {
            Stream::Plain(r) => read_http1_response(r).await,
            Stream::Tls(r) => read_http1_response(r).await,
        }
    }
}

/// Persistent single-socket HTTP/1.1 Keep-Alive connection.
pub struct Http1Conn {
    host: String,
    port: u16,
    tls: bool,
    insecure_tls: bool,
    stream: Option<Stream>,
}

impl Http1Conn {
    pub fn new(host: String, port: u16, tls: bool, insecure_tls: bool) -> Self {
        Self {
            host,
            port,
            tls,
            insecure_tls,
            stream: None,
        }
    }

    pub fn host_header(&self) -> String {
        let host_fmt = if self.host.contains(':') && !self.host.starts_with('[') {
            format!("[{}]", self.host)
        } else {
            self.host.clone()
        };
        let default_port = if self.tls { 443 } else { 80 };
        if self.port == default_port {
            host_fmt
        } else {
            format!("{host_fmt}:{}", self.port)
        }
    }

    pub fn endpoint_url(&self, path: &str) -> String {
        let scheme = if self.tls { "https" } else { "http" };
        let host_fmt = if self.host.contains(':') && !self.host.starts_with('[') {
            format!("[{}]", self.host)
        } else {
            self.host.clone()
        };
        format!("{scheme}://{host_fmt}:{}{path}", self.port)
    }

    pub fn is_connected(&self) -> bool {
        self.stream.is_some()
    }

    pub fn close(&mut self) {
        self.stream = None;
    }

    pub async fn ensure_connected(&mut self, timeout: Duration) -> Result<()> {
        if self.stream.is_some() {
            return Ok(());
        }
        let addr = format!("{}:{}", self.host, self.port);
        let tcp = tokio::time::timeout(timeout, TcpStream::connect(&addr))
            .await
            .map_err(|_| anyhow!("WinRM TCP connect to {addr} timed out after {}s", timeout.as_secs()))?
            .with_context(|| format!("WinRM TCP connect to {addr} failed"))?;
        let _ = tcp.set_nodelay(true);

        if self.tls {
            let validation = if self.insecure_tls {
                ironrdp_tls::CertificateValidation::DangerouslyAcceptInvalidCertificate
            } else {
                ironrdp_tls::CertificateValidation::Strict
            };
            let tls_cfg = ironrdp_tls::rustls_client_config(validation, &self.host, None)
                .map_err(|e| anyhow!("failed to build WinRM TLS config: {e}"))?;
            let server_name = ServerName::try_from(self.host.clone())
                .map_err(|e| anyhow!("invalid TLS server name '{}': {e}", self.host))?;
            let connector = TlsConnector::from(Arc::new(tls_cfg));
            let tls_stream = tokio::time::timeout(timeout, connector.connect(server_name, tcp))
                .await
                .map_err(|_| anyhow!("WinRM TLS handshake with {addr} timed out"))?
                .with_context(|| format!("WinRM TLS handshake with {addr} failed"))?;
            self.stream = Some(Stream::Tls(Box::new(BufReader::new(tls_stream))));
        } else {
            self.stream = Some(Stream::Plain(BufReader::new(tcp)));
        }
        Ok(())
    }

    /// Send an HTTP/1.1 POST request over this connection and read the full response.
    pub async fn post(
        &mut self,
        path: &str,
        extra_headers: &[(&str, &str)],
        body: &[u8],
        timeout: Duration,
    ) -> Result<HttpResponse> {
        self.ensure_connected(timeout).await?;

        let mut req_buf = Vec::with_capacity(512 + body.len());
        req_buf.extend_from_slice(format!("POST {path} HTTP/1.1\r\n").as_bytes());
        req_buf.extend_from_slice(format!("Host: {}\r\n", self.host_header()).as_bytes());
        req_buf.extend_from_slice(b"User-Agent: ShellAX-WinOps/0.1\r\n");
        req_buf.extend_from_slice(b"Connection: Keep-Alive\r\n");
        req_buf.extend_from_slice(format!("Content-Length: {}\r\n", body.len()).as_bytes());
        for (k, v) in extra_headers {
            req_buf.extend_from_slice(format!("{k}: {v}\r\n").as_bytes());
        }
        req_buf.extend_from_slice(b"\r\n");
        req_buf.extend_from_slice(body);

        let stream = self
            .stream
            .as_mut()
            .ok_or_else(|| anyhow!("WinRM connection closed unexpectedly"))?;

        let res = tokio::time::timeout(timeout, async {
            stream
                .write_all_flush(&req_buf)
                .await
                .context("write WinRM HTTP request")?;
            stream.read_response().await
        })
        .await;

        match res {
            Ok(Ok(resp)) => {
                if resp.connection_close {
                    self.stream = None;
                }
                Ok(resp)
            }
            Ok(Err(e)) => {
                self.stream = None;
                Err(e)
            }
            Err(_) => {
                self.stream = None;
                Err(anyhow!(
                    "WinRM HTTP request timed out after {}s",
                    timeout.as_secs()
                ))
            }
        }
    }
}

async fn read_http1_response<S: AsyncRead + AsyncWrite + Unpin>(
    reader: &mut BufReader<S>,
) -> Result<HttpResponse> {
    // Handle optional 100-continue interim responses transparently.
    loop {
        let mut status_line = String::new();
        let n = reader
            .read_line(&mut status_line)
            .await
            .context("read HTTP status line")?;
        if n == 0 {
            bail!("WinRM server closed connection before sending HTTP status");
        }
        let status_line_trimmed = status_line.trim_end_matches(['\r', '\n']);
        let mut parts = status_line_trimmed.splitn(3, ' ');
        let version = parts
            .next()
            .ok_or_else(|| anyhow!("malformed HTTP status line: {status_line_trimmed}"))?;
        let status_str = parts
            .next()
            .ok_or_else(|| anyhow!("missing HTTP status code: {status_line_trimmed}"))?;
        let status: u16 = status_str
            .parse()
            .with_context(|| format!("invalid HTTP status code '{status_str}'"))?;

        let mut headers = Vec::new();
        for _ in 0..MAX_HEADER_LINES {
            let mut line = String::new();
            let hn = reader.read_line(&mut line).await.context("read HTTP header")?;
            if hn == 0 {
                bail!("unexpected EOF while reading HTTP response headers");
            }
            let trimmed = line.trim_end_matches(['\r', '\n']);
            if trimmed.is_empty() {
                break;
            }
            if let Some((k, v)) = trimmed.split_once(':') {
                headers.push((k.trim().to_string(), v.trim().to_string()));
            }
        }

        if status == 100 {
            continue;
        }

        let mut connection_close = version.eq_ignore_ascii_case("HTTP/1.0");
        let mut is_chunked = false;
        let mut content_length: Option<usize> = None;

        for (k, v) in &headers {
            if k.eq_ignore_ascii_case("connection") {
                if v.to_ascii_lowercase().contains("close") {
                    connection_close = true;
                } else if v.to_ascii_lowercase().contains("keep-alive") {
                    connection_close = false;
                }
            } else if k.eq_ignore_ascii_case("transfer-encoding") {
                if v.to_ascii_lowercase().contains("chunked") {
                    is_chunked = true;
                }
            } else if k.eq_ignore_ascii_case("content-length") {
                if let Ok(len) = v.trim().parse::<usize>() {
                    content_length = Some(len);
                }
            }
        }

        let body = if status == 204 || status == 304 || (100..200).contains(&status) {
            Vec::new()
        } else if is_chunked {
            read_chunked_body(reader).await?
        } else if let Some(len) = content_length {
            if len > MAX_RESPONSE_BODY {
                bail!("WinRM HTTP response Content-Length ({len}) exceeds limit");
            }
            let mut buf = vec![0u8; len];
            reader
                .read_exact(&mut buf)
                .await
                .context("read HTTP response body")?;
            buf
        } else if connection_close {
            let mut buf = Vec::new();
            let mut limited = reader.take((MAX_RESPONSE_BODY + 1) as u64);
            limited
                .read_to_end(&mut buf)
                .await
                .context("read HTTP response body until EOF")?;
            if buf.len() > MAX_RESPONSE_BODY {
                bail!("WinRM HTTP response body exceeds limit");
            }
            buf
        } else {
            Vec::new()
        };

        return Ok(HttpResponse {
            status,
            headers,
            body,
            connection_close,
        });
    }
}

async fn read_chunked_body<S: AsyncRead + Unpin>(reader: &mut BufReader<S>) -> Result<Vec<u8>> {
    let mut out = Vec::new();
    loop {
        let mut size_line = String::new();
        let n = reader
            .read_line(&mut size_line)
            .await
            .context("read HTTP chunk size")?;
        if n == 0 {
            bail!("unexpected EOF while reading chunked HTTP body");
        }
        let hex_part = size_line
            .trim()
            .split(';')
            .next()
            .unwrap_or("")
            .trim();
        let chunk_len = usize::from_str_radix(hex_part, 16)
            .with_context(|| format!("invalid HTTP chunk size '{hex_part}'"))?;
        if chunk_len == 0 {
            // Drain optional trailer headers until empty line.
            loop {
                let mut trailer = String::new();
                let tn = reader.read_line(&mut trailer).await?;
                if tn == 0 || trailer == "\r\n" || trailer == "\n" {
                    break;
                }
            }
            break;
        }
        if out.len().saturating_add(chunk_len) > MAX_RESPONSE_BODY {
            bail!("chunked HTTP response exceeds maximum allowed size");
        }
        let start = out.len();
        out.resize(start + chunk_len, 0);
        reader
            .read_exact(&mut out[start..])
            .await
            .context("read HTTP chunk payload")?;

        // Consume trailing CRLF after chunk payload.
        let mut crlf = String::new();
        let _ = reader.read_line(&mut crlf).await?;
    }
    Ok(out)
}
