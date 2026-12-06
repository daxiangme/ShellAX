//! 扩展包：WebAssembly 模块，在 wasmi 解释器里运行，不提供 WASI，也不提供任何导入函数。
//! 宿主只负责把字节传进去、把字节取出来；界面由宿主按包里的工具描述原生渲染。
//!
//! ABI（版本 1），模块需导出：
//! - `memory`
//! - `shellax_alloc(len: i32) -> i32`：分配 `len` 字节，返回指针。
//! - `shellax_run(ptr: i32, len: i32) -> i64`：返回 `(ptr << 32) | len`。
//!
//! 请求与响应缓冲区格式相同：`[u32 LE json_len][json][附加字节]`。
//! 请求 JSON：`{"op":"manifest"|"run","lang":"zh-CN"|"en","tool":..,"args":{..},"files":[{"field","name","len"}]}`，
//! 文件内容按 `files` 顺序依次拼在 JSON 之后。`op=run` 时还带 `now_ms`（Unix 毫秒）与 `utc_offset`（秒），
//! 因为扩展包里没有时钟。
//! 响应 JSON：`op=manifest` 时为 [`PackManifest`]；`op=run` 时为 [`RunReply`]，附加字节是输出文件内容。
//! `RunReply` 的 `rows` / `meta` 是可选的按行结果，旧包不带这两个字段时按 `text` 显示。
use std::collections::{BTreeMap, HashMap};
use std::path::{Path, PathBuf};
use std::sync::{OnceLock, RwLock};
use std::time::UNIX_EPOCH;

use anyhow::{anyhow, bail, Context, Result};
use serde::{Deserialize, Serialize};

use crate::tools::{Args, Output, Row, RowFmt, Tone, ToolSpec};

mod catalog;
mod install;
mod registry;
pub mod sidecar_rpc;
mod zip_extract;

pub use catalog::{
    builtin_catalog, cached_catalog, cached_catalog_in, catalog_from_v1_index, catalog_url,
    catalog_url_for_source, current_target_triple, default_sidecar_entry_for, fetch_catalog,
    fetch_catalog_for_source, fetch_catalog_for_source_in, fetch_catalog_in, merge_with_builtin,
    parse_catalog_json, resolve_catalog_url, resolve_catalog_url_for_source, resolve_download_urls,
    rewrite_url_for_source, take_pending_extensions, take_pending_extensions_in, target_triple_for,
    v1_fallback_url_for, ArtifactSpec, CatalogEntry, ExtCatalog, ExtCategory, ExtDataSource,
    ExtKind, ExtSource, PresetSpec, CATALOG_SCHEMA_VERSION, CATALOG_URL, GITHUB_CATALOG_URL,
    GITHUB_INDEX_URL, GITHUB_RELEASE_BASE, GITEE_CATALOG_URL, GITEE_INDEX_URL, GITEE_RELEASE_BASE,
    NATIVE_TARGETS, PROTOCOL_API, TARGET_LINUX_ARM64, TARGET_LINUX_X64, TARGET_MAC_ARM64,
    TARGET_MAC_X64, TARGET_WASM32, TARGET_WIN_X64,
};
pub use install::{
    cleanup_pending_deletes_in, install_local_package, install_local_package_in,
    install_local_package_verified, install_remote, install_remote_for_source,
    install_remote_for_source_in, install_remote_in, install_remote_with_progress, sha256_file,
    uninstall_extension, uninstall_extension_in, verify_sha256,
};
pub use sidecar_rpc::{
    decode_rdp_frame_bgra, encode_rpc_request, inflate_zlib, parse_wire_line,
    probe_sidecar_manifest, resolve_winops_binary, PingResult, RdpConnectParams, RdpConnectResult,
    RdpFrameEvent, RdpInput, RdpMouseButton, RdpResizeResult, RpcRequest, RpcResponse,
    SidecarEvent, SidecarManifest, WinOpsClient, WinRmExecResult, WinRmTarget, WinRmTestResult,
    WireMessage,
};
pub use registry::{
    app_data_dir, bundled_dirs_from_exe, bundled_ext_dirs, extensions_dir, find_installed,
    is_installed, legacy_ext_dir, list_installed, list_installed_in, read_lock,
    resolve_sidecar_binary, resolve_sidecar_binary_in, validate_ext_id, write_lock_atomic,
    InstalledExt, LockedExt, PackMeta, RegistryLock, StorageRoots, LOCK_FILE_NAME, LOCK_VERSION,
    PACK_META_FILE_NAME,
};
pub use zip_extract::{extract_zip, extract_zip_bytes, is_zip_file};

