//! Update check (general.check_updates / general.update_channel).
//! Default source: GitHub Releases of daxiangme/ShellAX (stable = latest release, beta = newest
//! release including pre-releases). A custom JSON manifest `{"version","url","notes","sha256"}`
//! can still be used via general.update_url / SHELLAX_UPDATE_URL. Downloading and installing is
//! in `updater` and only happens after the user asks for it (or turns on auto download).
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};
use std::time::Duration;

pub const CURRENT: &str = env!("CARGO_PKG_VERSION");
/// GitHub repository the releases come from.
pub const REPO: &str = "daxiangme/ShellAX";
/// Human-readable default source (shown in Settings).
pub const DEFAULT_SOURCE: &str = "GitHub Releases (daxiangme/ShellAX)";

/// Installed packaging edition (`Full` bundles official extension packs offline; `Base` ships core binaries only).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Edition {
    #[default]
    Full,
    Base,
}

impl Edition {
    pub fn as_str(self) -> &'static str {
        match self {
            Edition::Full => "full",
            Edition::Base => "base",
        }
    }

    pub fn parse_str(raw: &str) -> Option<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "full" => Some(Edition::Full),
            "base" | "lite" => Some(Edition::Base),
            _ => None,
        }
    }
}

/// Parses `edition.json` contents (`{"edition":"full"|"base", ...}`, a JSON string, or plain text).
pub fn parse_edition_json(raw: &str) -> Option<Edition> {
    let s = raw.trim().trim_start_matches('\u{feff}').trim();
    if s.is_empty() {
        return None;
    }
    if let Ok(val) = serde_json::from_str::<serde_json::Value>(s) {
        if let Some(ed) = val.get("edition").and_then(|v| v.as_str()) {
            return Edition::parse_str(ed);
        }
        if let Some(ed) = val.as_str() {
            return Edition::parse_str(ed);
        }
        return None;
    }
    Edition::parse_str(s)
}

/// Candidate `edition.json` paths derived from the executable location:
/// - `<exe_dir>/edition.json` (Windows installer/portable, flat Linux installs, dev builds)
/// - `<App>.app/Contents/Resources/edition.json` (macOS app bundle)
/// - `<prefix>/share/shellax/edition.json` and `<prefix>/lib/shellax/edition.json` (Linux FHS / AppImage)
pub fn edition_paths_from_exe(exe_path: &Path) -> Vec<PathBuf> {
    let mut paths = Vec::new();
    let Some(exe_dir) = exe_path.parent() else {
        return paths;
    };
    paths.push(exe_dir.join("edition.json"));

    let is_macos_bundle_dir = exe_dir
        .file_name()
        .is_some_and(|n| n.eq_ignore_ascii_case("MacOS"))
        && exe_dir
            .parent()
            .and_then(|p| p.file_name())
            .is_some_and(|n| n.eq_ignore_ascii_case("Contents"));
    if is_macos_bundle_dir {
        if let Some(contents) = exe_dir.parent() {
            paths.push(contents.join("Resources").join("edition.json"));
        }
    }

    if exe_dir.file_name().is_some_and(|n| n == "bin") {
        if let Some(prefix) = exe_dir.parent() {
            paths.push(prefix.join("share").join("shellax").join("edition.json"));
            paths.push(prefix.join("lib").join("shellax").join("edition.json"));
        }
    }

    paths
}

/// Detects the edition for an explicit executable path; defaults to [`Edition::Full`] when absent.
pub fn detect_edition_from_exe(exe_path: &Path) -> Edition {
    for path in edition_paths_from_exe(exe_path) {
        if let Ok(raw) = std::fs::read_to_string(&path) {
            if let Some(ed) = parse_edition_json(&raw) {
                return ed;
            }
        }
    }
    Edition::Full
}

/// Detects the installed ShellAX edition from `<exe_dir>/edition.json` (or `../Resources/edition.json`
/// on macOS), defaulting to [`Edition::Full`] when absent for backward compatibility with existing installs.
pub fn detect_edition() -> Edition {
    std::env::current_exe()
        .ok()
        .map(|exe| detect_edition_from_exe(&exe))
        .unwrap_or(Edition::Full)
}

#[derive(Debug, Clone, Deserialize, PartialEq)]
pub struct Manifest {
    pub version: String,
    #[serde(default)]
    pub url: String,
    #[serde(default)]
    pub notes: String,
    #[serde(default)]
    pub sha256: String,
}

fn parts(v: &str) -> (Vec<u64>, String) {
    let v = v.trim().trim_start_matches('v');
    let (main, pre) = v
        .split_once('-')
        .map(|(a, b)| (a, b.to_string()))
        .unwrap_or((v, String::new()));
    (
        main.split('.').map(|x| x.parse().unwrap_or(0)).collect(),
        pre,
    )
}

