//! Pure-Rust ZIP archive extractor supporting Store (method 0) and Deflate (method 8, RFC 1951).
//!
//! Designed for extension packs without adding external crate dependencies:
//! - Reads the Central Directory and Local File Headers with CRC-32 verification.
//! - Protects against Zip-Slip path traversal (`..`, absolute paths, drive prefixes, symlinks).
//! - Enforces extraction limits on file count and total uncompressed size.
//! - Preserves Unix executable permissions when recorded in ZIP external attributes.

use std::fs::{self, File};
use std::io::Write;
use std::path::{Component, Path, PathBuf};

const SIG_EOCD: u32 = 0x0605_4b50;
const SIG_CDFH: u32 = 0x0201_4b50;
const SIG_LFH: u32 = 0x0403_4b50;

const METHOD_STORE: u16 = 0;
const METHOD_DEFLATE: u16 = 8;

const MAX_FILES: usize = 2048;
const MAX_TOTAL_UNCOMPRESSED: u64 = 512 * 1024 * 1024; // 512 MiB

/// Returns true if the file looks like a ZIP archive (by `.zip` extension or `PK` magic bytes).
pub fn is_zip_file(path: &Path) -> bool {
    if path
        .extension()
        .is_some_and(|e| e.eq_ignore_ascii_case("zip"))
    {
        return true;
    }
    let Ok(mut f) = File::open(path) else {
        return false;
    };
    let mut magic = [0u8; 4];
    use std::io::Read;
    if f.read_exact(&mut magic).is_err() {
        return false;
    }
    magic == [b'P', b'K', 0x03, 0x04] || magic == [b'P', b'K', 0x05, 0x06]
}

/// Safely extracts a ZIP archive at `zip_path` into `dest_dir`.
/// Returns the list of extracted file paths relative to `dest_dir`.
pub fn extract_zip(zip_path: &Path, dest_dir: &Path) -> Result<Vec<PathBuf>, String> {
    let data = fs::read(zip_path)
        .map_err(|e| format!("failed to read zip '{}': {e}", zip_path.display()))?;
    extract_zip_bytes(&data, dest_dir)
}