pub const ABI: u32 = 1;
/// 扩展索引：发布在 ext-index 版本下的 index.json。
pub const INDEX_URL: &str =
    "https://github.com/daxiangme/ShellAX/releases/download/ext-index/index.json";
const FUEL: u64 = 400_000_000_000;
const MEMORY_LIMIT: usize = 1 << 30;
const MAX_REPLY: usize = 512 << 20;

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct PackManifest {
    #[serde(default)]
    pub abi: u32,
    pub id: String,
    pub name: String,
    pub version: String,
    #[serde(default)]
    pub description: String,
    #[serde(default)]
    pub tools: Vec<ToolSpec>,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct RunReply {
    #[serde(default)]
    pub text: String,
    #[serde(default)]
    pub error: Option<String>,
    #[serde(default)]
    pub color: Option<[u8; 4]>,
    #[serde(default)]
    pub file_name: Option<String>,
    /// 可选：按行的结果（键值）。旧包没有这个字段，仍按 `text` 显示。
    #[serde(default)]
    pub rows: Vec<ReplyRow>,
    /// 可选：键值结果上方的一行说明。
    #[serde(default)]
    pub meta: String,
}

/// 扩展包回复里的一行结果。除 `value` 外都可省略。
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct ReplyRow {
    #[serde(default)]
    pub label: String,
    #[serde(default)]
    pub value: String,
    /// 主结果：加大加粗。
    #[serde(default)]
    pub primary: bool,
    /// 行尾小标签。
    #[serde(default)]
    pub tag: String,
    /// 悬停提示。
    #[serde(default)]
    pub hint: String,
    /// 内容颜色：`good` / `warn` / `danger` / `accent` / `muted`；其它值忽略。
    #[serde(default)]
    pub tone: String,
}

fn tone_of(s: &str) -> Option<Tone> {
    match s {
        "good" => Some(Tone::Good),
        "warn" => Some(Tone::Warn),
        "danger" => Some(Tone::Danger),
        "accent" => Some(Tone::Accent),
        "muted" => Some(Tone::Muted),
        _ => None,
    }
}

impl ReplyRow {
    fn into_row(self) -> Row {
        let mut r = Row::kv(self.label, self.value);
        r.primary = self.primary;
        r.hint = self.hint;
        r.tone = tone_of(&self.tone);
        if !self.tag.is_empty() {
            r.tag = Some((self.tag, Tone::Muted));
        }
        r
    }
}

/// 把回复整理成界面用的结果：有 `rows` 时按键值行显示，文件结果附带描述，其余按文本。
fn output_of(r: RunReply, rest: &[u8], in_size: u64) -> Output {
    let file = r.file_name.map(|n| (n, rest.to_vec()));
    let info = file
        .as_ref()
        .map(|(n, b)| crate::tools::fileinfo::inspect(n, b));
    let mut o = if r.rows.is_empty() {
        Output {
            text: r.text,
            ..Default::default()
        }
    } else {
        let rows: Vec<Row> = r.rows.into_iter().map(ReplyRow::into_row).collect();
        let mut o = Output::kv(rows, RowFmt::Colon);
        if !r.text.is_empty() {
            o.text = r.text;
        }
        o
    };
    o.meta = r.meta;
    o.color = r.color;
    o.file = file;
    o.info = info;
    o.in_size = (in_size > 0).then_some(in_size);
    o
}

#[derive(Serialize)]
struct FileMeta<'a> {
    field: &'a str,
    name: String,
    len: usize,
}

/// 打包 `[u32 json_len][json][bytes]`。
pub fn frame(json: &[u8], bytes: &[u8]) -> Vec<u8> {
    let mut v = Vec::with_capacity(4 + json.len() + bytes.len());
    v.extend_from_slice(&(json.len() as u32).to_le_bytes());
    v.extend_from_slice(json);
    v.extend_from_slice(bytes);
    v
}