/// Semver-ish: numeric components, a pre-release (`-beta.1`) sorts before the release.
pub fn is_newer(candidate: &str, current: &str) -> bool {
    let (a, ap) = parts(candidate);
    let (b, bp) = parts(current);
    let n = a.len().max(b.len());
    for i in 0..n {
        let (x, y) = (
            a.get(i).copied().unwrap_or(0),
            b.get(i).copied().unwrap_or(0),
        );
        if x != y {
            return x > y;
        }
    }
    match (ap.is_empty(), bp.is_empty()) {
        (true, false) => true,
        (false, true) => false,
        _ => ap > bp,
    }
}

pub fn url_for(template: &str, channel: &str) -> String {
    let ch = if channel == "beta" { "beta" } else { "stable" };
    template.replace("{channel}", ch)
}

fn get(url: &str) -> anyhow::Result<ureq::Response> {
    let agent = crate::proxy::ureq_builder_sys(
        url,
        ureq::AgentBuilder::new().timeout(Duration::from_secs(10)),
    )?
    .build();
    match agent
        .get(url)
        .set("User-Agent", &format!("shellax/{CURRENT}"))
        .set("Accept", "application/vnd.github+json")
        .call()
    {
        Ok(r) => Ok(r),
        Err(ureq::Error::Status(403 | 429, r))
            if r.header("x-ratelimit-remaining") == Some("0") || r.status() == 429 =>
        {
            anyhow::bail!("{}", crate::i18n::t("update.rate_limited"))
        }
        Err(ureq::Error::Status(404, _)) => anyhow::bail!("no release published yet"),
        Err(ureq::Error::Status(code, _)) => anyhow::bail!("HTTP {code}"),
        Err(ureq::Error::Transport(t)) => anyhow::bail!("network unavailable ({})", t.kind()),
    }
}

/// Ok(Some(manifest)) when a newer version exists (custom JSON manifest URL).
pub fn check(url: &str) -> anyhow::Result<Option<Manifest>> {
    let m: Manifest = get(url)?.into_json()?;
    Ok(is_newer(&m.version, CURRENT).then_some(m))
}

#[derive(Debug, Clone, Deserialize)]
pub struct Asset {
    pub name: String,
    pub browser_download_url: String,
}
#[derive(Debug, Clone, Deserialize)]
pub struct Release {
    pub tag_name: String,
    #[serde(default)]
    pub html_url: String,
    #[serde(default)]
    pub body: Option<String>,
    #[serde(default)]
    pub draft: bool,
    #[serde(default)]
    pub prerelease: bool,
    #[serde(default)]
    pub assets: Vec<Asset>,
}

fn is_extension_bundle(lname: &str) -> bool {
    lname.contains("-extensions-") || lname.starts_with("extensions-")
}

fn is_edition_match(lname: &str, edition: Edition) -> bool {
    match edition {
        Edition::Full => lname.contains("-full-"),
        Edition::Base => lname.contains("-base-"),
    }
}

fn is_legacy_unsuffixed(lname: &str) -> bool {
    !lname.contains("-full-") && !lname.contains("-base-")
}

type AssetMatcher = &'static dyn Fn(&str) -> bool;

fn platform_asset_matchers(os: &str, arch: &str) -> &'static [AssetMatcher] {
    match (os, arch) {
        ("windows", _) => &[
            &|n: &str| !is_extension_bundle(n) && n.ends_with(".exe") && n.contains("setup"),
            &|n: &str| {
                !is_extension_bundle(n)
                    && n.ends_with(".zip")
                    && (n.contains("x64") || n.contains("windows"))
            },
        ],
        ("macos", "aarch64") => &[
            &|n: &str| {
                !is_extension_bundle(n)
                    && n.ends_with(".dmg")
                    && (n.contains("aarch64") || n.contains("arm64") || n.contains("macos"))
            },
            &|n: &str| {
                !is_extension_bundle(n)
                    && n.ends_with(".zip")
                    && (n.contains("aarch64") || n.contains("arm64") || n.contains("macos"))
            },
        ],
        ("linux", "x86_64") => &[
            &|n: &str| {
                !is_extension_bundle(n)
                    && n.ends_with(".appimage")
                    && (n.contains("x86_64") || n.contains("amd64") || n.contains("linux"))
            },
            &|n: &str| {
                !is_extension_bundle(n)
                    && n.ends_with(".tar.gz")
                    && (n.contains("x86_64") || n.contains("amd64") || n.contains("linux"))
            },
            &|n: &str| {
                !is_extension_bundle(n)
                    && n.ends_with(".deb")
                    && (n.contains("x86_64") || n.contains("amd64") || n.contains("linux"))
            },
        ],
        ("linux", "aarch64") => &[
            &|n: &str| {
                !is_extension_bundle(n)
                    && n.ends_with(".appimage")
                    && (n.contains("aarch64") || n.contains("arm64"))
            },
            &|n: &str| {
                !is_extension_bundle(n)
                    && n.ends_with(".tar.gz")
                    && (n.contains("aarch64") || n.contains("arm64"))
            },
        ],
        _ => &[],
    }
}