/// Safely extracts a ZIP archive from raw bytes into `dest_dir`.
pub fn extract_zip_bytes(data: &[u8], dest_dir: &Path) -> Result<Vec<PathBuf>, String> {
    let entries = parse_central_directory(data)?;
    if entries.len() > MAX_FILES {
        return Err(format!(
            "zip archive contains too many entries ({} > {MAX_FILES})",
            entries.len()
        ));
    }

    fs::create_dir_all(dest_dir).map_err(|e| {
        format!(
            "failed to create extraction dir '{}': {e}",
            dest_dir.display()
        )
    })?;

    let mut extracted = Vec::new();
    let mut total_written: u64 = 0;

    for entry in entries {
        if entry.is_symlink() {
            return Err(format!(
                "zip archive contains unsupported symlink entry: '{}'",
                entry.name
            ));
        }

        let rel = sanitize_zip_path(&entry.name)?;
        if rel.as_os_str().is_empty() {
            continue;
        }
        let target = dest_dir.join(&rel);

        if entry.name.ends_with('/') || entry.is_dir() {
            fs::create_dir_all(&target).map_err(|e| {
                format!(
                    "failed to create directory '{}': {e}",
                    target.display()
                )
            })?;
            continue;
        }

        // Parse local file header to find exact payload offset.
        let lfh = entry.local_header_offset as usize;
        if lfh + 30 > data.len() {
            return Err(format!("truncated local header for '{}'", entry.name));
        }
        if read_u32_le(data, lfh) != SIG_LFH {
            return Err(format!("invalid local file header for '{}'", entry.name));
        }
        let lfh_name_len = read_u16_le(data, lfh + 26) as usize;
        let lfh_extra_len = read_u16_le(data, lfh + 28) as usize;
        let payload_start = lfh
            .checked_add(30)
            .and_then(|v| v.checked_add(lfh_name_len))
            .and_then(|v| v.checked_add(lfh_extra_len))
            .ok_or_else(|| format!("zip offset overflow for '{}'", entry.name))?;
        let comp_size = entry.compressed_size as usize;
        let payload_end = payload_start
            .checked_add(comp_size)
            .ok_or_else(|| format!("zip size overflow for '{}'", entry.name))?;
        if payload_end > data.len() {
            return Err(format!("truncated payload for '{}'", entry.name));
        }
        let payload = &data[payload_start..payload_end];

        let remaining_budget = MAX_TOTAL_UNCOMPRESSED.saturating_sub(total_written);
        let decoded = match entry.compression_method {
            METHOD_STORE => {
                if payload.len() as u64 > remaining_budget {
                    return Err("zip archive exceeds maximum allowed uncompressed size".into());
                }
                payload.to_vec()
            }
            METHOD_DEFLATE => inflate_raw(payload, remaining_budget as usize)
                .map_err(|e| format!("failed to inflate '{}': {e}", entry.name))?,
            other => {
                return Err(format!(
                    "unsupported zip compression method {other} for '{}'",
                    entry.name
                ));
            }
        };

        if decoded.len() as u64 != entry.uncompressed_size as u64 {
            return Err(format!(
                "size mismatch for '{}': expected {}, got {}",
                entry.name,
                entry.uncompressed_size,
                decoded.len()
            ));
        }
        let got_crc = crc32(&decoded);
        if got_crc != entry.crc32 {
            return Err(format!(
                "CRC-32 mismatch for '{}': expected {:08x}, got {:08x}",
                entry.name, entry.crc32, got_crc
            ));
        }

        total_written = total_written.saturating_add(decoded.len() as u64);
        if total_written > MAX_TOTAL_UNCOMPRESSED {
            return Err("zip archive exceeds maximum allowed uncompressed size".into());
        }

        if let Some(parent) = target.parent() {
            fs::create_dir_all(parent).map_err(|e| {
                format!(
                    "failed to create parent directory '{}': {e}",
                    parent.display()
                )
            })?;
        }
        let mut out = File::create(&target)
            .map_err(|e| format!("failed to create '{}': {e}", target.display()))?;
        out.write_all(&decoded)
            .map_err(|e| format!("failed to write '{}': {e}", target.display()))?;

        #[cfg(unix)]
        if let Some(mode) = entry.unix_mode() {
            use std::os::unix::fs::PermissionsExt;
            let perm_bits = (mode & 0o777) | 0o600;
            let _ = fs::set_permissions(&target, fs::Permissions::from_mode(perm_bits));
        }

        extracted.push(rel);
    }

    Ok(extracted)
}

#[derive(Debug)]
struct CdEntry {
    name: String,
    compression_method: u16,
    crc32: u32,
    compressed_size: u32,
    uncompressed_size: u32,
    local_header_offset: u32,
    version_made_by: u16,
    external_attr: u32,
}

impl CdEntry {
    fn unix_mode(&self) -> Option<u32> {
        let host_os = self.version_made_by >> 8;
        // 3 = Unix, 19 = macOS (OS X / Darwin)
        if host_os == 3 || host_os == 19 {
            let mode = self.external_attr >> 16;
            if mode != 0 {
                return Some(mode);
            }
        }
        None
    }

    fn is_symlink(&self) -> bool {
        self.unix_mode()
            .is_some_and(|m| (m & 0o170_000) == 0o120_000)
    }

    fn is_dir(&self) -> bool {
        if let Some(m) = self.unix_mode() {
            if (m & 0o170_000) == 0o040_000 {
                return true;
            }
        }
        // DOS directory attribute bit (0x10)
        (self.external_attr & 0x10) != 0 && self.uncompressed_size == 0
    }
}

