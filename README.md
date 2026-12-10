<p align="center">
  <img src="assets/brand/shellax-icon.svg" alt="ShellAX" width="128" />
</p>

# ShellAX

[English](README.en.md) · [下载最新版](https://github.com/daxiangme/ShellAX/releases) · [功能截图](#界面) · [构建](#构建) · [更新记录](CHANGELOG.md) · [LINUX DO](https://linux.do/)

[![Release](https://img.shields.io/github/v/release/daxiangme/ShellAX?style=flat-square)](https://github.com/daxiangme/ShellAX/releases)
[![License](https://img.shields.io/github/license/daxiangme/ShellAX?style=flat-square)](LICENSE)
[![Built with Rust](https://img.shields.io/badge/Rust-GPUI-orange?style=flat-square)](https://github.com/daxiangme/ShellAX)
[![Platforms](https://img.shields.io/badge/Platform-Windows%20%7C%20macOS%20%7C%20Linux-blue?style=flat-square)](#安装)

**ShellAX** 是基于 **Rust + GPUI** 原生 GPU 渲染的跨平台终端与基础设施工作台（非 Electron / WebView）。在一个原生窗口里集成 **终端 / SSH**、**Agent 工作台**、**SFTP**、**12 种数据库（含达梦）与 DB MCP**、**Redis**、**Docker**、**Homebrew（macOS）**、**端口转发** 与 **50 个内置效率工具**。

### 核心亮点
- **原生轻量**：Rust + GPUI 硬件加速渲染，默认半透磨砂与 macOS 液态玻璃质感，支持一键「纯净模式（`Ctrl+Shift+Z`）」与侧栏/底栏按需隐藏。
- **AI Agent 工作台**：原生扫描 Claude Code / Codex / Antigravity 会话，实时追踪 `ctx` 上下文构成、5h/周订阅额度与输出速率，支持 Git Worktree 并发编排与权限审计。
- **全栈运维一体**：SSH 会话复用与拖入直传、双栏 SFTP、主流及国产数据库（含数据库 MCP 精细授权）、Redis、Docker、端口转发与 50 个 Wasm 沙箱效率工具。
- **目录上下文命令推荐**：按当前目录历史优先 + 当前目录脚本补位，屏蔽跨目录相对脚本噪音，`Tab` 留给 Shell 原生补全，`→` 采纳行内建议。
- **凭据不出本机**：密钥口令与 API Key 存入系统钥匙串（或加密文件），不写入明文配置，外发 AI 上下文自动脱敏。

> **支持平台**：提供 **Windows x64** 与 **macOS（Apple Silicon）** 开箱安装包；**Linux**（支持 X11 / Wayland 与系统托盘）可通过 `cargo build --release` 从源码构建。各版本详细变更见 [更新记录](CHANGELOG.md)。

## 界面

<img src="assets/screenshots/agent-workbench.png" alt="Agent 工作台" width="100%" />

**Agent 工作台**：按项目目录分组的历史与运行中会话、上下文水平微进度条（`ctx`）、以及底部栏的「订阅额度与用量」卡片、模型速率与 Git 分支信息。

<img src="assets/screenshots/terminal.png" alt="主机与 SSH 终端" width="100%" />

**主机管理与 SSH 终端**：左侧主机树与连接分组，中间 SSH 会话与底部实时路径/CPU/内存/磁盘/负载/延迟栏（支持直接拖入本地文件上传），右侧展开「主机工具」实时监控与进程管理。

<img src="assets/screenshots/database.png" alt="数据库与数据库 MCP" width="100%" />

**数据库与数据库 MCP**：左侧库表/视图/函数/查询结构树，中间数据网格浏览与分页筛选，右侧展开「数据库 MCP」卡片进行库/表级权限授权。

<img src="assets/screenshots/sftp.png" alt="SFTP 双栏文件管理" width="100%" />

**SFTP 文件管理**：双栏并排（本机 ↔ 远端或远端 ↔ 远端），支持从系统文件管理器或对侧面板拖拽上传至具体子文件夹，底部提供传输队列与断点续传。

<img src="assets/screenshots/toolbox.png" alt="内置工具箱" width="100%" />

**内置工具箱**：50 个内置工具按 10 类筛选，提供专属工作台（如颜色转换、Crontab 拆解、延迟测试、JSON 转 TS 等）与一键复制输出。

<details>
<summary>更多界面截图（macOS Homebrew 与终端提示符设置）</summary>

<img src="assets/screenshots/homebrew.png" alt="Homebrew" width="100%" />

**Homebrew（仅 macOS）**：顶置可更新条目与本地服务状态，支持全部 / 配方 / 应用筛选与批量/单项升级。

<img src="assets/screenshots/settings-terminal.png" alt="终端提示符设置" width="100%" />

**设置（18 项分类）**：内置 4 套零依赖本地终端提示符样式（Pure 极简、Capsule 胶囊、DevOps 工程、Classic 经典），未配置 Starship / Oh My Posh 时开箱可用。

</details>

## 功能概览

### 左侧模块
左侧功能条按模块切换，每个模块维护独立的标签页与最近激活标签；再次点击当前模块图标可收起其工具窗口。

| 模块 | 内容 |
|---|---|
| **主机 / 终端** | 主机树与终端：本地 shell、SSH 会话。底部路径栏和 CPU、内存、磁盘、负载、延迟只在这个模块显示 |
| **Agent 工作台** | 本地编码 Agent 会话扫描与恢复、Git Worktree 并发任务、上下文构成与订阅额度监控 |
| **SFTP** | 双栏文件管理，两侧各自选择“本机”或任一已保存主机 |
| **数据库** | 连接管理、表浏览与 SQL 编辑器，另有文档型数据库浏览 |
| **Redis** | 键树、按类型查看与编辑、控制台 |
| **Docker** | 本机或经 SSH 访问的容器引擎 |
| **Homebrew** | 仅 macOS。管理本机已安装的配方、应用和服务，可升级、卸载，也可搜索后安装 |
| **端口** | 端口转发管理（按 SSH 主机分组、常用服务预设、活动栏运行计数角标） |
| **工具** | 50 个内置小工具与可下载的 WebAssembly 扩展包 |

窗口底部的工具窗口有两个标签：**传输队列**与**执行日志**（记录各模块执行过的操作）。

### Agent 工作台
- **多 Agent 会话扫描与恢复**：自动扫描本地 **Claude Code**、**Codex** 与 **Antigravity（`agy`）** 历史会话；按项目目录分组（支持滚动吸顶目录头、状态分组与归档折叠），支持按 Agent 类型统计筛选、关键字搜索，以及会话标题自动回显。
- **Git Worktree 并发任务**：一键新建任务至独立 Git worktree（可多选多个 Agent 并发启动，并可选伴随终端），结束任务时检查工作区未提交变更与 diff 统计后安全清理。
- **22 种 CLI Agent 状态识别**：内置 `agents/` 下 22 份状态识别清单（Claude、Codex、Antigravity、Gemini、Cursor、Grok、Cline、Devin、OpenCode、Kimi、Qwen 等），在标签与列表实时区分空闲 / 工作中 / 等待审批状态，支持桌面通知与审批超时策略。
- **上下文微进度条与构成明细（`ctx`）**：底部状态栏与会话列表统一以水平微进度条展示精确上下文占用（优先解析会话 Transcript 账本，准确识别 `/clear` 与 `/compact` 边界）。点击 `ctx` 可弹出「上下文构成（Context Usage）」彩色分段条，按系统提示词、工具定义、规则与记忆、技能列表、MCP、对话与工具调用、自动压缩预留等维度拆解占比。
- **订阅额度与 5h 用量监控**：自动识别订阅模式与 API Key 模式；优先接入 Antigravity（`agy -p "/usage"`）获取分组 5h / Weekly 剩余额度与重置倒计时，同时支持 Codex `rate_limits` 与 Claude Code `/usage`，点击底部额度条可查看明细与近 5h / 24h 本地 Token 汇总。
- **模型速率与 Git 分支弹窗**：底部栏可点击的模型徽标集中展示服务商、计费方式（订阅 / API）、模型 ID、上下文窗口与输出速率（`tok/s`）；点击分支名可查看未提交文件数与最近 20 条 commit 并支持一键复制哈希。

### 终端与 SSH
- **终端**：本地 shell 与 SSH 会话，多标签、分屏（拖动标签到面板边缘分屏）、正则搜索、矩形选择、URL 识别、OSC 52、关键字高亮、Sixel / Kitty 图形协议、asciicast v2 录制与回放（录制默认脱敏、不记录无回显输入）、广播输入（目标含生产主机时需确认）、布局快照与回滚、启动时恢复上次布局。
- **本地终端提示符主题**：纯只读检测默认 Shell（`zsh` / `bash` / `pwsh` / Windows PowerShell / `cmd.exe`）是否已配置 `Starship`、`Oh My Posh`、`Oh My Zsh`、`Powerlevel10k`、`posh-git` 或自定义提示符；未配置时内置 **Pure 极简**、**Capsule 胶囊**、**DevOps 工程**、**Classic 经典** 4 套零依赖 ANSI 16 色样式（随深浅主题自适应，纯读 `.git/HEAD` 展示分支并兼容 worktree，不改写本地配置文件），支持在引导向导与设置中实时预览。
- **命令建议与历史下拉**：基于当前目录上下文的灰色行内命令建议（默认 `→` 接受，把 `Tab` 完整留给 Shell 原生补全）。优先推荐当前目录执行过的历史命令及当前目录下的匹配脚本/可执行文件（支持 `./` 与 `bash`/`sh`/`python`/`node` 等），同时屏蔽其他目录的相对脚本噪音；在提示符输入时光标下方列出匹配候选，上下键选择，回车或 Tab 填入当前行，Esc 关闭（可在设置中调整或关闭）。历史可按主机记录，也可读取远端 shell 历史，含密钥等敏感命令会被自动过滤。
- **终端拖入上传**：把本地文件拖入 SSH 终端窗格后，可一键上传至当前远程工作目录（同名自动保留副本并刷新目录栏）或插入转义路径；本地终端拖入直接插入转义路径。
- **SSH**：公钥 / 密码 / ssh-agent / keyboard-interactive（2FA）认证，known_hosts 校验，ProxyJump，HTTP CONNECT / SOCKS5 代理，连接复用，断线自动重连，可选用远端 tmux 保持会话。
- **主机管理**：分组（`a/b/c` 嵌套）、颜色标签、生产主机标记、右键更换分组 / 位置 / 主机图标（8 色、12 个文件夹字形、11 个主机图标）、从 `~/.ssh/config` 导入、`ssh://` / `sftp://` 链接、SSH 密钥生成与导入；密钥口令与 API Key 存入系统钥匙串，不可用时退回加密文件，不写入配置文件。

### SFTP
SFTP 在独立标签页中打开，两侧各自选择“本机”或任一已保存主机，本机与远端、远端与远端之间均可传输。支持将系统外部文件（多文件或文件夹）或对侧面板文件直接拖放到列表或具体子文件夹行（悬停高亮指示）；传输同名文件或文件夹时可选择覆盖、跳过或保留副本，并支持对后续条目沿用选择；新传输从头写入，队列中暂停或失败的任务可从已有字节继续。内置只读文本查看、带冲突检测的文本编辑、勾选多选，以及单向 / 双向目录同步（先预览差异，删除需确认）；文件管理操作均留在当前窗口内完成。

### 数据库
- **连接**：MySQL、MariaDB、StarRocks、OceanBase、PostgreSQL、openGauss、Kingbase、达梦、SQLite、SQL Server、ClickHouse，以及 MongoDB（独立的文档标签）。新建弹窗采用 4 列品牌图标矩阵；可直连或经 SSH 隧道，连接可标记为只读或生产。左侧树支持单击展开箭头直连，并可按连接名与已打开表名搜索高亮。
- **表浏览与设计**：服务端分页、筛选、排序（状态栏显示排序胶囊）、暂存式编辑（确认后提交）、结构与 DDL 视图、表设计（列、索引、外键变更），支持从数据表直接联动打开「SQL 查询」。
- **SQL 编辑器与脚本**：语法高亮、补全、SQL 美化、多结果标签、查询历史、已保存查询。MySQL 新建数据库支持筛选与选择字符集及排序规则；支持**转储 SQL 文件**（自选表与视图、结构/数据/`DROP`、进度展示与停止）和**运行 SQL 文件**（逐条执行、出错即停并定位失败语句，只读连接禁用）。
- **导入导出**：导出 CSV / JSON / SQL INSERT，导入 CSV / JSON。
- **MongoDB**：库与集合树，带 JSON 筛选 / 排序 / 投影的分页文档浏览，树形或 JSON 视图，编辑 / 插入 / 删除，索引，基础聚合管道编辑，JSON 导出。
- DuckDB 为可选编译特性（`--features duckdb`），发布包不含。
- **数据库 MCP**：在本机 `127.0.0.1` 提供 MCP 服务，目前支持 MySQL 与达梦。可按库、表授权，写操作需要确认并记入审计。端口默认自动分配并记住，只有手动刷新才会更换；也可以指定固定端口。令牌和接入配置可从右侧卡片复制到 Cursor、Claude Code 或 Codex。

### Redis
单机 / 哨兵 / 集群连接，ACL 用户，TLS，可经 SSH 隧道。键树基于 SCAN（不使用 KEYS），支持侧栏单击展开直连、内联 `dbN ▾` 逻辑库切换与键类型过滤；按类型（string、hash、list、set、zset、stream）查看与编辑，提供 TTL 快捷预设、重命名、删除、服务器信息（支持 KPI 搜索）、慢日志与命令控制台（按风险提示危险命令）。

### Docker
连接本机引擎，或经 SSH 连接远端引擎。容器按 compose 项目分组，支持容器 / 镜像 / 端口实时筛选，启停 / 重启 / 暂停 / 删除等操作、详情、语义着色日志（支持复制）与 exec（各自打开标签）、compose 操作，以及镜像（拉取 / 删除）、卷、网络。

### 端口转发
独立一级模块，提供按 SSH 主机分组的侧栏、常用服务预设，以及活动栏运行计数角标。支持本地（-L）、远程（-R）与动态 SOCKS5（-D）转发；保存的转发可手动启停，也可在连接到对应主机时自动启动；实时显示状态、连接数与流量。

### 工具与扩展包
内置 50 个小工具，分 10 类：单位与财务、文本、开发、网络（含延迟测试、IP 查询、CIDR 计算等）、加密编码、日期时间、生成、中文与时区、图片与条码、PDF。针对正则、时间戳实时仪表盘、Cron 五域可视化、色彩对比双预览、对称加密双列 Key/IV、WebSocket 等提供专属工作台交互；支持目录分类筛选、折叠展开、收藏与最近使用；多条结果逐条显示并保留历史（支持整行点击复制反馈），输入与输出区高度随内容自适应并可拖动分隔。

其中一部分需要下载扩展包后使用。扩展包是 WebAssembly 模块，下载到 `<配置目录>/ext/<id>/`，在沙箱中运行（无任何导入、限制指令与内存、每次调用新建实例）。源码位于 [extensions/](extensions/)。

| 扩展包 | 工具 |
|---|---|
| `lang-zh` | 汉字转拼音、简繁转换 |
| `worldtime` | 世界时钟、时区换算 |
| `image` | 二维码生成 / 识别、条形码、图片压缩、图片水印 |
| `pdf` | PDF 合并、拆分、旋转、删页、重排、水印、页码、图片转 PDF、提取文本、清理元数据 |
| `pdf-render` | PDF 转图片 |

### 右侧栏
右侧栏有六张卡片：**主机工具**、**AI 助手**、**常用命令**、**历史命令**、**目录**、**数据库 MCP**。设置 → 外观中可选择允许多张卡片同时展开，或同一时间只显示一张（打开新卡片会替换当前卡片）。数据库 MCP 仍在监听时，卡片收起或关闭后，右侧图标上会有一个圆点。
- **主机工具**：对当前主机（本机或 SSH）查看系统监控、进程、服务（systemd）与 Docker 容器，并可执行结束进程、服务 / 容器操作；所有写操作先经权限引擎判定并记入审计。本机为 Windows 时只支持系统概览与进程。
- **AI 助手**：多轮流式对话，可按设置附带当前终端的上下文；命令失败后可一键“解释失败”；数据库、Redis、Docker 视图有各自的上下文与快捷提问。生成的命令只“插入”（不回车），或“执行”——是否放行由权限模式与规则决定。
- **常用命令**：所有模块共用同一份列表，按分组保存命令，支持 `{{变量}}` 填写后再插入或执行：焦点在 SQL 编辑器、Redis 控制台或终端时分别插入到对应位置（Redis 控制台需点击才会执行），没有可插入位置时复制到剪贴板；多行脚本执行前需确认；列表为空时可一键添加终端、SQL、Redis、Docker 示例。
- **历史命令**：按当前主机或全部主机查看、搜索，可插入、复制、存为常用命令、删除单条或清空当前主机。
- **目录**：浏览某个终端标签的当前目录（本机直接读磁盘，SSH 走已建立的 SFTP）。路径栏支持一键「前往」联动终端切换目录，并支持从系统文件管理器直接拖入多文件或文件夹到当前目录或子文件夹递归上传（带同名冲突处理队列）。
- **数据库 MCP**：见上文。卡片里管理令牌、监听地址、超时、最大行数，以及每张表的可见范围。

### AI 与 Agent 管控
- **内置 AI（自带 Key）**：支持 OpenAI 兼容接口与 Anthropic 接口，可配置多个服务商、列出并选择模型、测试连接；API Key 存入系统钥匙串。在提示符输入 `# 需求` 回车（或 `Ctrl+Shift+G`）用自然语言生成命令。
- **隐私**：发送前脱敏密钥与令牌；可选择上下文范围（不发送 / 上一条命令 / 选中内容 / 当前屏幕）、是否带命令输出；可按主机名模式禁止发送输出；首次发送前提示将离开本机的内容。
- **权限引擎**：三种模式（询问 / 只读计划 / 自动）、风险等级与允许 / 询问 / 拒绝规则，生产主机写操作与危险命令可强制确认；`Ctrl+Shift+M` 循环切换模式。
- **外部 Agent**：识别运行在终端中的命令行 Agent 的状态（空闲 / 工作中 / 等待审批），可在状态变化时发桌面通知；审批超时可自动拒绝或继续等待。
- **`shellax-cli` 与本地策略服务**：为外部 Agent 安装命令钩子，所有命令经权限引擎判定；Agent 也可通过 `exec` / `upload` / `download` 在已保存的主机上操作（凭据与密钥始终留在 ShellAX 内），或通过 `pane` / `agent` 子命令在多窗格间协同编排并读取脱敏输出。
- **审计**：追加式 JSONL 日志，带 SHA-256 哈希链，保留天数可配置；`Ctrl+Shift+L` 打开审计查看。
- **组织托管策略**：`/etc/shellax/managed-policy.yaml`（只读、优先级最高）可强制硬拒绝规则、限定权限模式、对生产主机限制风险等级、设定审计保留下限。

### 界面与设置
- **9 套内置主题与磨砂质感**：内置 Light、Dark、Catppuccin Latte、Catppuccin Mocha、ShellAX Daylight、ShellAX Midnight、Linear Carbon、Linear Paper、Tokyo Night（支持「跟随系统」双色分割预览）；支持导入终端配色（ShellAX TOML、`.itermcolors` 与通用 TOML）；窗口默认采用柔和半透磨砂背景（`0.5–1.0` 透明度可调，macOS 接入原生 `NSGlassEffectView` 液态玻璃层次），弹出层采用实心抬升表面配合遮罩避免穿透重影。
- **全局交互与纯净模式**：支持「纯净模式（`Ctrl+Shift+Z`）」及左右图标条、底部目录栏、全局状态栏与窗格悬浮按钮的独立显隐开关（收起左侧栏时隐藏模块条，展开时完整恢复）；顶部居中悬浮 Toast 通知（含加载态与 SSH 四步诊断进度）、中英文界面、可选“减少动态效果”、Linux 系统托盘（显示运行中 Agent 数量）、命令面板（`Ctrl+Shift+P`）、可自定义右键上下文菜单与快捷键。
- **18 项设置分类**：通用、外观、终端、命令建议、SSH、代理、凭据与密钥、AI、外部 Agent、权限与安全、标签、审计、会话与布局、快捷键、通知、右键菜单、扩展、关于；通用与关于页提供开源协议、反馈建议（GitHub Issue）与点 Star 快捷入口。

### 更新
- 默认从 GitHub Releases 检查更新，可选“稳定版 / 测试版”通道；也可指定自定义清单地址（`general.update_url` 或 `SHELLAX_UPDATE_URL`）。
- 可手动下载或开启自动下载；下载后按 `SHA256SUMS.txt` 校验，退出后安装。Windows 安装版使用安装包静默更新并重启；Mac 在可写入时直接替换应用，否则打开安装包所在位置；便携版会在文件夹中显示安装包。

## 安装

### Windows
从发布页下载 `ShellAX-v<版本>-Setup-x64.exe`（安装包）或 `ShellAX-v<版本>-portable-x64.zip`（便携版）。安装包未做代码签名，SmartScreen 可能提示“已保护你的电脑”，点“更多信息 → 仍要运行”。

### Mac
打开 `ShellAX-v<版本>-macos-aarch64.dmg`（或使用同名 `.zip`），把 ShellAX 拖到 Applications。应用仅做 ad-hoc 签名、未经公证，首次打开若提示“无法验证开发者”：
- 在“应用程序”中右键 ShellAX →“打开”；或
- “系统设置 → 隐私与安全性”中点击“仍要打开”；或
- 终端执行 `xattr -dr com.apple.quarantine /Applications/ShellAX.app`。

## 程序与目录
- GUI：`shellax`（Windows 为 `shellax.exe`）。
- CLI：`shellax-cli`，子命令：
  - `status`：查看本地策略服务状态
  - `check`：询问某条命令的权限结果（退出码 0 允许 / 1 询问 / 2 拒绝）
  - `hook`、`install`：外部 Agent 的命令钩子及其安装 / 卸载
  - `serve`：无界面运行策略服务
  - `hosts`、`exec`、`upload`、`download`：在已保存的主机上列出、执行、传输
  - `pane`：`list` / `split` / `send` / `keys` / `read` / `close`，跨窗格检查、分屏、发送指令与读取脱敏输出
  - `agent`：`start` / `wait` / `prompt`，启动子 Agent、等待状态（`done` / `blocked`）与发送后续提示词
  - `skill`：输出内置多 Agent 编排技能文档（`SKILL.md`）
  - `play`：播放 asciicast 录制
  - `daemon`：本地常驻进程，窗口关闭后 shell 仍保留（需在设置的“会话与布局”中开启；仅 Linux / Mac）
- 配置：`~/.config/shellax/config.toml`（Windows：`%APPDATA%\ShellAX`）；数据：`~/.local/share/shellax`（Windows：`%LOCALAPPDATA%\shellax`）。
- 环境变量：`SHELLAX_CONFIG` 指定配置文件，`SHELLAX_NO_ANIM=1` 关闭动画，`SHELLAX_SERVER_DECORATIONS=1` 使用系统标题栏，`SHELLAX_UPDATE_URL` 指定自定义更新清单。

## 构建
使用 Rust stable 工具链（CI 与发布均使用 stable）。
```bash
cargo build --release
cargo build --profile dist        # 发布构建：LTO + strip
```
Windows 安装包：`tools/package_win.ps1`（Windows 本机）或 `tools/package_win.sh`（交叉编译）。扩展包位于独立工作区 [extensions/](extensions/)。

## 测试
```bash
testenv/setup.sh                  # 生成本地测试用的一次性密钥并填写路径
/usr/sbin/sshd -f $PWD/testenv/sshd_config   # 回环测试 sshd（127.0.0.1:2222）
source testenv/test.env
cargo test --release
```
测试账号、端口和密码只用于本机回环环境。

## 自建中继服务端（Docker）
`shellax-server` 位于 [server/](server/) 目录，用于在个人 VPS 上部署 P2P 信令与加密中继服务，多架构镜像（`linux/amd64` / `linux/arm64`）发布于 `ghcr.io/daxiangme/shellax-server:latest`。

### 发给 AI 一键部署（复制下方提示词给 Claude Code / Codex / Gemini CLI 等）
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

### 手动部署或从源码构建
```bash
docker run -d --name shellax-server --restart unless-stopped \
  -p 443:8443/tcp -p 3478:3478/udp -v shellax-data:/data \
  -e SHELLAX_PUBLIC_HOST=<YOUR_VPS_IP> \
  ghcr.io/daxiangme/shellax-server:latest

docker logs shellax-server   # 复制控制台输出的 shellax:// 配置串到客户端
```
也可使用 [server/docker-compose.yml](server/docker-compose.yml)，或进入 `server/` 目录直接从源码构建：`cd server && docker build -t shellax-server .`。

## 社区与致谢

- 感谢 [LINUX DO](https://linux.do/) 社区的技术交流与反馈支持
- 欢迎通过 [GitHub Issues](https://github.com/daxiangme/ShellAX/issues) 提交 Bug 反馈或功能建议；如果这个项目对你有帮助，欢迎点一个 Star 支持

## 许可证
ShellAX 以 AGPL-3.0 发布，见 [LICENSE](LICENSE)。第三方组件许可见 [THIRD_PARTY_NOTICES.md](THIRD_PARTY_NOTICES.md) 与 [licenses/](licenses/)。
