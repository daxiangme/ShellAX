//! 读取系统剪贴板中的文件/文件夹（资源管理器 / Finder 复制），并格式化为可粘贴到终端的路径文本。

use std::path::PathBuf;

/// 剪贴板中复制的文件路径；没有文件时返回 None。
pub fn read() -> Option<Vec<PathBuf>> {
    let v = imp::read()?;
    if v.is_empty() {
        None
    } else {
        Some(v)
    }
}

/// 多个路径以空格分隔；`windows_shell` 为 true 时使用双引号，否则使用 POSIX 单引号。
pub fn format(paths: &[PathBuf], windows_shell: bool) -> String {
    paths
        .iter()
        .map(|p| quote(&p.to_string_lossy(), windows_shell))
        .collect::<Vec<_>>()
        .join(" ")
}

pub fn quote(s: &str, windows_shell: bool) -> String {
    if windows_shell {
        let special = |c: char| c.is_whitespace() || "&()[]{}^=;!'+,`~$@#%".contains(c);
        if s.chars().any(special) {
            format!("\"{s}\"")
        } else {
            s.to_string()
        }
    } else {
        let safe = |c: char| {
            c.is_ascii_alphanumeric()
                || "/._-+,:@%=".contains(c)
                || (!c.is_ascii() && !c.is_whitespace())
        };
        if !s.is_empty() && s.chars().all(safe) {
            s.to_string()
        } else {
            format!("'{}'", s.replace('\'', r"'\''"))
        }
    }
}

/// file:// URL 转本地路径（含百分号解码）。
pub fn file_url_to_path(url: &str) -> Option<PathBuf> {
    let rest = url.strip_prefix("file://")?;
    let rest = rest.strip_prefix("localhost").unwrap_or(rest);
    let b = rest.as_bytes();
    let mut out = Vec::with_capacity(b.len());
    let mut i = 0;
    while i < b.len() {
        if b[i] == b'%' && i + 2 < b.len() {
            if let Ok(v) = u8::from_str_radix(std::str::from_utf8(&b[i + 1..i + 3]).ok()?, 16) {
                out.push(v);
                i += 3;
                continue;
            }
        }
        out.push(b[i]);
        i += 1;
    }
    let mut s = String::from_utf8(out).ok()?;
    if !s.starts_with('/') || s.contains('\0') || s.starts_with("/.file/id=") {
        return None;
    }
    if s.len() > 1 && s.ends_with('/') {
        s.pop();
    }
    Some(PathBuf::from(s))
}

#[cfg(windows)]
mod imp {
    use std::os::windows::ffi::OsStringExt;
    use std::path::PathBuf;
    use windows_sys::Win32::System::DataExchange::{
        CloseClipboard, GetClipboardData, IsClipboardFormatAvailable, OpenClipboard,
    };
    use windows_sys::Win32::UI::Shell::{DragQueryFileW, HDROP};
    const CF_HDROP: u32 = 15;

    pub fn read() -> Option<Vec<PathBuf>> {
        unsafe {
            if IsClipboardFormatAvailable(CF_HDROP) == 0 {
                return None;
            }
            if OpenClipboard(std::ptr::null_mut()) == 0 {
                return None;
            }
            let h = GetClipboardData(CF_HDROP);
            let mut out = Vec::new();
            if !h.is_null() {
                let drop = h as HDROP;
                let n = DragQueryFileW(drop, u32::MAX, std::ptr::null_mut(), 0);
                for i in 0..n {
                    let len = DragQueryFileW(drop, i, std::ptr::null_mut(), 0);
                    let mut buf = vec![0u16; len as usize + 1];
                    let got = DragQueryFileW(drop, i, buf.as_mut_ptr(), buf.len() as u32);
                    buf.truncate(got as usize);
                    out.push(PathBuf::from(std::ffi::OsString::from_wide(&buf)));
                }
            }
            CloseClipboard();
            Some(out)
        }
    }
}

#[cfg(target_os = "macos")]
#[allow(unexpected_cfgs)]
mod imp {
    use objc::runtime::{Object, BOOL, NO};
    use objc::{class, msg_send, sel, sel_impl};
    use std::path::PathBuf;

    pub(super) unsafe fn nsstring(s: &str) -> *mut Object {
        let c = std::ffi::CString::new(s).unwrap();
        msg_send![class!(NSString), stringWithUTF8String: c.as_ptr()]
    }
    pub(super) unsafe fn to_string(o: *mut Object) -> Option<String> {
        if o.is_null() {
            return None;
        }
        let p: *const std::os::raw::c_char = msg_send![o, UTF8String];
        if p.is_null() {
            return None;
        }
        Some(std::ffi::CStr::from_ptr(p).to_string_lossy().into_owned())
    }