/// 拆开 `[u32 json_len][json][bytes]`。
pub fn unframe(buf: &[u8]) -> Result<(&[u8], &[u8])> {
    if buf.len() < 4 {
        bail!("reply too short");
    }
    let n = u32::from_le_bytes(buf[..4].try_into().unwrap()) as usize;
    if 4 + n > buf.len() {
        bail!("bad reply frame");
    }
    Ok((&buf[4..4 + n], &buf[4 + n..]))
}

fn lang() -> &'static str {
    if crate::i18n::current() == crate::i18n::Lang::ZhCn {
        "zh-CN"
    } else {
        "en"
    }
}

const MODULE_CACHE_MAX: usize = 32;

fn shared_engine() -> &'static wasmi::Engine {
    static ENGINE: OnceLock<wasmi::Engine> = OnceLock::new();
    ENGINE.get_or_init(|| {
        let mut cfg = wasmi::Config::default();
        cfg.consume_fuel(true);
        wasmi::Engine::new(&cfg)
    })
}

type ModuleCacheKey = (PathBuf, u64, u64);

fn module_cache() -> &'static RwLock<HashMap<ModuleCacheKey, wasmi::Module>> {
    static CACHE: OnceLock<RwLock<HashMap<ModuleCacheKey, wasmi::Module>>> = OnceLock::new();
    CACHE.get_or_init(|| RwLock::new(HashMap::new()))
}

fn wasm_file_cache_key(path: &Path) -> Result<ModuleCacheKey> {
    let meta = std::fs::metadata(path).with_context(|| path.display().to_string())?;
    let mtime = meta
        .modified()
        .ok()
        .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
        .map(|d| d.as_nanos() as u64)
        .unwrap_or(0);
    Ok((path.to_path_buf(), mtime, meta.len()))
}

fn load_cached_module(path: &Path) -> Result<wasmi::Module> {
    let key = wasm_file_cache_key(path)?;
    if let Some(m) = module_cache()
        .read()
        .unwrap_or_else(|e| e.into_inner())
        .get(&key)
        .cloned()
    {
        return Ok(m);
    }
    let wasm = std::fs::read(path).with_context(|| path.display().to_string())?;
    let engine = shared_engine();
    let module =
        wasmi::Module::new(engine, &wasm).map_err(|e| anyhow!("invalid extension module: {e}"))?;
    if module.imports().len() > 0 {
        bail!("extension modules must not import anything");
    }
    let mut guard = module_cache().write().unwrap_or_else(|e| e.into_inner());
    if guard.len() >= MODULE_CACHE_MAX && !guard.contains_key(&key) {
        guard.clear();
    }
    guard.insert(key, module.clone());
    Ok(module)
}

/// 在全新实例里调用一次 `shellax_run`。每次调用都重新实例化，调用之间不共享状态。
pub fn call(wasm: &[u8], req: &[u8]) -> Result<Vec<u8>> {
    call_with(wasm, req, FUEL)
}

fn call_with(wasm: &[u8], req: &[u8], fuel: u64) -> Result<Vec<u8>> {
    let engine = shared_engine();
    let module =
        wasmi::Module::new(engine, wasm).map_err(|e| anyhow!("invalid extension module: {e}"))?;
    if module.imports().len() > 0 {
        bail!("extension modules must not import anything");
    }
    call_module(engine, &module, req, fuel)
}

