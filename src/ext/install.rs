//! Remote download (with mirror fallback, progress & SHA-256 verification),
//! offline local package import, and safe uninstall for Extensions v2.

use std::collections::BTreeMap;
use std::fs::{self, File};
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use sha2::{Digest, Sha256};

use super::catalog::{
    builtin_catalog, current_target_triple, default_sidecar_entry_for, is_loopback_url,
    resolve_download_urls, validate_ext_url, CatalogEntry, ExtCategory, ExtDataSource, ExtKind,
    ExtSource, PROTOCOL_API,
};
use super::registry::{
    atomic_write_bytes, compute_dir_size, next_nonce, read_lock, scan_bundled_dir,
    validate_ext_id, validate_relative_entry, write_lock_atomic, InstalledExt, LockedExt, PackMeta,
    StorageRoots, LOCK_FILE_NAME, PACK_META_FILE_NAME, REGISTRY_MUTEX,
};
use super::zip_extract::{extract_zip, is_zip_file};
use super::manifest_of;

/// RAII drop guard that cleans up a temporary staging directory on drop.
struct StagingGuard(PathBuf);

impl Drop for StagingGuard {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

/// Computes the lowercase hex SHA-256 digest of a file.
pub fn sha256_file(path: &Path) -> Result<String, String> {
    let mut f = File::open(path)
        .map_err(|e| format!("failed to open '{}' for hashing: {e}", path.display()))?;
    let mut hasher = Sha256::new();
    let mut buf = [0u8; 64 * 1024];
    loop {
        let n = f
            .read(&mut buf)
            .map_err(|e| format!("failed to read '{}' for hashing: {e}", path.display()))?;
        if n == 0 {
            break;
        }
        hasher.update(&buf[..n]);
    }
    Ok(hasher
        .finalize()
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect())
}

/// Verifies that the SHA-256 digest of `path` matches `expected` (case-insensitive hex).
pub fn verify_sha256(path: &Path, expected: &str) -> Result<String, String> {
    let exp = expected.trim().to_ascii_lowercase();
    let got = sha256_file(path)?;
    if !exp.is_empty() && exp != got {
        return Err(format!("checksum mismatch (expected {exp}, got {got})"));
    }
    Ok(got)
}

fn validate_version_dir(version: &str) -> Result<String, String> {
    let v = version.trim();
    if v.is_empty()
        || v == "."
        || v == ".."
        || v.contains(['/', '\\', '\0'])
        || v.len() > 64
    {
        return Err(format!("invalid extension version '{version}'"));
    }
    Ok(v.to_string())
}

fn url_file_name(url: &str) -> String {
    url.split(['?', '#'])
        .next()
        .unwrap_or("")
        .rsplit('/')
        .next()
        .unwrap_or("")
        .to_string()
}

fn infer_category(id: &str, kind: ExtKind) -> ExtCategory {
    if let Some(entry) = builtin_catalog().find(id) {
        return entry.category;
    }
    match kind {
        ExtKind::Wasm => ExtCategory::Toolbox,
        ExtKind::Sidecar => ExtCategory::Ops,
    }
}

fn ensure_executable(path: &Path) -> Result<(), String> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let meta = fs::metadata(path)
            .map_err(|e| format!("failed to stat '{}': {e}", path.display()))?;
        let mode = meta.permissions().mode();
        fs::set_permissions(path, fs::Permissions::from_mode(mode | 0o755))
            .map_err(|e| format!("failed to mark '{}' executable: {e}", path.display()))?;
    }
    #[cfg(target_os = "macos")]
    {
        // Best-effort strip macOS quarantine flag on offline-imported or downloaded sidecars.
        let _ = std::process::Command::new("xattr")
            .args(["-d", "com.apple.quarantine"])
            .arg(path)
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .status();
    }
    #[cfg(not(unix))]
    {
        let _ = path;
    }
    Ok(())
}

/// If `dir` contains only a single subdirectory (common wrapper directory in `.zip` archives),
/// returns that subdirectory; otherwise returns `dir`.
fn unwrap_single_subdir(dir: &Path) -> PathBuf {
    let Ok(rd) = fs::read_dir(dir) else {
        return dir.to_path_buf();
    };
    let mut entries = Vec::new();
    for e in rd.flatten() {
        let name = e.file_name();
        let name_str = name.to_string_lossy();
        if name_str == "__MACOSX" || name_str == ".DS_Store" {
            continue;
        }
        entries.push(e.path());
    }
    if entries.len() == 1 && entries[0].is_dir() {
        entries.pop().unwrap()
    } else {
        dir.to_path_buf()
    }
}

