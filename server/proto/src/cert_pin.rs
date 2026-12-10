use std::sync::Arc;

use anyhow::{bail, ensure, Result};
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use base64::Engine as _;
use rustls::client::danger::{HandshakeSignatureValid, ServerCertVerified, ServerCertVerifier};
use rustls::crypto::{verify_tls12_signature, verify_tls13_signature, WebPkiSupportedAlgorithms};
use rustls::pki_types::{CertificateDer, ServerName, UnixTime};
use rustls::{DigitallySignedStruct, Error as TlsError, SignatureScheme};
use sha2::{Digest, Sha256};
use subtle::ConstantTimeEq;

/// Parses an ASN.1 DER TLV at `offset`, returning `(tag, header_len, value_slice, next_offset)`.
fn read_tlv(data: &[u8], offset: usize) -> Result<(u8, usize, &[u8], usize)> {
    ensure!(offset < data.len(), "DER unexpected EOF at {offset}");
    let tag = data[offset];
    // Reject high-tag-number form (all X.509 certificate outer fields use single-byte tags).
    ensure!(tag & 0x1f != 0x1f, "unsupported DER multi-byte tag {tag:#x}");
    ensure!(offset + 1 < data.len(), "DER missing length byte");
    let len_byte = data[offset + 1];
    let (len, hdr_len) = if len_byte & 0x80 == 0 {
        (len_byte as usize, 2usize)
    } else {
        let num_octets = (len_byte & 0x7f) as usize;
        ensure!(
            num_octets > 0 && num_octets <= 4,
            "invalid DER length octets {num_octets}"
        );
        ensure!(
            offset + 2 + num_octets <= data.len(),
            "DER truncated long length"
        );
        let mut l = 0usize;
        for &b in &data[offset + 2..offset + 2 + num_octets] {
            l = (l << 8) | (b as usize);
        }
        (l, 2 + num_octets)
    };
    let val_start = offset + hdr_len;
    let val_end = val_start
        .checked_add(len)
        .ok_or_else(|| anyhow::anyhow!("DER length overflow"))?;
    ensure!(val_end <= data.len(), "DER value exceeds buffer");
    Ok((tag, hdr_len, &data[val_start..val_end], val_end))
}

/// Extracts the raw `SubjectPublicKeyInfo` TLV (including tag & length) from an X.509 DER certificate.
pub fn extract_spki_from_x509_der(cert_der: &[u8]) -> Result<&[u8]> {
    let (cert_tag, _, cert_body, cert_end) = read_tlv(cert_der, 0)?;
    ensure!(cert_tag == 0x30, "Certificate must be SEQUENCE");
    ensure!(cert_end == cert_der.len(), "trailing bytes after Certificate");

    let (tbs_tag, _, tbs_body, _) = read_tlv(cert_body, 0)?;
    ensure!(tbs_tag == 0x30, "TBSCertificate must be SEQUENCE");

    let mut pos = 0usize;
    // Optional explicit [0] version
    if let Ok((tag, _, _, next)) = read_tlv(tbs_body, pos) {
        if tag == 0xA0 {
            pos = next;
        }
    }
    // serialNumber (INTEGER 0x02)
    let (t_serial, _, _, next) = read_tlv(tbs_body, pos)?;
    ensure!(t_serial == 0x02, "expected serialNumber INTEGER");
    pos = next;
    // signature (AlgorithmIdentifier SEQUENCE 0x30)
    let (t_sig, _, _, next) = read_tlv(tbs_body, pos)?;
    ensure!(t_sig == 0x30, "expected signature AlgorithmIdentifier");
    pos = next;
    // issuer (Name SEQUENCE 0x30)
    let (t_iss, _, _, next) = read_tlv(tbs_body, pos)?;
    ensure!(t_iss == 0x30, "expected issuer Name");
    pos = next;
    // validity (Validity SEQUENCE 0x30)
    let (t_val, _, _, next) = read_tlv(tbs_body, pos)?;
    ensure!(t_val == 0x30, "expected Validity");
    pos = next;
    // subject (Name SEQUENCE 0x30)
    let (t_sub, _, _, next) = read_tlv(tbs_body, pos)?;
    ensure!(t_sub == 0x30, "expected subject Name");
    pos = next;
    // subjectPublicKeyInfo (SEQUENCE 0x30) -> return full TLV bytes!
    let (t_spki, _, _, spki_end) = read_tlv(tbs_body, pos)?;
    ensure!(t_spki == 0x30, "expected subjectPublicKeyInfo SEQUENCE");
    Ok(&tbs_body[pos..spki_end])
}

/// Computes `SHA-256(SubjectPublicKeyInfo)` of an X.509 DER certificate.
pub fn spki_sha256(cert_der: &[u8]) -> Result<[u8; 32]> {
    let spki = extract_spki_from_x509_der(cert_der)?;
    let mut h = Sha256::new();
    h.update(spki);
    Ok(h.finalize().into())
}

pub fn format_spki_pin(digest: &[u8; 32]) -> String {
    URL_SAFE_NO_PAD.encode(digest)
}

pub fn parse_spki_pin(s: &str) -> Result<[u8; 32]> {
    let raw = URL_SAFE_NO_PAD.decode(s.trim())?;
    if raw.len() != 32 {
        bail!("SPKI pin must be 32 bytes, got {}", raw.len());
    }
    let mut out = [0u8; 32];
    out.copy_from_slice(&raw);
    Ok(out)
}

