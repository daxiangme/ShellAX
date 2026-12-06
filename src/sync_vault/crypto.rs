//! Zero-dependency E2EE vault encryption for ShellAX migration bundles and sync.
//!
//! Uses RFC 2898 PBKDF2-HMAC-SHA256 for key derivation and ChaCha20-Poly1305 AEAD
//! with Associated Authenticated Data (AAD) to bind ciphertexts to the bundle envelope.

use anyhow::{anyhow, bail, Context, Result};
use base64::Engine as _;
use chacha20poly1305::aead::{Aead, KeyInit, Payload};
use chacha20poly1305::{ChaCha20Poly1305, Key, Nonce};
use hmac::{Hmac, Mac};
use rand::rngs::OsRng;
use rand::RngCore;
use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};
use sha2::Sha256;

/// KDF identifier stored in [`EncryptedVault`].
pub const KDF_ALGO: &str = "pbkdf2-hmac-sha256";
/// AEAD cipher identifier stored in [`EncryptedVault`].
pub const CIPHER_ALGO: &str = "chacha20poly1305";
/// Default PBKDF2 iteration count (OWASP 2023+ recommendation for PBKDF2-HMAC-SHA256: 210k+).
pub const DEFAULT_KDF_ITERATIONS: u32 = 210_000;
/// Minimum accepted PBKDF2 iteration count when decrypting a vault.
pub const MIN_KDF_ITERATIONS: u32 = 10_000;
/// Upper bound on PBKDF2 iterations to guard against DoS from hostile bundles.
pub const MAX_KDF_ITERATIONS: u32 = 10_000_000;

const SALT_LEN: usize = 16;
const MIN_SALT_LEN: usize = 8;
const NONCE_LEN: usize = 12;
const POLY1305_TAG_LEN: usize = 16;

type HmacSha256 = Hmac<Sha256>;

/// Self-describing encrypted JSON envelope persisted inside a [`super::bundle::MigrationBundle`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct EncryptedVault {
    pub kdf: String,
    pub iterations: u32,
    pub salt_b64: String,
    pub cipher: String,
    pub nonce_b64: String,
    pub ciphertext_b64: String,
}

/// RFC 2898 PBKDF2-HMAC-SHA256 filling an arbitrary-length derived key buffer `dk`.
pub fn pbkdf2_hmac_sha256(password: &[u8], salt: &[u8], iterations: u32, dk: &mut [u8]) {
    if dk.is_empty() || iterations == 0 {
        dk.fill(0);
        return;
    }
    let base_mac = <HmacSha256 as Mac>::new_from_slice(password)
        .expect("HMAC-SHA256 accepts keys of any length");

    for (block_idx, chunk) in dk.chunks_mut(32).enumerate() {
        let counter = (block_idx as u32)
            .checked_add(1)
            .expect("PBKDF2 derived key length overflow");

        let mut mac = base_mac.clone();
        mac.update(salt);
        mac.update(&counter.to_be_bytes());
        let mut u: [u8; 32] = mac.finalize().into_bytes().into();
        let mut t = u;

        for _ in 1..iterations {
            let mut next = base_mac.clone();
            next.update(&u);
            u = next.finalize().into_bytes().into();
            for (dst, src) in t.iter_mut().zip(u.iter()) {
                *dst ^= *src;
            }
        }

        chunk.copy_from_slice(&t[..chunk.len()]);
    }
}

/// Derives a 32-byte encryption key using RFC 2898 PBKDF2-HMAC-SHA256.
pub fn derive_key(passphrase: &str, salt: &[u8], iterations: u32) -> [u8; 32] {
    let mut out = [0u8; 32];
    pbkdf2_hmac_sha256(passphrase.as_bytes(), salt, iterations, &mut out);
    out
}

/// Serializes `value` as JSON and encrypts it with ChaCha20-Poly1305 using a key derived
/// from `passphrase` via PBKDF2-HMAC-SHA256 (`DEFAULT_KDF_ITERATIONS`).
pub fn encrypt_json<T: Serialize>(
    value: &T,
    passphrase: &str,
    aad: &[u8],
) -> Result<EncryptedVault> {
    encrypt_json_with_iterations(value, passphrase, aad, DEFAULT_KDF_ITERATIONS)
}