fn copy_dir_recursive(src: &Path, dst: &Path) -> Result<(), String> {
    fs::create_dir_all(dst)
        .map_err(|e| format!("failed to create directory '{}': {e}", dst.display()))?;
    let rd = fs::read_dir(src)
        .map_err(|e| format!("failed to read directory '{}': {e}", src.display()))?;
    for entry in rd {
        let entry = entry.map_err(|e| format!("failed to read dir entry: {e}"))?;
        let from = entry.path();
        let to = dst.join(entry.file_name());
        if from.is_dir() {
            copy_dir_recursive(&from, &to)?;
        } else {
            fs::copy(&from, &to).map_err(|e| {
                format!(
                    "failed to copy '{}' to '{}': {e}",
                    from.display(),
                    to.display()
                )
            })?;
            #[cfg(unix)]
            if let Ok(meta) = fs::metadata(&from) {
                let _ = fs::set_permissions(&to, meta.permissions());
            }
        }
    }
    Ok(())
}

fn move_dir_atomic_or_copy(src: &Path, dst: &Path) -> Result<(), String> {
    match fs::rename(src, dst) {
        Ok(()) => Ok(()),
        Err(_) => {
            copy_dir_recursive(src, dst)?;
            let _ = fs::remove_dir_all(src);
            Ok(())
        }
    }
}

/// Removes a directory with brief retries for transient locks; if still locked (e.g. running
/// sidecar executable on Windows), attempts to move it into `staging_dir` for deferred deletion.
/// Returns `Ok(Some(pending_path))` when moved/deferred cleanly, `Ok(None)` when fully deleted,
/// or `Err` when the directory could neither be deleted nor moved out of the way.
fn remove_dir_resilient(target: &Path, staging_dir: &Path, tag: &str) -> Result<Option<PathBuf>, String> {
    if !target.exists() {
        return Ok(None);
    }
    let mut last_err = None;
    for attempt in 0..3 {
        match fs::remove_dir_all(target) {
            Ok(()) => return Ok(None),
            Err(e) => {
                last_err = Some(e);
                if attempt < 2 {
                    std::thread::sleep(Duration::from_millis(40 * (attempt + 1)));
                }
            }
        }
    }

    // Fallback for locked files: move out of active packs/ directory into staging trash.
    let _ = fs::create_dir_all(staging_dir);
    let trash = staging_dir.join(format!("trash-{tag}-{}-{}", std::process::id(), next_nonce()));
    if fs::rename(target, &trash).is_ok() {
        let _ = fs::remove_dir_all(&trash);
        if trash.exists() {
            return Ok(Some(trash));
        }
        return Ok(None);
    }

    Err(format!(
        "cannot remove '{}' (files may be in use by a running extension): {}",
        target.display(),
        last_err.unwrap()
    ))
}

struct PreparedPack {
    root: PathBuf,
    id: String,
    version: String,
    kind: ExtKind,
    category: ExtCategory,
    protocol_api: u32,
    entry: String,
    sha256: String,
}