fn parse_central_directory(data: &[u8]) -> Result<Vec<CdEntry>, String> {
    if data.len() < 22 {
        return Err("invalid zip archive: file too short".into());
    }
    // Search backwards for End of Central Directory (max comment length = 65535).
    let min_pos = data.len().saturating_sub(22 + 65535);
    let mut eocd_pos = None;
    for pos in (min_pos..=data.len() - 22).rev() {
        if read_u32_le(data, pos) == SIG_EOCD {
            let comment_len = read_u16_le(data, pos + 20) as usize;
            if pos + 22 + comment_len == data.len() {
                eocd_pos = Some(pos);
                break;
            }
        }
    }
    let eocd = eocd_pos.ok_or_else(|| "invalid zip archive: EOCD not found".to_string())?;

    let entry_count = read_u16_le(data, eocd + 10) as usize;
    let cd_size = read_u32_le(data, eocd + 12) as usize;
    let cd_offset = read_u32_le(data, eocd + 16) as usize;

    if entry_count == 0xffff || cd_offset == 0xffff_ffff || cd_size == 0xffff_ffff {
        return Err("ZIP64 archives are not supported".into());
    }
    if cd_offset.saturating_add(cd_size) > data.len() {
        return Err("invalid zip archive: central directory out of bounds".into());
    }

    let mut entries = Vec::with_capacity(entry_count.min(MAX_FILES));
    let mut pos = cd_offset;
    let cd_end = cd_offset + cd_size;

    for _ in 0..entry_count {
        if pos + 46 > cd_end {
            return Err("invalid zip archive: truncated central directory entry".into());
        }
        if read_u32_le(data, pos) != SIG_CDFH {
            return Err("invalid zip archive: bad central directory signature".into());
        }
        let version_made_by = read_u16_le(data, pos + 4);
        let flags = read_u16_le(data, pos + 8);
        if (flags & 0x01) != 0 {
            return Err("encrypted zip archives are not supported".into());
        }
        let compression_method = read_u16_le(data, pos + 10);
        let crc32 = read_u32_le(data, pos + 16);
        let compressed_size = read_u32_le(data, pos + 20);
        let uncompressed_size = read_u32_le(data, pos + 24);
        let name_len = read_u16_le(data, pos + 28) as usize;
        let extra_len = read_u16_le(data, pos + 30) as usize;
        let comment_len = read_u16_le(data, pos + 32) as usize;
        let external_attr = read_u32_le(data, pos + 38);
        let local_header_offset = read_u32_le(data, pos + 42);

        let name_start = pos + 46;
        let name_end = name_start + name_len;
        let next_pos = name_end + extra_len + comment_len;
        if next_pos > cd_end {
            return Err("invalid zip archive: central directory entry overflows".into());
        }
        let name = String::from_utf8(data[name_start..name_end].to_vec())
            .map_err(|_| "invalid zip archive: non-UTF-8 entry name".to_string())?;

        entries.push(CdEntry {
            name,
            compression_method,
            crc32,
            compressed_size,
            uncompressed_size,
            local_header_offset,
            version_made_by,
            external_attr,
        });
        pos = next_pos;
    }

    Ok(entries)
}

/// Validates and normalizes an entry path inside a ZIP archive, rejecting traversal attacks.
pub(crate) fn sanitize_zip_path(raw: &str) -> Result<PathBuf, String> {
    if raw.contains('\0') {
        return Err("zip entry path contains NUL byte".into());
    }
    let normalized = raw.replace('\\', "/");
    if normalized.starts_with('/') {
        return Err(format!("zip entry has absolute path: '{raw}'"));
    }
    // Reject Windows drive letter prefixes like "C:/..." or "C:..."
    let bytes = normalized.as_bytes();
    if bytes.len() >= 2 && bytes[0].is_ascii_alphabetic() && bytes[1] == b':' {
        return Err(format!("zip entry has drive prefix: '{raw}'"));
    }

    let mut clean = PathBuf::new();
    for comp in Path::new(&normalized).components() {
        match comp {
            Component::Normal(part) => {
                if part.is_empty() {
                    continue;
                }
                clean.push(part);
            }
            Component::CurDir => {}
            Component::ParentDir | Component::RootDir | Component::Prefix(_) => {
                return Err(format!("zip entry escapes target directory: '{raw}'"));
            }
        }
    }
    Ok(clean)
}