/// Same as [`encrypt_json`], allowing an explicit iteration count (`>= MIN_KDF_ITERATIONS`).
pub fn encrypt_json_with_iterations<T: Serialize>(
    value: &T,
    passphrase: &str,
    aad: &[u8],
    iterations: u32,
) -> Result<EncryptedVault> {
    if passphrase.is_empty() {
        bail!("passphrase must not be empty");
    }
    if !(MIN_KDF_ITERATIONS..=MAX_KDF_ITERATIONS).contains(&iterations) {
        bail!(
            "KDF iterations ({iterations}) must be between {MIN_KDF_ITERATIONS} and {MAX_KDF_ITERATIONS}"
        );
    }

    let plaintext = serde_json::to_vec(value).context("failed to serialize vault payload")?;

    let mut salt = [0u8; SALT_LEN];
    let mut nonce_bytes = [0u8; NONCE_LEN];
    OsRng.fill_bytes(&mut salt);
    OsRng.fill_bytes(&mut nonce_bytes);

    let key = derive_key(passphrase, &salt, iterations);
    let cipher = ChaCha20Poly1305::new(Key::from_slice(&key));
    let ciphertext = cipher
        .encrypt(
            Nonce::from_slice(&nonce_bytes),
            Payload {
                msg: &plaintext,
                aad,
            },
        )
        .map_err(|_| anyhow!("ChaCha20-Poly1305 encryption failed"))?;

    let b64 = base64::engine::general_purpose::STANDARD;
    Ok(EncryptedVault {
        kdf: KDF_ALGO.to_string(),
        iterations,
        salt_b64: b64.encode(salt),
        cipher: CIPHER_ALGO.to_string(),
        nonce_b64: b64.encode(nonce_bytes),
        ciphertext_b64: b64.encode(ciphertext),
    })
}

