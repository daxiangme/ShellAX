use std::collections::HashMap;
use std::io::SeekFrom;
use std::path::{Component, Path, PathBuf};
use std::sync::Arc;

use russh_sftp::protocol::{
    Attrs, Data, File, FileAttributes, Handle, Name, OpenFlags, Status, StatusCode, Version,
};
use tokio::fs::{self, File as AsyncFile, OpenOptions};
use tokio::io::{AsyncReadExt, AsyncSeekExt, AsyncWriteExt};

use crate::guard::HostGuard;
use crate::shell_env::default_home_dir;

/// Enforces host `allowed_dirs` restrictions with symlink-safe canonicalization.
#[derive(Clone, Debug, Default)]
pub struct AllowedDirsGuard {
    canonical_roots: Vec<PathBuf>,
}

impl AllowedDirsGuard {
    pub fn new(allowed_dirs: &[PathBuf]) -> Self {
        let mut canonical_roots = Vec::new();
        for dir in allowed_dirs {
            if let Ok(canon) = std::fs::canonicalize(dir) {
                canonical_roots.push(canon);
            } else {
                canonical_roots.push(dir.clone());
            }
        }
        Self { canonical_roots }
    }

    pub fn is_unrestricted(&self) -> bool {
        self.canonical_roots.is_empty()
    }

    pub fn home_or_first_root(&self) -> PathBuf {
        self.canonical_roots
            .first()
            .cloned()
            .unwrap_or_else(default_home_dir)
    }

    /// Normalizes a client-supplied path (relative to home/first-root, or Windows `/C:/...`)
    /// and validates that its resolved target lies strictly under `canonical_roots`.
    pub fn resolve_and_check(&self, raw: &str) -> Result<PathBuf, StatusCode> {
        let normalized = normalize_sftp_path(raw, &self.home_or_first_root());
        let resolved = resolve_with_missing_tail(&normalized)?;
        if self.canonical_roots.is_empty() {
            return Ok(resolved);
        }
        if self
            .canonical_roots
            .iter()
            .any(|root| resolved == *root || resolved.starts_with(root))
        {
            Ok(resolved)
        } else {
            Err(StatusCode::PermissionDenied)
        }
    }
}

fn normalize_sftp_path(raw: &str, base: &Path) -> PathBuf {
    let trimmed = raw.trim();
    if trimmed.is_empty() || trimmed == "." {
        return base.to_path_buf();
    }
    #[cfg(windows)]
    {
        let b = trimmed.as_bytes();
        // Convert OpenSSH-style `/C:/foo` or `/c/foo`? Keep `/C:/foo` -> `C:\foo`.
        if b.len() >= 3 && b[0] == b'/' && b[1].is_ascii_alphabetic() && b[2] == b':' {
            let win_str = trimmed[1..].replace('/', "\\");
            return PathBuf::from(win_str);
        }
    }
    let p = Path::new(trimmed);
    if p.is_absolute() {
        p.to_path_buf()
    } else {
        base.join(p)
    }
}

/// Resolves symlinks via `canonicalize` on the deepest existing ancestor so non-existent
/// targets (for `open(CREATE)`, `mkdir`, `rename`) still prevent symlink escapes and `..` traversal.
fn resolve_with_missing_tail(path: &Path) -> Result<PathBuf, StatusCode> {
    if let Ok(canon) = std::fs::canonicalize(path) {
        return Ok(canon);
    }
    let mut cur = path.to_path_buf();
    let mut tail: Vec<String> = Vec::new();
    while !cur.exists() {
        let Some(name) = cur.file_name() else {
            return Err(StatusCode::NoSuchFile);
        };
        let s = name.to_string_lossy().to_string();
        if s == ".." {
            if !tail.is_empty() {
                tail.pop();
            } else {
                let Some(parent) = cur.parent() else {
                    return Err(StatusCode::PermissionDenied);
                };
                cur = parent.to_path_buf();
                continue;
            }
        } else if s != "." {
            tail.push(s);
        }
        let Some(parent) = cur.parent() else {
            break;
        };
        cur = parent.to_path_buf();
    }
    let mut base = std::fs::canonicalize(&cur).map_err(|_| StatusCode::NoSuchFile)?;
    for seg in tail.into_iter().rev() {
        base.push(seg);
    }
    // Reject any remaining ParentDir components
    if base.components().any(|c| matches!(c, Component::ParentDir)) {
        return Err(StatusCode::PermissionDenied);
    }
    Ok(base)
}

enum OpenEntry {
    File(AsyncFile),
    Dir { entries: Vec<File>, done: bool },
}

pub struct EmbeddedSftpHandler {
    path_guard: AllowedDirsGuard,
    host_guard: Option<Arc<HostGuard>>,
    next_handle: u64,
    handles: HashMap<String, OpenEntry>,
}