fn read_u16_le(buf: &[u8], off: usize) -> u16 {
    u16::from_le_bytes([buf[off], buf[off + 1]])
}

fn read_u32_le(buf: &[u8], off: usize) -> u32 {
    u32::from_le_bytes([buf[off], buf[off + 1], buf[off + 2], buf[off + 3]])
}

/// Standard IEEE 802.3 CRC-32 used by ZIP.
pub(crate) fn crc32(bytes: &[u8]) -> u32 {
    let mut crc: u32 = 0xffff_ffff;
    for &b in bytes {
        crc ^= b as u32;
        for _ in 0..8 {
            let mask = (crc & 1).wrapping_neg();
            crc = (crc >> 1) ^ (0xedb8_8320 & mask);
        }
    }
    !crc
}

// ---------- RFC 1951 Raw Deflate Decoder (Inflate) ----------

struct BitReader<'a> {
    data: &'a [u8],
    pos: usize,
    bit_buf: u64,
    bit_len: u32,
}

impl<'a> BitReader<'a> {
    fn new(data: &'a [u8]) -> Self {
        Self {
            data,
            pos: 0,
            bit_buf: 0,
            bit_len: 0,
        }
    }

    fn ensure(&mut self, n: u32) -> Result<(), String> {
        while self.bit_len < n {
            if self.pos >= self.data.len() {
                return Err("unexpected EOF in deflate stream".into());
            }
            self.bit_buf |= (self.data[self.pos] as u64) << self.bit_len;
            self.pos += 1;
            self.bit_len += 8;
        }
        Ok(())
    }

    fn read_bits(&mut self, n: u32) -> Result<u32, String> {
        if n == 0 {
            return Ok(0);
        }
        self.ensure(n)?;
        let val = (self.bit_buf & ((1u64 << n) - 1)) as u32;
        self.bit_buf >>= n;
        self.bit_len -= n;
        Ok(val)
    }

    fn align_byte(&mut self) {
        let drop = self.bit_len & 7;
        self.bit_buf >>= drop;
        self.bit_len -= drop;
    }

    fn read_u16_aligned(&mut self) -> Result<u16, String> {
        let lo = self.read_bits(8)? as u16;
        let hi = self.read_bits(8)? as u16;
        Ok(lo | (hi << 8))
    }

    fn read_bytes_aligned(&mut self, count: usize, out: &mut Vec<u8>) -> Result<(), String> {
        // Drain any whole bytes still buffered in bit_buf first.
        let mut remaining = count;
        while remaining > 0 && self.bit_len >= 8 {
            out.push((self.bit_buf & 0xff) as u8);
            self.bit_buf >>= 8;
            self.bit_len -= 8;
            remaining -= 1;
        }
        if self.pos + remaining > self.data.len() {
            return Err("unexpected EOF in stored deflate block".into());
        }
        out.extend_from_slice(&self.data[self.pos..self.pos + remaining]);
        self.pos += remaining;
        Ok(())
    }
}

const MAX_BITS: usize = 15;

struct HuffTree {
    counts: [u16; MAX_BITS + 1],
    symbols: Vec<u16>,
}