fn call_module(
    engine: &wasmi::Engine,
    module: &wasmi::Module,
    req: &[u8],
    fuel: u64,
) -> Result<Vec<u8>> {
    use wasmi::{Linker, Store, StoreLimits, StoreLimitsBuilder};
    let limits = StoreLimitsBuilder::new()
        .memory_size(MEMORY_LIMIT)
        .instances(1)
        .build();
    let mut store: Store<StoreLimits> = Store::new(engine, limits);
    store.limiter(|l| l);
    store.set_fuel(fuel).map_err(|e| anyhow!("{e}"))?;
    let linker = Linker::<StoreLimits>::new(engine);
    let inst = linker
        .instantiate_and_start(&mut store, module)
        .map_err(|e| anyhow!("instantiate: {e}"))?;
    let mem = inst
        .get_memory(&store, "memory")
        .ok_or_else(|| anyhow!("extension does not export memory"))?;
    let alloc = inst
        .get_typed_func::<i32, i32>(&store, "shellax_alloc")
        .map_err(|e| anyhow!("shellax_alloc: {e}"))?;
    let run = inst
        .get_typed_func::<(i32, i32), i64>(&store, "shellax_run")
        .map_err(|e| anyhow!("shellax_run: {e}"))?;
    let len = i32::try_from(req.len()).context("request too large")?;
    let ptr = alloc
        .call(&mut store, len)
        .map_err(|e| anyhow!("shellax_alloc: {e}"))?;
    mem.write(&mut store, ptr as u32 as usize, req)
        .map_err(|e| anyhow!("write request: {e}"))?;
    let r = run
        .call(&mut store, (ptr, len))
        .map_err(|e| anyhow!("{e}"))? as u64;
    let (rp, rl) = ((r >> 32) as usize, (r & 0xffff_ffff) as usize);
    if rl > MAX_REPLY {
        bail!("reply too large");
    }
    let mut out = vec![0u8; rl];
    mem.read(&store, rp, &mut out)
        .map_err(|e| anyhow!("read reply: {e}"))?;
    Ok(out)
}

/// 读取包的清单（按当前语言），并校验 ABI 版本，给每个工具填上包 id。
pub fn manifest_of(wasm: &[u8]) -> Result<PackManifest> {
    let req = serde_json::json!({ "op": "manifest", "lang": lang() }).to_string();
    let out = call(wasm, &frame(req.as_bytes(), &[]))?;
    let (j, _) = unframe(&out)?;
    let mut m: PackManifest = serde_json::from_slice(j).context("bad manifest")?;
    if m.abi != ABI {
        bail!("unsupported extension ABI {} (expected {ABI})", m.abi);
    }
    if m.id.is_empty()
        || !m
            .id
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-')
    {
        bail!("bad extension id");
    }
    for t in &mut m.tools {
        t.pack = m.id.clone();
        t.heavy = true;
    }
    Ok(m)
}

fn build_run_request(tool: &str, a: &Args) -> Result<(Vec<u8>, u64)> {
    let mut files = vec![];
    let mut bytes = vec![];
    for (field, paths) in &a.files {
        for p in paths {
            let data = std::fs::read(p).with_context(|| p.display().to_string())?;
            files.push(FileMeta {
                field,
                name: p
                    .file_name()
                    .map(|n| n.to_string_lossy().into_owned())
                    .unwrap_or_default(),
                len: data.len(),
            });
            bytes.extend_from_slice(&data);
        }
    }
    let args: BTreeMap<_, _> = a.values.iter().collect();
    // 扩展包里没有时钟，当前时间与本地时区偏移由宿主传入。
    let now = chrono::Local::now();
    let req = serde_json::json!({ "op": "run", "lang": lang(), "tool": tool, "args": args, "files": files,
        "now_ms": now.timestamp_millis(), "utc_offset": now.offset().local_minus_utc() }).to_string();
    let in_size = bytes.len() as u64;
    Ok((frame(req.as_bytes(), &bytes), in_size))
}

fn finish_run_reply(out: &[u8], in_size: u64) -> Result<Output> {
    let (j, rest) = unframe(out)?;
    let r: RunReply = serde_json::from_slice(j).context("bad reply")?;
    if let Some(e) = r.error {
        bail!(e);
    }
    Ok(output_of(r, rest, in_size))
}

/// 运行包里的一个工具。文件字段的内容由宿主读出后传入。
pub fn run_tool(wasm: &[u8], tool: &str, a: &Args) -> Result<Output> {
    let (req, in_size) = build_run_request(tool, a)?;
    let out = call(wasm, &req)?;
    finish_run_reply(&out, in_size)
}

/// 从路径运行 Wasm 工具，复用 `(path, mtime, len)` 缓存的已编译 `wasmi::Module`。
pub fn run_tool_path(path: &Path, tool: &str, a: &Args) -> Result<Output> {
    let module = load_cached_module(path)?;
    let (req, in_size) = build_run_request(tool, a)?;
    let out = call_module(shared_engine(), &module, &req, FUEL)?;
    finish_run_reply(&out, in_size)
}

// ---------- 本地安装 ----------