impl EmbeddedSftpHandler {
    pub fn new(allowed_dirs: Vec<PathBuf>, host_guard: Option<Arc<HostGuard>>) -> Self {
        Self {
            path_guard: AllowedDirsGuard::new(&allowed_dirs),
            host_guard,
            next_handle: 1,
            handles: HashMap::new(),
        }
    }

    fn alloc_handle(&mut self) -> String {
        let id = self.next_handle;
        self.next_handle += 1;
        format!("shx-{id}")
    }

    fn check_path(&self, raw: &str) -> Result<PathBuf, StatusCode> {
        match self.path_guard.resolve_and_check(raw) {
            Ok(p) => Ok(p),
            Err(StatusCode::PermissionDenied) => {
                if let Some(g) = &self.host_guard {
                    g.record_sftp_denied();
                }
                Err(StatusCode::PermissionDenied)
            }
            Err(e) => Err(e),
        }
    }
}

fn map_io_err(err: std::io::Error) -> StatusCode {
    match err.kind() {
        std::io::ErrorKind::NotFound => StatusCode::NoSuchFile,
        std::io::ErrorKind::PermissionDenied => StatusCode::PermissionDenied,
        _ => StatusCode::Failure,
    }
}

fn ok_status(id: u32) -> Status {
    Status {
        id,
        status_code: StatusCode::Ok,
        error_message: "Ok".into(),
        language_tag: "en-US".into(),
    }
}

impl russh_sftp::server::Handler for EmbeddedSftpHandler {
    type Error = StatusCode;

    fn unimplemented(&self) -> Self::Error {
        StatusCode::OpUnsupported
    }

    async fn init(
        &mut self,
        _version: u32,
        _extensions: HashMap<String, String>,
    ) -> Result<Version, Self::Error> {
        Ok(Version::new())
    }

    async fn open(
        &mut self,
        id: u32,
        filename: String,
        pflags: OpenFlags,
        _attrs: FileAttributes,
    ) -> Result<Handle, Self::Error> {
        let path = self.check_path(&filename)?;
        let mut std_opts: std::fs::OpenOptions = pflags.into();
        // Ensure at least read or write if client only passed CREATE/TRUNCATE.
        if !pflags.intersects(OpenFlags::READ | OpenFlags::WRITE | OpenFlags::APPEND) {
            std_opts.read(true);
        }
        let file = OpenOptions::from(std_opts)
            .open(&path)
            .await
            .map_err(map_io_err)?;
        let handle = self.alloc_handle();
        self.handles.insert(handle.clone(), OpenEntry::File(file));
        Ok(Handle { id, handle })
    }

    async fn close(&mut self, id: u32, handle: String) -> Result<Status, Self::Error> {
        self.handles
            .remove(&handle)
            .ok_or(StatusCode::NoSuchFile)?;
        Ok(ok_status(id))
    }

    async fn read(
        &mut self,
        id: u32,
        handle: String,
        offset: u64,
        len: u32,
    ) -> Result<Data, Self::Error> {
        let Some(OpenEntry::File(file)) = self.handles.get_mut(&handle) else {
            return Err(StatusCode::Failure);
        };
        file.seek(SeekFrom::Start(offset))
            .await
            .map_err(map_io_err)?;
        let capped = (len as usize).min(256 * 1024);
        let mut buf = vec![0u8; capped];
        let n = file.read(&mut buf).await.map_err(map_io_err)?;
        if n == 0 {
            return Err(StatusCode::Eof);
        }
        buf.truncate(n);
        Ok(Data { id, data: buf })
    }

    async fn write(
        &mut self,
        id: u32,
        handle: String,
        offset: u64,
        data: Vec<u8>,
    ) -> Result<Status, Self::Error> {
        let Some(OpenEntry::File(file)) = self.handles.get_mut(&handle) else {
            return Err(StatusCode::Failure);
        };
        file.seek(SeekFrom::Start(offset))
            .await
            .map_err(map_io_err)?;
        file.write_all(&data).await.map_err(map_io_err)?;
        Ok(ok_status(id))
    }

    async fn lstat(&mut self, id: u32, path: String) -> Result<Attrs, Self::Error> {
        let p = self.check_path(&path)?;
        let meta = fs::symlink_metadata(&p).await.map_err(map_io_err)?;
        Ok(Attrs {
            id,
            attrs: FileAttributes::from(&meta),
        })
    }

    async fn fstat(&mut self, id: u32, handle: String) -> Result<Attrs, Self::Error> {
        let Some(OpenEntry::File(file)) = self.handles.get_mut(&handle) else {
            return Err(StatusCode::Failure);
        };
        let meta = file.metadata().await.map_err(map_io_err)?;
        Ok(Attrs {
            id,
            attrs: FileAttributes::from(&meta),
        })
    }