fn prepare_from_file(
    staging_root: &Path,
    id: &str,
    kind: ExtKind,
    category: ExtCategory,
    protocol_api: u32,
    expected_version: Option<&str>,
    expected_entry: Option<&str>,
    src_path: &Path,
    sha256: String,
) -> Result<PreparedPack, String> {
    let unpacked_base = staging_root.join("unpacked");
    fs::create_dir_all(&unpacked_base)
        .map_err(|e| format!("failed to create staging unpack dir: {e}"))?;

    if is_zip_file(src_path) {
        extract_zip(src_path, &unpacked_base)?;
        let root = unwrap_single_subdir(&unpacked_base);

        // Optional `ext-meta.json` inside archive can provide version & entry.
        let embedded_meta: Option<PackMeta> = fs::read(root.join(PACK_META_FILE_NAME))
            .ok()
            .and_then(|b| serde_json::from_slice(&b).ok());

        match kind {
            ExtKind::Wasm => {
                let wasm_src = locate_wasm_in_dir(&root, expected_entry, embedded_meta.as_ref())?;
                let bytes = fs::read(&wasm_src)
                    .map_err(|e| format!("failed to read '{}': {e}", wasm_src.display()))?;
                let manifest = manifest_of(&bytes)
                    .map_err(|e| format!("invalid WASM extension pack: {e}"))?;
                if manifest.id != id {
                    return Err(format!(
                        "pack id mismatch (manifest has '{}', expected '{id}')",
                        manifest.id
                    ));
                }
                let canonical_wasm = root.join("pack.wasm");
                if wasm_src != canonical_wasm {
                    fs::copy(&wasm_src, &canonical_wasm)
                        .map_err(|e| format!("failed to place pack.wasm: {e}"))?;
                }
                let mf_bytes = serde_json::to_vec_pretty(&manifest)
                    .map_err(|e| format!("failed to serialize manifest: {e}"))?;
                atomic_write_bytes(&root.join("manifest.json"), &mf_bytes)?;

                let version = expected_version
                    .filter(|v| !v.trim().is_empty())
                    .map(str::to_string)
                    .unwrap_or_else(|| manifest.version.clone());

                Ok(PreparedPack {
                    root,
                    id: id.to_string(),
                    version: validate_version_dir(&version)?,
                    kind: ExtKind::Wasm,
                    category,
                    protocol_api: manifest.abi.max(1),
                    entry: "pack.wasm".to_string(),
                    sha256,
                })
            }
            ExtKind::Sidecar => {
                let rel_entry =
                    locate_sidecar_in_dir(&root, id, expected_entry, embedded_meta.as_ref())?;
                let entry_abs = root.join(&rel_entry);
                let meta = fs::metadata(&entry_abs)
                    .map_err(|e| format!("failed to inspect sidecar binary: {e}"))?;
                if meta.len() == 0 {
                    return Err("sidecar executable file is empty".into());
                }
                ensure_executable(&entry_abs)?;

                let version = expected_version
                    .filter(|v| !v.trim().is_empty())
                    .map(str::to_string)
                    .or_else(|| embedded_meta.as_ref().map(|m| m.version.clone()))
                    .filter(|v| !v.trim().is_empty())
                    .unwrap_or_else(|| "0.0.0-local".to_string());

                let entry_str = rel_entry.to_string_lossy().replace('\\', "/");
                Ok(PreparedPack {
                    root,
                    id: id.to_string(),
                    version: validate_version_dir(&version)?,
                    kind: ExtKind::Sidecar,
                    category,
                    protocol_api: embedded_meta
                        .map(|m| m.protocol_api)
                        .unwrap_or(protocol_api)
                        .max(1),
                    entry: entry_str,
                    sha256,
                })
            }
        }
    } else {
        match kind {
            ExtKind::Wasm => {
                let bytes = fs::read(src_path)
                    .map_err(|e| format!("failed to read '{}': {e}", src_path.display()))?;
                let manifest = manifest_of(&bytes)
                    .map_err(|e| format!("invalid WASM extension pack: {e}"))?;
                if manifest.id != id {
                    return Err(format!(
                        "pack id mismatch (manifest has '{}', expected '{id}')",
                        manifest.id
                    ));
                }
                fs::write(unpacked_base.join("pack.wasm"), &bytes)
                    .map_err(|e| format!("failed to write pack.wasm: {e}"))?;
                let mf_bytes = serde_json::to_vec_pretty(&manifest)
                    .map_err(|e| format!("failed to serialize manifest: {e}"))?;
                atomic_write_bytes(&unpacked_base.join("manifest.json"), &mf_bytes)?;

                let version = expected_version
                    .filter(|v| !v.trim().is_empty())
                    .map(str::to_string)
                    .unwrap_or_else(|| manifest.version.clone());

                Ok(PreparedPack {
                    root: unpacked_base,
                    id: id.to_string(),
                    version: validate_version_dir(&version)?,
                    kind: ExtKind::Wasm,
                    category,
                    protocol_api: manifest.abi.max(1),
                    entry: "pack.wasm".to_string(),
                    sha256,
                })
            }
            ExtKind::Sidecar => {
                let src_meta = fs::metadata(src_path)
                    .map_err(|e| format!("failed to inspect '{}': {e}", src_path.display()))?;
                if src_meta.len() == 0 {
                    return Err("sidecar executable file is empty".into());
                }
                let entry_name = expected_entry
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(str::to_string)
                    .or_else(|| {
                        src_path
                            .file_name()
                            .and_then(|n| n.to_str())
                            .filter(|s| !s.is_empty())
                            .map(str::to_string)
                    })
                    .unwrap_or_else(|| default_sidecar_entry_for(id, current_target_triple()));
                let rel_entry = validate_relative_entry(&entry_name)?;
                let dst_entry = unpacked_base.join(&rel_entry);
                if let Some(parent) = dst_entry.parent() {
                    fs::create_dir_all(parent).map_err(|e| {
                        format!("failed to create entry dir '{}': {e}", parent.display())
                    })?;
                }
                fs::copy(src_path, &dst_entry).map_err(|e| {
                    format!(
                        "failed to copy sidecar binary to '{}': {e}",
                        dst_entry.display()
                    )
                })?;
                ensure_executable(&dst_entry)?;

                let version = expected_version
                    .filter(|v| !v.trim().is_empty())
                    .map(str::to_string)
                    .unwrap_or_else(|| "0.0.0-local".to_string());

                let entry_str = rel_entry.to_string_lossy().replace('\\', "/");
                Ok(PreparedPack {
                    root: unpacked_base,
                    id: id.to_string(),
                    version: validate_version_dir(&version)?,
                    kind: ExtKind::Sidecar,
                    category,
                    protocol_api: protocol_api.max(1),
                    entry: entry_str,
                    sha256,
                })
            }
        }
    }
}

