use super::*;

const MANIFEST: &str = r#"{"abi":1,"id":"demo","name":"Demo","version":"1.0.0","tools":[{"id":"echo","cat":"text","name":"Echo","inputs":[{"id":"file","kind":"file"}]}]}"#;
const REPLY: &str = r#"{"text":"ok","file_name":"out.bin"}"#;

/// 手写的测试模块：请求 JSON 很短时返回清单，否则返回固定回复并把附加字节原样带回。
fn demo() -> Vec<u8> {
    let m = frame(MANIFEST.as_bytes(), &[]);
    let r = frame(REPLY.as_bytes(), &[]);
    let src = format!(
        r#"(module
      (memory (export "memory") 2)
      (global $top (mut i32) (i32.const 16384))
      (data (i32.const 1024) "{m}")
      (data (i32.const 8192) "{r}")
      (func (export "shellax_alloc") (param $n i32) (result i32)
        (local $p i32) (local.set $p (global.get $top))
        (global.set $top (i32.add (global.get $top) (local.get $n))) (local.get $p))
      (func (export "shellax_run") (param $p i32) (param $n i32) (result i64)
        (local $j i32) (local $rest i32) (local $out i32)
        (local.set $j (i32.load (local.get $p)))
        (if (i32.lt_u (local.get $j) (i32.const 40))
          (then (return (i64.or (i64.shl (i64.const 1024) (i64.const 32)) (i64.const {ml})))))
        (local.set $rest (i32.sub (local.get $n) (i32.add (local.get $j) (i32.const 4))))
        (local.set $out (global.get $top))
        (memory.copy (local.get $out) (i32.const 8192) (i32.const {rl}))
        (memory.copy (i32.add (local.get $out) (i32.const {rl})) (i32.add (i32.add (local.get $p) (i32.const 4)) (local.get $j)) (local.get $rest))
        (i64.or (i64.shl (i64.extend_i32_u (local.get $out)) (i64.const 32)) (i64.extend_i32_u (i32.add (local.get $rest) (i32.const {rl}))))))"#,
        m = m.iter().map(|b| format!("\\{b:02x}")).collect::<String>(),
        ml = m.len(),
        r = r.iter().map(|b| format!("\\{b:02x}")).collect::<String>(),
        rl = r.len()
    );
    wat::parse_str(src).unwrap()
}

#[test]
fn frame_roundtrip() {
    let f = frame(b"{}", b"abc");
    assert_eq!(unframe(&f).unwrap(), (&b"{}"[..], &b"abc"[..]));
    assert!(unframe(&[1, 0]).is_err());
    assert!(unframe(&[9, 0, 0, 0, b'{']).is_err());
}