/// User extensions directory (`<data_dir>/extensions`). Legacy `<config_dir>/ext` is still scanned read-only.
pub fn ext_dir() -> PathBuf {
    extensions_dir()
}

#[derive(Clone, Debug, PartialEq)]
pub struct Installed {
    pub manifest: PackManifest,
    pub wasm: PathBuf,
}

static INSTALLED: RwLock<Option<Vec<Installed>>> = RwLock::new(None);

#[cfg_attr(not(test), allow(dead_code))]
fn scan(dir: &Path) -> Vec<Installed> {
    let mut v = vec![];
    let Ok(rd) = std::fs::read_dir(dir) else {
        return v;
    };
    for e in rd.flatten() {
        let p = e.path();
        let (mf, wasm) = (p.join("manifest.json"), p.join("pack.wasm"));
        if !wasm.is_file() {
            continue;
        }
        let m = std::fs::read(&mf)
            .ok()
            .and_then(|b| serde_json::from_slice::<PackManifest>(&b).ok());
        if let Some(m) = m {
            v.push(Installed { manifest: m, wasm });
        }
    }
    v.sort_by(|a, b| a.manifest.id.cmp(&b.manifest.id));
    v
}

/// 已安装的 WASM 包（跨用户 v2 目录、内置只读目录与旧版 config 目录；安装、卸载、切换语言后调用 [`reload`]）。
pub fn installed() -> Vec<Installed> {
    if let Some(v) = INSTALLED
        .read()
        .unwrap_or_else(|e| e.into_inner())
        .as_ref()
    {
        return v.clone();
    }
    let v = registry::scan_wasm_packs_in(&StorageRoots::default_paths(), false);
    *INSTALLED.write().unwrap_or_else(|e| e.into_inner()) = Some(v.clone());
    v
}

/// 重新扫描；可写包清单按当前语言重新生成（只读内置包仅在内存中更新，失败时保留旧清单）。
pub fn reload() {
    let v = registry::scan_wasm_packs_in(&StorageRoots::default_paths(), true);
    *INSTALLED.write().unwrap_or_else(|e| e.into_inner()) = Some(v);
    module_cache()
        .write()
        .unwrap_or_else(|e| e.into_inner())
        .clear();
}

fn write_manifest(dir: &Path, m: &PackManifest) -> Result<()> {
    std::fs::write(dir.join("manifest.json"), serde_json::to_vec_pretty(m)?)?;
    Ok(())
}

/// 已安装包的全部工具。
pub fn installed_tools() -> Vec<ToolSpec> {
    installed()
        .into_iter()
        .flat_map(|i| i.manifest.tools)
        .collect()
}

/// 运行已安装包里的工具（复用已编译的 `wasmi::Module` 缓存）。
pub fn run_installed(pack: &str, tool: &str, a: &Args) -> Result<Output> {
    let i = installed()
        .into_iter()
        .find(|i| i.manifest.id == pack)
        .ok_or_else(|| anyhow!(crate::i18n::tf("ext.err_not_installed", &[("id", &pack)])))?;
    run_tool_path(&i.wasm, tool, a)
}

/// 从本地 wasm 字节安装（下载完成后、或测试时调用）。返回清单。
pub fn install_bytes(dir: &Path, wasm: &[u8]) -> Result<PackManifest> {
    let m = manifest_of(wasm)?;
    let d = dir.join(&m.id);
    std::fs::create_dir_all(&d)?;
    let tmp = d.join("pack.wasm.new");
    std::fs::write(&tmp, wasm)?;
    std::fs::rename(&tmp, d.join("pack.wasm"))?;
    write_manifest(&d, &m)?;
    Ok(m)
}