    pub(super) unsafe fn resolve_file_url(raw: *mut Object) -> Option<PathBuf> {
        if raw.is_null() {
            return None;
        }
        let url: *mut Object = msg_send![class!(NSURL), URLWithString: raw];
        if url.is_null() {
            return None;
        }
        let is_file: BOOL = msg_send![url, isFileURL];
        if is_file == NO {
            return None;
        }
        let path_url: *mut Object = msg_send![url, filePathURL];
        if path_url.is_null() {
            return None;
        }
        let path: *mut Object = msg_send![path_url, path];
        let mut s = to_string(path)?;
        if !s.starts_with('/') || s.contains('\0') || s.starts_with("/.file/id=") {
            return None;
        }
        if s.len() > 1 && s.ends_with('/') {
            s.pop();
        }
        Some(PathBuf::from(s))
    }

    unsafe fn types(pb: *mut Object) -> Vec<String> {
        let arr: *mut Object = msg_send![pb, types];
        if arr.is_null() {
            return Vec::new();
        }
        let n: usize = msg_send![arr, count];
        (0..n)
            .filter_map(|i| {
                let o: *mut Object = msg_send![arr, objectAtIndex: i];
                to_string(o)
            })
            .collect()
    }

    /// 仅当剪贴板确实含有文件 URL（Finder 复制）时返回路径；普通文本复制一律返回 None，走文本粘贴。
    pub fn read() -> Option<Vec<PathBuf>> {
        unsafe {
            let pb: *mut Object = msg_send![class!(NSPasteboard), generalPasteboard];
            if pb.is_null() {
                return None;
            }
            let tys = types(pb);
            let has_url = tys.iter().any(|t| t == "public.file-url");
            let has_names = tys.iter().any(|t| t == "NSFilenamesPboardType");
            if !has_url && !has_names {
                return None;
            }
            let mut out = Vec::new();
            if has_url {
                let items: *mut Object = msg_send![pb, pasteboardItems];
                if !items.is_null() {
                    let n: usize = msg_send![items, count];
                    let ty = nsstring("public.file-url");
                    for i in 0..n {
                        let item: *mut Object = msg_send![items, objectAtIndex: i];
                        let s: *mut Object = msg_send![item, stringForType: ty];
                        let resolved = resolve_file_url(s)
                            .or_else(|| to_string(s).and_then(|u| super::file_url_to_path(&u)));
                        if let Some(p) = resolved {
                            out.push(p);
                        }
                    }
                }
            }
            if out.is_empty() && has_names {
                let arr: *mut Object =
                    msg_send![pb, propertyListForType: nsstring("NSFilenamesPboardType")];
                if !arr.is_null() {
                    let is_arr: BOOL = msg_send![arr, isKindOfClass: class!(NSArray)];
                    if is_arr != NO {
                        let n: usize = msg_send![arr, count];
                        for i in 0..n {
                            let s: *mut Object = msg_send![arr, objectAtIndex: i];
                            if let Some(p) = to_string(s) {
                                out.push(PathBuf::from(p));
                            }
                        }
                    }
                }
            }
            out.retain(|p| p.is_absolute());
            if out.is_empty() {
                None
            } else {
                Some(out)
            }
        }
    }
}

#[cfg(not(any(windows, target_os = "macos")))]
mod imp {
    pub fn read() -> Option<Vec<std::path::PathBuf>> {
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn quoting() {
        assert_eq!(quote("/a/b", false), "/a/b");
        assert_eq!(quote("/a b/it's", false), r"'/a b/it'\''s'");
        assert_eq!(quote(r"C:\a b", true), r#""C:\a b""#);
        assert_eq!(quote(r"C:\ab", true), r"C:\ab");
        assert_eq!(
            format(&[PathBuf::from("/x"), PathBuf::from("/y z")], false),
            "/x '/y z'"
        );
        assert!(file_url_to_path("hello").is_none());
        assert!(file_url_to_path("file://host/x").is_none());
        assert!(file_url_to_path("file:///.file/id=6571367.15051692").is_none());
        assert_eq!(
            file_url_to_path("file:///Users/a/My%20Dir/").unwrap(),
            PathBuf::from("/Users/a/My Dir")
        );
    }

    #[cfg(target_os = "macos")]
    #[test]
    #[allow(unexpected_cfgs)]
    fn macos_resolves_file_reference_url() {
        use objc::runtime::Object;
        use objc::{class, msg_send, sel, sel_impl};

        let target = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("Cargo.toml");
        let expected = std::fs::canonicalize(&target).unwrap();

        unsafe {
            let path_ns = imp::nsstring(target.to_str().unwrap());
            let file_url: *mut Object = msg_send![class!(NSURL), fileURLWithPath: path_ns];
            assert!(!file_url.is_null());
            let ref_url: *mut Object = msg_send![file_url, fileReferenceURL];
            assert!(!ref_url.is_null());
            let ref_str: *mut Object = msg_send![ref_url, absoluteString];
            let ref_text = imp::to_string(ref_str).unwrap();
            assert!(
                ref_text.starts_with("file:///.file/id="),
                "unexpected fileReferenceURL: {ref_text}"
            );

            let resolved = imp::resolve_file_url(ref_str).unwrap();
            assert_eq!(std::fs::canonicalize(resolved).unwrap(), expected);

            let http_str = imp::nsstring("https://example.com/a");
            assert!(imp::resolve_file_url(http_str).is_none());
        }
    }
}
