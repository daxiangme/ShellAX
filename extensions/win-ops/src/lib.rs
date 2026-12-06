//! `shellax-ext-winops` — Native Windows Server & Ops Suite sidecar for ShellAX.
//!
//! Provides:
//! - Pure-Rust WinRM / WS-Man client (HTTP/HTTPS, Basic & NTLMv2 auth + SPNEGO sealing)
//! - Structured Windows Server Ops RPCs (stats, processes, services, event logs, scheduled tasks, IIS)
//! - Embedded IronRDP client (TLS + NLA/CredSSP, BGRA framebuffer + zlib dirty rect streaming, FastPath input, DisplayControl resize)

pub mod protocol;
pub mod rdp;
pub mod rpc;
pub mod winrm;

/// Install the process-wide Rustls crypto provider (idempotent).
pub fn init_crypto_provider() {
    let _ = tokio_rustls::rustls::crypto::aws_lc_rs::default_provider().install_default();
}
