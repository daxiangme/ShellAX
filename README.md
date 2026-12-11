<div align="center">

<img src="assets/brand/shellax-icon.svg" alt="ShellAX" width="112" />

# ShellAX

**原生 GPU 加速的跨平台终端、AI Agent 工作台与 P2P 远程运维套件**

基于 **Rust + GPUI** 原生渲染（非 Electron / WebView） · 轻量、低占用、本地优先

[![Release](https://img.shields.io/github/v/release/daxiangme/ShellAX?style=flat-square)](https://github.com/daxiangme/ShellAX/releases)
[![License](https://img.shields.io/github/license/daxiangme/ShellAX?style=flat-square)](LICENSE)
[![Built with Rust](https://img.shields.io/badge/Rust-GPUI-orange?style=flat-square)](https://github.com/daxiangme/ShellAX)
[![Platforms](https://img.shields.io/badge/Platform-Windows%20%7C%20macOS%20%7C%20Linux-blue?style=flat-square)](#快速安装)

[English](README.en.md) · [下载最新版](https://github.com/daxiangme/ShellAX/releases) · [快速安装](#快速安装) · [P2P 远程互联](#p2p-远程互联与自建中继) · [界面预览](#界面预览) · [更新记录](CHANGELOG.md) · [LINUX DO](https://linux.do/)

</div>

---

<p align="center">
  <img src="assets/screenshots/agent-workbench.png" alt="ShellAX Agent 工作台" width="100%" />
</p>

## 为什么选择 ShellAX？

- **原生轻量，拒绝卡顿**：纯 Rust + GPUI 硬件加速渲染，支持默认半透磨砂与 macOS 原生液态玻璃（`NSGlassEffectView`）、9 套主题与一键「纯净模式（`Ctrl+Shift+Z`）」。
- **AI Coding Agent 一等公民**：深度集成 **Claude Code**、**Codex**、**Antigravity（`agy`）** 与 **OpenCode**，统一追踪 `ctx` 上下文占用与构成拆解、订阅额度与输出速率、Git Worktree 多 Agent 并发编排，并内置 22 种 CLI Agent 状态识别。
- **P2P 跨设备远程协同**：无需公网 IP 或复杂内网穿透，通过 P2P 直连或自建加密中继，像操作本机一样无缝接管另一台电脑的终端、SFTP、主机树与远程 Agent（实时同步 `ctx` 上下文与构成明细）。
- **全栈运维一个窗口搞定**：SSH 会话复用与拖入直传、双栏 SFTP、12 种数据库（含达梦）与数据库 MCP、Redis、Docker、Homebrew（macOS）、端口转发、以及 50 个 Wasm 沙箱效率工具。
- **凭据不出本机，安全可控**：密钥口令与 API Key 存入系统钥匙串（或加密文件），外发 AI 上下文自动脱敏；内置三级权限引擎、SHA-256 哈希链审计日志与组织托管策略。

| 典型场景 | ShellAX 带来的体验 |
| --- | --- |
| **多 AI Agent 并发开发** | 左侧按项目聚合 Claude Code / Codex / Antigravity / OpenCode 会话，Git Worktree 一键隔离并发，实时看 `ctx` 构成与 5h/周额度 |
| **跨电脑 / 远程继续写代码** | 左上角一键切入远程 P2P 设备，直接复用原生主机树与 Agent 工作台，远程 OpenCode / Claude 同样可见实时上下文与历史恢复 |
| **日常全栈运维与研发** | 一个原生窗口替代终端 + SFTP + 数据库客户端 + Redis + Docker + 工具箱，告别多软件来回切换 |

---

## 快速安装

> 提供 **Windows x64** 与 **macOS（Apple Silicon）** 开箱安装包；**Linux**（支持 X11 / Wayland 与系统托盘）可通过 `cargo build --release` 从源码构建。应用内支持通过 GitHub Releases 自动检查与校验更新。

- **Windows**：前往 [Releases](https://github.com/daxiangme/ShellAX/releases) 下载 `ShellAX-v<版本>-Setup-x64.exe`（安装包）或 `ShellAX-v<版本>-portable-x64.zip`（便携版）。
- **macOS (Apple Silicon)**：前往 [Releases](https://github.com/daxiangme/ShellAX/releases) 下载 `ShellAX-v<版本>-macos-aarch64.dmg`（或 `.zip`），拖入「应用程序」即可。
- **Linux**：使用 Rust stable 执行 `cargo build --release`。

<details>
<summary>首次打开遇到系统未签名拦截提示？（Windows SmartScreen / macOS 隔离属性）</summary>

- **Windows**：安装包暂未做代码签名，若 SmartScreen 提示“已保护你的电脑”，点击 **「更多信息 → 仍要运行」**。
- **macOS**：应用为 ad-hoc 签名、未经 Apple 公证，首次打开若提示“无法验证开发者”，可任选以下一种方式放行：
  1. 在「应用程序」中右键 ShellAX → **「打开」**；
  2. 前往 **「系统设置 → 隐私与安全性」** 点击 **「仍要打开」**；
  3. 或在终端执行：
     ```bash
     xattr -dr com.apple.quarantine /Applications/ShellAX.app
     ```

</details>

---

## 核心能力

### AI Agent 工作台

- **4 款主流 Agent 深度集成**：原生只读扫描 **Claude Code**、**Codex**、**Antigravity（`agy`）** 与 **OpenCode**（WAL 兼容 SQLite 解析）会话记录；按项目目录吸顶分组，支持状态筛选、关键字搜索、单条/批量归档与永久删除、以及一键恢复历史对话。
- **精确上下文进度与构成明细（`ctx`）**：底部状态栏与会话列表统一以水平微进度条实时展示上下文占用，准确识别 `/clear` 与 `/compact` 边界；点击 `ctx` 弹出「上下文构成（Context Usage）」彩色分段条，按系统提示词、工具定义、规则与记忆、技能列表、MCP、子 Agent、对话与工具 I/O 拆解占比。
- **OpenCode 多会话与标题适配**：自动清洗 OpenCode OSC 标题前缀，归并子 Agent 会话（防止列表刷屏与误绑，同时计入 Subagents 构成），支持在同一窗格内通过 `/new`、`/sessions` 等新建或来回切换多个 session 时自动同步标题与 `ctx`。
- **订阅额度、速率与推理强度**：自动区分订阅模式与 API Key 模式，展示分组 5h / 周剩余额度与重置倒计时、本地 5h / 24h Token 汇总、模型输出速率（`tok/s`），并支持在弹窗中查看和切换推理强度（Effort）。
- **Git Worktree 并发编排 & 22 种状态识别**：一键基于独立 Git worktree 启动单个或多个 Agent 并发任务，结束前检查未提交变更与 diff 后安全清理；内置 `agents/` 下 **22 种 CLI Agent 状态识别清单**（Claude、Codex、Antigravity、OpenCode、Gemini、Cursor、Grok、Cline、Devin、Kimi、Qwen 等），实时区分空闲 / 工作中 / 等待审批并推送桌面通知。

---

### P2P 远程互联与自建中继

通过去中心化 P2P 互联（直连优先、自动回落加密中继）将你的多台电脑连为一体：

- **原生一致的远程体验**：左上角设备切换器一键进入远程电脑，支持 `context_peer` 上下文隔离；远程态复用原生主机树、延迟按精确视口挂载的持久 PTY（断线重连自动防重回放），以及完整的远程 Agent 工作台。
- **远程 Agent 实时上下文同步**：两端均运行桌面版 ShellAX 时，远程 OpenCode / Claude Code / Codex / Antigravity 同样支持实时 `ctx` 进度条、点击查看远端「上下文构成明细」、标题同步与历史会话恢复；亦支持在无桌面 Linux 服务器部署轻量守护进程 `shellax-daemon`。
- **安全与代理兼容**：支持 `shellax://` 一键导入连接串、TLS SPKI 证书指纹固定、TOFU 设备信任与密码鉴权，并支持直连 / 系统代理 / 手动 HTTP·SOCKS5 代理（自动过滤 Clash Fake-IP 与虚拟网卡）。

#### 自建中继服务端（Docker）

`shellax-server` 位于 [server/](server/)，多架构镜像（`linux/amd64` / `linux/arm64`）发布于 `ghcr.io/daxiangme/shellax-server:latest`。无需自行配置 Nginx 或 SSL 证书。

<details open>
<summary><strong>发给 AI 一键部署（复制下方提示词给 OpenCode / Claude Code / Codex / Gemini CLI 等）</strong></summary>

```text
请帮我在这台 Linux 服务器上使用 Docker 部署 ShellAX 自建中继服务端（ghcr.io/daxiangme/shellax-server:latest），按以下步骤执行：
1. 检查是否已安装并运行 Docker，若未安装请先安装并启动 Docker 服务。
2. 自动获取当前服务器公网 IPv4（如 curl -4s ifconfig.me）；如果我已提供域名则优先使用域名，记为 PUBLIC_HOST。
3. 检查 443/tcp 和 3478/udp 是否被占用：
   - 若 443/tcp 空闲，映射 -p 443:8443/tcp；
   - 若 443/tcp 已被其他服务占用，不要停止现有服务，改用空闲端口（如 8443），映射 -p <端口>:8443/tcp 并增加环境变量 -e SHELLAX_PUBLIC_TCP_PORT=<端口>。
4. 按系统防火墙类型（ufw / firewalld）放行上述 TCP 端口与 3478/udp（不要影响其他规则），并提醒我在云厂商安全组同步放行。
5. 运行容器（镜像内置 non-root 运行、自动生成密钥与自签 TLS 证书及 SPKI 指纹固定，无需额外配置 SSL 或 Nginx）：
   docker run -d --name shellax-server --restart unless-stopped \
     -p <TCP端口>:8443/tcp -p 3478:3478/udp -v shellax-data:/data \
     -e SHELLAX_PUBLIC_HOST=<PUBLIC_HOST> \
     [-e SHELLAX_PUBLIC_TCP_PORT=<非443时的TCP端口>] \
     ghcr.io/daxiangme/shellax-server:latest
6. 等待容器启动后执行 docker logs shellax-server，将输出的完整 shellax://v1/... 连接串直接发给我，让我粘贴到 ShellAX「远程」页完成连接。
```

</details>

<details>
<summary>手动 Docker 部署或从源码构建</summary>

```bash
docker run -d --name shellax-server --restart unless-stopped \
  -p 443:8443/tcp -p 3478:3478/udp -v shellax-data:/data \
  -e SHELLAX_PUBLIC_HOST=<YOUR_VPS_IP> \
  ghcr.io/daxiangme/shellax-server:latest

docker logs shellax-server   # 复制控制台输出的 shellax:// 配置串到客户端
```

也可使用 [server/docker-compose.yml](server/docker-compose.yml)，或进入 `server/` 目录从源码构建：`cd server && docker build -t shellax-server .`。

</details>

---

### 终端、SSH 与双栏 SFTP

- **现代终端体验**：多标签与拖边分屏、正则搜索、矩形选择、URL 识别、OSC 52、Sixel / Kitty 图形协议、asciicast v2 脱敏录制回放、生产主机确认的广播输入、布局快照与重启恢复、以及宽字符 / CJK 精确对齐。
- **目录上下文命令推荐**：按当前目录历史优先 + 当前目录脚本补位，屏蔽跨目录相对脚本噪音；`Tab` 留给 Shell 原生补全，`→` 接受行内灰字建议，光标下方提供可筛选历史下拉，敏感命令自动过滤。
- **开箱即用的提示符主题**：纯只读检测 Starship / Oh My Posh / Oh My Zsh / Powerlevel10k；未配置时内置 **Pure / Capsule / DevOps / Classic** 4 套零依赖 ANSI 16 色提示符（不改写本地配置文件，自动读取 `.git/HEAD` 分支）。
- **SSH 与主机管理**：支持公钥 / 密码 / ssh-agent / 2FA、ProxyJump、HTTP/SOCKS5 代理、连接复用、断线重连与远端 `tmux` 持久会话；支持从 `~/.ssh/config` 导入、嵌套分组、生产主机标记、底部实时路径/CPU/内存/磁盘/负载/延迟条，以及**直接拖入本地文件上传到远程 `cwd`**。
- **双栏 SFTP**：支持本机 ↔ 远端及远端 ↔ 远端互传、拖放至具体子文件夹、冲突处理策略（覆盖 / 跳过 / 保留副本）、队列断点续传、带冲突检测的内置文本编辑与双向目录同步。

---

### 全栈运维套件与内置工具

| 模块 | 核心能力 |
| --- | --- |
| **数据库（12 种）& DB MCP** | 支持 **MySQL、MariaDB、StarRocks、OceanBase、PostgreSQL、openGauss、Kingbase、达梦、SQLite、SQL Server、ClickHouse、MongoDB**（DuckDB 为可选编译特性）。具备服务端分页筛选、暂存编辑、多选/条件删除模式（`SELECT COUNT(*)` 预校验）、结构/DDL 与字段名快捷复制、光标锚定 SQL 智能补全、SQL 转储与执行、CSV/JSON/SQL 导入导出；内置本机 **数据库 MCP**（MySQL / 达梦，按库表细粒度授权与审计，一键复制到 Claude Code / Cursor / Codex）。 |
| **Redis** | 支持单机 / 哨兵 / 集群、ACL、TLS 与 SSH 隧道；基于 `SCAN` 的键树、`dbN` 快捷切换、按类型查看编辑、TTL 预设、慢日志与高危命令提示控制台。 |
| **Docker** | 支持本机与 SSH 远端引擎；容器按 Compose 项目分组，支持启停/重启/日志（语义着色）/ `exec`、Compose 操作及镜像/卷/网络管理。 |
| **端口转发** | 按 SSH 主机分组的一级模块，支持 `-L` / `-R` / `-D` 转发、常用预设、随连接自动启动与实时流量/连接数监控。 |
| **Homebrew（macOS）** | 顶置可更新条目与本地服务状态，支持 Formulae / Casks 筛选、搜索安装与批量/单项升级。 |
| **内置工具箱（50 个）** | 覆盖 10 大分类（正则、时间戳仪表盘、Cron 拆解、色彩对比、加解密、延迟测试、WebSocket、图片/条码、PDF 等）；重型工具以 Wasm 沙箱扩展包按需加载（源码见 [extensions/](extensions/)）。 |
| **右侧 6 张效率卡片** | **主机工具**（系统监控/进程/systemd/容器）、**内置 AI 助手**（自带 Key，支持 `# 需求` 与一键解释失败）、**常用命令**（支持 `{{变量}}`）、**历史命令**、**目录浏览器**（一键前往与拖入上传）、**数据库 MCP**。 |

---

## 界面预览

<img src="assets/screenshots/terminal.png" alt="主机与 SSH 终端" width="100%" />

**主机管理与 SSH 终端**：左侧多级主机树，中间终端与底部实时系统状态栏（支持拖入上传），右侧「主机工具」实时监控与进程管理。

<img src="assets/screenshots/database.png" alt="数据库与数据库 MCP" width="100%" />

**数据库与数据库 MCP**：左侧对象树，中间数据网格浏览/筛选/编辑，右侧「数据库 MCP」库表级权限管理。

<img src="assets/screenshots/sftp.png" alt="SFTP 双栏文件管理" width="100%" />

**双栏 SFTP**：左右任意选择本机或远端主机，支持拖拽上传至子文件夹与底部断点续传队列。

<details>
<summary>展开更多截图（内置工具箱、macOS Homebrew、终端提示符设置）</summary>

<br />

<img src="assets/screenshots/toolbox.png" alt="内置工具箱" width="100%" />

**内置工具箱**：50 个内置效率工具按 10 类筛选，提供专属工作台与一键复制。

<img src="assets/screenshots/homebrew.png" alt="Homebrew" width="100%" />

**Homebrew（仅 macOS）**：顶置可更新条目与本地服务状态，支持批量或单项升级。

<img src="assets/screenshots/settings-terminal.png" alt="终端提示符设置" width="100%" />

**设置（18 项分类）**：内置 4 套零依赖本地终端提示符样式，支持实时预览与 9 套主题切换。

</details>

---

## 安全、隐私与管控

- **本地凭据隔离**：SSH 密钥口令、主机密码与 AI API Key 存入操作系统钥匙串（不可用时退回加密文件），绝不写入明文配置文件。
- **外发上下文脱敏**：内置 AI 与 `shellax-cli` 外发终端内容前自动脱敏密钥与令牌；支持按主机名模式禁止外发输出，首次发送明确提示。
- **三级权限引擎与审计**：询问 / 只读计划 / 自动三种模式（`Ctrl+Shift+M` 切换），生产主机写操作与危险命令强制二次确认；所有敏感操作写入带 SHA-256 哈希链的追加式 JSONL 审计日志（`Ctrl+Shift+L` 查看）。
- **组织托管策略**：支持只读最高优先级的 `/etc/shellax/managed-policy.yaml`，统一强制拒绝规则、权限模式上限与审计保留期限。

---

## CLI 与开发构建

### 源码构建
使用 Rust stable 工具链：
```bash
cargo build --release
cargo build --profile dist        # 发布构建：LTO + strip
```

<details>
<summary>展开：<code>shellax-cli</code> 子命令、配置目录、环境变量与本地测试说明</summary>

#### 程序与 `shellax-cli`
- **GUI**：`shellax`（Windows 为 `shellax.exe`）
- **无头远程守护进程**：`shellax-daemon`（用于无图形界面的 Linux 服务器接入 P2P 远程互联）
- **CLI（`shellax-cli`）**：
  - `status` / `check` / `serve`：本地策略服务状态、单条命令权限判定（0 允许 / 1 询问 / 2 拒绝）与无界面启动
  - `hook` / `install` / `agy-telemetry`：外部 Agent 命令钩子、安装卸载与状态采集
  - `hosts` / `exec` / `upload` / `download`：在已保存主机上代理执行命令与传输文件（凭据留在 ShellAX 内）
  - `pane` / `agent` / `skill`：跨窗格检查/分屏/读写、子 Agent 编排与内置 `SKILL.md` 技能输出
  - `play` / `daemon`：asciicast 录制回放、本地 Shell 后台保活（Linux / macOS）

#### 目录与环境变量
- 配置目录：`~/.config/shellax/config.toml`（Windows：`%APPDATA%\ShellAX`）
- 数据目录：`~/.local/share/shellax`（Windows：`%LOCALAPPDATA%\shellax`）
- 环境变量：`SHELLAX_CONFIG`（自定义配置路径）、`SHELLAX_NO_ANIM=1`（关闭动画）、`SHELLAX_SERVER_DECORATIONS=1`（使用系统标题栏）、`SHELLAX_UPDATE_URL`（自定义更新清单）

#### Wasm 扩展包
源码位于独立工作区 [extensions/](extensions/)，运行时下载到 `<配置目录>/ext/<id>/` 并在无导入、限指令与内存的 Wasm 沙箱中执行：

| 扩展包 | 包含工具 |
| --- | --- |
| `lang-zh` | 汉字转拼音、简繁转换 |
| `worldtime` | 世界时钟、时区换算 |
| `image` | 二维码生成 / 识别、条形码、图片压缩、图片水印 |
| `pdf` | PDF 合并、拆分、旋转、删页、重排、水印、页码、图片转 PDF、提取文本、清理元数据 |
| `pdf-render` | PDF 转图片 |

#### 打包与本地测试
- Windows 安装包：`tools/package_win.ps1`（本机）或 `tools/package_win.sh`（交叉编译）
- 回环测试：
  ```bash
  testenv/setup.sh                              # 生成本地测试用一次性密钥
  /usr/sbin/sshd -f $PWD/testenv/sshd_config    # 回环测试 sshd（127.0.0.1:2222）
  source testenv/test.env
  cargo test --release
  ```

</details>

---

## 社区与致谢

- 感谢 [LINUX DO](https://linux.do/) 社区的技术交流与反馈支持
- 欢迎通过 [GitHub Issues](https://github.com/daxiangme/ShellAX/issues) 提交 Bug 反馈或功能建议；如果这个项目对你有帮助，欢迎点一个 Star 支持

## 许可证

ShellAX 以 **AGPL-3.0** 协议开源，详见 [LICENSE](LICENSE)。第三方组件许可见 [THIRD_PARTY_NOTICES.md](THIRD_PARTY_NOTICES.md) 与 [licenses/](licenses/)。