/// Download asset for this platform and requested edition:
/// matches `-full-` / `-base-` assets first, then gracefully falls back to legacy un-suffixed
/// assets (e.g. `ShellAX-vX.Y.Z-Setup-x64.exe`, `ShellAX-vX.Y.Z-macos-aarch64.dmg`) for older releases.
pub fn pick_asset_for_edition<'a>(
    assets: &'a [Asset],
    os: &str,
    arch: &str,
    edition: Edition,
) -> Option<&'a Asset> {
    let pref = platform_asset_matchers(os, arch);
    if pref.is_empty() {
        return None;
    }
    if let Some(hit) = pref.iter().find_map(|f| {
        assets.iter().find(|a| {
            let n = a.name.to_ascii_lowercase();
            is_edition_match(&n, edition) && f(&n)
        })
    }) {
        return Some(hit);
    }
    pref.iter().find_map(|f| {
        assets.iter().find(|a| {
            let n = a.name.to_ascii_lowercase();
            is_legacy_unsuffixed(&n) && f(&n)
        })
    })
}

/// Download asset for this platform using [`detect_edition`]:
/// Windows x64 installer (.exe) then zip; macOS arm64 .dmg then zip; Linux AppImage then tar.gz/deb.
pub fn pick_asset<'a>(assets: &'a [Asset], os: &str, arch: &str) -> Option<&'a Asset> {
    pick_asset_for_edition(assets, os, arch, detect_edition())
}

/// Turn a release into a manifest for an explicit edition when it is newer than this build.
pub fn from_release_for_edition(
    r: &Release,
    os: &str,
    arch: &str,
    edition: Edition,
) -> Option<Manifest> {
    if r.draft || !is_newer(&r.tag_name, CURRENT) {
        return None;
    }
    let url = pick_asset_for_edition(&r.assets, os, arch, edition)
        .map(|a| a.browser_download_url.clone())
        .unwrap_or_else(|| r.html_url.clone());
    Some(Manifest {
        version: r.tag_name.trim_start_matches('v').to_string(),
        url,
        notes: r.body.clone().unwrap_or_default(),
        sha256: String::new(),
    })
}

/// Turn a release into a manifest when it is newer than this build.
pub fn from_release(r: &Release, os: &str, arch: &str) -> Option<Manifest> {
    from_release_for_edition(r, os, arch, detect_edition())
}

/// GitHub Releases: stable = /releases/latest, beta = newest entry of /releases (pre-releases included).
pub fn check_github(channel: &str) -> anyhow::Result<Option<Manifest>> {
    let base = format!("https://api.github.com/repos/{REPO}");
    let rel: Release = if channel == "beta" {
        let all: Vec<Release> = get(&format!("{base}/releases?per_page=10"))?.into_json()?;
        match all.into_iter().find(|r| !r.draft && !r.assets.is_empty()) {
            Some(r) => r,
            None => return Ok(None),
        }
    } else {
        get(&format!("{base}/releases/latest"))?.into_json()?
    };
    Ok(from_release(
        &rel,
        std::env::consts::OS,
        std::env::consts::ARCH,
    ))
}

/// 本平台安装包的带版本号与版本形态（full/base）的文件名（与 pick_asset 的优先项一致）。
pub fn asset_name_for_edition(
    tag: &str,
    os: &str,
    arch: &str,
    edition: Edition,
) -> Option<String> {
    let tag = tag.trim();
    let ver_tag = if tag.starts_with('v') {
        tag.to_string()
    } else {
        format!("v{tag}")
    };
    let ed = edition.as_str();
    match (os, arch) {
        ("windows", _) => Some(format!("ShellAX-{ver_tag}-{ed}-Setup-x64.exe")),
        ("macos", "aarch64") => Some(format!("ShellAX-{ver_tag}-{ed}-macos-aarch64.dmg")),
        ("linux", "x86_64") => Some(format!("ShellAX-{ver_tag}-{ed}-linux-x86_64.AppImage")),
        ("linux", "aarch64") => Some(format!("ShellAX-{ver_tag}-{ed}-linux-aarch64.AppImage")),
        _ => None,
    }
}

/// 旧版不带 `-full-`/`-base-` 后缀的安装包文件名（兼容 <= v1.5.0 Release）。
pub fn legacy_asset_name(tag: &str, os: &str, arch: &str) -> Option<String> {
    let tag = tag.trim();
    let ver_tag = if tag.starts_with('v') {
        tag.to_string()
    } else {
        format!("v{tag}")
    };
    match (os, arch) {
        ("windows", _) => Some(format!("ShellAX-{ver_tag}-Setup-x64.exe")),
        ("macos", "aarch64") => Some(format!("ShellAX-{ver_tag}-macos-aarch64.dmg")),
        _ => None,
    }
}

/// 本平台安装包的带版本号文件名（与 pick_asset 的优先项一致，使用 [`detect_edition`]）。
pub fn asset_name(tag: &str, os: &str, arch: &str) -> Option<String> {
    asset_name_for_edition(tag, os, arch, detect_edition())
}

/// 从 `.../releases/tag/vX.Y.Z` 形式的地址里取出标签。
fn tag_from_url(u: &str) -> Option<String> {
    let i = u.find("/releases/tag/")? + "/releases/tag/".len();
    let tag: String = u[i..]
        .chars()
        .take_while(|ch| !matches!(ch, '"' | '?' | '#' | '/' | '<' | ' '))
        .collect();
    (!tag.is_empty()).then_some(tag)
}