    async fn stat(&mut self, id: u32, path: String) -> Result<Attrs, Self::Error> {
        let p = self.check_path(&path)?;
        let meta = fs::metadata(&p).await.map_err(map_io_err)?;
        Ok(Attrs {
            id,
            attrs: FileAttributes::from(&meta),
        })
    }

    async fn setstat(
        &mut self,
        id: u32,
        path: String,
        attrs: FileAttributes,
    ) -> Result<Status, Self::Error> {
        let p = self.check_path(&path)?;
        #[cfg(unix)]
        if let Some(perm) = attrs.permissions {
            use std::os::unix::fs::PermissionsExt;
            let _ = fs::set_permissions(&p, std::fs::Permissions::from_mode(perm & 0o7777)).await;
        }
        #[cfg(not(unix))]
        let _ = (&p, attrs);
        Ok(ok_status(id))
    }

    async fn fsetstat(
        &mut self,
        id: u32,
        handle: String,
        attrs: FileAttributes,
    ) -> Result<Status, Self::Error> {
        let Some(OpenEntry::File(file)) = self.handles.get_mut(&handle) else {
            return Err(StatusCode::Failure);
        };
        #[cfg(unix)]
        if let Some(perm) = attrs.permissions {
            use std::os::unix::fs::PermissionsExt;
            let _ = file
                .set_permissions(std::fs::Permissions::from_mode(perm & 0o7777))
                .await;
        }
        #[cfg(not(unix))]
        let _ = (file, attrs);
        Ok(ok_status(id))
    }

    async fn opendir(&mut self, id: u32, path: String) -> Result<Handle, Self::Error> {
        let p = self.check_path(&path)?;
        let mut rd = fs::read_dir(&p).await.map_err(map_io_err)?;
        let mut entries = Vec::new();
        while let Ok(Some(ent)) = rd.next_entry().await {
            let fname = ent.file_name().to_string_lossy().to_string();
            let attrs = match ent.metadata().await {
                Ok(m) => FileAttributes::from(&m),
                Err(_) => FileAttributes::dummy(),
            };
            entries.push(File::new(fname, attrs));
        }
        let handle = self.alloc_handle();
        self.handles.insert(
            handle.clone(),
            OpenEntry::Dir {
                entries,
                done: false,
            },
        );
        Ok(Handle { id, handle })
    }

    async fn readdir(&mut self, id: u32, handle: String) -> Result<Name, Self::Error> {
        let Some(OpenEntry::Dir { entries, done }) = self.handles.get_mut(&handle) else {
            return Err(StatusCode::Failure);
        };
        if *done {
            return Err(StatusCode::Eof);
        }
        *done = true;
        Ok(Name {
            id,
            files: std::mem::take(entries),
        })
    }

    async fn remove(&mut self, id: u32, filename: String) -> Result<Status, Self::Error> {
        let p = self.check_path(&filename)?;
        fs::remove_file(&p).await.map_err(map_io_err)?;
        Ok(ok_status(id))
    }

    async fn mkdir(
        &mut self,
        id: u32,
        path: String,
        _attrs: FileAttributes,
    ) -> Result<Status, Self::Error> {
        let p = self.check_path(&path)?;
        fs::create_dir(&p).await.map_err(map_io_err)?;
        Ok(ok_status(id))
    }

    async fn rmdir(&mut self, id: u32, path: String) -> Result<Status, Self::Error> {
        let p = self.check_path(&path)?;
        fs::remove_dir(&p).await.map_err(map_io_err)?;
        Ok(ok_status(id))
    }

    async fn realpath(&mut self, id: u32, path: String) -> Result<Name, Self::Error> {
        let resolved = self.check_path(&path)?;
        #[cfg(not(windows))]
        let s = resolved.to_string_lossy().to_string();
        #[cfg(windows)]
        let mut s = resolved.to_string_lossy().to_string();
        #[cfg(windows)]
        {
            s = s.replace('\\', "/");
            if !s.starts_with('/') {
                s = format!("/{s}");
            }
        }
        Ok(Name {
            id,
            files: vec![File::dummy(s)],
        })
    }

    async fn rename(
        &mut self,
        id: u32,
        oldpath: String,
        newpath: String,
    ) -> Result<Status, Self::Error> {
        let old_p = self.check_path(&oldpath)?;
        let new_p = self.check_path(&newpath)?;
        fs::rename(old_p, new_p).await.map_err(map_io_err)?;
        Ok(ok_status(id))
    }

    async fn readlink(&mut self, id: u32, path: String) -> Result<Name, Self::Error> {
        let p = self.check_path(&path)?;
        let target = fs::read_link(&p).await.map_err(map_io_err)?;
        Ok(Name {
            id,
            files: vec![File::dummy(target.to_string_lossy().to_string())],
        })
    }
}