impl HuffTree {
    fn from_lengths(lengths: &[u8]) -> Result<Self, String> {
        let mut counts = [0u16; MAX_BITS + 1];
        for &len in lengths {
            let l = len as usize;
            if l > MAX_BITS {
                return Err("huffman code length exceeds 15 bits".into());
            }
            if l > 0 {
                counts[l] = counts[l]
                    .checked_add(1)
                    .ok_or_else(|| "huffman symbol count overflow".to_string())?;
            }
        }

        // Check for oversubscribed tree.
        let mut left: i32 = 1;
        for &c in &counts[1..=MAX_BITS] {
            left <<= 1;
            left -= c as i32;
            if left < 0 {
                return Err("oversubscribed huffman tree".into());
            }
        }

        let mut offsets = [0u16; MAX_BITS + 1];
        let mut total = 0u16;
        for bits in 1..=MAX_BITS {
            offsets[bits] = total;
            total += counts[bits];
        }

        let mut symbols = vec![0u16; total as usize];
        for (sym, &len) in lengths.iter().enumerate() {
            let l = len as usize;
            if l > 0 {
                let idx = offsets[l] as usize;
                symbols[idx] = sym as u16;
                offsets[l] += 1;
            }
        }

        Ok(Self { counts, symbols })
    }

    fn decode(&self, br: &mut BitReader<'_>) -> Result<u16, String> {
        let mut code: i32 = 0;
        let mut first: i32 = 0;
        let mut index: i32 = 0;
        for len in 1..=MAX_BITS {
            code |= br.read_bits(1)? as i32;
            let count = self.counts[len] as i32;
            if code - count < first {
                return Ok(self.symbols[(index + (code - first)) as usize]);
            }
            index += count;
            first = (first + count) << 1;
            code <<= 1;
        }
        Err("invalid huffman code in deflate stream".into())
    }
}

fn fixed_trees() -> (HuffTree, HuffTree) {
    let mut lit_len = [0u8; 288];
    lit_len[0..144].fill(8);
    lit_len[144..256].fill(9);
    lit_len[256..280].fill(7);
    lit_len[280..288].fill(8);
    let dist = [5u8; 32];
    (
        HuffTree::from_lengths(&lit_len).expect("fixed lit/len tree is valid"),
        HuffTree::from_lengths(&dist).expect("fixed dist tree is valid"),
    )
}

fn read_dynamic_trees(br: &mut BitReader<'_>) -> Result<(HuffTree, HuffTree), String> {
    const CL_ORDER: [usize; 19] = [
        16, 17, 18, 0, 8, 7, 9, 6, 10, 5, 11, 4, 12, 3, 13, 2, 14, 1, 15,
    ];
    let hlit = br.read_bits(5)? as usize + 257;
    let hdist = br.read_bits(5)? as usize + 1;
    let hclen = br.read_bits(4)? as usize + 4;
    if hlit > 286 || hdist > 30 {
        return Err("invalid dynamic huffman header counts".into());
    }

    let mut cl_lengths = [0u8; 19];
    for &idx in &CL_ORDER[..hclen] {
        cl_lengths[idx] = br.read_bits(3)? as u8;
    }
    let cl_tree = HuffTree::from_lengths(&cl_lengths)?;

    let total = hlit + hdist;
    let mut lengths = Vec::with_capacity(total);
    while lengths.len() < total {
        let sym = cl_tree.decode(br)?;
        match sym {
            0..=15 => lengths.push(sym as u8),
            16 => {
                let prev = *lengths
                    .last()
                    .ok_or_else(|| "repeat code 16 with no previous length".to_string())?;
                let rep = br.read_bits(2)? as usize + 3;
                if lengths.len() + rep > total {
                    return Err("huffman length repeat overflows table".into());
                }
                lengths.resize(lengths.len() + rep, prev);
            }
            17 => {
                let rep = br.read_bits(3)? as usize + 3;
                if lengths.len() + rep > total {
                    return Err("huffman zero repeat 17 overflows table".into());
                }
                lengths.resize(lengths.len() + rep, 0);
            }
            18 => {
                let rep = br.read_bits(7)? as usize + 11;
                if lengths.len() + rep > total {
                    return Err("huffman zero repeat 18 overflows table".into());
                }
                lengths.resize(lengths.len() + rep, 0);
            }
            _ => return Err(format!("invalid code length symbol {sym}")),
        }
    }

    let lit_tree = HuffTree::from_lengths(&lengths[..hlit])?;
    let dist_tree = HuffTree::from_lengths(&lengths[hlit..])?;
    Ok((lit_tree, dist_tree))
}