/// 下载、校验 SHA-256 并安装到 v2 存储目录（覆盖旧版本即为更新）。走系统代理，失败自动重试。
pub fn install(p: &IndexPack, prog: &crate::updater::Progress) -> Result<PackManifest> {
    let mut artifacts = BTreeMap::new();
    artifacts.insert(
        TARGET_WASM32.to_string(),
        ArtifactSpec {
            url: p.url.clone(),
            mirrors: Vec::new(),
            size: p.size,
            sha256: p.sha256.clone(),
            entry: "pack.wasm".to_string(),
        },
    );
    let entry = CatalogEntry {
        id: p.id.clone(),
        kind: ExtKind::Wasm,
        category: ExtCategory::Toolbox,
        version: p.version.clone(),
        protocol_api: ABI,
        entry: "pack.wasm".to_string(),
        url: p.url.clone(),
        size: p.size,
        sha256: p.sha256.clone(),
        artifacts,
        tools: p.tools.clone(),
        ..Default::default()
    };
    let installed = install_remote_with_progress(&entry, prog).map_err(|e| anyhow!(e))?;
    let mf_bytes =
        std::fs::read(installed.path.join("manifest.json")).context("read installed manifest")?;
    let m: PackManifest = serde_json::from_slice(&mf_bytes).context("parse installed manifest")?;
    Ok(m)
}

pub fn uninstall(id: &str) -> Result<()> {
    validate_ext_id(id).map_err(|e| anyhow!(e))?;
    match uninstall_extension(id) {
        Ok(()) => Ok(()),
        Err(e) if e.contains("is not installed") => {
            reload();
            Ok(())
        }
        Err(e) => Err(anyhow!(e)),
    }
}