/// 由标签直接拼出更新信息（指定版本形态）。
fn manifest_from_tag_for_edition(
    tag: &str,
    os: &str,
    arch: &str,
    edition: Edition,
) -> Option<Manifest> {
    if !is_newer(tag, CURRENT) {
        return None;
    }
    let page = format!("https://github.com/{REPO}/releases/tag/{tag}");
    let url = asset_name_for_edition(tag, os, arch, edition)
        .map(|n| format!("https://github.com/{REPO}/releases/download/{tag}/{n}"))
        .unwrap_or_else(|| page.clone());
    Some(Manifest {
        version: tag.trim_start_matches('v').to_string(),
        url,
        notes: page,
        sha256: String::new(),
    })
}

/// 由标签直接拼出更新信息（不走 API）：安装包为 releases/download/<tag>/<文件名>，说明为 release 网页。
fn manifest_from_tag(tag: &str, os: &str, arch: &str) -> Option<Manifest> {
    manifest_from_tag_for_edition(tag, os, arch, detect_edition())
}

fn web_agent(url: &str, redirects: u32) -> anyhow::Result<ureq::Agent> {
    Ok(crate::proxy::ureq_builder_sys(
        url,
        ureq::AgentBuilder::new()
            .timeout(Duration::from_secs(10))
            .redirects(redirects),
    )?
    .build())
}

/// 网页请求的错误说明（保留状态码或底层原因，便于定位）。
fn web_err(step: &str, e: ureq::Error) -> String {
    match e {
        ureq::Error::Status(code, _) => format!("{step}: HTTP {code}"),
        ureq::Error::Transport(t) => format!("{step}: {t}"),
    }
}

/// 网页请求（不带 API 的 Accept 头）。`redirects` 为 0 时 3xx 原样返回。
fn web_get(url: &str, redirects: u32, step: &str) -> Result<ureq::Response, String> {
    let agent = web_agent(url, redirects).map_err(|e| format!("{step}: {e}"))?;
    agent
        .get(url)
        .set("User-Agent", &format!("shellax/{CURRENT}"))
        .set("Accept", "text/html,application/xhtml+xml,*/*")
        .call()
        .map_err(|e| web_err(step, e))
}

/// 正式版：/releases/latest 会 302 到 /releases/tag/<最新正式版>，不受 API 限流。
/// 依次尝试：读 Location → 跟随重定向取最终地址或页面内容 → releases.atom 第一条；全部失败时返回每一步的原因。
fn latest_tag_web() -> anyhow::Result<String> {
    let url = format!("https://github.com/{REPO}/releases/latest");
    let mut errs: Vec<String> = Vec::new();
    match web_get(&url, 0, "redirect") {
        Ok(r) => match r.header("location").and_then(tag_from_url) {
            Some(t) => return Ok(t),
            None => errs.push(format!(
                "redirect: HTTP {} location={:?}",
                r.status(),
                r.header("location")
            )),
        },
        Err(e) => errs.push(e),
    }
    match web_get(&url, 5, "page") {
        Ok(r) => {
            if let Some(t) = tag_from_url(r.get_url()) {
                return Ok(t);
            }
            let final_url = r.get_url().to_string();
            match r.into_string() {
                Ok(body) => match tag_from_url(&body) {
                    Some(t) => return Ok(t),
                    None => errs.push(format!("page: no release tag ({final_url})")),
                },
                Err(e) => errs.push(format!("page: {e}")),
            }
        }
        Err(e) => errs.push(e),
    }
    match latest_stable_from_atom() {
        Ok(t) => return Ok(t),
        Err(e) => errs.push(e),
    }
    anyhow::bail!("{}", errs.join("; "))
}

fn atom_body() -> Result<String, String> {
    let url = format!("https://github.com/{REPO}/releases.atom");
    web_get(&url, 5, "atom")?
        .into_string()
        .map_err(|e| format!("atom: {e}"))
}

fn atom_tags(body: &str, stable_only: bool) -> Vec<String> {
    let mut out = Vec::new();
    for t in body.split("<entry>").skip(1).filter_map(tag_from_url) {
        if stable_only && t.contains('-') {
            continue;
        }
        if !out.contains(&t) {
            out.push(t);
        }
    }
    out
}

/// 探测标签是否已真正发布带校验清单的安装包（跳过刚推送、CI 仍在构建中的纯 Git Tag）。
/// GitHub 对已发布 Release 资产的 HEAD 请求直接返回 302（零体积、不占 API 限额），
/// 对纯 Tag 或草稿 Release 返回 404。
fn release_has_sums(tag: &str) -> Result<bool, String> {
    let url = format!("https://github.com/{REPO}/releases/download/{tag}/SHA256SUMS.txt");
    let agent = web_agent(&url, 0).map_err(|e| format!("probe({tag}): {e}"))?;
    match agent
        .head(&url)
        .set("User-Agent", &format!("shellax/{CURRENT}"))
        .call()
    {
        Ok(r) => Ok((200..400).contains(&r.status())),
        Err(ureq::Error::Status(404, _)) => Ok(false),
        Err(e) => Err(web_err(&format!("probe({tag})"), e)),
    }
}