/// Inflates a raw RFC 1951 Deflate bitstream with an upper limit on output size.
pub(crate) fn inflate_raw(input: &[u8], max_out: usize) -> Result<Vec<u8>, String> {
    const LEN_BASE: [u16; 29] = [
        3, 4, 5, 6, 7, 8, 9, 10, 11, 13, 15, 17, 19, 23, 27, 31, 35, 43, 51, 59, 67, 83, 99, 115,
        131, 163, 195, 227, 258,
    ];
    const LEN_EXTRA: [u32; 29] = [
        0, 0, 0, 0, 0, 0, 0, 0, 1, 1, 1, 1, 2, 2, 2, 2, 3, 3, 3, 3, 4, 4, 4, 4, 5, 5, 5, 5, 0,
    ];
    const DIST_BASE: [u16; 30] = [
        1, 2, 3, 4, 5, 7, 9, 13, 17, 25, 33, 49, 65, 97, 129, 193, 257, 385, 513, 769, 1025, 1537,
        2049, 3073, 4097, 6145, 8193, 12289, 16385, 24577,
    ];
    const DIST_EXTRA: [u32; 30] = [
        0, 0, 0, 0, 1, 1, 2, 2, 3, 3, 4, 4, 5, 5, 6, 6, 7, 7, 8, 8, 9, 9, 10, 10, 11, 11, 12, 12,
        13, 13,
    ];

    let mut br = BitReader::new(input);
    let mut out = Vec::new();

    loop {
        let bfinal = br.read_bits(1)?;
        let btype = br.read_bits(2)?;
        match btype {
            0 => {
                br.align_byte();
                let len = br.read_u16_aligned()?;
                let nlen = br.read_u16_aligned()?;
                if len != !nlen {
                    return Err("corrupted stored block length check".into());
                }
                if out.len().saturating_add(len as usize) > max_out {
                    return Err("inflated data exceeds maximum size limit".into());
                }
                br.read_bytes_aligned(len as usize, &mut out)?;
            }
            1 | 2 => {
                let (lit_tree, dist_tree) = if btype == 1 {
                    fixed_trees()
                } else {
                    read_dynamic_trees(&mut br)?
                };
                loop {
                    let sym = lit_tree.decode(&mut br)?;
                    match sym {
                        0..=255 => {
                            if out.len() >= max_out {
                                return Err("inflated data exceeds maximum size limit".into());
                            }
                            out.push(sym as u8);
                        }
                        256 => break,
                        257..=285 => {
                            let idx = (sym - 257) as usize;
                            let length =
                                LEN_BASE[idx] as usize + br.read_bits(LEN_EXTRA[idx])? as usize;
                            let dsym = dist_tree.decode(&mut br)? as usize;
                            if dsym >= 30 {
                                return Err(format!("invalid deflate distance code {dsym}"));
                            }
                            let dist =
                                DIST_BASE[dsym] as usize + br.read_bits(DIST_EXTRA[dsym])? as usize;
                            if dist == 0 || dist > out.len() {
                                return Err("deflate back-reference beyond output start".into());
                            }
                            if out.len().saturating_add(length) > max_out {
                                return Err("inflated data exceeds maximum size limit".into());
                            }
                            for _ in 0..length {
                                let b = out[out.len() - dist];
                                out.push(b);
                            }
                        }
                        _ => return Err(format!("invalid deflate literal/length symbol {sym}")),
                    }
                }
            }
            _ => return Err("reserved deflate block type 3".into()),
        }

        if bfinal != 0 {
            break;
        }
    }

    Ok(out)
}