fn locate_wasm_in_dir(
    root: &Path,
    expected_entry: Option<&str>,
    embedded_meta: Option<&PackMeta>,
) -> Result<PathBuf, String> {
    if let Some(entry) = expected_entry
        .filter(|s| !s.trim().is_empty())
        .or_else(|| embedded_meta.map(|m| m.entry.as_str()))
    {
        if let Ok(rel) = validate_relative_entry(entry) {
            let p = root.join(rel);
            if p.is_file() {
                return Ok(p);
            }
        }
    }
    let default_wasm = root.join("pack.wasm");
    if default_wasm.is_file() {
        return Ok(default_wasm);
    }
    let rd = fs::read_dir(root)
        .map_err(|e| format!("failed to scan extracted archive '{}': {e}", root.display()))?;
    for e in rd.flatten() {
        let p = e.path();
        if p.is_file() && p.extension().is_some_and(|x| x.eq_ignore_ascii_case("wasm")) {
            return Ok(p);
        }
    }
    Err("no .wasm module found inside extension archive".into())
}

fn locate_sidecar_in_dir(
    root: &Path,
    id: &str,
    expected_entry: Option<&str>,
    embedded_meta: Option<&PackMeta>,
) -> Result<PathBuf, String> {
    let target = current_target_triple();
    let mut candidates: Vec<String> = Vec::new();
    if let Some(e) = expected_entry.filter(|s| !s.trim().is_empty()) {
        candidates.push(e.to_string());
    }
    if let Some(m) = embedded_meta {
        if !m.entry.trim().is_empty() {
            candidates.push(m.entry.clone());
        }
    }
    let compact_id = id.replace('-', "");
    candidates.push(default_sidecar_entry_for(id, target));
    candidates.push(format!("shellax-ext-{id}"));
    candidates.push(format!("shellax-ext-{id}.exe"));
    if compact_id != id {
        candidates.push(default_sidecar_entry_for(&compact_id, target));
        candidates.push(format!("shellax-ext-{compact_id}"));
        candidates.push(format!("shellax-ext-{compact_id}.exe"));
    }
    candidates.push(id.to_string());
    candidates.push(format!("{id}.exe"));

    for cand in &candidates {
        if let Ok(rel) = validate_relative_entry(cand) {
            if root.join(&rel).is_file() {
                return Ok(rel);
            }
        }
    }

    // Fallback: if the archive has exactly one non-metadata payload file at root, use it.
    let mut non_meta = Vec::new();
    if let Ok(rd) = fs::read_dir(root) {
        for e in rd.flatten() {
            let p = e.path();
            if !p.is_file() {
                continue;
            }
            let name = e.file_name().to_string_lossy().to_ascii_lowercase();
            let is_doc_or_meta = name.ends_with(".json")
                || name.ends_with(".md")
                || name.ends_with(".txt")
                || name.ends_with(".sig")
                || name.starts_with("sha256sums")
                || name == "license";
            if !is_doc_or_meta {
                non_meta.push(PathBuf::from(e.file_name()));
            }
        }
    }
    if non_meta.len() == 1 {
        return Ok(non_meta.pop().unwrap());
    }

    Err(format!(
        "could not locate sidecar entrypoint for '{id}' inside archive"
    ))
}