/// 从 Atom feed 候选标签中选出最新已发布（存在安装包）的标签；跳过刚打标仍在 CI 构建中的空 Tag。
fn pick_published_tag_for(
    tags: &[String],
    current: &str,
    mut has_assets: impl FnMut(&str) -> Result<bool, String>,
) -> Result<String, String> {
    if tags.is_empty() {
        return Err("atom: no release tag in feed".to_string());
    }
    for tag in tags.iter().take(5) {
        if !is_newer(tag, current) {
            return Ok(tag.clone());
        }
        if has_assets(tag)? {
            return Ok(tag.clone());
        }
    }
    Err("atom: no published release with assets yet".to_string())
}

/// releases.atom 里第一条不含预发布后缀（-beta 等）且已产出安装包的标签。
fn latest_stable_from_atom() -> Result<String, String> {
    let body = atom_body()?;
    let tags = atom_tags(&body, true);
    pick_published_tag_for(&tags, CURRENT, release_has_sums)
}

/// 测试版：releases.atom 里最新一条已产出安装包的标签（含预发布，跳过构建中的纯 Tag），不受 API 限流。
fn latest_tag_atom() -> anyhow::Result<String> {
    let body = atom_body().map_err(|e| anyhow::anyhow!(e))?;
    let tags = atom_tags(&body, false);
    pick_published_tag_for(&tags, CURRENT, release_has_sums).map_err(|e| anyhow::anyhow!(e))
}

/// GitHub：先用网页重定向 / Atom feed 取标签，都失败再退回 API（API 还能带上更新说明）。
/// 两条路都失败时同时给出两边的原因。
pub fn check_github_web_first(channel: &str) -> anyhow::Result<Option<Manifest>> {
    let (os, arch) = (std::env::consts::OS, std::env::consts::ARCH);
    let tag = if channel == "beta" {
        latest_tag_atom()
    } else {
        latest_tag_web()
    };
    match tag {
        Ok(t) => Ok(manifest_from_tag(&t, os, arch)),
        Err(web) => check_github(channel).map_err(|api| {
            anyhow::anyhow!(
                "{}",
                crate::i18n::tf("update.both_failed", &[("web", &web), ("api", &api)])
            )
        }),
    }
}