/// Helper for tests: creates a valid uncompressed (STORED) ZIP archive in memory.
#[cfg(test)]
pub(crate) fn build_stored_zip(files: &[(&str, &[u8], Option<u32>)]) -> Vec<u8> {
    build_stored_zip_with_host_os(3, files)
}

/// Helper for tests: creates a STORED ZIP archive with an explicit `version_made_by` host OS byte
/// (e.g. `3` for Unix, `19` for macOS/OSX).
#[cfg(test)]
pub(crate) fn build_stored_zip_with_host_os(
    host_os: u8,
    files: &[(&str, &[u8], Option<u32>)],
) -> Vec<u8> {
    let mut out = Vec::new();
    let mut cd = Vec::new();

    for &(name, content, unix_mode) in files {
        let offset = out.len() as u32;
        let c = crc32(content);
        let len = content.len() as u32;
        let name_bytes = name.as_bytes();

        // Local file header
        out.extend_from_slice(&SIG_LFH.to_le_bytes());
        out.extend_from_slice(&20u16.to_le_bytes()); // version needed
        out.extend_from_slice(&0u16.to_le_bytes()); // flags
        out.extend_from_slice(&METHOD_STORE.to_le_bytes());
        out.extend_from_slice(&0u16.to_le_bytes()); // mod time
        out.extend_from_slice(&0u16.to_le_bytes()); // mod date
        out.extend_from_slice(&c.to_le_bytes());
        out.extend_from_slice(&len.to_le_bytes());
        out.extend_from_slice(&len.to_le_bytes());
        out.extend_from_slice(&(name_bytes.len() as u16).to_le_bytes());
        out.extend_from_slice(&0u16.to_le_bytes()); // extra len
        out.extend_from_slice(name_bytes);
        out.extend_from_slice(content);

        // Central directory header
        let (ver_made, ext_attr) = match unix_mode {
            Some(mode) => ((u16::from(host_os) << 8) | 20u16, mode << 16),
            None => (20u16, 0u32),
        };
        cd.extend_from_slice(&SIG_CDFH.to_le_bytes());
        cd.extend_from_slice(&ver_made.to_le_bytes());
        cd.extend_from_slice(&20u16.to_le_bytes()); // version needed
        cd.extend_from_slice(&0u16.to_le_bytes()); // flags
        cd.extend_from_slice(&METHOD_STORE.to_le_bytes());
        cd.extend_from_slice(&0u16.to_le_bytes()); // mod time
        cd.extend_from_slice(&0u16.to_le_bytes()); // mod date
        cd.extend_from_slice(&c.to_le_bytes());
        cd.extend_from_slice(&len.to_le_bytes());
        cd.extend_from_slice(&len.to_le_bytes());
        cd.extend_from_slice(&(name_bytes.len() as u16).to_le_bytes());
        cd.extend_from_slice(&0u16.to_le_bytes()); // extra len
        cd.extend_from_slice(&0u16.to_le_bytes()); // comment len
        cd.extend_from_slice(&0u16.to_le_bytes()); // disk start
        cd.extend_from_slice(&0u16.to_le_bytes()); // internal attr
        cd.extend_from_slice(&ext_attr.to_le_bytes());
        cd.extend_from_slice(&offset.to_le_bytes());
        cd.extend_from_slice(name_bytes);
    }

    let cd_offset = out.len() as u32;
    let cd_size = cd.len() as u32;
    out.extend_from_slice(&cd);

    // EOCD
    out.extend_from_slice(&SIG_EOCD.to_le_bytes());
    out.extend_from_slice(&0u16.to_le_bytes()); // disk num
    out.extend_from_slice(&0u16.to_le_bytes()); // cd disk
    out.extend_from_slice(&(files.len() as u16).to_le_bytes());
    out.extend_from_slice(&(files.len() as u16).to_le_bytes());
    out.extend_from_slice(&cd_size.to_le_bytes());
    out.extend_from_slice(&cd_offset.to_le_bytes());
    out.extend_from_slice(&0u16.to_le_bytes()); // comment len

    out
}