fn commit_prepared_pack(roots: &StorageRoots, pack: PreparedPack) -> Result<InstalledExt, String> {
    let _guard = REGISTRY_MUTEX
        .lock()
        .map_err(|_| "registry mutex poisoned".to_string())?;

    let installed_at = chrono::Utc::now().timestamp();
    let size = compute_dir_size(&pack.root);

    let meta = PackMeta {
        id: pack.id.clone(),
        version: pack.version.clone(),
        kind: pack.kind,
        category: pack.category,
        protocol_api: pack.protocol_api,
        entry: pack.entry.clone(),
        sha256: pack.sha256.clone(),
        size,
        installed_at,
    };
    let meta_bytes = serde_json::to_vec_pretty(&meta)
        .map_err(|e| format!("failed to serialize pack metadata: {e}"))?;
    atomic_write_bytes(&pack.root.join(PACK_META_FILE_NAME), &meta_bytes)?;

    let id_dir = roots.packs_dir().join(&pack.id);
    fs::create_dir_all(&id_dir)
        .map_err(|e| format!("failed to create pack directory '{}': {e}", id_dir.display()))?;
    let final_dir = id_dir.join(&pack.version);

    let mut pending_from_swap = None;
    if final_dir.exists() {
        let backup = id_dir.join(format!(
            ".{}.old.{}.{}",
            pack.version,
            std::process::id(),
            next_nonce()
        ));
        fs::rename(&final_dir, &backup).map_err(|e| {
            format!(
                "cannot replace existing version '{}' (files may be locked): {e}",
                final_dir.display()
            )
        })?;
        if let Err(move_err) = move_dir_atomic_or_copy(&pack.root, &final_dir) {
            // Roll back to previous version directory on failure.
            let _ = fs::rename(&backup, &final_dir);
            return Err(move_err);
        }
        if let Ok(Some(deferred)) =
            remove_dir_resilient(&backup, &roots.staging_dir(), &pack.id)
        {
            pending_from_swap = Some(deferred);
        }
    } else {
        move_dir_atomic_or_copy(&pack.root, &final_dir)?;
    }

    let mut lock = read_lock(&roots.user_dir);
    if let Some(p) = pending_from_swap {
        if !lock.pending_delete.contains(&p) {
            lock.pending_delete.push(p);
        }
    }
    lock.installed.insert(
        pack.id.clone(),
        LockedExt {
            id: pack.id.clone(),
            version: pack.version.clone(),
            kind: pack.kind,
            category: pack.category,
            protocol_api: pack.protocol_api,
            entry: pack.entry.clone(),
            sha256: pack.sha256.clone(),
            size,
            installed_at,
        },
    );
    write_lock_atomic(&roots.user_dir, &lock)?;

    let rel_entry = validate_relative_entry(&pack.entry)?;
    Ok(InstalledExt {
        id: pack.id,
        version: pack.version,
        kind: pack.kind,
        category: pack.category,
        source: ExtSource::User,
        entry_path: final_dir.join(rel_entry),
        path: final_dir,
        size,
        sha256: pack.sha256,
        protocol_api: pack.protocol_api,
    })
}

/// Downloads and installs an extension from a [`CatalogEntry`] with mirror fallback, SHA-256
/// verification, `.zip` extraction, Unix `+x` permissions, and atomic `registry.lock.json` update.
///
/// Calls `on_progress(downloaded_bytes, total_bytes)` during the download (`total_bytes == 0` when
/// the server omits `Content-Length`).
pub fn install_remote<F>(entry: &CatalogEntry, mut on_progress: F) -> Result<InstalledExt, String>
where
    F: FnMut(u64, u64),
{
    let progress = crate::updater::Progress::default();
    let finished = AtomicBool::new(false);

    std::thread::scope(|s| {
        let handle = s.spawn(|| {
            let res = install_remote_with_progress(entry, &progress);
            finished.store(true, Ordering::Release);
            res
        });

        let mut last = (u64::MAX, u64::MAX);
        while !finished.load(Ordering::Acquire) {
            let cur = (
                progress.done.load(Ordering::Relaxed),
                progress.total.load(Ordering::Relaxed),
            );
            if cur != last {
                on_progress(cur.0, cur.1);
                last = cur;
            }
            std::thread::sleep(Duration::from_millis(50));
        }

        let final_cur = (
            progress.done.load(Ordering::Relaxed),
            progress.total.load(Ordering::Relaxed),
        );
        if final_cur != last {
            on_progress(final_cur.0, final_cur.1);
        }

        handle
            .join()
            .unwrap_or_else(|_| Err("extension installer thread panicked".into()))
    })
}

/// Same as [`install_remote`] but driven directly by a shared [`crate::updater::Progress`]
/// (supporting progress polling and cancellation from GPUI).
pub fn install_remote_with_progress(
    entry: &CatalogEntry,
    progress: &crate::updater::Progress,
) -> Result<InstalledExt, String> {
    install_remote_for_source(entry, ExtDataSource::Github, progress)
}