// ---------- 远程索引 ----------

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct IndexTool {
    pub id: String,
    #[serde(default)]
    pub cat: String,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct IndexPack {
    pub id: String,
    pub version: String,
    #[serde(default)]
    pub size: u64,
    #[serde(default)]
    pub sha256: String,
    pub url: String,
    #[serde(default)]
    pub tools: Vec<IndexTool>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Index {
    #[serde(default)]
    pub packs: Vec<IndexPack>,
}

fn index_cache() -> PathBuf {
    extensions_dir().join("index.json")
}

/// 上次成功获取的索引（离线时使用；兼容 v2 与旧版缓存）。
pub fn cached_index() -> Option<Index> {
    let v2 = extensions_dir().join("extensions-v2.json");
    if let Ok(raw) = std::fs::read_to_string(&v2) {
        if let Ok(cat) = parse_catalog_json(&raw) {
            let idx = cat.to_v1_index();
            if !idx.packs.is_empty() {
                return Some(idx);
            }
        }
    }
    for path in [index_cache(), legacy_ext_dir().join("index.json")] {
        if let Ok(b) = std::fs::read(&path) {
            if let Ok(idx) = serde_json::from_slice::<Index>(&b) {
                return Some(idx);
            }
        }
    }
    None
}

/// 获取远程索引并缓存（优先尝试 v2 目录并自动兼容旧版 `ext-index/index.json`）。
pub fn fetch_index() -> Result<Index> {
    let cat = fetch_catalog(None).map_err(|e| anyhow!(e))?;
    let idx = cat.to_v1_index();
    if let Ok(bytes) = serde_json::to_vec_pretty(&idx) {
        let _ = registry::atomic_write_bytes(&index_cache(), &bytes);
    }
    Ok(idx)
}

/// 已知的扩展包与其工具（未安装、也还没获取索引时，用来显示灰色占位）。
/// (包 id, 分类, 工具 id 列表)；名称文案为 `ext.<包>` 与 `tools.<工具>`。
pub const KNOWN: &[(&str, &str, &[&str])] = &[
    ("lang-zh", "lang", &["pinyin", "zh_convert"]),
    ("worldtime", "time", &["world_clock", "tz_convert"]),
    (
        "image",
        "image",
        &[
            "qr_gen",
            "qr_decode",
            "barcode",
            "img_compress",
            "img_watermark",
        ],
    ),
    (
        "pdf",
        "pdf",
        &[
            "pdf_merge",
            "pdf_split",
            "pdf_rotate",
            "pdf_delete",
            "pdf_reorder",
            "pdf_watermark",
            "pdf_pagenum",
            "img_to_pdf",
            "pdf_text",
            "pdf_clean",
        ],
    ),
    ("pdf-render", "pdf", &["pdf_to_img"]),
];

pub fn pack_name(id: &str) -> String {
    let k = format!("ext.{id}");
    let s = crate::i18n::t(&k);
    if s == k {
        id.to_string()
    } else {
        s.to_string()
    }
}

/// 某个包的状态，供界面显示。
#[derive(Clone, Debug, PartialEq)]
pub struct PackRow {
    pub id: String,
    pub name: String,
    pub installed: Option<String>,
    pub latest: Option<IndexPack>,
}
impl PackRow {
    pub fn has_update(&self) -> bool {
        matches!((&self.installed, &self.latest), (Some(a), Some(l)) if crate::update::is_newer(&l.version, a))
    }
}

/// 合并已知列表、索引与本地安装，得到扩展管理器的行。
pub fn rows(index: Option<&Index>, inst: &[Installed]) -> Vec<PackRow> {
    let mut ids: Vec<String> = KNOWN.iter().map(|k| k.0.to_string()).collect();
    for p in index.map(|i| i.packs.as_slice()).unwrap_or(&[]) {
        if !ids.contains(&p.id) {
            ids.push(p.id.clone());
        }
    }
    for i in inst {
        if !ids.contains(&i.manifest.id) {
            ids.push(i.manifest.id.clone());
        }
    }
    ids.into_iter()
        .map(|id| {
            let ins = inst.iter().find(|i| i.manifest.id == id);
            PackRow {
                name: ins
                    .map(|i| i.manifest.name.clone())
                    .unwrap_or_else(|| pack_name(&id)),
                installed: ins.map(|i| i.manifest.version.clone()),
                latest: index.and_then(|x| x.packs.iter().find(|p| p.id == id).cloned()),
                id,
            }
        })
        .collect()
}

/// 未安装包的工具占位：(包 id, 工具 spec)。spec 只有 id、分类与名称。
pub fn placeholders(inst: &[Installed]) -> Vec<ToolSpec> {
    let mut v = vec![];
    for (pack, cat, tools) in KNOWN {
        if inst.iter().any(|i| i.manifest.id == *pack) {
            continue;
        }
        for t in *tools {
            v.push(ToolSpec {
                id: t.to_string(),
                cat: cat.to_string(),
                name: crate::i18n::t(&format!("tools.{t}")).to_string(),
                desc: crate::i18n::t(&format!("tools.{t}_desc")).to_string(),
                keywords: String::new(),
                inputs: vec![],
                options: vec![],
                interactive: false,
                heavy: true,
                live: false,
                pack: pack.to_string(),
                icon: String::new(),
            });
        }
    }
    v
}

#[cfg(test)]
mod tests;

#[cfg(test)]
mod cache_tests {
    use super::*;

    #[test]
    fn wasm_module_cache_hits_and_invalidates_on_change() {
        let wasm = wat::parse_str(
            r#"(module
                (memory (export "memory") 1)
                (func (export "shellax_alloc") (param i32) (result i32) (i32.const 1024))
                (func (export "shellax_run") (param i32 i32) (result i64) (i64.const 0))
            )"#,
        )
        .unwrap();
        let dir = std::env::temp_dir().join(format!(
            "shellax-wasm-cache-test-{}",
            std::process::id()
        ));
        let _ = std::fs::create_dir_all(&dir);
        let p = dir.join("pack.wasm");
        std::fs::write(&p, &wasm).unwrap();

        let key1 = wasm_file_cache_key(&p).unwrap();
        let _m1 = load_cached_module(&p).unwrap();
        assert!(module_cache()
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .contains_key(&key1));

        // Second call reuses cached entry
        let _m2 = load_cached_module(&p).unwrap();
        assert!(module_cache()
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .contains_key(&key1));

        // Modifying the file changes length/mtime and creates a new key
        let wasm2 = wat::parse_str(
            r#"(module
                (memory (export "memory") 2)
                (func (export "shellax_alloc") (param i32) (result i32) (i32.const 2048))
                (func (export "shellax_run") (param i32 i32) (result i64) (i64.const 0))
            )"#,
        )
        .unwrap();
        let mut padded = wasm2;
        // Append a tiny custom section so file length differs reliably even within same fs mtime tick
        padded.extend_from_slice(&[0x00, 0x02, 0x01, b'x']);
        std::fs::write(&p, &padded).unwrap();
        let key2 = wasm_file_cache_key(&p).unwrap();
        assert_ne!(key1, key2);
        let _m3 = load_cached_module(&p).unwrap();
        assert!(module_cache()
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .contains_key(&key2));

        let _ = std::fs::remove_dir_all(&dir);
    }
}
