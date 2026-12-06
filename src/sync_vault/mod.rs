//! End-to-end encrypted migration bundles and zero-server sync engine for ShellAX.

pub mod bundle;
pub mod crypto;
pub mod transport;

pub use bundle::{
    default_backups_dir, expand_portable_path, is_bundle_text, list_backups, normalize_home_path,
    sha256_hex, validate_safe_rel_path, write_backup_file, BackupEntry, BundleManifest,
    BundlePayload, BundledKey, ExtManifestEntry, MigrationBundle, VaultPayload, BUNDLE_AAD,
    BUNDLE_FORMAT, BUNDLE_VERSION,
};
pub use crypto::{
    decrypt_json, derive_key, encrypt_json, encrypt_json_with_iterations, pbkdf2_hmac_sha256,
    EncryptedVault, CIPHER_ALGO, DEFAULT_KDF_ITERATIONS, KDF_ALGO, MAX_KDF_ITERATIONS,
    MIN_KDF_ITERATIONS,
};
pub use transport::{
    pull_bundle, push_bundle, test_connection, SyncBackendKind, SyncBackendParams, SYNC_FILENAME,
};
