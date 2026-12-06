#!/usr/bin/env python3
"""Extract one version section from CHANGELOG.md or render full bilingual GitHub Release notes.

Usage:
  release_notes.py <version-or-tag> <output>
  release_notes.py --release-page <version-or-tag> <output>

The CHANGELOG heading must be exactly `## 1.3.6` (optional square brackets).
Issue numbers stay as written, for example `#12`.
"""
import pathlib
import sys

REPO = "daxiangme/ShellAX"


def normalize_tag(version_or_tag: str) -> str:
    v = version_or_tag.strip()
    return v if v.startswith("v") else f"v{v}"


def section(text: str, version: str) -> str:
    version = version[1:] if version.startswith("v") else version
    lines = text.splitlines()
    start = None
    for i, line in enumerate(lines):
        if not line.startswith("## "):
            continue
        heading = line[3:].strip().strip("[]")
        if heading == version:
            start = i + 1
            break
    if start is None:
        raise SystemExit(f"CHANGELOG.md has no section '## {version}'")
    body = []
    for line in lines[start:]:
        if line.startswith("## "):
            break
        body.append(line)
    notes = "\n".join(body).strip()
    if not notes:
        raise SystemExit(f"CHANGELOG.md section '## {version}' is empty")
    return notes + "\n"


def dl(tag: str, filename: str) -> str:
    return f"[`{filename}`](https://github.com/{REPO}/releases/download/{tag}/{filename})"


def demote_h3(md: str) -> str:
    return "\n".join(
        f"#{line}" if line.startswith("### ") else line for line in md.splitlines()
    )


def split_bilingual(changelog_md: str) -> tuple[str, str | None]:
    marker = "\n### English\n"
    text = "\n" + changelog_md.strip() + "\n"
    if marker in text:
        zh, en = text.split(marker, 1)
        return demote_h3(zh.strip()), demote_h3(en.strip())
    return demote_h3(changelog_md.strip()), None


