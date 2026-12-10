use std::fs::OpenOptions;
use std::io::Write;
use std::path::Path;
use std::sync::Arc;

use anyhow::{Context, Result};
use rustls::pki_types::{CertificateDer, PrivateKeyDer};
use rustls::ServerConfig as RustlsServerConfig;
use shellax_p2p_proto::cert_pin::spki_sha256;

const CERT_FILE: &str = "cert.pem";
const KEY_FILE: &str = "key.pem";

pub struct TlsBundle {
    pub server_config: Arc<RustlsServerConfig>,
    pub spki_sha256: [u8; 32],
}

fn write_private_file(path: &Path, data: &[u8]) -> Result<()> {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    let tmp = path.with_extension("tmp");
    {
        let mut opts = OpenOptions::new();
        opts.create(true).write(true).truncate(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            opts.mode(0o600);
        }
        let mut f = opts.open(&tmp)?;
        f.write_all(data)?;
    }
    std::fs::rename(&tmp, path)?;
    Ok(())
}

pub fn load_or_generate_tls(data_dir: &Path, public_host: &str) -> Result<TlsBundle> {
    let tls_dir = data_dir.join("tls");
    let cert_path = tls_dir.join(CERT_FILE);
    let key_path = tls_dir.join(KEY_FILE);

    let (cert_pem, key_pem) = if cert_path.is_file() && key_path.is_file() {
        (
            std::fs::read_to_string(&cert_path).context("read tls cert")?,
            std::fs::read_to_string(&key_path).context("read tls key")?,
        )
    } else {
        let mut sans = vec!["localhost".to_string(), "127.0.0.1".to_string()];
        let h = public_host.trim();
        if !h.is_empty() && !sans.iter().any(|s| s == h) {
            sans.push(h.to_string());
        }
        let ck = rcgen::generate_simple_self_signed(sans)
            .context("generate self-signed ECDSA certificate")?;
        let cert_pem = ck.cert.pem();
        let key_pem = ck.signing_key.serialize_pem();
        write_private_file(&cert_path, cert_pem.as_bytes())?;
        write_private_file(&key_path, key_pem.as_bytes())?;
        (cert_pem, key_pem)
    };

    let cert_der = pem_to_cert_der(&cert_pem)?;
    let spki = spki_sha256(cert_der.as_ref())?;
    let key_der = pem_to_key_der(&key_pem)?;

    let mut cfg = RustlsServerConfig::builder()
        .with_no_client_auth()
        .with_single_cert(vec![cert_der], key_der)
        .context("build rustls ServerConfig")?;
    cfg.alpn_protocols = vec![b"h2".to_vec(), b"http/1.1".to_vec()];

    Ok(TlsBundle {
        server_config: Arc::new(cfg),
        spki_sha256: spki,
    })
}

fn pem_to_cert_der(pem_str: &str) -> Result<CertificateDer<'static>> {
    let b64: String = pem_str
        .lines()
        .filter(|l| !l.starts_with("-----"))
        .map(str::trim)
        .collect();
    use base64::Engine as _;
    let der = base64::engine::general_purpose::STANDARD.decode(b64)?;
    Ok(CertificateDer::from(der))
}

fn pem_to_key_der(pem_str: &str) -> Result<PrivateKeyDer<'static>> {
    let is_pkcs1 = pem_str.contains("RSA PRIVATE KEY");
    let is_sec1 = pem_str.contains("EC PRIVATE KEY");
    let b64: String = pem_str
        .lines()
        .filter(|l| !l.starts_with("-----"))
        .map(str::trim)
        .collect();
    use base64::Engine as _;
    let der = base64::engine::general_purpose::STANDARD.decode(b64)?;
    if is_pkcs1 {
        Ok(PrivateKeyDer::Pkcs1(der.into()))
    } else if is_sec1 {
        Ok(PrivateKeyDer::Sec1(der.into()))
    } else {
        Ok(PrivateKeyDer::Pkcs8(der.into()))
    }
}