/// Decrypts an [`EncryptedVault`] with `passphrase` and `aad` and deserializes the JSON payload.
pub fn decrypt_json<T: DeserializeOwned>(
    vault: &EncryptedVault,
    passphrase: &str,
    aad: &[u8],
) -> Result<T> {
    if passphrase.is_empty() {
        bail!("passphrase must not be empty");
    }
    if vault.kdf != KDF_ALGO {
        bail!("unsupported vault KDF: {}", vault.kdf);
    }
    if vault.cipher != CIPHER_ALGO {
        bail!("unsupported vault cipher: {}", vault.cipher);
    }
    if vault.iterations < MIN_KDF_ITERATIONS {
        bail!(
            "vault KDF iterations ({}) is below minimum ({MIN_KDF_ITERATIONS})",
            vault.iterations
        );
    }
    if vault.iterations > MAX_KDF_ITERATIONS {
        bail!(
            "vault KDF iterations ({}) exceeds maximum ({MAX_KDF_ITERATIONS})",
            vault.iterations
        );
    }

    let b64 = base64::engine::general_purpose::STANDARD;
    let salt = b64
        .decode(vault.salt_b64.trim())
        .context("invalid vault salt base64")?;
    if salt.len() < MIN_SALT_LEN {
        bail!("vault salt is too short ({} bytes)", salt.len());
    }

    let nonce_bytes = b64
        .decode(vault.nonce_b64.trim())
        .context("invalid vault nonce base64")?;
    if nonce_bytes.len() != NONCE_LEN {
        bail!(
            "invalid vault nonce length: expected {NONCE_LEN} bytes, got {}",
            nonce_bytes.len()
        );
    }

    let ciphertext = b64
        .decode(vault.ciphertext_b64.trim())
        .context("invalid vault ciphertext base64")?;
    if ciphertext.len() < POLY1305_TAG_LEN {
        bail!("vault ciphertext is truncated");
    }

    let key = derive_key(passphrase, &salt, vault.iterations);
    let cipher = ChaCha20Poly1305::new(Key::from_slice(&key));
    let plaintext = cipher
        .decrypt(
            Nonce::from_slice(&nonce_bytes),
            Payload {
                msg: &ciphertext,
                aad,
            },
        )
        .map_err(|_| anyhow!("decryption failed: wrong passphrase or tampered vault data"))?;

    serde_json::from_slice(&plaintext).context("decrypted vault payload is not valid JSON")
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::BTreeMap;

    #[test]
    fn pbkdf2_hmac_sha256_rfc6070_vectors() {
        // Vector 1: P="password", S="salt", c=1, dkLen=32
        let dk1 = derive_key("password", b"salt", 1);
        assert_eq!(
            hex::encode(dk1),
            "120fb6cffcf8b32c43e7225256c4f837a86548c92ccc35480805987cb70be17b"
        );

        // Vector 2: P="password", S="salt", c=2, dkLen=32
        let dk2 = derive_key("password", b"salt", 2);
        assert_eq!(
            hex::encode(dk2),
            "ae4d0c95af6b46d32d0adff928f06dd02a303f8ef3c251dfd6e2d85a95474c43"
        );

        // Vector 3: P="password", S="salt", c=4096, dkLen=32
        let dk3 = derive_key("password", b"salt", 4096);
        assert_eq!(
            hex::encode(dk3),
            "c5e478d59288c841aa530db6845c4c8d962893a001ce4e11a4963873aa98134a"
        );

        // Vector 4 (multi-block): P="passwordPASSWORDpassword",
        // S="saltSALTsaltSALTsaltSALTsaltSALTsalt", c=4096, dkLen=40
        let mut dk4 = [0u8; 40];
        pbkdf2_hmac_sha256(
            b"passwordPASSWORDpassword",
            b"saltSALTsaltSALTsaltSALTsaltSALTsalt",
            4096,
            &mut dk4,
        );
        assert_eq!(
            hex::encode(dk4),
            "348c89dbcbd32b2f32d814b8116e84cf2b17347ebc1800181c4e2a1fb8dd53e1c635518c7dac47e9"
        );

        // Vector 5 (embedded NUL bytes): P="pass\0word", S="sa\0lt", c=4096, dkLen=16
        let mut dk5 = [0u8; 16];
        pbkdf2_hmac_sha256(b"pass\0word", b"sa\0lt", 4096, &mut dk5);
        assert_eq!(hex::encode(dk5), "89b69d0516f829893c696226650a8687");
    }

    #[test]
    fn encrypt_decrypt_roundtrip_default_iterations() {
        let mut data = BTreeMap::new();
        data.insert("openai".to_string(), "sk-test-secret-123".to_string());
        data.insert("webdav".to_string(), "p@ssw0rd!".to_string());

        let aad = b"shellax-bundle-v1";
        let vault = encrypt_json(&data, "correct horse battery staple", aad).unwrap();

        assert_eq!(vault.kdf, KDF_ALGO);
        assert_eq!(vault.cipher, CIPHER_ALGO);
        assert_eq!(vault.iterations, DEFAULT_KDF_ITERATIONS);

        let b64 = base64::engine::general_purpose::STANDARD;
        assert_eq!(b64.decode(&vault.salt_b64).unwrap().len(), 16);
        assert_eq!(b64.decode(&vault.nonce_b64).unwrap().len(), 12);

        let decoded: BTreeMap<String, String> =
            decrypt_json(&vault, "correct horse battery staple", aad).unwrap();
        assert_eq!(decoded, data);
    }

    #[test]
    fn wrong_passphrase_fails_clearly() {
        let payload = vec!["secret-a".to_string(), "secret-b".to_string()];
        let vault =
            encrypt_json_with_iterations(&payload, "my-strong-pass", b"aad-v1", 10_000).unwrap();

        let err = decrypt_json::<Vec<String>>(&vault, "wrong-pass", b"aad-v1").unwrap_err();
        let msg = err.to_string();
        assert!(
            msg.contains("wrong passphrase") || msg.contains("tampered"),
            "unexpected error message: {msg}"
        );
    }

    #[test]
    fn tampered_ciphertext_and_aad_fail() {
        let payload = "top-secret-token".to_string();
        let aad = b"shellax-bundle-v1";
        let vault = encrypt_json_with_iterations(&payload, "passphrase", aad, 10_000).unwrap();

        // Wrong AAD must fail authentication.
        assert!(decrypt_json::<String>(&vault, "passphrase", b"shellax-bundle-v2").is_err());

        // Flip a bit in ciphertext.
        let b64 = base64::engine::general_purpose::STANDARD;
        let mut raw_ct = b64.decode(&vault.ciphertext_b64).unwrap();
        raw_ct[0] ^= 0x01;
        let mut tampered = vault.clone();
        tampered.ciphertext_b64 = b64.encode(raw_ct);
        assert!(decrypt_json::<String>(&tampered, "passphrase", aad).is_err());

        // Flip a bit in nonce.
        let mut raw_nonce = b64.decode(&vault.nonce_b64).unwrap();
        raw_nonce[0] ^= 0x80;
        let mut tampered_nonce = vault.clone();
        tampered_nonce.nonce_b64 = b64.encode(raw_nonce);
        assert!(decrypt_json::<String>(&tampered_nonce, "passphrase", aad).is_err());
    }

    #[test]
    fn validates_empty_passphrase_and_low_iterations() {
        let payload = "hello".to_string();
        assert!(encrypt_json(&payload, "", b"aad").is_err());

        let mut vault =
            encrypt_json_with_iterations(&payload, "valid-pass", b"aad", 10_000).unwrap();
        assert!(decrypt_json::<String>(&vault, "", b"aad").is_err());

        vault.iterations = 9_999;
        let err = decrypt_json::<String>(&vault, "valid-pass", b"aad").unwrap_err();
        assert!(err.to_string().contains("below minimum"));
    }
}