/// Downloads and installs an extension prioritizing mirrors matching `source` (`Github` / `Gitee`
/// / `Custom`), automatically falling back to alternate mirrors on failure.
pub fn install_remote_for_source(
    entry: &CatalogEntry,
    source: ExtDataSource,
    progress: &crate::updater::Progress,
) -> Result<InstalledExt, String> {
    let res = install_remote_for_source_in(&StorageRoots::default_paths(), entry, source, progress)?;
    super::reload();
    Ok(res)
}

fn download_url_to(
    url: &str,
    dest: &Path,
    expected_sha: Option<&str>,
    progress: &crate::updater::Progress,
) -> Result<u64, String> {
    validate_ext_url(url)?;
    if !is_loopback_url(url) {
        return crate::updater::fetch_to(url, dest, expected_sha, progress)
            .map_err(|e| format!("{e:#}"));
    }

    // Loopback direct download (bypasses any configured system HTTP/SOCKS proxy).
    let part = dest.with_file_name(format!(
        "{}.part",
        dest.file_name()
            .and_then(|n| n.to_str())
            .unwrap_or("download")
    ));
    let agent = ureq::AgentBuilder::new()
        .timeout_connect(Duration::from_secs(5))
        .timeout_read(Duration::from_secs(15))
        .build();
    let resp = agent.get(url).call().map_err(|e| match e {
        ureq::Error::Status(code, _) => format!("HTTP {code}"),
        ureq::Error::Transport(t) => t.to_string(),
    })?;
    let total = resp
        .header("content-length")
        .and_then(|v| v.parse().ok())
        .unwrap_or(0u64);
    progress.total.store(total, Ordering::Relaxed);
    progress.done.store(0, Ordering::Relaxed);

    let res = (|| -> Result<(u64, String), String> {
        let mut f = File::create(&part)
            .map_err(|e| format!("failed to create '{}': {e}", part.display()))?;
        let mut rd = resp.into_reader();
        let mut hasher = Sha256::new();
        let mut buf = [0u8; 64 * 1024];
        let mut n = 0u64;
        loop {
            if progress.cancel.load(Ordering::Relaxed) {
                return Err("cancelled".into());
            }
            let k = rd
                .read(&mut buf)
                .map_err(|e| format!("failed reading response: {e}"))?;
            if k == 0 {
                break;
            }
            f.write_all(&buf[..k])
                .map_err(|e| format!("failed writing download: {e}"))?;
            hasher.update(&buf[..k]);
            n += k as u64;
            progress.done.store(n, Ordering::Relaxed);
        }
        f.flush().map_err(|e| format!("failed flushing download: {e}"))?;
        if total > 0 && n != total {
            return Err(format!("incomplete download ({n} / {total} bytes)"));
        }
        let digest = hasher
            .finalize()
            .iter()
            .map(|b| format!("{b:02x}"))
            .collect();
        Ok((n, digest))
    })();

    let (size, got) = match res {
        Ok(v) => v,
        Err(e) => {
            let _ = fs::remove_file(&part);
            return Err(e);
        }
    };
    if let Some(exp) = expected_sha {
        let exp = exp.trim().to_ascii_lowercase();
        if !exp.is_empty() && exp != got {
            let _ = fs::remove_file(&part);
            return Err(format!("checksum mismatch (expected {exp}, got {got})"));
        }
    }
    fs::rename(&part, dest).map_err(|e| format!("failed to finalize download: {e}"))?;
    Ok(size)
}

/// Testable implementation of [`install_remote_with_progress`] targeting explicit [`StorageRoots`].
pub fn install_remote_in(
    roots: &StorageRoots,
    entry: &CatalogEntry,
    progress: &crate::updater::Progress,
) -> Result<InstalledExt, String> {
    install_remote_for_source_in(roots, entry, ExtDataSource::Github, progress)
}