/// Check the configured source: a custom manifest URL when given, else GitHub Releases.
pub fn check_source(custom_url: Option<&str>, channel: &str) -> anyhow::Result<Option<Manifest>> {
    match custom_url {
        Some(u) => check(&url_for(u, channel)),
        None => check_github_web_first(channel),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn version_compare() {
        assert!(is_newer("0.2.0", "0.1.9"));
        assert!(is_newer("v0.2.0", "0.1.19"));
        assert!(is_newer("v1.0.0", "0.9.12"));
        assert!(is_newer("0.1.10", "0.1.9"));
        assert!(!is_newer("0.1.0", "0.1.0"));
        assert!(!is_newer("0.1.0-beta.1", "0.1.0"));
        assert!(is_newer("0.1.0", "0.1.0-beta.2"));
        assert!(is_newer("0.1.0-beta.2", "0.1.0-beta.1"));
        let a = |n: &str| Asset {
            name: n.into(),
            browser_download_url: format!("https://x/{n}"),
        };
        let assets = vec![
            a("ShellAX-macos-aarch64.dmg"),
            a("ShellAX-portable-x64.zip"),
            a("ShellAX-Setup-x64.exe"),
        ];
        assert_eq!(
            pick_asset(&assets, "windows", "x86_64").unwrap().name,
            "ShellAX-Setup-x64.exe"
        );
        assert_eq!(
            pick_asset(&assets, "macos", "aarch64").unwrap().name,
            "ShellAX-macos-aarch64.dmg"
        );
        let versioned = vec![
            a("ShellAX-v1.3.20-macos-aarch64.dmg"),
            a("ShellAX-v1.3.20-portable-x64.zip"),
            a("ShellAX-v1.3.20-Setup-x64.exe"),
        ];
        assert_eq!(
            pick_asset(&versioned, "windows", "x86_64").unwrap().name,
            "ShellAX-v1.3.20-Setup-x64.exe"
        );
        assert_eq!(
            pick_asset(&versioned, "macos", "aarch64").unwrap().name,
            "ShellAX-v1.3.20-macos-aarch64.dmg"
        );
        assert_eq!(
            asset_name("v1.3.20", "windows", "x86_64").as_deref(),
            Some("ShellAX-v1.3.20-full-Setup-x64.exe")
        );
        assert_eq!(
            asset_name("1.3.20", "macos", "aarch64").as_deref(),
            Some("ShellAX-v1.3.20-full-macos-aarch64.dmg")
        );
        assert_eq!(
            asset_name_for_edition("v1.6.0", "windows", "x86_64", Edition::Base).as_deref(),
            Some("ShellAX-v1.6.0-base-Setup-x64.exe")
        );
        assert_eq!(
            asset_name_for_edition("1.6.0", "macos", "aarch64", Edition::Base).as_deref(),
            Some("ShellAX-v1.6.0-base-macos-aarch64.dmg")
        );
        assert_eq!(
            asset_name_for_edition("v1.6.0", "linux", "x86_64", Edition::Full).as_deref(),
            Some("ShellAX-v1.6.0-full-linux-x86_64.AppImage")
        );
        assert_eq!(
            asset_name_for_edition("v1.6.0", "linux", "x86_64", Edition::Base).as_deref(),
            Some("ShellAX-v1.6.0-base-linux-x86_64.AppImage")
        );
        assert_eq!(
            legacy_asset_name("v1.3.20", "windows", "x86_64").as_deref(),
            Some("ShellAX-v1.3.20-Setup-x64.exe")
        );
        let m = manifest_from_tag("v99.0.0", "macos", "aarch64").unwrap();
        assert_eq!(
            m.url,
            format!("https://github.com/{REPO}/releases/download/v99.0.0/ShellAX-v99.0.0-full-macos-aarch64.dmg")
        );
        let m_base =
            manifest_from_tag_for_edition("v99.0.0", "linux", "x86_64", Edition::Base).unwrap();
        assert_eq!(
            m_base.url,
            format!("https://github.com/{REPO}/releases/download/v99.0.0/ShellAX-v99.0.0-base-linux-x86_64.AppImage")
        );
        assert!(pick_asset(&assets, "linux", "x86_64").is_none());
        assert_eq!(url_for("x/{channel}", "weird"), "x/stable");
        assert_eq!(
            tag_from_url("https://github.com/daxiangme/ShellAX/releases/tag/v0.1.12").as_deref(),
            Some("v0.1.12")
        );
        assert_eq!(
            tag_from_url(r#"<link href="https://github.com/a/b/releases/tag/v1.0.0-beta.1"/>"#)
                .as_deref(),
            Some("v1.0.0-beta.1")
        );
    }

    #[test]
    fn edition_parsing_and_detection() {
        assert_eq!(Edition::default(), Edition::Full);
        assert_eq!(Edition::Full.as_str(), "full");
        assert_eq!(Edition::Base.as_str(), "base");
        assert_eq!(parse_edition_json(r#"{"edition":"full","version":"1.6.0"}"#), Some(Edition::Full));
        assert_eq!(parse_edition_json(r#"{"edition":"BASE"}"#), Some(Edition::Base));
        assert_eq!(parse_edition_json("\u{feff}{\"edition\":\"base\"}"), Some(Edition::Base));
        assert_eq!(parse_edition_json(r#""lite""#), Some(Edition::Base));
        assert_eq!(parse_edition_json("full"), Some(Edition::Full));
        assert_eq!(parse_edition_json(r#"{"edition":"unknown"}"#), None);
        assert_eq!(parse_edition_json(""), None);

        let base = std::env::temp_dir().join(format!("shellax-ed-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&base);

        // 1. Missing edition.json defaults to Full (backward compatibility)
        let win_exe = base.join("win-missing").join("shellax.exe");
        std::fs::create_dir_all(win_exe.parent().unwrap()).unwrap();
        assert_eq!(detect_edition_from_exe(&win_exe), Edition::Full);

        // 2. Sibling <exe_dir>/edition.json
        let win_base_exe = base.join("win-base").join("shellax.exe");
        std::fs::create_dir_all(win_base_exe.parent().unwrap()).unwrap();
        std::fs::write(
            win_base_exe.parent().unwrap().join("edition.json"),
            r#"{"edition":"base","version":"1.6.0"}"#,
        )
        .unwrap();
        assert_eq!(detect_edition_from_exe(&win_base_exe), Edition::Base);

        // 3. macOS .app/Contents/Resources/edition.json
        let mac_exe = base
            .join("ShellAX.app")
            .join("Contents")
            .join("MacOS")
            .join("shellax");
        let mac_res = base
            .join("ShellAX.app")
            .join("Contents")
            .join("Resources");
        std::fs::create_dir_all(mac_exe.parent().unwrap()).unwrap();
        std::fs::create_dir_all(&mac_res).unwrap();
        std::fs::write(mac_res.join("edition.json"), r#"{"edition":"base"}"#).unwrap();
        assert_eq!(detect_edition_from_exe(&mac_exe), Edition::Base);

        // 4. Linux FHS <prefix>/share/shellax/edition.json
        let linux_exe = base.join("usr").join("bin").join("shellax");
        let linux_share = base.join("usr").join("share").join("shellax");
        std::fs::create_dir_all(linux_exe.parent().unwrap()).unwrap();
        std::fs::create_dir_all(&linux_share).unwrap();
        std::fs::write(linux_share.join("edition.json"), r#"{"edition":"base"}"#).unwrap();
        assert_eq!(detect_edition_from_exe(&linux_exe), Edition::Base);

        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn pick_asset_dual_edition_and_legacy_fallback() {
        let a = |n: &str| Asset {
            name: n.into(),
            browser_download_url: format!("https://github.com/{REPO}/releases/download/v1.6.0/{n}"),
        };

        // Full release with both editions + legacy aliases + offline extension bundles
        let dual_assets = vec![
            a("SHA256SUMS.txt"),
            a("ShellAX-v1.6.0-extensions-ops-windows-x64.zip"),
            a("ShellAX-v1.6.0-extensions-ops-macos-aarch64.zip"),
            a("ShellAX-v1.6.0-extensions-ops-linux-x86_64.zip"),
            a("ShellAX-v1.6.0-Setup-x64.exe"),
            a("ShellAX-v1.6.0-portable-x64.zip"),
            a("ShellAX-v1.6.0-full-Setup-x64.exe"),
            a("ShellAX-v1.6.0-full-portable-x64.zip"),
            a("ShellAX-v1.6.0-base-Setup-x64.exe"),
            a("ShellAX-v1.6.0-base-portable-x64.zip"),
            a("ShellAX-v1.6.0-macos-aarch64.dmg"),
            a("ShellAX-v1.6.0-macos-aarch64.zip"),
            a("ShellAX-v1.6.0-full-macos-aarch64.dmg"),
            a("ShellAX-v1.6.0-full-macos-aarch64.zip"),
            a("ShellAX-v1.6.0-base-macos-aarch64.dmg"),
            a("ShellAX-v1.6.0-base-macos-aarch64.zip"),
            a("ShellAX-v1.6.0-full-linux-x86_64.tar.gz"),
            a("ShellAX-v1.6.0-full-linux-x86_64.AppImage"),
            a("ShellAX-v1.6.0-base-linux-x86_64.tar.gz"),
            a("ShellAX-v1.6.0-base-linux-x86_64.AppImage"),
        ];

        // Windows Full vs Base
        assert_eq!(
            pick_asset_for_edition(&dual_assets, "windows", "x86_64", Edition::Full)
                .unwrap()
                .name,
            "ShellAX-v1.6.0-full-Setup-x64.exe"
        );
        assert_eq!(
            pick_asset_for_edition(&dual_assets, "windows", "x86_64", Edition::Base)
                .unwrap()
                .name,
            "ShellAX-v1.6.0-base-Setup-x64.exe"
        );

        // macOS Full vs Base
        assert_eq!(
            pick_asset_for_edition(&dual_assets, "macos", "aarch64", Edition::Full)
                .unwrap()
                .name,
            "ShellAX-v1.6.0-full-macos-aarch64.dmg"
        );
        assert_eq!(
            pick_asset_for_edition(&dual_assets, "macos", "aarch64", Edition::Base)
                .unwrap()
                .name,
            "ShellAX-v1.6.0-base-macos-aarch64.dmg"
        );

        // Linux Full vs Base (prefers AppImage over tar.gz)
        assert_eq!(
            pick_asset_for_edition(&dual_assets, "linux", "x86_64", Edition::Full)
                .unwrap()
                .name,
            "ShellAX-v1.6.0-full-linux-x86_64.AppImage"
        );
        assert_eq!(
            pick_asset_for_edition(&dual_assets, "linux", "x86_64", Edition::Base)
                .unwrap()
                .name,
            "ShellAX-v1.6.0-base-linux-x86_64.AppImage"
        );

        // Linux tar.gz fallback when AppImage isn't present
        let linux_tar_only = vec![
            a("ShellAX-v1.6.0-extensions-ops-linux-x86_64.zip"),
            a("ShellAX-v1.6.0-full-linux-x86_64.tar.gz"),
            a("ShellAX-v1.6.0-base-linux-x86_64.tar.gz"),
        ];
        assert_eq!(
            pick_asset_for_edition(&linux_tar_only, "linux", "x86_64", Edition::Full)
                .unwrap()
                .name,
            "ShellAX-v1.6.0-full-linux-x86_64.tar.gz"
        );
        assert_eq!(
            pick_asset_for_edition(&linux_tar_only, "linux", "x86_64", Edition::Base)
                .unwrap()
                .name,
            "ShellAX-v1.6.0-base-linux-x86_64.tar.gz"
        );

        // Legacy release (<= v1.5.0 without -full-/-base- tags): both editions gracefully fall back
        let legacy_assets = vec![
            a("ShellAX-v1.5.0-Setup-x64.exe"),
            a("ShellAX-v1.5.0-portable-x64.zip"),
            a("ShellAX-v1.5.0-macos-aarch64.dmg"),
            a("ShellAX-v1.5.0-macos-aarch64.zip"),
        ];
        assert_eq!(
            pick_asset_for_edition(&legacy_assets, "windows", "x86_64", Edition::Full)
                .unwrap()
                .name,
            "ShellAX-v1.5.0-Setup-x64.exe"
        );
        assert_eq!(
            pick_asset_for_edition(&legacy_assets, "windows", "x86_64", Edition::Base)
                .unwrap()
                .name,
            "ShellAX-v1.5.0-Setup-x64.exe"
        );
        assert_eq!(
            pick_asset_for_edition(&legacy_assets, "macos", "aarch64", Edition::Base)
                .unwrap()
                .name,
            "ShellAX-v1.5.0-macos-aarch64.dmg"
        );

        // Extension bundle zips are never mistaken for app packages
        let ext_only = vec![
            a("ShellAX-v1.6.0-extensions-ops-windows-x64.zip"),
            a("ShellAX-v1.6.0-extensions-ops-macos-aarch64.zip"),
        ];
        assert!(pick_asset_for_edition(&ext_only, "windows", "x86_64", Edition::Full).is_none());
        assert!(pick_asset_for_edition(&ext_only, "macos", "aarch64", Edition::Full).is_none());

        // Never cross-match opposite edition when release only has -full-
        let full_only = vec![
            a("ShellAX-v1.6.0-full-Setup-x64.exe"),
            a("ShellAX-v1.6.0-full-macos-aarch64.dmg"),
        ];
        assert!(pick_asset_for_edition(&full_only, "windows", "x86_64", Edition::Base).is_none());
        assert!(pick_asset_for_edition(&full_only, "macos", "aarch64", Edition::Base).is_none());

        // from_release_for_edition picks the matching edition URL
        let rel = Release {
            tag_name: "v99.0.0".into(),
            html_url: format!("https://github.com/{REPO}/releases/tag/v99.0.0"),
            body: Some("notes".into()),
            draft: false,
            prerelease: false,
            assets: dual_assets,
        };
        let mf_base = from_release_for_edition(&rel, "windows", "x86_64", Edition::Base).unwrap();
        assert!(mf_base.url.ends_with("/ShellAX-v1.6.0-base-Setup-x64.exe"));
        let mf_full = from_release_for_edition(&rel, "macos", "aarch64", Edition::Full).unwrap();
        assert!(mf_full.url.ends_with("/ShellAX-v1.6.0-full-macos-aarch64.dmg"));
    }

    #[test]
    fn atom_skips_bare_tags_still_building_in_ci() {
        let feed = r#"
        <feed>
          <entry>
            <link href="https://github.com/daxiangme/ShellAX/releases/tag/v1.5.2"/>
            <title>v1.5.2</title>
          </entry>
          <entry>
            <link href="https://github.com/daxiangme/ShellAX/releases/tag/v1.5.2-beta.1"/>
            <title>v1.5.2-beta.1</title>
          </entry>
          <entry>
            <link href="https://github.com/daxiangme/ShellAX/releases/tag/v1.5.1"/>
            <title>ShellAX v1.5.1</title>
          </entry>
        </feed>"#;
        let beta_tags = atom_tags(feed, false);
        assert_eq!(beta_tags, vec!["v1.5.2", "v1.5.2-beta.1", "v1.5.1"]);
        let stable_tags = atom_tags(feed, true);
        assert_eq!(stable_tags, vec!["v1.5.2", "v1.5.1"]);

        // Bare tag v1.5.2 (404) is skipped in favor of published v1.5.2-beta.1 (beta) / v1.5.1 (stable)
        let picked_beta = pick_published_tag_for(&beta_tags, "1.5.0", |t| {
            Ok(t != "v1.5.2")
        })
        .unwrap();
        assert_eq!(picked_beta, "v1.5.2-beta.1");

        let picked_stable = pick_published_tag_for(&stable_tags, "1.5.0", |t| {
            Ok(t != "v1.5.2")
        })
        .unwrap();
        assert_eq!(picked_stable, "v1.5.1");

        // When already on v1.5.1 and v1.5.2 is still a bare tag, short-circuits without probing v1.5.1
        let mut probed = Vec::new();
        let picked_current = pick_published_tag_for(&stable_tags, "1.5.1", |t| {
            probed.push(t.to_string());
            Ok(false)
        })
        .unwrap();
        assert_eq!(picked_current, "v1.5.1");
        assert_eq!(probed, vec!["v1.5.2"]);

        // Network error propagates so caller can fall back to GitHub API
        let err = pick_published_tag_for(&stable_tags, "1.5.0", |_| Err("timeout".into()));
        assert!(err.is_err());
    }
}
#[cfg(test)]
mod live {
    use super::*;
    /// 联网验证网页取标签（默认忽略）：cargo test --lib update::live -- --ignored --nocapture
    #[test]
    #[ignore]
    fn web_and_atom() {
        // 可用 SHELLAX_TEST_PROXY 指定代理验证代理路径
        if let Ok(u) = std::env::var("SHELLAX_TEST_PROXY") {
            *crate::proxy::URL.lock().unwrap() = u;
        }
        if std::env::var_os("SHELLAX_TEST_BOTH").is_some() {
            eprintln!(
                "both={:?}",
                check_github_web_first("stable").map(|m| m.map(|m| m.version))
            );
        }
        let w = latest_tag_web();
        let a = latest_tag_atom();
        eprintln!("web={w:?} atom={a:?}");
        assert!(w.unwrap().starts_with('v'));
        assert!(a.unwrap().starts_with('v'));
    }
}