/// Certificate-pinning `ServerCertVerifier` for bare-IP / self-signed deployments.
///
/// Bypasses CA chain and hostname checks ONLY after verifying that the presented leaf
/// certificate's SPKI SHA-256 matches `expected_spki_sha256` in constant time, and
/// strictly verifies TLS 1.2/1.3 handshake signatures to defeat replay/MITM.
#[derive(Debug)]
pub struct PinnedCertVerifier {
    expected_spki_sha256: [u8; 32],
    supported_algs: WebPkiSupportedAlgorithms,
}

impl PinnedCertVerifier {
    pub fn new(expected_spki_sha256: [u8; 32]) -> Self {
        Self::with_algs(
            expected_spki_sha256,
            rustls::crypto::aws_lc_rs::default_provider().signature_verification_algorithms,
        )
    }

    pub fn with_algs(
        expected_spki_sha256: [u8; 32],
        supported_algs: WebPkiSupportedAlgorithms,
    ) -> Self {
        Self {
            expected_spki_sha256,
            supported_algs,
        }
    }

    pub fn arc(expected_spki_sha256: [u8; 32]) -> Arc<Self> {
        Arc::new(Self::new(expected_spki_sha256))
    }
}

impl ServerCertVerifier for PinnedCertVerifier {
    fn verify_server_cert(
        &self,
        end_entity: &CertificateDer<'_>,
        _intermediates: &[CertificateDer<'_>],
        _server_name: &ServerName<'_>,
        _ocsp_response: &[u8],
        _now: UnixTime,
    ) -> std::result::Result<ServerCertVerified, TlsError> {
        let actual = spki_sha256(end_entity.as_ref())
            .map_err(|e| TlsError::General(format!("invalid server certificate DER: {e}")))?;
        let matches: bool = actual.ct_eq(&self.expected_spki_sha256).into();
        if !matches {
            return Err(TlsError::General(
                "server certificate SPKI pin mismatch".into(),
            ));
        }
        Ok(ServerCertVerified::assertion())
    }

    fn verify_tls12_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        dss: &DigitallySignedStruct,
    ) -> std::result::Result<HandshakeSignatureValid, TlsError> {
        verify_tls12_signature(message, cert, dss, &self.supported_algs)
    }

    fn verify_tls13_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        dss: &DigitallySignedStruct,
    ) -> std::result::Result<HandshakeSignatureValid, TlsError> {
        verify_tls13_signature(message, cert, dss, &self.supported_algs)
    }

    fn supported_verify_schemes(&self) -> Vec<SignatureScheme> {
        self.supported_algs.supported_schemes()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io;
    use rustls::{ClientConfig, ClientConnection, ServerConfig, ServerConnection};

    fn drive_handshake(client: &mut ClientConnection, server: &mut ServerConnection) -> Result<(), TlsError> {
        let mut buf = Vec::new();
        for _ in 0..16 {
            buf.clear();
            let _ = client.write_tls(&mut buf);
            if !buf.is_empty() {
                let mut rd = io::Cursor::new(&buf);
                server.read_tls(&mut rd).map_err(|e| TlsError::General(e.to_string()))?;
                server.process_new_packets().map_err(|e| match e {
                    TlsError::AlertReceived(a) => TlsError::AlertReceived(a),
                    other => other,
                })?;
            }
            buf.clear();
            let _ = server.write_tls(&mut buf);
            if !buf.is_empty() {
                let mut rd = io::Cursor::new(&buf);
                client.read_tls(&mut rd).map_err(|e| TlsError::General(e.to_string()))?;
                client.process_new_packets()?;
            }
            if !client.is_handshaking() && !server.is_handshaking() {
                return Ok(());
            }
        }
        Err(TlsError::General("handshake did not complete".into()))
    }

    #[test]
    fn pinned_verifier_accepts_matching_spki_and_rejects_mismatch() {
        let _ = rustls::crypto::aws_lc_rs::default_provider().install_default();
        let ck = rcgen::generate_simple_self_signed(vec!["127.0.0.1".to_string()]).unwrap();
        let cert_der = CertificateDer::from(ck.cert.der().to_vec());
        let key_der =
            rustls::pki_types::PrivateKeyDer::try_from(ck.signing_key.serialize_der()).unwrap();
        let expected = spki_sha256(cert_der.as_ref()).unwrap();

        let server_cfg = Arc::new(
            ServerConfig::builder()
                .with_no_client_auth()
                .with_single_cert(vec![cert_der.clone()], key_der)
                .unwrap(),
        );

        let sn = ServerName::try_from("127.0.0.1").unwrap();
        let verifier = PinnedCertVerifier::new(expected);
        assert!(verifier
            .verify_server_cert(&cert_der, &[], &sn, &[], UnixTime::now())
            .is_ok());

        // Full TLS 1.3 handshake with matching SPKI pin must succeed (verifies cert + signature).
        let ok_client_cfg = Arc::new(
            ClientConfig::builder()
                .dangerous()
                .with_custom_certificate_verifier(PinnedCertVerifier::arc(expected))
                .with_no_client_auth(),
        );
        let mut c1 = ClientConnection::new(ok_client_cfg, sn.clone()).unwrap();
        let mut s1 = ServerConnection::new(server_cfg.clone()).unwrap();
        assert!(drive_handshake(&mut c1, &mut s1).is_ok());

        // Full TLS 1.3 handshake with wrong SPKI pin must fail.
        let bad_client_cfg = Arc::new(
            ClientConfig::builder()
                .dangerous()
                .with_custom_certificate_verifier(PinnedCertVerifier::arc([0x55u8; 32]))
                .with_no_client_auth(),
        );
        let mut c2 = ClientConnection::new(bad_client_cfg, sn).unwrap();
        let mut s2 = ServerConnection::new(server_cfg).unwrap();
        assert!(drive_handshake(&mut c2, &mut s2).is_err());
    }
}