/// Testable implementation of [`install_remote_for_source`] targeting explicit [`StorageRoots`].
pub fn install_remote_for_source_in(
    roots: &StorageRoots,
    entry: &CatalogEntry,
    source: ExtDataSource,
    progress: &crate::updater::Progress,
) -> Result<InstalledExt, String> {
    validate_ext_id(&entry.id)?;
    if !entry.is_compatible_with_app(crate::update::CURRENT) {
        return Err(format!(
            "extension '{}' requires ShellAX version {}{}",
            entry.id,
            entry
                .min_app_version
                .as_deref()
                .map(|v| format!(">={v}"))
                .unwrap_or_default(),
            entry
                .max_app_version
                .as_deref()
                .map(|v| format!(" <={v}"))
                .unwrap_or_default()
        ));
    }

    let target = current_target_triple();
    let artifact = entry.artifact_for(target).ok_or_else(|| {
        format!(
            "extension '{}' has no compatible artifact for target '{target}'",
            entry.id
        )
    })?;
    let urls = resolve_download_urls(entry, target, source);
    if urls.is_empty() {
        return Err(format!(
            "extension '{}' has no downloadable URL for target '{target}'; refresh the catalog or import a local package",
            entry.id
        ));
    }

    let expected_sha = (!artifact.sha256.trim().is_empty()).then_some(artifact.sha256.trim());
    if entry.kind == ExtKind::Sidecar && expected_sha.is_none() {
        return Err(format!(
            "refusing to install unverified remote native sidecar '{}' without a SHA-256 checksum; refresh to a verified catalog manifest or use local offline package import",
            entry.id
        ));
    }

    let staging_dir = roots.staging_dir().join(format!(
        "{}-{}-{}",
        entry.id,
        std::process::id(),
        next_nonce()
    ));
    fs::create_dir_all(&staging_dir)
        .map_err(|e| format!("failed to create staging directory: {e}"))?;
    let _guard = StagingGuard(staging_dir.clone());

    let mut errors = Vec::new();
    let mut downloaded_path: Option<PathBuf> = None;

    for url in &urls {
        if progress.cancel.load(Ordering::Relaxed) {
            return Err("cancelled".into());
        }
        progress.done.store(0, Ordering::Relaxed);
        progress.total.store(artifact.size, Ordering::Relaxed);

        let fname = {
            let n = url_file_name(url);
            if n.is_empty() || n.contains(['/', '\\']) {
                format!("{}.download", entry.id)
            } else {
                n
            }
        };
        let dl_path = staging_dir.join(&fname);
        let _ = fs::remove_file(&dl_path);

        match download_url_to(url, &dl_path, expected_sha, progress) {
            Ok(_) => {
                downloaded_path = Some(dl_path);
                break;
            }
            Err(msg) => {
                if msg.contains("cancelled") || progress.cancel.load(Ordering::Relaxed) {
                    return Err("cancelled".into());
                }
                errors.push(format!("{url}: {msg}"));
            }
        }
    }

    let dl_path = downloaded_path.ok_or_else(|| {
        format!(
            "all download sources failed for '{}': {}",
            entry.id,
            errors.join("; ")
        )
    })?;

    let sha256 = if let Some(exp) = expected_sha {
        verify_sha256(&dl_path, exp)?
    } else {
        sha256_file(&dl_path)?
    };

    let expected_version = (!entry.version.trim().is_empty()).then_some(entry.version.as_str());
    let expected_entry = (!artifact.entry.trim().is_empty()).then_some(artifact.entry.as_str());
    let prepared = prepare_from_file(
        &staging_dir,
        &entry.id,
        entry.kind,
        entry.category,
        entry.protocol_api,
        expected_version,
        expected_entry,
        &dl_path,
        sha256,
    )?;

    commit_prepared_pack(roots, prepared)
}

/// Installs an extension offline from a local `.wasm`, `.zip`, or native executable file
/// (for air-gapped environments).
pub fn install_local_package(
    id: &str,
    kind: ExtKind,
    src_path: &Path,
) -> Result<InstalledExt, String> {
    install_local_package_verified(id, kind, src_path, None)
}

/// Same as [`install_local_package`] with optional SHA-256 checksum verification before installation.
pub fn install_local_package_verified(
    id: &str,
    kind: ExtKind,
    src_path: &Path,
    expected_sha256: Option<&str>,
) -> Result<InstalledExt, String> {
    let res = install_local_package_in(
        &StorageRoots::default_paths(),
        id,
        kind,
        src_path,
        expected_sha256,
    )?;
    super::reload();
    Ok(res)
}

/// Testable implementation of [`install_local_package_verified`] targeting explicit [`StorageRoots`].
pub fn install_local_package_in(
    roots: &StorageRoots,
    id: &str,
    kind: ExtKind,
    src_path: &Path,
    expected_sha256: Option<&str>,
) -> Result<InstalledExt, String> {
    validate_ext_id(id)?;
    if !src_path.is_file() {
        return Err(format!(
            "local extension package not found: '{}'",
            src_path.display()
        ));
    }

    let sha256 = match expected_sha256.map(str::trim).filter(|s| !s.is_empty()) {
        Some(exp) => verify_sha256(src_path, exp)?,
        None => sha256_file(src_path)?,
    };

    let staging_dir = roots.staging_dir().join(format!(
        "{}-local-{}-{}",
        id,
        std::process::id(),
        next_nonce()
    ));
    fs::create_dir_all(&staging_dir)
        .map_err(|e| format!("failed to create staging directory: {e}"))?;
    let _guard = StagingGuard(staging_dir.clone());

    let category = infer_category(id, kind);
    let prepared = prepare_from_file(
        &staging_dir,
        id,
        kind,
        category,
        PROTOCOL_API,
        None,
        None,
        src_path,
        sha256,
    )?;

    commit_prepared_pack(roots, prepared)
}