#[test]
fn manifest_and_run() {
    let w = demo();
    let m = manifest_of(&w).unwrap();
    assert_eq!(m.id, "demo");
    assert_eq!(m.tools[0].pack, "demo");
    assert!(m.tools[0].heavy);
    let dir = std::env::temp_dir().join(format!("shellax-ext-test-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let f = dir.join("in.bin");
    std::fs::write(&f, b"\x00\x01binary payload").unwrap();
    let mut a = Args::default();
    a.set("mode", "x".repeat(50));
    a.files.insert("file".into(), vec![f]);
    let out = run_tool(&w, "echo", &a).unwrap();
    assert_eq!(out.text, "ok");
    assert_eq!(
        out.file,
        Some(("out.bin".into(), b"\x00\x01binary payload".to_vec()))
    );
    // 安装到临时目录后能被扫描到
    let m2 = install_bytes(&dir, &w).unwrap();
    assert_eq!(m2, m);
    let s = scan(&dir);
    assert_eq!(s.len(), 1);
    assert_eq!(s[0].manifest.id, "demo");
    std::fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn rejects_imports_and_runaway() {
    let imp = wat::parse_str(r#"(module (import "env" "f" (func)) (memory (export "memory") 1))"#)
        .unwrap();
    assert!(call(&imp, b"").unwrap_err().to_string().contains("import"));
    let spin = wat::parse_str(r#"(module (memory (export "memory") 1)
        (func (export "shellax_alloc") (param i32) (result i32) (i32.const 0))
        (func (export "shellax_run") (param i32 i32) (result i64) (loop $l (br $l)) (i64.const 0)))"#).unwrap();
    assert!(call_with(&spin, b"xxxx", 1_000_000).is_err());
    let big = wat::parse_str(r#"(module (memory (export "memory") 1)
        (func (export "shellax_alloc") (param i32) (result i32) (i32.const 0))
        (func (export "shellax_run") (param i32 i32) (result i64) (drop (memory.grow (i32.const 20000))) (i64.const 0x7fffffff)))"#).unwrap();
    assert!(
        call(&big, b"xxxx").is_err(),
        "memory beyond limit must not be readable"
    );
}

#[test]
fn rows_merge() {
    let idx = Index {
        packs: vec![
            IndexPack {
                id: "pdf".into(),
                version: "1.2.0".into(),
                url: "u".into(),
                ..Default::default()
            },
            IndexPack {
                id: "new".into(),
                version: "0.1.0".into(),
                url: "u".into(),
                ..Default::default()
            },
        ],
    };
    let inst = vec![Installed {
        manifest: PackManifest {
            abi: 1,
            id: "pdf".into(),
            name: "PDF".into(),
            version: "1.1.0".into(),
            description: String::new(),
            tools: vec![],
        },
        wasm: PathBuf::new(),
    }];
    let r = rows(Some(&idx), &inst);
    assert_eq!(r.len(), KNOWN.len() + 1);
    let pdf = r.iter().find(|x| x.id == "pdf").unwrap();
    assert!(pdf.has_update());
    assert!(!r.iter().find(|x| x.id == "image").unwrap().has_update());
    let ph = placeholders(&inst);
    assert!(ph.iter().all(|t| t.pack != "pdf"));
    assert!(ph.iter().any(|t| t.id == "qr_gen" && t.pack == "image"));
}

#[test]
fn locale_keys() {
    let en = include_str!("../../locales/en.toml");
    let zh = include_str!("../../locales/zh-CN.toml");
    let mut keys: Vec<String> = KNOWN.iter().map(|k| format!("ext.{}", k.0)).collect();
    for (_, _, tools) in KNOWN {
        for t in *tools {
            keys.push(format!("tools.{t}"));
            keys.push(format!("tools.{t}_desc"));
        }
    }
    let src = concat!(include_str!("mod.rs"), include_str!("../ext_ui.rs"));
    for part in src.split("\"ext.").skip(1) {
        let Some(end) = part.find('"') else { continue };
        let k = &part[..end];
        if !k.is_empty() && !k.contains(['{', ' ', '<']) {
            keys.push(format!("ext.{k}"));
        }
    }
    let missing: Vec<_> = keys
        .iter()
        .filter(|k| !en.contains(&format!("\"{k}\" =")) || !zh.contains(&format!("\"{k}\" =")))
        .collect();
    assert!(missing.is_empty(), "missing: {missing:?}");
}

/// 若 extensions/ 已构建出 wasm，则在宿主运行时里实际加载并跑一遍（未构建时跳过）。
#[test]
fn built_packs_run_in_host() {
    let dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("extensions/target/wasm32-unknown-unknown/release");
    let load = |n: &str| std::fs::read(dir.join(format!("ext_{n}.wasm"))).ok();
    let run = |w: &[u8], tool: &str, kv: &[(&str, &str)]| {
        let mut a = Args::default();
        for (k, v) in kv {
            a.values.insert(k.to_string(), v.to_string());
        }
        run_tool(w, tool, &a)
    };
    for (n, id) in [
        ("lang_zh", "lang-zh"),
        ("worldtime", "worldtime"),
        ("image", "image"),
        ("pdf", "pdf"),
        ("pdf_render", "pdf-render"),
    ] {
        let Some(w) = load(n) else { continue };
        let m = manifest_of(&w).unwrap();
        assert_eq!(m.id, id);
        let known: Vec<&str> = KNOWN
            .iter()
            .find(|k| k.0 == id)
            .map(|k| k.2.to_vec())
            .unwrap_or_default();
        for t in &m.tools {
            assert!(
                known.contains(&t.id.as_str()),
                "{id}: {} not in KNOWN",
                t.id
            );
        }
    }
    if let Some(w) = load("lang_zh") {
        assert!(!run(&w, "pinyin", &[("input", "中文")])
            .unwrap()
            .text
            .is_empty());
    }
    if let Some(w) = load("image") {
        let o = run(&w, "qr_gen", &[("input", "hello")]).unwrap();
        assert!(o.file.is_some());
    }
    // 中文水印：在 wasm 里完成字体子集化与 CID 嵌入。
    if let (Some(pdfw), Some(imgw)) = (load("pdf"), load("image")) {
        let png = run(&imgw, "qr_gen", &[("input", "x")])
            .unwrap()
            .file
            .unwrap()
            .1;
        let tmp = std::env::temp_dir().join(format!("shellax-ext-{}.png", std::process::id()));
        std::fs::write(&tmp, &png).unwrap();
        let mut a = Args::default();
        a.files.insert("files".into(), vec![tmp.clone()]);
        let pdf = run_tool(&pdfw, "img_to_pdf", &a).unwrap().file.unwrap().1;
        let tmp2 = tmp.with_extension("pdf");
        std::fs::write(&tmp2, &pdf).unwrap();
        let mut a = Args::default();
        a.files.insert("file".into(), vec![tmp2.clone()]);
        a.values.insert("text".into(), "内部资料".into());
        let out = run_tool(&pdfw, "pdf_watermark", &a)
            .unwrap()
            .file
            .unwrap()
            .1;
        assert!(out.windows(12).any(|w| w == b"CIDFontType2"));
        let mut a = Args::default();
        a.files.insert("file".into(), vec![tmp.clone()]);
        a.values.insert("text".into(), "内部资料".into());
        assert!(run_tool(&imgw, "img_watermark", &a).unwrap().file.is_some());
        let _ = (std::fs::remove_file(tmp), std::fs::remove_file(tmp2));
    }
}

#[test]
fn reply_old_and_rows() {
    // 旧包的回复没有 rows / meta，仍是纯文本结果
    let old: RunReply = serde_json::from_str(r#"{"text":"3 页","file_name":"a.pdf"}"#).unwrap();
    let o = output_of(old, b"%PDF-1.4", 10);
    assert_eq!(
        (o.kind, o.text.as_str()),
        (crate::tools::OutKind::Text, "3 页")
    );
    assert_eq!(o.file.as_ref().map(|f| f.0.as_str()), Some("a.pdf"));
    assert_eq!(
        o.info.as_ref().map(|i| i.kind),
        Some(crate::tools::fileinfo::FileKind::Pdf)
    );
    assert_eq!(o.in_size, Some(10));
    // 新包带 rows：按键值行显示
    let new: RunReply = serde_json::from_str(r#"{"text":"","meta":"m","rows":[{"label":"a","value":"1","primary":true,"tone":"good","tag":"x"},{"value":"2"}]}"#).unwrap();
    let o = output_of(new, &[], 0);
    assert_eq!(o.kind, crate::tools::OutKind::Kv);
    assert_eq!(o.rows.len(), 2);
    assert!(o.rows[0].primary && o.rows[0].tone == Some(Tone::Good) && o.rows[0].tag.is_some());
    assert_eq!(o.text, "a: 1\n2");
    assert_eq!(o.meta, "m");
    assert!(o.in_size.is_none() && o.info.is_none());
}

// ---------- Extensions v2 tests ----------

fn unique_temp_dir(tag: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!(
        "shellax-ext-v2-{tag}-{}-{}",
        std::process::id(),
        registry::next_nonce()
    ));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

struct TempDirGuard(PathBuf);
impl Drop for TempDirGuard {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn temp_roots(base: &Path) -> StorageRoots {
    StorageRoots {
        user_dir: base.join("user-extensions"),
        legacy_dir: base.join("legacy-ext"),
        bundled_dirs: vec![base.join("bundled-extensions"), base.join("bundled-helpers")],
    }
}

fn sha256_bytes(data: &[u8]) -> String {
    use sha2::{Digest, Sha256};
    Sha256::digest(data)
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect()
}

/// Builds a minimal ZIP archive containing one DEFLATE-compressed file (for testing method 8).
fn build_deflate_zip(name: &str, compressed: &[u8], raw_len: u32, crc: u32) -> Vec<u8> {
    let mut out = Vec::new();
    let name_bytes = name.as_bytes();
    let comp_len = compressed.len() as u32;

    // Local File Header
    out.extend_from_slice(&0x0403_4b50u32.to_le_bytes());
    out.extend_from_slice(&20u16.to_le_bytes());
    out.extend_from_slice(&0u16.to_le_bytes());
    out.extend_from_slice(&8u16.to_le_bytes()); // DEFLATE
    out.extend_from_slice(&0u16.to_le_bytes());
    out.extend_from_slice(&0u16.to_le_bytes());
    out.extend_from_slice(&crc.to_le_bytes());
    out.extend_from_slice(&comp_len.to_le_bytes());
    out.extend_from_slice(&raw_len.to_le_bytes());
    out.extend_from_slice(&(name_bytes.len() as u16).to_le_bytes());
    out.extend_from_slice(&0u16.to_le_bytes());
    out.extend_from_slice(name_bytes);
    out.extend_from_slice(compressed);

    let cd_offset = out.len() as u32;
    let mut cd = Vec::new();
    cd.extend_from_slice(&0x0201_4b50u32.to_le_bytes());
    cd.extend_from_slice(&((3u16 << 8) | 20u16).to_le_bytes());
    cd.extend_from_slice(&20u16.to_le_bytes());
    cd.extend_from_slice(&0u16.to_le_bytes());
    cd.extend_from_slice(&8u16.to_le_bytes()); // DEFLATE
    cd.extend_from_slice(&0u16.to_le_bytes());
    cd.extend_from_slice(&0u16.to_le_bytes());
    cd.extend_from_slice(&crc.to_le_bytes());
    cd.extend_from_slice(&comp_len.to_le_bytes());
    cd.extend_from_slice(&raw_len.to_le_bytes());
    cd.extend_from_slice(&(name_bytes.len() as u16).to_le_bytes());
    cd.extend_from_slice(&0u16.to_le_bytes());
    cd.extend_from_slice(&0u16.to_le_bytes());
    cd.extend_from_slice(&0u16.to_le_bytes());
    cd.extend_from_slice(&0u16.to_le_bytes());
    cd.extend_from_slice(&(0o100_755u32 << 16).to_le_bytes());
    cd.extend_from_slice(&0u32.to_le_bytes()); // local header offset
    cd.extend_from_slice(name_bytes);

    let cd_size = cd.len() as u32;
    out.extend_from_slice(&cd);

    // EOCD
    out.extend_from_slice(&0x0605_4b50u32.to_le_bytes());
    out.extend_from_slice(&0u16.to_le_bytes());
    out.extend_from_slice(&0u16.to_le_bytes());
    out.extend_from_slice(&1u16.to_le_bytes());
    out.extend_from_slice(&1u16.to_le_bytes());
    out.extend_from_slice(&cd_size.to_le_bytes());
    out.extend_from_slice(&cd_offset.to_le_bytes());
    out.extend_from_slice(&0u16.to_le_bytes());
    out
}

#[test]
fn builtin_catalog_has_official_sidecars_wasm_packs_and_presets() {
    let cat = builtin_catalog();
    assert_eq!(cat.schema_version, CATALOG_SCHEMA_VERSION);
    assert!(cat.extensions.len() >= 7);

    let win_ops = cat.find("win-ops").expect("win-ops missing");
    assert_eq!(win_ops.kind, ExtKind::Sidecar);
    assert_eq!(win_ops.category, ExtCategory::Ops);
    assert_eq!(win_ops.protocol_api, PROTOCOL_API);
    assert!(win_ops.presets.contains(&"ops".to_string()));
    assert!(win_ops.presets.contains(&"full".to_string()));
    assert_eq!(
        win_ops.artifact_for(TARGET_WIN_X64).unwrap().entry,
        "shellax-ext-winops.exe"
    );
    assert_eq!(
        win_ops.artifact_for(TARGET_MAC_ARM64).unwrap().entry,
        "shellax-ext-winops"
    );
    assert_eq!(
        win_ops.artifact_for(TARGET_LINUX_ARM64).unwrap().entry,
        "shellax-ext-winops"
    );
    assert!(win_ops.is_downloadable(TARGET_WIN_X64));
    assert!(win_ops.is_downloadable(TARGET_MAC_ARM64));
    assert!(win_ops.is_downloadable(TARGET_LINUX_X64));
    let win_x64_art = win_ops.artifact_for(TARGET_WIN_X64).unwrap();
    assert!(win_x64_art
        .url
        .starts_with(GITHUB_RELEASE_BASE));
    assert!(win_x64_art.url.ends_with("shellax-ext-winops-x86_64-pc-windows-msvc.zip"));
    assert!(win_x64_art
        .mirrors
        .iter()
        .any(|m| m.starts_with(GITEE_RELEASE_BASE)));

    let docker = cat.find("docker").expect("docker missing");
    assert_eq!(docker.kind, ExtKind::Sidecar);
    assert_eq!(docker.category, ExtCategory::DevOps);
    assert_eq!(docker.sidebar_tool.as_deref(), Some("docker"));
    assert!(docker.presets.contains(&"dev".to_string()));
    assert_eq!(
        docker.artifact_for(TARGET_WIN_X64).unwrap().entry,
        "shellax-ext-docker.exe"
    );
    assert!(docker.is_downloadable(TARGET_WIN_X64));
    assert!(docker.is_downloadable(TARGET_MAC_ARM64));
    assert!(docker.is_downloadable(TARGET_LINUX_X64));

    for wasm_id in ["lang-zh", "worldtime", "image", "pdf", "pdf-render"] {
        let e = cat.find(wasm_id).expect("wasm pack missing");
        assert_eq!(e.kind, ExtKind::Wasm);
        assert_eq!(e.category, ExtCategory::Toolbox);
        let art = e.artifact_for(TARGET_WASM32).unwrap();
        assert_eq!(art.entry, "pack.wasm");
        assert!(art.url.starts_with(GITHUB_RELEASE_BASE));
        assert!(art.url.ends_with(&format!("/{wasm_id}.wasm")));
        assert!(art.mirrors.iter().any(|m| m.starts_with(GITEE_RELEASE_BASE)));
        assert!(e.is_downloadable(TARGET_WASM32));
        assert!(!e.tools.is_empty());
    }

    assert!(cat.for_preset("base").is_empty());
    assert_eq!(
        cat.for_preset("ops")
            .iter()
            .map(|e| e.id.as_str())
            .collect::<Vec<_>>(),
        vec!["win-ops"]
    );
    assert_eq!(
        cat.for_preset("dev")
            .iter()
            .map(|e| e.id.as_str())
            .collect::<Vec<_>>(),
        vec!["docker"]
    );
    assert_eq!(cat.for_preset("full").len(), 7);
    assert_eq!(cat.by_category(ExtCategory::Toolbox).len(), 5);
}

#[test]
fn catalog_url_precedence_and_target_triples() {
    assert_eq!(
        resolve_catalog_url(Some("https://env.example/v2.json"), Some("https://cfg.example/v2.json")),
        "https://env.example/v2.json"
    );
    assert_eq!(
        resolve_catalog_url(Some("   "), Some("https://cfg.example/v2.json")),
        "https://cfg.example/v2.json"
    );
    assert_eq!(resolve_catalog_url(None, Some("")), CATALOG_URL);
    assert_eq!(resolve_catalog_url(None, None), CATALOG_URL);

    assert_eq!(target_triple_for("windows", "x86_64"), TARGET_WIN_X64);
    assert_eq!(target_triple_for("macos", "aarch64"), TARGET_MAC_ARM64);
    assert_eq!(target_triple_for("macos", "x86_64"), TARGET_MAC_X64);
    assert_eq!(target_triple_for("linux", "x86_64"), TARGET_LINUX_X64);
    assert_eq!(target_triple_for("linux", "aarch64"), TARGET_LINUX_ARM64);
    assert!(!current_target_triple().is_empty());
}

#[test]
fn v2_catalog_parse_target_matching_and_compatibility() {
    let raw = r#"{
      "schema_version": 2,
      "published_at": "2026-12-05T00:00:00Z",
      "presets": {
        "ops": ["win-ops"],
        "custom": { "sidebar": ["hosts", "k8s"], "packs": ["k8s"] }
      },
      "extensions": [
        {
          "id": "win-ops",
          "kind": "sidecar",
          "category": "ops",
          "version": "0.3.0",
          "protocol_api": 1,
          "min_app_version": "1.5.0",
          "max_app_version": "2.0.0",
          "presets": ["ops", "full"],
          "artifacts": {
            "x86_64-pc-windows-msvc": {
              "url": "https://primary.example/win-ops-win.zip",
              "mirrors": ["https://mirror1.example/win-ops-win.zip", "https://primary.example/win-ops-win.zip"],
              "size": 6500000,
              "sha256": "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa",
              "entry": "shellax-ext-win-ops.exe"
            },
            "aarch64-apple-darwin": {
              "url": "https://primary.example/win-ops-mac-arm64.zip",
              "mirrors": ["https://mirror1.example/win-ops-mac-arm64.zip"],
              "size": 5800000,
              "sha256": "bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb",
              "entry": "shellax-ext-win-ops"
            }
          }
        },
        {
          "id": "k8s",
          "name": "Kubernetes Workbench",
          "kind": "sidecar",
          "category": "devops",
          "version": "0.1.0",
          "protocol_api": 1,
          "min_app_version": "9.9.0",
          "artifacts": {
            "x86_64-unknown-linux-gnu": {
              "url": "https://primary.example/k8s-linux.zip",
              "size": 4000000,
              "sha256": "cccccccccccccccccccccccccccccccccccccccccccccccccccccccccccccccc",
              "entry": "shellax-ext-k8s"
            }
          }
        }
      ]
    }"#;

    let cat = parse_catalog_json(raw).unwrap();
    assert_eq!(cat.schema_version, 2);
    assert_eq!(cat.published_at.as_deref(), Some("2026-12-05T00:00:00Z"));

    // Built-in metadata (name & description) preserved on merged win-ops
    let win = cat.find("win-ops").unwrap();
    assert_eq!(win.version, "0.3.0");
    assert_eq!(win.name, "Windows Server Ops Suite");
    assert!(!win.description.is_empty());
    assert!(win.is_compatible_with_app("1.5.0"));
    assert!(win.is_compatible_with_app("1.9.1"));
    assert!(!win.is_compatible_with_app("1.4.9"));
    assert!(!win.is_compatible_with_app("2.1.0"));

    // Exact target matching & mirror deduplication
    let win_art = win.artifact_for(TARGET_WIN_X64).unwrap();
    assert_eq!(
        win_art.candidate_urls(),
        vec![
            "https://primary.example/win-ops-win.zip",
            "https://mirror1.example/win-ops-win.zip"
        ]
    );
    assert_eq!(win_art.size, 6_500_000);
    assert!(win.artifact_for(TARGET_MAC_ARM64).is_some());
    // Remote v2 omitted Linux ARM64 for win-ops -> must return None
    assert!(win.artifact_for(TARGET_LINUX_ARM64).is_none());

    // Third-party pack appended
    let k8s = cat.find("k8s").unwrap();
    assert_eq!(k8s.category, ExtCategory::DevOps);
    assert!(!k8s.is_compatible_with_app("1.5.0"));
    assert!(k8s.is_compatible_with_app("9.9.0"));
    assert!(k8s.artifact_for(TARGET_LINUX_X64).is_some());
    assert!(k8s.artifact_for(TARGET_MAC_X64).is_none());

    // Built-in packs absent from remote (e.g. docker, pdf) are retained
    assert!(cat.find("docker").is_some());
    assert!(cat.find("pdf").is_some());

    // Both array and object preset formats parsed
    assert_eq!(cat.presets["ops"].packs, vec!["win-ops"]);
    assert_eq!(cat.presets["custom"].packs, vec!["k8s"]);
    assert_eq!(cat.presets["custom"].sidebar, vec!["hosts", "k8s"]);
}

#[test]
fn v1_index_json_fallback_merges_with_builtin_catalog() {
    let v1_json = r#"{
      "packs": [
        {
          "id": "pdf",
          "version": "1.2.3",
          "size": 4200000,
          "sha256": "1111111111111111111111111111111111111111111111111111111111111111",
          "url": "https://example.com/pdf.wasm"
        },
        {
          "id": "extra-wasm",
          "version": "0.2.0",
          "size": 12345,
          "sha256": "2222222222222222222222222222222222222222222222222222222222222222",
          "url": "https://example.com/extra.wasm"
        }
      ]
    }"#;

    let cat = parse_catalog_json(v1_json).unwrap();
    let pdf = cat.find("pdf").unwrap();
    assert_eq!(pdf.kind, ExtKind::Wasm);
    assert_eq!(pdf.category, ExtCategory::Toolbox);
    assert_eq!(pdf.version, "1.2.3");
    assert!(!pdf.tools.is_empty(), "built-in tool list should be preserved");
    let pdf_art = pdf.artifact_for(TARGET_MAC_ARM64).unwrap();
    assert_eq!(pdf_art.url, "https://example.com/pdf.wasm");
    assert_eq!(pdf_art.entry, "pack.wasm");

    // Official sidecars remain present when reading legacy v1 index
    assert!(cat.find("win-ops").is_some());
    assert!(cat.find("docker").is_some());
    assert!(cat.find("extra-wasm").is_some());

    // Round-trip back to legacy v1 Index includes all downloadable WASM packs (5 built-in + extra-wasm)
    let back = cat.to_v1_index();
    assert_eq!(back.packs.len(), KNOWN.len() + 1);
    assert!(back.packs.iter().any(|p| p.id == "pdf" && p.version == "1.2.3"));
    assert!(back.packs.iter().any(|p| p.id == "extra-wasm"));

    // Invalid formats rejected cleanly
    assert!(parse_catalog_json("{}").is_err());
    assert!(parse_catalog_json("not json").is_err());
}

#[test]
fn bundled_dirs_resolution_for_win_mac_linux() {
    let mac = bundled_dirs_from_exe(Path::new("/Applications/ShellAX.app/Contents/MacOS/shellax"));
    assert_eq!(
        mac,
        vec![
            PathBuf::from("/Applications/ShellAX.app/Contents/MacOS/extensions"),
            PathBuf::from("/Applications/ShellAX.app/Contents/Resources/extensions"),
            PathBuf::from("/Applications/ShellAX.app/Contents/Helpers"),
        ]
    );

    let linux = bundled_dirs_from_exe(Path::new("/usr/bin/shellax"));
    assert_eq!(
        linux,
        vec![
            PathBuf::from("/usr/bin/extensions"),
            PathBuf::from("/usr/lib/shellax/extensions"),
        ]
    );

    let win = bundled_dirs_from_exe(Path::new("/opt/ShellAX/shellax.exe"));
    assert_eq!(win, vec![PathBuf::from("/opt/ShellAX/extensions")]);
}

#[test]
fn zip_extractor_handles_stored_deflate_and_rejects_zip_slip() {
    let dir = unique_temp_dir("zip");
    let _guard = TempDirGuard(dir.clone());

    // 1. Stored ZIP with nested directory & Unix +x permissions
    let stored = zip_extract::build_stored_zip(&[
        ("pkg/shellax-ext-win-ops", b"#!/bin/sh\necho hi\n", Some(0o100_755)),
        ("pkg/readme.txt", b"hello", Some(0o100_644)),
    ]);
    let out1 = dir.join("out1");
    let files = extract_zip_bytes(&stored, &out1).unwrap();
    assert_eq!(files.len(), 2);
    assert_eq!(
        std::fs::read(out1.join("pkg/shellax-ext-win-ops")).unwrap(),
        b"#!/bin/sh\necho hi\n"
    );
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = std::fs::metadata(out1.join("pkg/shellax-ext-win-ops"))
            .unwrap()
            .permissions()
            .mode();
        assert_ne!(mode & 0o111, 0, "executable bit should be preserved");
    }

    // 2. Real RFC 1951 dynamic Huffman DEFLATE ZIP
    let expected_dyn: Vec<u8> = (0..40)
        .map(|i| format!("ext-{i:03}:win-ops,docker,pdf,image,lang-zh,worldtime;sha256={:04x}\n", i * 17))
        .collect::<String>()
        .into_bytes();
    let deflate_dyn: &[u8] = &[
        157, 211, 81, 110, 194, 48, 20, 68, 209, 127, 214, 226, 72, 121, 243, 98, 59, 105, 213,
        197, 56, 177, 3, 81, 129, 32, 64, 162, 234, 234, 91, 181, 179, 130, 89, 192, 253, 59, 183,
        125, 61, 187, 190, 239, 223, 94, 219, 181, 219, 111, 143, 80, 247, 229, 179, 221, 195, 173,
        174, 97, 187, 148, 99, 11, 231, 114, 61, 118, 223, 167, 240, 218, 239, 231, 250, 220, 46,
        237, 253, 113, 42, 136, 233, 227, 183, 234, 15, 237, 47, 55, 41, 55, 99, 14, 41, 7, 152,
        187, 148, 187, 51, 31, 164, 124, 24, 152, 71, 41, 143, 145, 121, 146, 242, 148, 152, 103,
        41, 207, 153, 249, 40, 229, 227, 200, 124, 146, 242, 105, 250, 207, 77, 83, 87, 10, 115,
        77, 221, 60, 51, 215, 212, 45, 11, 115, 77, 93, 173, 204, 53, 117, 173, 49, 215, 212, 173,
        43, 115, 73, 157, 25, 127, 55, 73, 157, 129, 191, 155, 164, 206, 156, 191, 155, 164, 206,
        6, 254, 14, 73, 157, 69, 254, 14, 73, 157, 37, 254, 14, 73, 157, 101, 254, 14, 73, 157,
        141, 252, 29, 146, 58, 155, 248, 59, 36, 117, 86, 248, 59, 52, 117, 51, 127, 135, 166, 110,
        225, 239, 208, 212, 85, 254, 14, 77, 93, 227, 239, 174, 169, 91, 249, 187, 75, 234, 208,
        243, 119, 151, 212, 1, 252, 221, 37, 117, 112, 254, 238, 146, 58, 12, 252, 221, 37, 117,
        136, 252, 221, 37, 117, 72, 252, 221, 37, 117, 200, 252, 221, 37, 117, 24, 249, 187, 75,
        234, 48, 229, 195, 15,
    ];
    let def_zip = build_deflate_zip(
        "shellax-ext-docker",
        deflate_dyn,
        expected_dyn.len() as u32,
        0x4150_5b06,
    );
    let out2 = dir.join("out2");
    extract_zip_bytes(&def_zip, &out2).unwrap();
    assert_eq!(std::fs::read(out2.join("shellax-ext-docker")).unwrap(), expected_dyn);

    // 3. Real RFC 1951 fixed Huffman DEFLATE ZIP
    let deflate_fixed: &[u8] = &[203, 72, 205, 201, 201, 87, 40, 207, 47, 202, 73, 1, 0];
    let fixed_zip = build_deflate_zip("hello.txt", deflate_fixed, 11, 0x0d4a_1185);
    let out3 = dir.join("out3");
    extract_zip_bytes(&fixed_zip, &out3).unwrap();
    assert_eq!(std::fs::read(out3.join("hello.txt")).unwrap(), b"hello world");

    // 4. Zip-Slip path traversal, absolute path, Windows drive prefix, symlink & bad CRC rejection
    let evil_dotdot = zip_extract::build_stored_zip(&[("../escape.txt", b"boom", None)]);
    assert!(extract_zip_bytes(&evil_dotdot, &dir.join("evil1")).is_err());

    let evil_abs = zip_extract::build_stored_zip(&[("/etc/evil", b"boom", None)]);
    assert!(extract_zip_bytes(&evil_abs, &dir.join("evil2")).is_err());

    let evil_drive = zip_extract::build_stored_zip(&[(r"C:\evil.exe", b"boom", None)]);
    assert!(extract_zip_bytes(&evil_drive, &dir.join("evil3")).is_err());

    let evil_symlink = zip_extract::build_stored_zip(&[("link", b"/etc/passwd", Some(0o120_777))]);
    assert!(extract_zip_bytes(&evil_symlink, &dir.join("evil4")).is_err());

    let bad_crc = build_deflate_zip("hello.txt", deflate_fixed, 11, 0xdead_beef);
    assert!(extract_zip_bytes(&bad_crc, &dir.join("evil5"))
        .unwrap_err()
        .contains("CRC-32"));
}

#[test]
fn local_offline_install_sidecar_resolve_and_uninstall() {
    let dir = unique_temp_dir("sidecar-lifecycle");
    let _guard = TempDirGuard(dir.clone());
    let roots = temp_roots(&dir);

    // 1. Install a raw local executable sidecar
    let bin_name = default_sidecar_entry_for("win-ops", current_target_triple());
    let raw_bin = dir.join(&bin_name);
    std::fs::write(&raw_bin, b"#!/bin/sh\necho win-ops-v1\n").unwrap();

    let inst = install_local_package_in(&roots, "win-ops", ExtKind::Sidecar, &raw_bin, None).unwrap();
    assert_eq!(inst.id, "win-ops");
    assert_eq!(inst.kind, ExtKind::Sidecar);
    assert_eq!(inst.category, ExtCategory::Ops);
    assert_eq!(inst.source, ExtSource::User);
    assert!(inst.entry_path.is_file());
    assert!(inst.size > 0);
    assert_eq!(inst.sha256, sha256_bytes(b"#!/bin/sh\necho win-ops-v1\n"));
    assert!(roots.lock_path().is_file(), "registry.lock.json must exist");

    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = std::fs::metadata(&inst.entry_path)
            .unwrap()
            .permissions()
            .mode();
        assert_ne!(mode & 0o111, 0, "installed sidecar must have +x bit on Unix");
    }

    let list = list_installed_in(&roots);
    assert_eq!(list.len(), 1);
    assert_eq!(list[0].id, "win-ops");
    assert_eq!(list[0].source, ExtSource::User);
    assert_eq!(
        resolve_sidecar_binary_in(&roots, "win-ops"),
        Some(inst.entry_path.clone())
    );
    assert_eq!(resolve_sidecar_binary_in(&roots, "nonexistent"), None);

    // 2. Install a zipped sidecar with wrapper directory and ext-meta.json (version 0.4.2)
    let docker_entry = default_sidecar_entry_for("docker", current_target_triple());
    let meta_json = serde_json::json!({
        "id": "docker",
        "version": "0.4.2",
        "kind": "sidecar",
        "category": "devops",
        "protocol_api": 1,
        "entry": docker_entry,
    })
    .to_string();
    let zip_bytes = zip_extract::build_stored_zip(&[
        ("docker-0.4.2/ext-meta.json", meta_json.as_bytes(), None),
        (
            &format!("docker-0.4.2/{docker_entry}"),
            b"#!/bin/sh\necho docker-0.4.2\n",
            Some(0o100_644),
        ),
    ]);
    let zip_path = dir.join("docker-offline.zip");
    std::fs::write(&zip_path, &zip_bytes).unwrap();

    let docker_inst =
        install_local_package_in(&roots, "docker", ExtKind::Sidecar, &zip_path, None).unwrap();
    assert_eq!(docker_inst.version, "0.4.2");
    assert_eq!(docker_inst.category, ExtCategory::DevOps);
    assert_eq!(
        resolve_sidecar_binary_in(&roots, "docker"),
        Some(docker_inst.entry_path.clone())
    );
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = std::fs::metadata(&docker_inst.entry_path)
            .unwrap()
            .permissions()
            .mode();
        assert_ne!(mode & 0o111, 0, "zip-imported sidecar must be marked +x");
    }

    assert_eq!(list_installed_in(&roots).len(), 2);

    // 3. Uninstall both and verify registry.lock.json & disk are cleanly updated
    uninstall_extension_in(&roots, "win-ops").unwrap();
    assert_eq!(resolve_sidecar_binary_in(&roots, "win-ops"), None);
    assert!(!roots.packs_dir().join("win-ops").exists());
    assert!(!read_lock(&roots.user_dir).installed.contains_key("win-ops"));
    assert_eq!(list_installed_in(&roots).len(), 1);

    uninstall_extension_in(&roots, "docker").unwrap();
    assert!(list_installed_in(&roots).is_empty());
    assert!(uninstall_extension_in(&roots, "docker")
        .unwrap_err()
        .contains("not installed"));
}

#[test]
fn local_offline_install_wasm_and_id_mismatch_rejection() {
    let dir = unique_temp_dir("wasm-local");
    let _guard = TempDirGuard(dir.clone());
    let roots = temp_roots(&dir);

    let wasm_bytes = demo();
    let wasm_file = dir.join("demo.wasm");
    std::fs::write(&wasm_file, &wasm_bytes).unwrap();

    // Wrong id rejected cleanly before writing lockfile or pack dir
    let err = install_local_package_in(&roots, "wrong-id", ExtKind::Wasm, &wasm_file, None)
        .unwrap_err();
    assert!(err.contains("pack id mismatch"), "unexpected error: {err}");
    assert!(list_installed_in(&roots).is_empty());

    // Valid raw .wasm install
    let inst = install_local_package_in(&roots, "demo", ExtKind::Wasm, &wasm_file, None).unwrap();
    assert_eq!(inst.id, "demo");
    assert_eq!(inst.version, "1.0.0");
    assert_eq!(inst.kind, ExtKind::Wasm);
    assert_eq!(inst.source, ExtSource::User);
    // WASM extensions are NOT returned by resolve_sidecar_binary
    assert_eq!(resolve_sidecar_binary_in(&roots, "demo"), None);

    // Unified WASM scanner picks up v2 user-installed WASM packs
    let wasm_packs = registry::scan_wasm_packs_in(&roots, false);
    assert_eq!(wasm_packs.len(), 1);
    assert_eq!(wasm_packs[0].manifest.id, "demo");

    // Re-install from a .zip wrapper also works
    let zip_bytes = zip_extract::build_stored_zip(&[("demo-pack/demo.wasm", &wasm_bytes, None)]);
    let zip_file = dir.join("demo.zip");
    std::fs::write(&zip_file, &zip_bytes).unwrap();
    let inst2 = install_local_package_in(&roots, "demo", ExtKind::Wasm, &zip_file, None).unwrap();
    assert_eq!(inst2.version, "1.0.0");
    assert!(inst2.entry_path.is_file());
}

#[test]
fn legacy_dir_fallback_and_bundled_readonly_protection() {
    let dir = unique_temp_dir("multi-source");
    let _guard = TempDirGuard(dir.clone());
    let roots = temp_roots(&dir);

    // 1. Populate legacy config_dir/ext/demo
    let wasm_bytes = demo();
    install_bytes(&roots.legacy_dir, &wasm_bytes).unwrap();

    // 2. Populate bundled sidecar in <exe_dir>/extensions/win-ops/ and macOS Helpers/shellax-ext-docker
    let bundled_win = roots.bundled_dirs[0].join("win-ops");
    std::fs::create_dir_all(&bundled_win).unwrap();
    let win_bin_path = bundled_win.join(default_sidecar_entry_for("win-ops", current_target_triple()));
    std::fs::write(&win_bin_path, b"bundled-win-ops").unwrap();

    std::fs::create_dir_all(&roots.bundled_dirs[1]).unwrap();
    let helper_docker = roots.bundled_dirs[1].join("shellax-ext-docker");
    std::fs::write(&helper_docker, b"bundled-docker").unwrap();

    let all = list_installed_in(&roots);
    assert_eq!(all.len(), 3);
    assert_eq!(
        all.iter().find(|e| e.id == "demo").unwrap().source,
        ExtSource::Legacy
    );
    assert_eq!(
        all.iter().find(|e| e.id == "win-ops").unwrap().source,
        ExtSource::Bundled
    );
    assert_eq!(
        all.iter().find(|e| e.id == "docker").unwrap().source,
        ExtSource::Bundled
    );
    assert_eq!(
        resolve_sidecar_binary_in(&roots, "win-ops"),
        Some(win_bin_path.clone())
    );
    assert_eq!(
        resolve_sidecar_binary_in(&roots, "docker"),
        Some(helper_docker.clone())
    );

    // Unified WASM scanner finds legacy pack too
    let wasm_packs = registry::scan_wasm_packs_in(&roots, false);
    assert_eq!(wasm_packs.len(), 1);
    assert_eq!(wasm_packs[0].manifest.id, "demo");

    // Attempting to uninstall read-only bundled extension returns clean error and keeps files intact
    let err = uninstall_extension_in(&roots, "win-ops").unwrap_err();
    assert!(
        err.contains("bundled") && err.contains("read-only"),
        "expected bundled read-only error, got: {err}"
    );
    assert!(win_bin_path.is_file());

    // Installing a User override takes precedence over Bundled
    let user_win_src = dir.join("user-win-ops-bin");
    std::fs::write(&user_win_src, b"user-win-ops-override").unwrap();
    let user_inst =
        install_local_package_in(&roots, "win-ops", ExtKind::Sidecar, &user_win_src, None).unwrap();
    assert_eq!(
        resolve_sidecar_binary_in(&roots, "win-ops"),
        Some(user_inst.entry_path.clone())
    );
    assert_eq!(
        list_installed_in(&roots)
            .iter()
            .find(|e| e.id == "win-ops")
            .unwrap()
            .source,
        ExtSource::User
    );

    // Uninstalling the User override succeeds and cleanly falls back to Bundled
    uninstall_extension_in(&roots, "win-ops").unwrap();
    assert_eq!(
        resolve_sidecar_binary_in(&roots, "win-ops"),
        Some(win_bin_path.clone())
    );
    assert_eq!(
        list_installed_in(&roots)
            .iter()
            .find(|e| e.id == "win-ops")
            .unwrap()
            .source,
        ExtSource::Bundled
    );

    // Uninstalling legacy pack deletes from legacy_dir cleanly
    uninstall_extension_in(&roots, "demo").unwrap();
    assert!(!roots.legacy_dir.join("demo").exists());
    assert!(list_installed_in(&roots).iter().all(|e| e.id != "demo"));
}

#[test]
fn sha256_mismatch_rejection_and_remote_mirror_fallback() {
    use std::io::{Read, Write};
    use std::net::TcpListener;

    let dir = unique_temp_dir("remote-sha256");
    let _guard = TempDirGuard(dir.clone());
    let roots = temp_roots(&dir);

    // 1. Local offline import rejects SHA-256 mismatch
    let payload = b"sidecar binary payload bytes";
    let local_bin = dir.join("shellax-ext-win-ops");
    std::fs::write(&local_bin, payload).unwrap();
    let bad_sha = "0".repeat(64);
    let err = install_local_package_in(
        &roots,
        "win-ops",
        ExtKind::Sidecar,
        &local_bin,
        Some(&bad_sha),
    )
    .unwrap_err();
    assert!(err.contains("checksum mismatch"), "unexpected error: {err}");
    assert!(list_installed_in(&roots).is_empty());

    // 2. Local loopback HTTP server testing mirror fallback + SHA-256 verification + fetch_catalog
    let entry_name = default_sidecar_entry_for("win-ops", current_target_triple());
    let zip_bytes =
        zip_extract::build_stored_zip(&[(&entry_name, b"#!/bin/sh\necho mirror-ok\n", None)]);
    let good_sha = sha256_bytes(&zip_bytes);

    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = listener.local_addr().unwrap();
    let catalog_json = serde_json::json!({
        "schema_version": 2,
        "extensions": [{
            "id": "win-ops",
            "kind": "sidecar",
            "category": "ops",
            "version": "0.5.0",
            "protocol_api": 1,
            "artifacts": {
                current_target_triple(): {
                    "url": format!("http://{addr}/primary-broken.zip"),
                    "mirrors": [format!("http://{addr}/mirror-good.zip")],
                    "size": zip_bytes.len(),
                    "sha256": good_sha,
                    "entry": entry_name
                }
            }
        }]
    })
    .to_string();

    let zip_for_srv = zip_bytes.clone();
    let cat_for_srv = catalog_json.clone();
    let server = std::thread::spawn(move || {
        // Handle up to 4 requests (catalog, primary 404, mirror 200, tampered 200)
        for _ in 0..4 {
            let Ok((mut stream, _)) = listener.accept() else {
                break;
            };
            let mut buf = [0u8; 2048];
            let n = stream.read(&mut buf).unwrap_or(0);
            let req = String::from_utf8_lossy(&buf[..n]);
            let path = req
                .lines()
                .next()
                .and_then(|l| l.split_whitespace().nth(1))
                .unwrap_or("/");
            let (status, body): (&str, Vec<u8>) = match path {
                "/catalog.json" => ("200 OK", cat_for_srv.as_bytes().to_vec()),
                "/primary-broken.zip" => ("404 Not Found", b"not found".to_vec()),
                "/mirror-good.zip" => ("200 OK", zip_for_srv.clone()),
                "/tampered.zip" => ("200 OK", b"tampered-corrupted-bytes".to_vec()),
                _ => ("404 Not Found", Vec::new()),
            };
            let header = format!(
                "HTTP/1.1 {status}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                body.len()
            );
            let _ = stream.write_all(header.as_bytes());
            let _ = stream.write_all(&body);
            let _ = stream.flush();
        }
    });

    // Fetch v2 catalog from loopback server & verify cache written
    let fetched =
        fetch_catalog_in(&roots.user_dir, Some(&format!("http://{addr}/catalog.json"))).unwrap();
    let win_entry = fetched.find("win-ops").unwrap().clone();
    assert_eq!(win_entry.version, "0.5.0");
    assert!(roots.user_dir.join("extensions-v2.json").is_file());

    // Remote install: primary 404 -> falls back cleanly to mirror -> verifies SHA-256 -> extracts zip
    let prog = crate::updater::Progress::default();
    let installed = install_remote_in(&roots, &win_entry, &prog).unwrap();
    assert_eq!(installed.id, "win-ops");
    assert_eq!(installed.version, "0.5.0");
    assert_eq!(installed.sha256, good_sha);
    assert_eq!(
        std::fs::read(&installed.entry_path).unwrap(),
        b"#!/bin/sh\necho mirror-ok\n"
    );
    assert_eq!(
        prog.done.load(std::sync::atomic::Ordering::Relaxed),
        zip_bytes.len() as u64
    );

    // Remote install with tampered payload & expected good_sha -> rejected cleanly!
    let mut bad_entry = win_entry.clone();
    bad_entry.id = "docker".to_string();
    bad_entry.artifacts.clear();
    bad_entry.artifacts.insert(
        current_target_triple().to_string(),
        ArtifactSpec {
            url: format!("http://{addr}/tampered.zip"),
            mirrors: Vec::new(),
            size: 24,
            sha256: good_sha,
            entry: default_sidecar_entry_for("docker", current_target_triple()),
        },
    );
    let err = install_remote_in(&roots, &bad_entry, &crate::updater::Progress::default())
        .unwrap_err();
    assert!(err.contains("checksum mismatch"), "expected checksum mismatch, got: {err}");
    assert_eq!(resolve_sidecar_binary_in(&roots, "docker"), None);

    let _ = server.join();
}

#[test]
fn remote_install_gates_incompatible_versions_and_cleans_pending_deletes() {
    let dir = unique_temp_dir("gates-and-pending");
    let _guard = TempDirGuard(dir.clone());
    let roots = temp_roots(&dir);

    // 1. Incompatible min_app_version rejected before network access
    let mut future_entry = builtin_catalog().find("win-ops").unwrap().clone();
    future_entry.min_app_version = Some("99.0.0".to_string());
    let err = install_remote_in(&roots, &future_entry, &crate::updater::Progress::default())
        .unwrap_err();
    assert!(err.contains("99.0.0"), "unexpected error: {err}");

    // 2. Entry with empty URLs rejected with actionable error
    let mut offline_entry = builtin_catalog().find("docker").unwrap().clone();
    offline_entry.url.clear();
    offline_entry.mirrors.clear();
    for art in offline_entry.artifacts.values_mut() {
        art.url.clear();
        art.mirrors.clear();
    }
    let err = install_remote_in(&roots, &offline_entry, &crate::updater::Progress::default())
        .unwrap_err();
    assert!(err.contains("no downloadable URL"), "unexpected error: {err}");

    // 3. cached_catalog_in falls back cleanly: builtin -> v1 index.json -> v2 extensions-v2.json
    let cat0 = cached_catalog_in(&roots.user_dir, &roots.legacy_dir);
    assert!(cat0.find("win-ops").is_some());
    assert!(cat0.find("pdf").is_some());

    std::fs::create_dir_all(&roots.legacy_dir).unwrap();
    std::fs::write(
        roots.legacy_dir.join("index.json"),
        r#"{"packs":[{"id":"pdf","version":"1.9.9","size":100,"sha256":"","url":"https://x/pdf.wasm"}]}"#,
    )
    .unwrap();
    let cat1 = cached_catalog_in(&roots.user_dir, &roots.legacy_dir);
    assert_eq!(cat1.find("pdf").unwrap().version, "1.9.9");
    assert!(cat1.find("win-ops").is_some());

    // 4. pending_delete entries in registry.lock.json are opportunistically cleaned on list_installed_in
    let trash = roots.staging_dir().join("trash-stale");
    std::fs::create_dir_all(&trash).unwrap();
    std::fs::write(trash.join("locked.bin"), b"stale").unwrap();
    let mut lock = RegistryLock::default();
    lock.pending_delete.push(trash.clone());
    write_lock_atomic(&roots.user_dir, &lock).unwrap();

    let _ = list_installed_in(&roots);
    assert!(!trash.exists(), "pending_delete path should have been cleaned");
    assert!(read_lock(&roots.user_dir).pending_delete.is_empty());
}

#[test]
fn data_source_urls_github_gitee_rewriting_and_resolution() {
    // Source precedence: SHELLAX_EXT_URL > source
    assert_eq!(
        resolve_catalog_url_for_source(
            Some("https://env.example/v2.json"),
            ExtDataSource::Gitee,
            Some("https://custom.example/v2.json")
        ),
        "https://env.example/v2.json"
    );
    assert_eq!(
        resolve_catalog_url_for_source(None, ExtDataSource::Github, Some("https://ignored")),
        GITHUB_CATALOG_URL
    );
    assert_eq!(
        resolve_catalog_url_for_source(None, ExtDataSource::Gitee, Some("https://ignored")),
        GITEE_CATALOG_URL
    );
    assert_eq!(
        resolve_catalog_url_for_source(
            None,
            ExtDataSource::Custom,
            Some("https://intranet.corp/ext/extensions-v2.json")
        ),
        "https://intranet.corp/ext/extensions-v2.json"
    );
    assert_eq!(
        resolve_catalog_url_for_source(None, ExtDataSource::Custom, Some("   ")),
        GITHUB_CATALOG_URL
    );

    // GitHub <-> Gitee URL rewriting
    let gh = "https://github.com/daxiangme/ShellAX/releases/download/ext-win-ops-v0.1.0/shellax-ext-winops-x86_64-pc-windows-msvc.zip";
    let ge = "https://gitee.com/daxiangme/ShellAX/releases/download/ext-win-ops-v0.1.0/shellax-ext-winops-x86_64-pc-windows-msvc.zip";
    assert_eq!(
        rewrite_url_for_source(gh, ExtDataSource::Gitee).as_deref(),
        Some(ge)
    );
    assert_eq!(
        rewrite_url_for_source(ge, ExtDataSource::Github).as_deref(),
        Some(gh)
    );
    assert_eq!(rewrite_url_for_source(gh, ExtDataSource::Github), None);
    assert_eq!(rewrite_url_for_source(gh, ExtDataSource::Custom), None);
    assert_eq!(
        rewrite_url_for_source("https://example.com/pkg.zip", ExtDataSource::Gitee),
        None
    );

    // v1 fallback URL derivation
    assert_eq!(
        v1_fallback_url_for(GITHUB_CATALOG_URL).as_deref(),
        Some(GITHUB_INDEX_URL)
    );
    assert_eq!(
        v1_fallback_url_for(GITEE_CATALOG_URL).as_deref(),
        Some(GITEE_INDEX_URL)
    );
    assert_eq!(
        v1_fallback_url_for("http://127.0.0.1:9999/ext-index/extensions-v2.json").as_deref(),
        Some("http://127.0.0.1:9999/ext-index/index.json")
    );
    assert_eq!(
        v1_fallback_url_for("http://127.0.0.1:9999/custom.json"),
        None
    );

    // resolve_download_urls prioritizes selected source and keeps alternate mirror as fallback
    let cat = builtin_catalog();
    let win_ops = cat.find("win-ops").unwrap();
    let gh_order = resolve_download_urls(win_ops, TARGET_WIN_X64, ExtDataSource::Github);
    assert_eq!(gh_order, vec![gh.to_string(), ge.to_string()]);
    let gitee_order = resolve_download_urls(win_ops, TARGET_WIN_X64, ExtDataSource::Gitee);
    assert_eq!(gitee_order, vec![ge.to_string(), gh.to_string()]);

    // Even when a remote catalog only lists GitHub URL without Gitee mirror, Gitee source synthesizes rewrite first!
    let mut gh_only = win_ops.clone();
    gh_only
        .artifacts
        .get_mut(TARGET_WIN_X64)
        .unwrap()
        .mirrors
        .clear();
    let synthesized = resolve_download_urls(&gh_only, TARGET_WIN_X64, ExtDataSource::Gitee);
    assert_eq!(synthesized, vec![ge.to_string(), gh.to_string()]);
}

#[test]
fn fetch_catalog_for_source_falls_back_from_v2_404_to_v1_index_over_loopback() {
    use std::io::{Read, Write};
    use std::net::TcpListener;

    let dir = unique_temp_dir("v2-to-v1-fallback");
    let _guard = TempDirGuard(dir.clone());

    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = listener.local_addr().unwrap();

    let v1_body = r#"{"packs":[{"id":"pdf","version":"1.5.0","size":2048,"sha256":"","url":"https://gitee.com/daxiangme/ShellAX/releases/download/ext-pdf-v1.5.0/pdf.wasm"}]}"#;
    let v1_srv = v1_body.to_string();

    let server = std::thread::spawn(move || {
        let mut seen = Vec::new();
        for _ in 0..2 {
            let Ok((mut stream, _)) = listener.accept() else {
                break;
            };
            let mut buf = [0u8; 2048];
            let n = stream.read(&mut buf).unwrap_or(0);
            let req = String::from_utf8_lossy(&buf[..n]);
            let path = req
                .lines()
                .next()
                .and_then(|l| l.split_whitespace().nth(1))
                .unwrap_or("/")
                .to_string();
            seen.push(path.clone());
            let (status, body): (&str, Vec<u8>) = match path.as_str() {
                "/ext-index/extensions-v2.json" => ("404 Not Found", b"not found".to_vec()),
                "/ext-index/index.json" => ("200 OK", v1_srv.as_bytes().to_vec()),
                _ => ("404 Not Found", Vec::new()),
            };
            let header = format!(
                "HTTP/1.1 {status}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                body.len()
            );
            let _ = stream.write_all(header.as_bytes());
            let _ = stream.write_all(&body);
            let _ = stream.flush();
        }
        seen
    });

    let v2_url = format!("http://{addr}/ext-index/extensions-v2.json");
    let cat = fetch_catalog_for_source_in(&dir, ExtDataSource::Custom, Some(&v2_url)).unwrap();
    let seen = server.join().unwrap();
    assert_eq!(
        seen,
        vec![
            "/ext-index/extensions-v2.json".to_string(),
            "/ext-index/index.json".to_string()
        ]
    );
    assert_eq!(cat.find("pdf").unwrap().version, "1.5.0");
    assert!(cat.find("win-ops").is_some(), "built-ins preserved on v1 fallback");
}

#[test]
fn take_pending_extensions_reads_and_removes_array_and_object_formats() {
    let dir = unique_temp_dir("pending-ext");
    let _guard = TempDirGuard(dir.clone());

    assert!(take_pending_extensions_in(&dir).is_empty());

    // 1. JSON array format written by Windows Base NSIS installer
    let pending_path = dir.join("pending-extensions.json");
    std::fs::write(&pending_path, r#"["win-ops", "pdf", "win-ops", "../bad"]"#).unwrap();
    let ids = take_pending_extensions_in(&dir);
    assert_eq!(ids, vec!["win-ops".to_string(), "pdf".to_string()]);
    assert!(!pending_path.exists(), "pending-extensions.json must be removed after read");
    assert!(take_pending_extensions_in(&dir).is_empty());

    // 2. JSON object wrapper format (`{"extensions": [...]}`)
    std::fs::write(&pending_path, r#"{"extensions":["docker","image"]}"#).unwrap();
    let ids2 = take_pending_extensions_in(&dir);
    assert_eq!(ids2, vec!["docker".to_string(), "image".to_string()]);
    assert!(!pending_path.exists());
}

#[test]
fn sidecar_rpc_framing_events_and_zlib_bgra_decoding() {
    use base64::Engine as _;

    // 1. Request framing
    let req = encode_rpc_request(42, "ping", &serde_json::json!({})).unwrap();
    assert!(req.ends_with('\n'));
    let parsed_req: RpcRequest = serde_json::from_str(req.trim()).unwrap();
    assert_eq!(parsed_req.id, 42);
    assert_eq!(parsed_req.method, "ping");

    // 2. Response parsing (ok & error)
    let ok_msg = parse_wire_line(r#"{"id":1,"ok":true,"result":{"ok":true,"protocol_api":1,"capabilities":["rdp","winrm"]}}"#).unwrap();
    assert!(matches!(ok_msg, WireMessage::Response(r) if r.id == 1 && r.ok));
    let err_msg = parse_wire_line(r#"{"id":2,"ok":false,"error":"auth failed"}"#).unwrap();
    assert!(matches!(err_msg, WireMessage::Response(r) if r.id == 2 && !r.ok && r.error.as_deref() == Some("auth failed")));

    // 3. Push event parsing (rdp.frame, rdp.closed, rdp.error, rdp.clipboard)
    // Build a valid RFC 1950 zlib stream wrapping a stored RFC 1951 deflate block of 2x1 BGRA pixels (8 bytes)
    let bgra: [u8; 8] = [0x10, 0x20, 0x30, 0xff, 0xaa, 0xbb, 0xcc, 0xff];
    let len = bgra.len() as u16;
    let nlen = !len;
    let mut zlib = vec![0x78u8, 0x01u8]; // CMF=8 (deflate, 32K), FLG=1 -> (0x7801 % 31 == 0)
    zlib.push(0x01); // BFINAL=1, BTYPE=00 (stored)
    zlib.extend_from_slice(&len.to_le_bytes());
    zlib.extend_from_slice(&nlen.to_le_bytes());
    zlib.extend_from_slice(&bgra);
    zlib.extend_from_slice(&sidecar_rpc::adler32(&bgra).to_be_bytes());
    let b64 = base64::engine::general_purpose::STANDARD.encode(&zlib);

    let frame_line = serde_json::json!({
        "event": "rdp.frame",
        "session_id": "s-1",
        "data": {
            "x": 0, "y": 0, "w": 2, "h": 1, "fb_w": 1280, "fb_h": 720,
            "encoding": "zlib_bgra",
            "data_b64": b64
        }
    })
    .to_string();
    let ev = parse_wire_line(&frame_line).unwrap();
    let WireMessage::Event(SidecarEvent::RdpFrame { session_id, frame }) = ev else {
        panic!("expected rdp.frame event");
    };
    assert_eq!(session_id, "s-1");
    assert_eq!(decode_rdp_frame_bgra(&frame).unwrap(), bgra);

    // Corrupted Adler-32 checksum rejected cleanly
    let mut bad_zlib = zlib.clone();
    *bad_zlib.last_mut().unwrap() ^= 0xff;
    let mut bad_frame = frame.clone();
    bad_frame.data_b64 = base64::engine::general_purpose::STANDARD.encode(&bad_zlib);
    assert!(decode_rdp_frame_bgra(&bad_frame)
        .unwrap_err()
        .contains("Adler-32"));

    // Dimension mismatch rejected
    let mut wrong_dim = frame.clone();
    wrong_dim.w = 4;
    assert!(decode_rdp_frame_bgra(&wrong_dim)
        .unwrap_err()
        .contains("length mismatch"));

    assert!(matches!(
        parse_wire_line(r#"{"event":"rdp.closed","session_id":"s-1","data":{"reason":"bye"}}"#).unwrap(),
        WireMessage::Event(SidecarEvent::RdpClosed { session_id, reason }) if session_id == "s-1" && reason == "bye"
    ));
    assert!(matches!(
        parse_wire_line(r#"{"event":"rdp.error","session_id":"s-1","data":{"message":"tls fail"}}"#).unwrap(),
        WireMessage::Event(SidecarEvent::RdpError { session_id, message }) if session_id == "s-1" && message == "tls fail"
    ));
    assert!(matches!(
        parse_wire_line(r#"{"event":"rdp.clipboard","session_id":"s-1","data":{"text":"copied"}}"#).unwrap(),
        WireMessage::Event(SidecarEvent::RdpClipboard { session_id, text }) if session_id == "s-1" && text == "copied"
    ));

    // 4. RdpInput wire serialization matches shellax-ext-winops schema
    let mb = RdpInput::MouseButton {
        x: 100,
        y: 200,
        button: RdpMouseButton::Right,
        pressed: true,
    }
    .to_params("s-1");
    assert_eq!(mb["kind"], "mouse_button");
    assert_eq!(mb["button"], "right");
    let wh = RdpInput::Wheel {
        x: 10,
        y: 20,
        delta: -120,
        horizontal: true,
    }
    .to_params("s-1");
    assert_eq!(wh["kind"], "wheel");
    assert_eq!(wh["horizontal"], true);
}

#[cfg(unix)]
#[test]
fn sidecar_rpc_mock_process_manifest_ping_events_and_shutdown() {
    use std::os::unix::fs::PermissionsExt;

    let dir = unique_temp_dir("mock-sidecar");
    let _guard = TempDirGuard(dir.clone());
    let script = dir.join("shellax-ext-winops");
    let body = r#"#!/bin/sh
if [ "$1" = "--manifest" ]; then
  echo '{"id":"win-ops","name":"Windows Server & Ops Suite","version":"0.1.0","kind":"sidecar","protocol_api":1,"capabilities":["rdp","winrm","win-ops"]}'
  exit 0
fi
while IFS= read -r line; do
  case "$line" in
    *'"method":"ping"'*)
      id=$(printf '%s\n' "$line" | sed -n 's/.*"id":\([0-9]*\).*/\1/p')
      echo "{\"id\":$id,\"ok\":true,\"result\":{\"ok\":true,\"protocol_api\":1,\"capabilities\":[\"rdp\",\"winrm\"]}}"
      ;;
    *'"method":"rdp.connect"'*)
      id=$(printf '%s\n' "$line" | sed -n 's/.*"id":\([0-9]*\).*/\1/p')
      echo '{"event":"rdp.clipboard","session_id":"sess-42","data":{"text":"hello-rdp"}}'
      echo "{\"id\":$id,\"ok\":true,\"result\":{\"session_id\":\"sess-42\",\"width\":1280,\"height\":720}}"
      ;;
    *'"method":"winrm.events"'*)
      id=$(printf '%s\n' "$line" | sed -n 's/.*"id":\([0-9]*\).*/\1/p')
      echo "{\"id\":$id,\"ok\":true,\"result\":[{\"time\":\"2026-12-05T10:00:00\",\"level\":\"Error\",\"provider\":\"Service Control Manager\",\"id\":7031,\"message\":\"Service terminated\"}]}"
      ;;
    *'"method":"shutdown"'*)
      id=$(printf '%s\n' "$line" | sed -n 's/.*"id":\([0-9]*\).*/\1/p')
      echo "{\"id\":$id,\"ok\":true,\"result\":{}}"
      exit 0
      ;;
  esac
done
"#;
    std::fs::write(&script, body).unwrap();
    std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o755)).unwrap();

    // 1. --manifest probe
    let mf = probe_sidecar_manifest(&script).unwrap();
    assert_eq!(mf.id, "win-ops");
    assert_eq!(mf.protocol_api, 1);
    assert!(mf.capabilities.contains(&"rdp".to_string()));

    // 2. Spawn client, ping, winrm.events, rdp.connect + push event, graceful shutdown
    let client = WinOpsClient::spawn_from(&script).unwrap();
    assert!(client.is_alive());
    let ping = client.ping().unwrap();
    assert!(ping.ok);
    assert_eq!(ping.protocol_api, 1);

    let events = client
        .winrm_events(&WinRmTarget::default(), "System", Some("error"), 20)
        .unwrap();
    assert_eq!(events.len(), 1);
    assert_eq!(events[0].id, 7031);
    assert_eq!(events[0].level, "Error");

    let conn = client.rdp_connect(&RdpConnectParams::default()).unwrap();
    assert_eq!(conn.session_id, "sess-42");
    let pushed = client
        .events()
        .recv_timeout(std::time::Duration::from_secs(2))
        .unwrap();
    assert!(matches!(
        pushed,
        SidecarEvent::RdpClipboard { session_id, text } if session_id == "sess-42" && text == "hello-rdp"
    ));

    client.shutdown().unwrap();
    assert!(!client.is_alive());
}

#[test]
fn rdp_input_unicode_and_text_wire_contract_and_bundled_winops_detection() {
    // 1. RdpInput::Unicode must NOT include "text" (prevents double-typing on keydown+keyup),
    //    and RdpInput::Text must emit kind="text".
    let u = RdpInput::Unicode {
        ch: '中',
        pressed: true,
    }
    .to_params("s1");
    assert_eq!(u["kind"], "unicode");
    assert_eq!(u["ch"], "中");
    assert_eq!(u["pressed"], true);
    assert!(u.get("text").is_none());

    let t = RdpInput::Text {
        text: "你好".into(),
    }
    .to_params("s1");
    assert_eq!(t["kind"], "text");
    assert_eq!(t["text"], "你好");
    assert!(t.get("pressed").is_none());

    // 2. Bundled `win-ops/shellax-ext-winops` (no ext-meta.json) and flat `shellax-ext-winops`
    //    must both resolve under canonical id "win-ops".
    let base = unique_temp_dir("bundled-winops");
    let bundled_sub = base.join("bundled_sub");
    let sub_dir = bundled_sub.join("win-ops");
    std::fs::create_dir_all(&sub_dir).unwrap();
    let bin_name = if cfg!(windows) {
        "shellax-ext-winops.exe"
    } else {
        "shellax-ext-winops"
    };
    std::fs::write(sub_dir.join(bin_name), b"bin").unwrap();
    let roots_sub = StorageRoots {
        user_dir: base.join("user1"),
        bundled_dirs: vec![bundled_sub],
        legacy_dir: base.join("legacy1"),
    };
    let found_sub = list_installed_in(&roots_sub);
    assert_eq!(found_sub.len(), 1);
    assert_eq!(found_sub[0].id, "win-ops");
    assert_eq!(found_sub[0].source, ExtSource::Bundled);
    assert!(resolve_sidecar_binary_in(&roots_sub, "win-ops").is_some());

    let bundled_flat = base.join("bundled_flat");
    std::fs::create_dir_all(&bundled_flat).unwrap();
    std::fs::write(bundled_flat.join(bin_name), b"bin").unwrap();
    let roots_flat = StorageRoots {
        user_dir: base.join("user2"),
        bundled_dirs: vec![bundled_flat],
        legacy_dir: base.join("legacy2"),
    };
    let found_flat = list_installed_in(&roots_flat);
    assert_eq!(found_flat.len(), 1);
    assert_eq!(found_flat[0].id, "win-ops");
    assert_eq!(found_flat[0].source, ExtSource::Bundled);
    assert!(resolve_sidecar_binary_in(&roots_flat, "win-ops").is_some());

    let _ = std::fs::remove_dir_all(&base);
}

#[test]
fn security_hardening_unverified_sidecar_https_url_and_macos_zip_symlink() {
    let dir = unique_temp_dir("sec-hardening");
    let _guard = TempDirGuard(dir.clone());
    let roots = temp_roots(&dir);

    // 1. Remote native sidecar with empty sha256 MUST be rejected before network/staging/chmod+x
    let mut unverified_sidecar = builtin_catalog().find("win-ops").unwrap().clone();
    unverified_sidecar.artifacts.insert(
        current_target_triple().to_string(),
        ArtifactSpec {
            url: "http://127.0.0.1:9/unverified.zip".to_string(),
            mirrors: Vec::new(),
            size: 128,
            sha256: String::new(),
            entry: default_sidecar_entry_for("win-ops", current_target_triple()),
        },
    );
    let err = install_remote_in(
        &roots,
        &unverified_sidecar,
        &crate::updater::Progress::default(),
    )
    .unwrap_err();
    assert!(
        err.contains("SHA-256") && err.contains("offline"),
        "expected actionable unverified sidecar error, got: {err}"
    );
    assert!(resolve_sidecar_binary_in(&roots, "win-ops").is_none());

    // 2. validate_ext_url enforces https:// for non-loopback hosts, allows loopback http://
    assert!(catalog::validate_ext_url("https://github.com/daxiangme/ShellAX/releases/download/v1/x.zip").is_ok());
    assert!(catalog::validate_ext_url("http://127.0.0.1:8080/catalog.json").is_ok());
    assert!(catalog::validate_ext_url("http://127.0.0.1/catalog.json").is_ok());
    assert!(catalog::validate_ext_url("http://localhost:3000/catalog.json").is_ok());
    assert!(catalog::validate_ext_url("http://localhost/catalog.json").is_ok());
    assert!(catalog::validate_ext_url("http://[::1]:8080/catalog.json").is_ok());
    assert!(catalog::validate_ext_url("http://[::1]/catalog.json").is_ok());

    assert!(catalog::validate_ext_url("http://example.com/extensions-v2.json").is_err());
    assert!(catalog::validate_ext_url("http://localhost.evil.com/extensions-v2.json").is_err());
    assert!(catalog::validate_ext_url("http://127.0.0.1@evil.com/extensions-v2.json").is_err());
    assert!(catalog::validate_ext_url("http://127.0.0.1.evil.com/extensions-v2.json").is_err());
    assert!(catalog::validate_ext_url("file:///etc/passwd").is_err());
    assert!(catalog::validate_ext_url("https://example.com/a\r\nb").is_err());

    // fetch_catalog_in rejects non-loopback http:// before connecting
    let fetch_err = fetch_catalog_in(&roots.user_dir, Some("http://example.com/catalog.json"))
        .unwrap_err();
    assert!(
        fetch_err.contains("https://"),
        "expected https enforcement error, got: {fetch_err}"
    );

    // 3. macOS-created ZIP symlink (host_os == 19) MUST be detected and rejected!
    let mac_symlink = zip_extract::build_stored_zip_with_host_os(
        19,
        &[("evil-link", b"/etc/passwd", Some(0o120_777))],
    );
    let mac_err = extract_zip_bytes(&mac_symlink, &dir.join("mac-sym")).unwrap_err();
    assert!(
        mac_err.contains("symlink"),
        "expected macOS symlink rejection, got: {mac_err}"
    );

    // Regular macOS-created ZIP file (host_os == 19) extracts cleanly with +x preserved
    let mac_regular = zip_extract::build_stored_zip_with_host_os(
        19,
        &[("tool-bin", b"#!/bin/sh\necho mac\n", Some(0o100_755))],
    );
    let mac_out = dir.join("mac-ok");
    let extracted = extract_zip_bytes(&mac_regular, &mac_out).unwrap();
    assert_eq!(extracted.len(), 1);
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = std::fs::metadata(mac_out.join("tool-bin"))
            .unwrap()
            .permissions()
            .mode();
        assert_ne!(mode & 0o111, 0, "macOS executable bit should be preserved");
    }
}

#[test]
fn sidecar_adler32_chunked_matches_reference_and_bounded_events_do_not_stall_rpc() {
    fn naive_adler32(data: &[u8]) -> u32 {
        const MOD: u32 = 65521;
        let (mut s1, mut s2) = (1u32, 0u32);
        for &b in data {
            s1 = (s1 + b as u32) % MOD;
            s2 = (s2 + s1) % MOD;
        }
        (s2 << 16) | s1
    }

    // Verify chunked NMAX=5552 matches reference on empty, boundary, >20KB, and worst-case 0xFF data
    for sample in [
        Vec::new(),
        b"hello world".to_vec(),
        vec![0xffu8; 5552],
        vec![0xffu8; 5553],
        vec![0xffu8; 20_000],
        (0..15_000usize).map(|i| ((i * 131 + 17) & 0xff) as u8).collect(),
    ] {
        assert_eq!(
            sidecar_rpc::adler32(&sample),
            naive_adler32(&sample),
            "adler32 mismatch for len={}",
            sample.len()
        );
    }

    // Bounded events channel: flooding 120 rdp.frame events without reading events() must NEVER
    // block subsequent ping RPC responses or grow past channel capacity (64).
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let dir = unique_temp_dir("bounded-events");
        let _guard = TempDirGuard(dir.clone());
        let script = dir.join("shellax-ext-winops");
        let body = r#"#!/bin/sh
while IFS= read -r line; do
  case "$line" in
    *'"method":"ping"'*)
      id=$(printf '%s\n' "$line" | sed -n 's/.*"id":\([0-9]*\).*/\1/p')
      i=0
      while [ "$i" -lt 120 ]; do
        echo '{"event":"rdp.frame","session_id":"s1","data":{"x":0,"y":0,"w":1,"h":1,"fb_w":1,"fb_h":1,"encoding":"raw_bgra","data_b64":"AAAA"}}'
        i=$((i + 1))
      done
      echo "{\"id\":$id,\"ok\":true,\"result\":{\"ok\":true,\"protocol_api\":1,\"capabilities\":[\"rdp\"]}}"
      ;;
    *'"method":"shutdown"'*)
      id=$(printf '%s\n' "$line" | sed -n 's/.*"id":\([0-9]*\).*/\1/p')
      echo "{\"id\":$id,\"ok\":true,\"result\":{}}"
      exit 0
      ;;
  esac
done
"#;
        std::fs::write(&script, body).unwrap();
        std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o755)).unwrap();

        let client = WinOpsClient::spawn_from(&script).unwrap();
        let ping = client.ping().unwrap();
        assert!(ping.ok);
        // Drain queued events: bounded strictly at 64 (not 120)
        let drained: Vec<_> = client.events().try_iter().collect();
        assert_eq!(drained.len(), 64);
        client.shutdown().unwrap();
    }
}