def render_release_page(tag: str, changelog_md: str) -> str:
    tag = normalize_tag(tag)
    zh_notes, en_notes = split_bilingual(changelog_md)
    en_changelog_block = (
        f"### 4. What's Changed\n\n{en_notes}"
        if en_notes
        else "### 4. What's Changed\n\nSee the changelog in [简体中文 — 本次更新内容](#4-本次更新内容) above."
    )
    win_full_setup = dl(tag, f"ShellAX-{tag}-full-Setup-x64.exe")
    win_full_port = dl(tag, f"ShellAX-{tag}-full-portable-x64.zip")
    mac_full_dmg = dl(tag, f"ShellAX-{tag}-full-macos-aarch64.dmg")
    mac_full_zip = dl(tag, f"ShellAX-{tag}-full-macos-aarch64.zip")
    lin_full_app = dl(tag, f"ShellAX-{tag}-full-linux-x86_64.AppImage")
    lin_full_tar = dl(tag, f"ShellAX-{tag}-full-linux-x86_64.tar.gz")

    win_base_setup = dl(tag, f"ShellAX-{tag}-base-Setup-x64.exe")
    win_base_port = dl(tag, f"ShellAX-{tag}-base-portable-x64.zip")
    mac_base_dmg = dl(tag, f"ShellAX-{tag}-base-macos-aarch64.dmg")
    mac_base_zip = dl(tag, f"ShellAX-{tag}-base-macos-aarch64.zip")
    lin_base_app = dl(tag, f"ShellAX-{tag}-base-linux-x86_64.AppImage")
    lin_base_tar = dl(tag, f"ShellAX-{tag}-base-linux-x86_64.tar.gz")

    ext_win = dl(tag, f"ShellAX-{tag}-extensions-ops-x86_64-pc-windows-msvc.zip")
    ext_mac = dl(tag, f"ShellAX-{tag}-extensions-ops-aarch64-apple-darwin.zip")
    ext_lin = dl(tag, f"ShellAX-{tag}-extensions-ops-x86_64-unknown-linux-gnu.zip")
    sums = dl(tag, "SHA256SUMS.txt")

    return f"""[简体中文](#简体中文) | [English](#english)

---

## 简体中文

### 1. 版本选择指南（怎么选安装包？）

| 版本形态 | 适合人群 | 包含内容 |
| :--- | :--- | :--- |
| **完整版 Full（默认推荐）** | 绝大多数用户、内网/离线环境、需要开箱即用全部功能 | 核心程序 + 全部官方内置扩展（`win-ops` Windows Server 运维套件、`lang-zh`、`worldtime`、`image`、`pdf` / `pdf-render`），完全离线可用 |
| **基础版 Base（轻量核心）** | 仅需终端 / SSH / SFTP / 数据库 / Redis / Docker / Agent，追求更小体积 | 仅核心程序，不含内置扩展；后续可在应用内「设置 → 扩展」按需在线安装或导入离线扩展包 |
| **离线扩展包（插件包）** | 已安装 **基础版 Base** 或处于内网环境，需要单独补充 Windows 运维插件的用户 | 含原生 Sidecar 扩展 `win-ops`（RDP 远程桌面、WinRM/NTLMv2、PowerShell 指标、事件日志、计划任务、IIS 运维） |

---

### 2. 下载列表（{tag}）

#### 完整版 Full（推荐 · 开箱即用）

| 平台 | 推荐安装包 | 免安装 / 压缩包 | 说明 |
| :--- | :--- | :--- | :--- |
| **Windows x64** | {win_full_setup} | {win_full_port} | `Setup` 为标准向导安装（支持组件选择与自动更新）；`portable` 解压即用 |
| **macOS (Apple Silicon)** | {mac_full_dmg} | {mac_full_zip} | `dmg` 打开后拖入「应用程序」；`zip` 适合命令行解压或应用内自动替换 |
| **Linux x86_64** | {lin_full_app} | {lin_full_tar} | `AppImage` 赋予执行权限直接运行；`tar.gz` 适合手动部署 |

#### 基础版 Base（轻量核心 · 按需装扩展）

| 平台 | 推荐安装包 | 免安装 / 压缩包 |
| :--- | :--- | :--- |
| **Windows x64** | {win_base_setup} | {win_base_port} |
| **macOS (Apple Silicon)** | {mac_base_dmg} | {mac_base_zip} |
| **Linux x86_64** | {lin_base_app} | {lin_base_tar} |

#### 离线运维扩展包（插件安装包）

> **安装方式**：下载对应系统的 zip 后，无需解压，打开 ShellAX 进入 **「设置 → 扩展 → 离线导入」** 选择该压缩包即可安装生效。（完整版 Full 已内置，无需重复下载。）

| 平台 | 离线运维扩展包（含 `win-ops`） |
| :--- | :--- |
| **Windows x64** | {ext_win} |
| **macOS (Apple Silicon)** | {ext_mac} |
| **Linux x86_64** | {ext_lin} |

> **校验与兼容说明**：所有文件哈希见 {sums}。下方 Assets 列表中不带 `-full-`/`-base-` 的文件名（如 `ShellAX-{tag}-macos-aarch64.dmg`、`ShellAX-Setup-x64.exe` 等）为旧版本应用内自动更新的兼容别名，内容与对应平台的 **完整版 Full** 完全一致，手动下载直接点击上方表格链接即可。

---

### 3. 安装与安全授权说明（必看）

> [!IMPORTANT]
> **macOS 首次打开授权说明（解决“无法验证开发者”或“已损坏，无法打开”）**
>
> 本应用目前仅做 ad-hoc 签名、尚未向 Apple 公证（Notarization），下载后系统会附加隔离属性（Quarantine）。安装步骤：
> 1. 双击 `.dmg`，将 **ShellAX.app** 拖入 **Applications（应用程序）** 文件夹。
> 2. **方法一（终端一键授权，推荐，兼容 macOS Sequoia / Sonoma）**：打开系统「终端」，执行：
>    ```bash
>    xattr -dr com.apple.quarantine /Applications/ShellAX.app
>    ```
>    执行完毕后即可正常双击打开。
> 3. **方法二（图形界面放行）**：
>    - 双击尝试打开 ShellAX（若弹窗提示无法验证，点「完成 / 好」关闭弹窗）；
>    - 打开 **「系统设置 → 隐私与安全性」**，滚动到页面下方安全性区域，找到关于 **ShellAX** 的提示，点击 **「仍要打开」** 并输入本机密码确认（部分旧版 macOS 也可在「应用程序」中右键 ShellAX →「打开」）。

- **Windows SmartScreen 提示**：安装包未做商业代码签名，若 Windows 弹出「Windows 已保护你的电脑」，点击 **「更多信息」→「仍要运行」** 即可。
- **Linux AppImage**：首次运行前执行 `chmod +x ShellAX-{tag}-full-linux-x86_64.AppImage`，随后直接运行即可。

---

### 4. 本次更新内容

{zh_notes}

---

## English

### 1. Which Package Should I Download?

| Edition | Best For | Included |
| :--- | :--- | :--- |
| **Full (Recommended)** | Most users, air-gapped / offline setups, out-of-the-box experience | Core app + all official built-in extensions (`win-ops` Windows Server Ops suite, `lang-zh`, `worldtime`, `image`, `pdf` / `pdf-render`), fully usable offline |
| **Base (Lightweight)** | Users who only need Terminal / SSH / SFTP / DB / Redis / Docker / Agents and want a smaller binary | Core app only; install extensions on demand via **Settings → Extensions** (online or offline import) |
| **Offline Extension Pack** | **Base** edition users or offline environments needing Windows Server Ops plugins | Native sidecar `win-ops` (built-in RDP, WinRM/NTLMv2, PowerShell metrics, Event Log, Scheduled Tasks, IIS management) |

---

### 2. Downloads ({tag})

#### Full Edition (Recommended · Batteries Included)

| Platform | Recommended Installer | Portable / Archive | Notes |
| :--- | :--- | :--- | :--- |
| **Windows x64** | {win_full_setup} | {win_full_port} | `Setup` installs with component selection & auto-updates; `portable` runs from any folder |
| **macOS (Apple Silicon)** | {mac_full_dmg} | {mac_full_zip} | Drag `ShellAX.app` from `.dmg` into `Applications`; `.zip` is also used by in-app updates |
| **Linux x86_64** | {lin_full_app} | {lin_full_tar} | `AppImage` is self-contained; `tar.gz` for manual deployment |

#### Base Edition (Core Only · Install Extensions on Demand)

| Platform | Recommended Installer | Portable / Archive |
| :--- | :--- | :--- |
| **Windows x64** | {win_base_setup} | {win_base_port} |
| **macOS (Apple Silicon)** | {mac_base_dmg} | {mac_base_zip} |
| **Linux x86_64** | {lin_base_app} | {lin_base_tar} |

#### Offline Extension Packs (Plugins)

> **How to install**: Download the zip for your OS (do **not** unzip), then open ShellAX → **Settings → Extensions → Import Offline Pack** and select the zip file. *(Already bundled in the Full edition.)*

| Platform | Offline Ops Extension Pack (`win-ops`) |
| :--- | :--- |
| **Windows x64** | {ext_win} |
| **macOS (Apple Silicon)** | {ext_mac} |
| **Linux x86_64** | {ext_lin} |

> **Checksums & Legacy Filenames**: Verify downloads against {sums}. Un-suffixed assets in the list below (e.g., `ShellAX-{tag}-macos-aarch64.dmg`, `ShellAX-Setup-x64.exe`) are compatibility aliases pointing to the **Full** edition for older in-app updaters — manual downloads can use the links in the tables above directly.

---

### 3. Installation & Security Authorization Notes

> [!IMPORTANT]
> **macOS Gatekeeper Authorization (Fixing “Apple could not verify…” or “ShellAX is damaged and can’t be opened”)**
>
> Builds are currently ad-hoc signed without Apple notarization, so macOS attaches a quarantine attribute to downloaded archives.
> 1. Open the `.dmg` and drag **ShellAX.app** into **Applications**.
> 2. **Option A — One-line Terminal command (Recommended, works on macOS Sequoia / Sonoma)**:
>    ```bash
>    xattr -dr com.apple.quarantine /Applications/ShellAX.app
>    ```
>    Then open **ShellAX** normally from Applications or Spotlight.
> 3. **Option B — System Settings GUI**:
>    - Try opening ShellAX once (dismiss the warning dialog);
>    - Open **System Settings → Privacy & Security**, scroll down to the Security section, click **Open Anyway** next to the ShellAX notice, and confirm with your password (on older macOS versions you can also right-click `ShellAX.app` in Applications → **Open**).

- **Windows SmartScreen**: Windows binaries are unsigned. If SmartScreen shows *"Windows protected your PC"*, click **More info → Run anyway**.
- **Linux AppImage**: Run `chmod +x ShellAX-{tag}-full-linux-x86_64.AppImage` before launching.
- **Verify SHA-256**: Compare against {sums} (`shasum -a 256 -c SHA256SUMS.txt` on macOS / `sha256sum -c SHA256SUMS.txt` on Linux).

---

{en_changelog_block}
"""


def main() -> None:
    args = sys.argv[1:]
    release_page = False
    if args and args[0] == "--release-page":
        release_page = True
        args = args[1:]
    if len(args) != 2:
        raise SystemExit("usage: release_notes.py [--release-page] <version-or-tag> <output>")
    tag_or_ver, out_path = args
    changelog_md = section(pathlib.Path("CHANGELOG.md").read_text(encoding="utf-8"), tag_or_ver)
    content = render_release_page(tag_or_ver, changelog_md) if release_page else changelog_md
    pathlib.Path(out_path).write_text(content, encoding="utf-8")


if __name__ == "__main__":
    main()