/// Uninstalls a user-installed or legacy extension by ID, updating `registry.lock.json` atomically.
/// Returns a clear error if the extension only exists as a read-only bundled extension.
pub fn uninstall_extension(id: &str) -> Result<(), String> {
    uninstall_extension_in(&StorageRoots::default_paths(), id)?;
    super::reload();
    Ok(())
}

/// Testable implementation of [`uninstall_extension`] targeting explicit [`StorageRoots`].
pub fn uninstall_extension_in(roots: &StorageRoots, id: &str) -> Result<(), String> {
    validate_ext_id(id)?;

    let _guard = REGISTRY_MUTEX
        .lock()
        .map_err(|_| "registry mutex poisoned".to_string())?;

    let mut lock = read_lock(&roots.user_dir);
    let user_pack_dir = roots.packs_dir().join(id);
    let legacy_pack_dir = roots.legacy_dir.join(id);

    let has_user = lock.installed.contains_key(id) || user_pack_dir.exists();
    let has_legacy = legacy_pack_dir.exists();

    if !has_user && !has_legacy {
        let mut bundled = BTreeMap::new();
        for dir in &roots.bundled_dirs {
            scan_bundled_dir(dir, &mut bundled);
        }
        if bundled.contains_key(id) {
            return Err(format!(
                "extension '{id}' is bundled (read-only) and cannot be uninstalled"
            ));
        }
        return Err(format!("extension '{id}' is not installed"));
    }

    // Deactivate in registry.lock.json first so a locked binary won't be launched again.
    let lock_existed = roots.lock_path().is_file();
    if lock.installed.remove(id).is_some() || lock_existed {
        write_lock_atomic(&roots.user_dir, &lock)?;
    }

    let mut lock_dirty = false;
    let mut removal_err = None;

    if user_pack_dir.exists() {
        match remove_dir_resilient(&user_pack_dir, &roots.staging_dir(), id) {
            Ok(Some(deferred)) => {
                if !lock.pending_delete.contains(&deferred) {
                    lock.pending_delete.push(deferred);
                    lock_dirty = true;
                }
            }
            Ok(None) => {}
            Err(e) => {
                if !lock.pending_delete.contains(&user_pack_dir) {
                    lock.pending_delete.push(user_pack_dir.clone());
                    lock_dirty = true;
                }
                removal_err = Some(e);
            }
        }
    }

    if legacy_pack_dir.exists() {
        match remove_dir_resilient(&legacy_pack_dir, &roots.staging_dir(), id) {
            Ok(Some(deferred)) => {
                if !lock.pending_delete.contains(&deferred) {
                    lock.pending_delete.push(deferred);
                    lock_dirty = true;
                }
            }
            Ok(None) => {}
            Err(e) => {
                if !lock.pending_delete.contains(&legacy_pack_dir) {
                    lock.pending_delete.push(legacy_pack_dir.clone());
                    lock_dirty = true;
                }
                if removal_err.is_none() {
                    removal_err = Some(e);
                }
            }
        }
    }

    if lock_dirty {
        let _ = write_lock_atomic(&roots.user_dir, &lock);
    }

    if let Some(e) = removal_err {
        return Err(e);
    }
    Ok(())
}

/// Opportunistically removes previously locked directories recorded in `registry.lock.json`.
pub fn cleanup_pending_deletes_in(user_dir: &Path) {
    let lock_path = user_dir.join(LOCK_FILE_NAME);
    if !lock_path.is_file() {
        return;
    }
    let quick = read_lock(user_dir);
    if quick.pending_delete.is_empty() {
        return;
    }
    let Ok(_guard) = REGISTRY_MUTEX.lock() else {
        return;
    };
    let mut lock = read_lock(user_dir);
    if lock.pending_delete.is_empty() {
        return;
    }
    let before = lock.pending_delete.len();
    lock.pending_delete.retain(|p| {
        if !p.exists() {
            return false;
        }
        let removed = if p.is_dir() {
            fs::remove_dir_all(p).is_ok()
        } else {
            fs::remove_file(p).is_ok()
        };
        !removed
    });
    if lock.pending_delete.len() != before {
        let _ = write_lock_atomic(user_dir, &lock);
    }
}
