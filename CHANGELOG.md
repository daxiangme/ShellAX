# 更新记录

各版本的发版说明写在这里。发布时采用对应版本的这一节。

新版本加在最上方。节标题与 `Cargo.toml` 的版本号相同，写成 `## 1.3.7`；Git 标签在版本号前加 `v`，写成 `v1.3.7`。条目有对应的 GitHub issue 时，在末尾写上编号，例如 `#12`。

**版本号规则（自 1.4.1 起）**：下一个版本是 `1.4.1`；此后每月发布一次，每月把中间的次版本号加 1（`1.4.x` → `1.5.x` → `1.6.x`…），末位从 1 开始。月内的补丁发布则只递增末位。

## 1.7.2

### 新增与优化

- **新增内置「Velvet Charcoal」低反差柔炭暗色主题**：提供参考 Herdr / Atom One Dark 的温润丝绒炭灰三阶色阶（外框 `#15171c` → 侧栏 `#181b21` → 主画布/终端同色 `#1e222a`），搭配柔和前景色与高辨识 ANSI 调色板，久看更舒适。
- **窗口骨架比例、终端水平呼吸留白与侧栏降密精修**：
  - 将顶栏高度调整为 `40px` 并微调 macOS 红绿灯居中位置，放宽窗口呼吸边距（`6px`）、岛间距（`5px`）与主画布圆角（`11px`）；
  - 放宽终端左右水平内边距（默认上下 `8px`、左右 `14px` 并随用户 padding 设置等比缩放），同步对齐列数、点击选区与 Quick Select 坐标；
  - Agent 侧栏纯历史归档项目默认收敛展示 `2` 条（活跃项目保持 `5` 条），同时优化行高、分组间距与次级时间戳透明度。
- **全局模态弹窗同心圆角与悬浮质感升级**：
  - 将全局弹窗卡片（`ui::card`）升级为 `16px` 大圆角与三层接触/关键/广域环境悬浮阴影（`modal_shadow`），弹出菜单同步升级为 `12px`、全局输入框与按钮统一为 `8px`，弹窗底栏增加柔和轻托底色；
  - 柔化输入框静息边线与聚焦态强调色轮廓；精修「新建 Agent 任务」弹窗内部同心圆角、圆润药丸项目标签、无硬边框未选中 Agent 卡片与主次按钮层次。

### English

- **New built-in “Velvet Charcoal” dark theme**: Added a low-contrast matte charcoal theme inspired by Herdr and Atom One Dark (`#15171c` chrome → `#181b21` sidebar → `#1e222a` unified sheet & terminal canvas) with soft foreground tones for comfortable long sessions.
- **Refined window proportions, horizontal terminal breathing room & sidebar focus**:
  - Raised the title bar height to `40px` with centered macOS traffic lights, expanded outer breathing margin (`6px`), inter-island gap (`5px`), and main sheet radius (`11px`);
  - Added generous horizontal terminal padding (`14px` default left/right alongside `8px` top/bottom, scaling proportionally with `terminal.padding`) while keeping column sizing, hit-testing, and Quick Select aligned;
  - Reduced default visible items for history-only projects in the Agent sidebar to `2` (keeping `5` for active projects) with improved row heights, group spacing, and dimmer inactive timestamps.
- **Upgraded modal concentric radii & floating depth**:
  - Upgraded `ui::card` modals to `16px` concentric corners with a 3-layer contact/key/ambient floating shadow, `12px` popovers, `8px` inputs and buttons, and a subtly tinted dialog footer;
  - Softened input rest borders and focus rings, and refined the **New Agent Task** dialog with concentric `10px` option cards, pill project shortcuts, borderless unselected agent chips, and clearer primary/secondary button hierarchy.

## 1.7.1

### 新增与优化

- **右侧 Git 代码变更与内联 Diff 审阅面板**：在 Agent 底部栏分支旁、顶栏右上角及快捷键 `Alt+Shift+D` 新增「代码变更」右侧停靠面板，自动跟随当前对话的仓库与 Worktree 目录；支持查看暂存/未暂存/未跟踪文件列表与行增删统计、点击展开内联彩色 Unified Diff、一键复制路径与二次确认撤销单文件改动，并在窗口失焦时暂停轮询、大仓库扫描耗时高时自适应降频。
- **Agent 工作台整体视觉减噪与交互升级**：
  - Agent 模式下隐藏冗余的底层全局终端状态栏与右侧空工具条，在顶栏右上角提供常驻的「伴生终端」「代码变更」「历史会话」紧凑入口，移除压在终端首行上的悬浮「打开终端」按钮；
  - 多窗格分屏时为 Agent 标签内各窗格展示极简 `22px` 轻头部，并新增「柔化非焦点分屏窗格（`terminal.dim_unfocused_pane`）」半透暗幕（可在「设置 → 终端」开关），输入焦点一目了然；
  - 侧栏项目行新增「项目视觉标记（`agents.project_mark`）」，默认采用彩色圆点并支持切换为首字母徽标或文件夹图标，同时增大项目组间距、柔化发丝分割线、美化无标题的裸 UUID 会话显示，并移除运行中会话左侧竖线指示条。
- **后台 Agent 悬浮 Peek 快速预览**：悬停侧栏后台运行中的非焦点 Agent 行可点击眼睛图标（或 `Option+单击`）打开居中悬浮预览卡片，实时查看终端输出并在底部输入框快速回复，不打断当前主对话，支持一键「切换过去」或按 `Esc` 关闭。
- **终端与 Agent 效率增强**：
  - 新增 `Goose` 与 `Oh My Pi (omp)` Agent 检测清单与启动支持；新增 `Alt+Shift+1..9` 快捷直达第 1～9 个运行中 Agent；
  - 新增「终端字重（`font.weight`）」设置（偏细 / 标准 / 中等），支持 macOS `⌘A` 终端全选、`Shift+Click` 扩展选区、文件路径 `#L` 行号/区间锚点解析，以及顶栏标签溢出时的左右隐藏数量快跳徽标；
  - 净化本地 PTY 启动时的继承环境变量（剥离外层残留的 `CLAUDECODE`、`CLAUDE_CODE_*` 会话变量与 `NO_COLOR`），加固 Worktree 删除前预检（拒绝误删主仓库、识别 `locked` 与未提交改动并先关标签停进程再删目录），并为自动化发送链路增加 30 秒草稿防误提交保护。

### 问题修复

- **修复 Agent 右侧打开伴生终端时侧栏与状态栏退化为终端样式**：通过统一解析标签主 Agent 窗格，伴生终端不再在侧栏生成独立的 `本地 · zsh` 会话行或抢走选中高亮，原 Agent 对话行保持选中态并展示紧凑伴生计数胶囊（`[>_ +1]`），同时完整保留顶栏图标与底部上下文、配额、模型及任务状态栏。

### English

- **Right-side Git Changes & Inline Diff Dock**: Added a live **Changes** dock panel (accessible from the Agent bottom bar, top-right title bar, or `Alt+Shift+D`) that follows the active conversation's repository/worktree, shows staged/unstaged/untracked files with `+/-` line stats, renders colorized inline unified diffs, supports path copy and confirmed single-file discard, pauses polling while unfocused, and adaptively backs off on large repositories.
- **Streamlined Agent workbench chrome & visual polish**:
  - Hid the redundant global terminal status bar and nearly-empty right icon strip in Agent mode, placing compact persistent **Companion Terminal**, **Changes**, and **Session History** buttons in the top-right title bar and removing the text-overlapping floating **Open terminal** overlay;
  - Added slim `22px` split pane headers for multi-pane Agent tabs along with a configurable unfocused-pane veil (`terminal.dim_unfocused_pane`) so active keyboard focus stands out immediately;
  - Added sidebar **Project marks** (`agents.project_mark`: Color dots / Letters / Folders), improved group spacing and softer hairline dividers, replaced raw UUID history titles with readable fallbacks, and removed the left vertical bar on running sessions.
- **Background Agent Peek overlay**: Hover any live background Agent row and click the Eye button (or `Option+Click`) to preview recent terminal output and send quick replies in a centered modal without leaving your current tab, with one-click **Switch to tab** or `Esc` to dismiss.
- **Terminal & Agent workflow enhancements**:
  - Added `Goose` and `Oh My Pi (omp)` detection manifests and `Alt+Shift+1..9` shortcuts to jump directly to running Agents #1–#9;
  - Added **Terminal font weight** (`font.weight`: Light / Regular / Medium), macOS `⌘A` terminal select-all, `Shift+Click` selection extension, `#L` file line/range anchor parsing, and clickable left/right hidden-tab overflow counts;
  - Sanitized inherited nested-agent env vars (`CLAUDECODE`, `CLAUDE_CODE_*`, `NO_COLOR`) on local PTY spawn, hardened worktree removal pre-flight (blocking main/locked checkouts and closing panes before deletion), and added a 30s draft guard for automated submits.
- **Fix companion terminal taking over Agent styling**: Resolved primary Agent panes per tab so opening a companion terminal no longer spawns a separate shell row in the sidebar or drops the Agent icon, selection highlight, or bottom telemetry bar; instead, the conversation row stays selected with a compact companion badge (`+1`).

## 1.6.9

### 新增与优化

- **macOS 本机内存压力监测与活动监视器口径内存统计**：在 macOS 本机路径栏与主机工具「内存」卡片中新增系统内存压力指标（读取 `kern.memorystatus_level` 与 `kern.memorystatus_vm_pressure_level`），按正常 / 警告 / 严重三档压力状态着色，并在悬浮提示中补充物理内存与交换空间明细；同时改用 `host_statistics64` 按 macOS 活动监视器口径计算可用内存，使内存读数更贴近系统真实负载。
- **Agent 默认上下文窗口统一为 1M 并优化显式窗口识别**：将未声明上下文窗口的默认回退上限统一提升至 1M（同时同步刷新历史解析缓存版本），兼容各类新一代及自定义代理模型；修复 Claude `/context` 显式声明的带括号窗口模型名与后续轮次匹配时的归并逻辑，完整保留模型显式声明的窗口上限（如 `[200k]` / `[2m]`），并为 OpenCode 模型补充括号窗口后缀识别。

### 问题修复

- **修复 Windows ConPTY 终端单按 `Esc` 键无响应问题**：在本地终端与持久化会话管理器的 ConPTY `win32-input-mode` 输入编码中，将单字节 `0x1b`（`Esc`）转换为完整的按键按下/松开记录，避免 ConPTY 的 VT 输入状态机停留在转义等待态导致 Claude Code `/config` 等界面无法按 `Esc` 关闭，同时保持多字节转义序列透传不变。
- **修复新建 Agent 窗格因工作区标题与过时子串误绑历史会话**：过滤与当前工作目录同名的通用 OSC 标题（如 `Antigravity · <目录名>`），并收紧非近期历史会话的 OSC 标题匹配为精确或前缀匹配，防止全新打开的 Agent 窗格被错误关联到旧对话。
- **修复 macOS 剪贴板文件引用 URL（`file:///.file/id=...`）路径解析异常**：在 macOS 剪贴板读取中通过 `NSURL.filePathURL` 将 Finder 等应用写入的 `fileReferenceURL` 正确解析为真实 POSIX 路径，拒绝未解析的 `/.file/id=` 占位路径，并修正 `pasteboardItems` 为空时的回退逻辑与 `isKindOfClass:` 的 Objective-C `BOOL` 返回值判断。

### English

- **macOS memory pressure & Activity Monitor RAM metrics**: Added live macOS memory pressure monitoring (`kern.memorystatus_level` and `kern.memorystatus_vm_pressure_level`) to the path bar and Host Tools Memory card with Normal / Warning / Critical severity colors and physical RAM + swap tooltip details; switched macOS local available memory calculation to `host_statistics64` matching Activity Monitor semantics.
- **Unified 1M default Agent context window & explicit window handling**: Raised the fallback context window for unrecognized or custom-proxy models to 1M (bumping history cache version to refresh stale entries), preserved explicit context windows reported by `/context` across subsequent assistant turns regardless of bracket suffixes (e.g. `[200k]` / `[2m]`), and added bracketed window parsing for OpenCode models.
- **Fix single `Esc` key unresponsive under Windows ConPTY**: Encoded standalone `0x1b` (`Esc`) as a full `win32-input-mode` key-down/key-up record in both local PTY and daemon `SessionManager` writers so ConPTY does not stall in escape-sequence state (fixing closing overlays such as Claude Code `/config`), while passing multi-byte VT sequences through unchanged.
- **Fix fresh Agent panes falsely binding to old sessions**: Treated OSC titles matching the workspace folder name (e.g. `Antigravity · <folder>`) as generic and restricted non-recent session OSC matching to exact or prefix matches, preventing newly opened Agent panes from binding to unrelated older sessions.
- **Fix macOS clipboard file reference URL (`file:///.file/id=...`) resolution**: Resolved `public.file-url` entries via `NSURL.filePathURL` on macOS before falling back to string URL parsing, rejected unresolved `/.file/id=` paths, preserved `NSFilenamesPboardType` fallback when `pasteboardItems` is nil, and fixed `isKindOfClass:` Objective-C `BOOL` return handling.

## 1.6.8

### 新增与优化

- **终端支持「右键直接粘贴」设置项**：在「设置 → 终端」紧邻「选中即复制」新增「右键直接粘贴」开关（`terminal.right_click_paste`，默认关闭）；开启后右键直接粘贴剪贴板内容并保留多行粘贴安全确认，配合「选中即复制」即可获得类 PuTTY / Xshell 习惯，按住 `Alt/Option` 或 `Ctrl/⌘` 右键仍可呼出上下文菜单。#10
- **远端剪贴板写入确认条新增「始终允许」**：SSH 会话下远端程序（如 `pi`、`tmux`、`vim`）通过 OSC 52 请求写入剪贴板时，底部确认条新增「始终允许」按钮，点击后立即完成本次复制并持久化 `ssh.osc52_write = "allow"`，同时通过 Toast 提示后续可在「设置 → SSH → 远端写入剪贴板」中修改。
- **Agent 主窗格悬浮操作栏优化为「打开终端」**：区分 Agent 主窗格与普通/伴生终端窗格，Agent 主窗格右上角仅展示「打开终端」按钮（移除分屏与关闭窗格按钮，避免误关会话）；点击后在右侧分出伴生终端并按工作目录 / worktree 优先级继承路径，伴生终端保留分屏与关闭控件，用完可随时收起。

### English

- **Terminal “Right-click to paste” setting**: Added a **Right-click to paste** toggle (`terminal.right_click_paste`, off by default) right below **Copy on select** under **Settings → Terminal**. When enabled, right-clicking pastes directly while preserving multi-line paste confirmation (pair with **Copy on select** for a PuTTY/Xshell workflow), and holding `Alt/Option` or `Ctrl/⌘` while right-clicking still opens the context menu. #10
- **“Always allow” action on remote clipboard (OSC 52) prompt**: Added an **Always allow** button to the SSH OSC 52 clipboard write prompt that immediately copies the payload, persists `ssh.osc52_write = "allow"`, and shows a toast pointing to **Settings → SSH → Remote clipboard write** to change it later.
- **Agent pane floating action bar refined to “Open terminal”**: Primary Agent conversation panes now show only an **Open terminal** button in their top-right hover bar (removing split and close controls to avoid accidental session closure). Clicking it opens a companion terminal split beside the Agent inheriting the active working directory / worktree, while the companion terminal retains standard split and close controls.

## 1.6.7

### 新增与优化

- **Windows 资源管理器地址栏、右键菜单与命令行按路径启动**：支持在 Windows 资源管理器地址栏直接输入 `shellax` 回车，或在终端使用 `shellax .` / `shellax <目录>` / `--cwd <目录>`（以及右键文件夹「Open in ShellAX」）直接进入对应路径打开本地终端；已运行实例时通过本地 `/v1/open` 自动复用主窗口新建对应目录标签页并置顶激活，冷启动时直接在该目录打开终端；自动区分快捷方式与系统目录启动，并修正资源管理器盘符根目录 `"C:\"` 传参转义问题。
- **「设置 → 通用」新增 Windows 系统集成管理**：提供「注册 `shellax` 命令与资源管理器地址栏（`App Paths` + 用户 `PATH`）」及「添加到资源管理器右键菜单（Open in ShellAX）」两个独立开关（无需管理员权限，安装版与便携版通用），实时探测注册表与路径一致性并支持一键更新旧路径；NSIS 安装器采用无长度截断方式维护用户 `PATH`，并在静默自动更新时尊重用户手动关闭的偏好。
- **Agent 侧栏运行态视觉与耗时展示增强**：为运行中的 Agent 会话行新增旋转状态胶囊与实时运行耗时展示，强化运行态行背景与文本层级区分；项目分组在折叠或展开截断隐藏了运行中会话时均展示运行中旋转指示图标。

### English

- **Windows Explorer address bar, context menu & CLI directory launch**: Type `shellax` directly in Windows File Explorer's address bar, right-click any folder/background to **Open in ShellAX**, or run `shellax .` / `shellax <dir>` / `--cwd <dir>` from any terminal to open ShellAX directly in that folder. When an instance is already running, local `/v1/open` forwards the directory to the existing window (activating it and opening a new local tab in that folder); on cold start it launches straight into the target directory, while ignoring shortcut/system-directory launches and fixing Windows `"%V"` drive-root quoting (`C:\`).
- **Windows System Integration settings & upgrade preference preservation**: Added two independent per-user (no-admin) toggles under **Settings → General** on Windows—**Register `shellax` command & Explorer address bar** (`App Paths` + user `PATH`) and **Add “Open in ShellAX” to Explorer context menu**—supporting both installed and portable builds with stale-path detection and one-click path refresh. The NSIS installer updates user `PATH` safely without string-length truncation and respects opt-out flags during silent auto-updates.
- **Agent sidebar working status pill & hidden-running indicator**: Replaced the subtle working dots on active Agent rows with an accented spinner pill showing elapsed working time, refined row emphasis for active vs. idle sessions, and extended the project header spinner indicator to appear both when collapsed and when running sessions are hidden past the row truncation limit.

## 1.6.6

### 新增与优化

- **SQL 执行报错语句定位与编辑器错误标注**：在批量、选区或单条 SQL 执行时记录每条语句的源码位置与行号范围（自动跳过前置注释与空白），出错结果标签页直接展示报错行号与悬浮 SQL 预览；错误结果视图新增报错语句序号与起止行号、完整出错 SQL 预览块、「定位到语句」跳转按钮与「复制 SQL」按钮，并在编辑器对应首行同步显示错误波浪线诊断（重新执行或清空结果时自动清除，编辑器修改后自动标记位置过期避免误跳转）。

### 问题修复

- **修复 Agent 侧栏右键菜单与筛选浮层层级遮挡及交互问题**：将 Agent 侧栏会话右键菜单与筛选下拉浮层提升至高优先级延迟渲染层并阻断鼠标事件穿透，支持右键点击遮罩关闭筛选浮层，并在触发删除会话或无目标提前返回时立即关闭菜单状态。

### English

- **SQL execution error localization & inline editor diagnostics**: Tracks each executed statement's source byte range and line span (skipping leading comments and whitespace) across full-script, selection, cursor, and gutter runs. Failing result tabs now show the failing line number and SQL preview tooltip; the error panel displays the failing statement index and line range, a scrollable failing SQL preview, **Locate SQL** (jumps editor cursor directly to the statement), and **Copy SQL**, while marking failing statements with inline editor error diagnostics (cleared on re-run/clear and invalidated when the editor text changes).
- **Fix Agent sidebar context menu & filter popover layering**: Promoted the Agent sidebar context menu and filter dropdown popovers to a high-priority deferred layer with occlusion and mouse-down propagation guards, enabled right-click backdrop dismissal on the filter popover, and ensured the context menu closes immediately when triggering deletion or returning early on empty targets.

## 1.6.5

### 新增与优化

- **编码 Agent CLI 一键安装与本地工具链检测**：新增跨平台安装目录（覆盖 Claude Code、Codex、OpenCode、Gemini CLI、Cursor CLI、Grok、Copilot、Amp、Qwen Code、Kimi Code、Droid、Cline、Kilo、Pi、Antigravity、Aider、Goose 共 17 款编码 Agent），按本机系统（macOS / Linux / Windows 及 PowerShell / Cmd）与已就绪工具链（`curl` / `brew` / `npm` / `winget` / `uv` / `python` / `powershell`）自动推荐安装方式并提示前置依赖安装；在「设置 → Agent」中支持预览/复制命令及一键在本地终端交互安装并自动轮询刷新检测状态，未检测到任何本地 Agent CLI 时在 Agent 欢迎页展示安装引导入口，同时扩展了各 CLI 常见本地安装路径扫描。

### 问题修复

- **修复 Agent 模块与设置页切换时的上下文会话状态恢复**：将 Agent 会话打开状态与各模块最近活跃标签页按本机/远端 `context_peer` 隔离，切出再切回 Agent 时保留原会话视图并跳过懒恢复休眠标签页的误唤醒；修复在设置页点击当前或其它活动栏模块时未正确退出设置页并恢复焦点的交互问题。

### English

- **Built-in Agent CLI one-click installer & toolchain detection**: Added an OS-aware installation catalog covering 17 coding-agent CLIs (Claude Code, Codex, OpenCode, Gemini CLI, Cursor CLI, Grok, Copilot, Amp, Qwen Code, Kimi Code, Droid, Cline, Kilo, Pi, Antigravity, Aider, Goose) that detects the local OS, Windows shell flavor (PowerShell/Cmd), and available toolchains (`curl`, `brew`, `npm`, `winget`, `uv`, `python`, `powershell`) to prioritize ready methods and offer prerequisite installs. Settings → Agents now provides an inline install drawer to preview/copy commands or run them interactively in a local terminal tab with automatic detection polling; the Agent welcome card shows an install banner when no local CLI is found, and CLI path scanning covers additional per-tool install directories.
- **Fix Agent & Settings module switching and context session restoration**: Isolated Agent open-session state and per-module last-active tabs by `context_peer` (local vs. remote), preserving the active session when switching back while skipping dormant lazy-restored Agent tabs; fixed clicking the active or another activity-bar icon while in Settings to properly leave Settings and restore focus.

## 1.6.4

### 问题修复

- **修复 Linux 发起 SSH 连接访问密钥环时的运行时嵌套崩溃**（#8 / #9）：将 `keyring` 的 Linux D-Bus 运行时特性从 `tokio` 切换为 `async-io`，避免 `zbus` 在 Tokio 工作线程中嵌套调用 `Runtime::block_on` 导致 `SIGABRT` 闪退，完整保留 Secret Service 兼容与加密文件回退，并补充隔离 D-Bus 的 Linux 回归测试。

### 新增与优化

- **异步密钥环读写卸载至阻塞线程池**：为 `SecretStore` 新增 `get_async` / `set_async` / `delete_async`，将 SSH 异步认证与批量任务凭据解析中的密钥环及加密文件 I/O 迁移至 `tokio::task::spawn_blocking`，避免阻塞 Tokio 工作线程。
- **默认文档切换为英文**：将根目录 `README.md` 切换为英文，并将中文说明迁移至 `README.zh-CN.md`。

### English

- **Fix Linux crash on SSH authentication when accessing the system keyring** (#8, #9): Switched `keyring`'s Linux runtime feature from `tokio` to `async-io` so `zbus` no longer nests `Runtime::block_on` inside Tokio worker threads (which triggered `SIGABRT` in `dist` builds), preserving Secret Service compatibility and encrypted-file fallback, with an isolated D-Bus Linux regression test.
- **Offload async keyring I/O to Tokio's blocking pool**: Added `SecretStore::get_async` / `set_async` / `delete_async` backed by `tokio::task::spawn_blocking` and migrated SSH authentication and batch-ops credential resolution off Tokio worker threads.
- **Default README switched to English**: Updated the root `README.md` to English and moved the Chinese README to `README.zh-CN.md`.

## 1.6.3

### 新增与优化

- **Agent 工作台隐藏 OpenCode 内置标签栏**：在本地（含常驻 daemon 与分屏恢复）及远端 Agent 工作台创建 PTY 时，自动通过进程环境变量合并注入 `OPENCODE_CLI_CONFIG_CONTENT`（`tabs.mode = "off"`），消除 OpenCode 内置标签栏与 ShellAX 左侧会话列表的重叠及状态割裂，同时不影响普通终端标签页与用户显式环境变量覆盖。
- **OpenCode 处理态动画与状态流转对齐**：更新 `agents/opencode.toml` 检测规则并补充 `OC |` OSC 标题识别，支持 OpenCode v2 的 `esc interrupt` / `esc again to interrupt`、`[⋯]` 非动画占位符、块状进度条以及底部输入框空闲回落与交互表单阻塞态识别，使 OpenCode 对话在处理中、等待输入及后台完成时在侧栏与顶栏展示与其他 CLI 一致的动态状态效果。

### English

- **Hide duplicate OpenCode built-in tabs in Agent Workbench**: Automatically merges `OPENCODE_CLI_CONFIG_CONTENT={"tabs":{"mode":"off"}}` into local (including daemon and restored/split panes) and remote Agent Workbench PTY environments so OpenCode's internal tab strip no longer overlaps or desyncs with ShellAX's sidebar session list, while leaving regular terminal tabs and explicit user env overrides untouched.
- **OpenCode v2 working/idle/blocked state detection**: Updated `agents/opencode.toml` and added `OC |` OSC title identification to detect OpenCode v2's `esc interrupt` / `esc again to interrupt`, `[⋯]` non-animated indicator, block spinner, bottom prompt-box idle transition, and interactive form prompts, matching the sidebar processing animations and background completion indicators of other coding CLIs.

## 1.6.2

### 新增与优化

- **OpenCode 上下文进度、构成明细与历史会话支持**：新增 OpenCode 本地 SQLite 只读解析（兼容 WAL 模式及新旧表结构），在底部状态栏、侧栏会话列表与右侧历史档案中实时展示 OpenCode 上下文占用、模型名称与生成速率，支持点击 `ctx` 查看上下文构成拆解（含系统提示、规则、MCP 工具、子 Agent 与对话占比）并一键恢复历史会话；同时补齐 OpenCode 顶部栏与侧边栏 `Context` 区块的屏幕抓取兜底。
- **P2P 远程 Agent 上下文同步与多会话切换**：扩展 P2P 远程会话元数据与 `agent.context_breakdown` RPC，打通远程桌面端 OpenCode 及其他 Agent 的实时 `ctx` 进度条与构成明细弹窗；优化 OpenCode OSC 标题前缀清洗与通用占位名过滤，默认归并子 Agent 会话防止历史刷屏与误绑，并支持在同一 OpenCode 窗格内新建或来回切换多个 session 时自动更新标题与上下文。
- **P2P 远程终端延迟挂载与交互优化**：远程启动或恢复 Agent PTY 时按客户端精确视口行列数延迟拉起，重连回放自动去重并过滤历史终端查询序列；将远程设备切换菜单提升至根层级锚定浮层，修复遮挡与外区点击关闭体验。

### 问题修复

- **修复终端 DEC 2026 同步更新超时刷新与尺寸抖动**：为未闭合的 DEC 2026 同步输出补充定时刷新逻辑避免画面卡住，并去重相同尺寸的远程 `window_change` 请求。

### English

- **OpenCode context usage, breakdown popover & session history**: Added a read-only WAL-aware SQLite provider for OpenCode (`opencode.db`, supporting both v2 and legacy schemas) to display live context occupancy, model, and throughput across the status bar, sidebar, and history archive, with detailed Context Usage breakdowns (System Prompt, Rules, MCP Tools, Subagents, and Conversation) and session resume (`opencode --session`), plus header/sidebar screen-scraping fallbacks.
- **P2P remote Agent context sync & multi-session handling**: Extended P2P remote history metadata and added the `agent.context_breakdown` RPC so remote desktop peers stream live context telemetry and breakdowns; improved OpenCode OSC title prefix stripping and generic-title filtering, grouped subagent child sessions cleanly out of the top-level list, and enabled bidirectional re-binding when creating or switching sessions within the same OpenCode pane.
- **Deferred P2P PTY attach & remote switcher popover**: Spawned remote Agent PTYs lazily at the exact attaching viewport dimensions, deduplicated replay offsets while stripping legacy terminal queries on reattach, and promoted the remote device menu to a root-anchored popover.
- **Terminal DEC 2026 flush & resize dedup**: Flushed unclosed DEC 2026 synchronized-update frames on timeout and suppressed redundant identical-size remote resize requests.

## 1.6.1

### 新增与优化

- **远程态顶栏归位与上下文隔离**：将远程设备切换器移入左上角 Logo 区（侧栏收起时自动回落至标签栏），配合无边框轻量化切换器与 `Undo2` 返回本机按钮；为标签页、关注队列与右侧卡片补齐 `context_peer` 隔离。
- **远程主机与 Agent 工作台对齐原生体验**：远程态左侧活动栏收敛为「主机」与「Agent」（设备中心从顶部切换器进入）；远程主机侧栏复用 `hosttree` 展示被控电脑默认终端与多级可折叠分组/主机/目录树；远程 Agent 复用原生项目对话树、欢迎页、历史卡片及完整 Agent 标签页打开流程，与本机操作体验一致。

### 问题修复

- **修复远程顶栏挤压与模块视图不一致**：移除远程态顶栏多余强调色底边线，修正 `drag_spacer` 与远程切换器平分宽度导致的设备名挤压问题，并清理非核心模块的冗余远程 UI 分支。

### English

- **Top-left remote device switcher & context isolation**: Moved the active remote device switcher into the top-left logo slot (falling back to the tab bar when the sidebar collapses) with a borderless native style and `Undo2` return-to-local button, alongside `context_peer` isolation for tabs, attention items, and docks.
- **Native Hosts & Agent parity in remote mode**: Scoped the remote activity strip to Hosts and Agents (with Device Hub accessible from the top switcher), reused `hosttree` in the remote Hosts sidebar for multi-level collapsible groups, hosts, and places, and unified remote Agents onto the native project/conversation tree, welcome view, history archive dock, and full Agent tab flow.
- **UI polish & cleanup**: Removed the accent bottom border on the remote header, fixed `drag_spacer` width contention squeezing the device alias, and removed unused non-core remote UI branches.

## 1.6.0

### 新增与优化

- **P2P 远程互联与自建 Docker 中继服务端**：新增去中心化设备互联体系与 `shellax-server` 自建中继服务端（支持多架构 Docker 镜像与一键部署说明），打通跨网段设备的安全终端、SFTP 文件访问与远程 Agent 协同；支持 `shellax://` 连接串导入、TLS 证书 SPKI 指纹固定、设备信任（TOFU）与密码鉴权。
- **远程互联代理与中继配置管理**：为信令与 443 中继连接新增直连、系统代理与手动 HTTP/SOCKS5 代理模式，自动过滤 Clash Fake-IP 与虚拟网卡干扰，并在「远程」页支持随时修改中继服务配置与重新导入连接串。

### 问题修复

- **终端向上滚动误触发翻看历史命令**：为持久化 SSH `tmux` 会话默认启用会话级鼠标滚动支持，补齐遗留 DEC 备用屏幕私有模式（`47` / `1047` / `1048`）退出处理，在 SSH 断线自动重连时安全复位残留的备用屏幕与输入模式，并修正按住 `Shift` 或关闭鼠标上报时的滚轮回退逻辑，避免查看 `kubectl` 等长输出向上滚动时变成翻看历史命令 `#7`。

### English

- **P2P Remote Connect & self-hosted Docker relay server**: Introduced peer-to-peer remote device connectivity and the self-hosted `shellax-server` signaling/encrypted relay server (with multi-arch Docker image and deployment guide) for cross-network terminal, SFTP, and remote Agent workflows, featuring `shellax://` URI import, TLS SPKI certificate pinning, TOFU device trust, and password authentication.
- **Remote proxy support & relay server configuration**: Added Direct, System, and manual HTTP/SOCKS5 proxy modes for signaling and 443 relay traffic, filtered Clash Fake-IP and virtual NIC addresses during discovery, and added in-place relay configuration editing and URI re-import in the Remote Hub.
- **Fixed scrolling up in terminal cycling command history**: Enabled session-scoped mouse scrolling in persistent SSH `tmux` sessions, added handling for legacy DEC alternate-screen private modes (`47` / `1047` / `1048`), reset stale alternate-screen and input modes on SSH auto-reconnect while preserving primary scrollback, and fixed scroll-wheel fallback when holding `Shift` or with mouse reporting disabled so scrolling up through long `kubectl` YAML output no longer sends Up Arrow history keys `#7`.

## 1.5.10

### 问题修复

- **SQL 补全弹窗字号优化与替换拼接修复**：替换数据库查询编辑器与 `WHERE` 过滤框的默认补全浮层为自定义光标锚定弹窗，增大候选文字字号、放宽弹窗宽度并展示表 / 列 / 关键字徽标与精确子串高亮；确认补全时改为基于光标前完整标识符区间实时替换，修复输入下划线等前缀后选中表名或列名错误拼接在末尾的问题。
- **终端行内补全与宽字符光标布局**：按终端单元格宽度（含中文、全角标点、Emoji 与组合字符）重新计算行内灰字建议的折行与宽字符居中绘制，并同步修正宽字符建议首字下的块状光标宽度与 IME 预编辑宽度。

### English

- **SQL autocomplete popup sizing & prefix replacement fix**: Replaced the default completion popover in the SQL query editor and `WHERE` filter inputs with a custom caret-anchored menu featuring larger readable monospace typography, wider layout without truncating long table names, table/column/keyword badges, and accurate substring highlighting. Accepting a completion now replaces the exact identifier prefix before the caret, fixing duplicate concatenation when completing names with underscores or after edits.
- **Terminal inline suggestion & wide-character cursor layout**: Fixed cell-width calculation and row wrapping for CJK/fullwidth/emoji characters and combining marks in terminal ghost suggestions, IME preedit, and wide block cursors.

## 1.5.9

### 新增与优化

- **Agent 对话单条删除与批量选择管理**：左侧 Agent 面板与右侧历史会话面板均新增多选模式（支持按项目 / 时间分桶三态全选、`Shift+点击` 区间连选、`Esc` 退出，运行中的会话自动禁用勾选保护）；底部操作栏支持批量归档与批量永久删除，右键菜单与历史预览卡片同步提供单条删除入口，经二次确认弹窗（展示选中条数、续接分段总数、Agent 分布与标题预览）后后台清理 Claude Code、Codex 与 Antigravity 的本地会话记录及增量缓存，并自动连带清理续接链前置分段。
- **Agent 账号套餐状态同步与推理强度切换**：支持读取并展示 Claude Code、Codex 与 Antigravity 的登录账号与订阅套餐信息，新增 `shellax-cli agy-telemetry` / `install agy` 及设置页 Antigravity 状态同步开关（无需篡改全局配置即可会话级注入状态采集），并在模型与额度面板中支持推理强度（Effort）查看与一键切换。

### English

- **Single & batch deletion for Agent conversations**: Added multi-select mode to both the left Agent sidebar and right Session History dock (tri-state project/bucket group selection, `Shift+click` range selection, `Esc` to exit, and automatic safeguard disabling live running sessions). The batch footer supports bulk archiving and permanent deletion, alongside single-item delete actions in context menus and expanded preview cards. A confirmation dialog previews conversation count, continuation-chain segments, agent breakdown, and top titles before pruning Claude Code, Codex, and Antigravity local records and caches.
- **Agent account/plan sync & reasoning effort switching**: Displays account and subscription plan details across Claude Code, Codex, and Antigravity, adds `shellax-cli agy-telemetry` / `install agy` and a Settings toggle for Antigravity telemetry (plus per-session settings injection without mutating global config), and lets users inspect and switch reasoning effort directly in the Model & Quota popovers.

## 1.5.8

### 新增与优化

- **数据库表结构字段名快捷复制**：表结构视图字段行悬停展示一键复制字段名按钮，点击后写入剪贴板并展示短暂勾选态与 Toast 提示反馈。

### 问题修复

- **Agent 顶部关闭会话反复切出历史标签与布局累积**：修复 Agent 面包屑模式下关闭当前会话后不断切到后台隐藏/历史恢复标签并自动唤醒的问题，关闭后直接回到欢迎页；同时在布局持久化与启动恢复阶段过滤无独立 worktree 且无存活 daemon 的普通 Agent 标签，避免历史标签跨重启累积，并同步修正后台标签关闭误切焦点、空态 `Cmd+W` 误关隐藏标签及欢迎页侧栏残留高亮问题。

### English

- **Quick column-name copy in Database Structure view**: Hovering a column row in the Table Structure view now reveals a one-click Copy button with brief check-icon feedback and a toast notification.
- **Fixed Agent close cycling through hidden historical tabs & layout accumulation**: Closing the active session in Agent breadcrumb mode now returns directly to the welcome view instead of stepping through and waking background/lazy-restored Agent tabs. Layout snapshots and startup restore also prune ordinary Agent tabs without an active worktree or live daemon, and fix background-close focus jumps, `Cmd+W` on empty states, and stale sidebar selection highlights.

## 1.5.7

### 新增与优化

- **数据库表数据「删除模式」**：数据表浏览工具栏新增删除模式入口，进入后支持左侧复选框多选记录（点击行切换、全选本页、反选、清空）并批量生成 `DELETE` SQL 经二次确认后事务执行；内置「条件删除 WHERE」输入框（支持列名自动补全与一键带入当前筛选），自动生成 `DELETE` SQL 并先通过只读 `SELECT COUNT(*)` 预校验命中行数后再二次确认执行；存在已选记录或未执行条件时，退出、按 `Esc`、切页或刷新均弹出二次提醒防止误操作。

### 问题修复

- **SSH 连接失败编辑主机后自动重连**：修复从连接失败提示面板点击「编辑主机」保存后不会按最新主机配置自动重连，以及手动点击「重试」仍复用旧连接参数的问题。

### English

- **Database Table Delete Mode**: Added a dedicated Delete Mode to the table data browser with a checkbox column for multi-selecting rows (click row to toggle, Select All, Invert, Clear) and batch `DELETE` SQL confirmation; also includes a conditional `DELETE WHERE` input (with column autocomplete and one-click copy from the active filter) that generates `DELETE` SQL and runs a read-only `SELECT COUNT(*)` dry-run preview before execution. Leaving Delete Mode with unchecked/unexecuted selections or conditions prompts for confirmation.
- **Auto-reconnect after editing a failed SSH host**: Saving a host edited from an SSH connection error overlay now automatically reconnects the pane in place using the updated host settings; clicking **Retry** also refreshes `SshTarget` from the latest saved configuration.

## 1.5.6

### 新增与优化

- **数据库表结构字段搜索与高亮**：表结构视图与表结构设计器支持 `Cmd+F`（macOS）/ `Ctrl+F`（Windows/Linux）及顶栏按钮唤起搜索条，支持大小写不敏感匹配列名、类型、默认值与注释，提供字符级高亮、当前命中行自动滚动定位、`Enter` / `Shift+Enter` 循环跳转与「仅显示匹配」筛选。

### English

- **Database table structure field search & highlighting**: Added `Cmd+F` (macOS) / `Ctrl+F` (Windows/Linux) and a toolbar search button to the Table Structure view and Structure Designer. Supports case-insensitive matching across column names, types, defaults, and comments with inline character highlights, auto-scrolling to the active match, `Enter` / `Shift+Enter` navigation, and a **Matches only** filter.

## 1.5.5

### 问题修复与优化

- **终端双击选中与右键路径复制增强**：修复终端双击左键误选中整行的问题，拆分为双击语义选中文件名/单词（支持按词拖选、宽字符对齐、跨软折行连选与 `terminal.word_separators` 自定义）与三击选中完整逻辑行；右键选中文件名或路径时自动补充「复制完整路径」与「复制相对路径」，并修复 Windows 驱动器路径（`C:\...`、`.\...`）的识别与拼接 `#6`。

### English

- **Terminal double-click filename selection & context-menu path copy**: Fixed double-clicking in the terminal selecting the entire line instead of the filename/word; added word-by-word drag expansion, logical wrapped-line selection on triple-click, wide-char alignment, and configurable `terminal.word_separators`. Right-clicking a selected filename or path now also offers **Copy full path** and **Copy relative path**, with full Windows drive/backslash path support `#6`.

## 1.5.4

### 新增与优化

- **顶部面包屑快速关闭入口**：Agent 对话及工具箱、端口转发、Homebrew 等面包屑顶栏新增当前会话/页面关闭按钮，收起或展开侧栏均可一键关闭。
- **Agent CLI 实时探测扩容**：打开「新建 Agent 任务」弹窗自动强制重扫并新增手动刷新按钮；Windows 实时读取注册表用户/系统 `Path` 并补齐 `npm` / `pnpm` / `bun` / `volta` / `scoop` / `Python Scripts` 与 `.ps1` 探测，macOS/Linux 补齐 `bun` / `volta` / `pnpm` / `fnm` / `nvm` / `asdf` / `mise` 等常见工具目录，刚安装的新 CLI 无需重启即可出现。
- **常用 Agent CLI 置顶与「更多」选择器**：「设置 → 外部 Agent」升级为统一的 CLI 与检测管理列表，支持查看安装状态、一键重新扫描与星标置顶常用 CLI；「新建 Agent 任务」弹窗与空白页优先平铺常用已安装 CLI，其余自动收纳进可展开的「更多」选择器（支持单选/多选）。

### English

- **Quick close button in breadcrumb titlebar**: Added a close button directly to the breadcrumb header for Agent sessions and navigator views (Tools, Ports, Homebrew) so active sessions can be closed in one click.
- **Live Agent CLI discovery across package managers**: Opening the New Agent Task dialog now automatically rescans installed CLIs (with a manual refresh button). Added live Windows Registry `Path` reading plus common bin directories (`npm`, `pnpm`, `bun`, `volta`, `scoop`, `nvm`, `fnm`, `asdf`, `mise`, `Python Scripts`, `.ps1`) so newly installed CLIs appear immediately without restarting.
- **Favorite CLIs & “More” selector**: Upgraded **Settings → External Agents** with installation status badges, rescan, and star-to-pin favorite CLIs. The New Agent Task dialog and landing view display pinned installed CLIs as primary chips while tucking remaining installed CLIs into an expandable **More** picker (supporting both single- and multi-select).

## 1.5.3

### 问题修复与优化

- **测试版更新通道稳定性修复**：解析 GitHub `releases.atom` 时通过零体积 `HEAD` 探测校验 `SHA256SUMS.txt` 是否已存在，自动跳过刚打标、CI 仍在构建中的纯 Git Tag；GitHub API 兜底路径同步过滤尚无资产的 Release，彻底解决构建窗口期误报“发布页上找不到对应的安装包”的问题。
- **GitHub Release 下载页优化**：重构为中英双语发布说明，按完整版 Full、基础版 Base 与离线扩展包分组呈现一键直链下载表格及选型说明，并补齐 macOS 首次打开 Gatekeeper 授权步骤（含一键终端命令与系统设置放行路径）、Windows SmartScreen 与 Linux AppImage 指引。

### English

- **Beta update channel reliability**: Probing `SHA256SUMS.txt` via a lightweight `HEAD` request when parsing GitHub `releases.atom` now skips bare Git tags still being built by CI; the GitHub API fallback also filters out releases with no assets, preventing false “installer not found” errors during build windows.
- **Bilingual GitHub Release download page**: Redesigned Release notes in both Chinese and English with direct download tables for Full, Base, and Offline Extension Packs, edition selection guidance, and step-by-step macOS Gatekeeper authorization (CLI + System Settings), Windows SmartScreen, and Linux AppImage instructions.

## 1.5.2

### 问题修复

- **工作区会话持久化修复**：修复工具箱、端口转发、Homebrew 与批量运维等非持久化标签页在保存布局时被误存为本地终端，导致每次重启自动多出幽灵终端并不断累积的问题；同步兼容复制标签、关闭恢复与移至新窗口操作。
- **退出确认弹窗统计优化**：退出确认弹窗改为仅统计活跃终端面板，并展示各模块分布明细（如主机终端、Agent、Docker），避免跨模块隐藏标签与非终端页混淆计数。
- **应用内更新稳定性增强**：发布流水线改为先以草稿模式上传全部安装包与校验清单再原子公开，消除旧版本自动更新在上传窗口期触发 404 的竞态；macOS 自动替换脚本补齐 `updates/update.log` 失败日志记录。

## 1.5.1

### 新增与优化

- **模块化场景预设、扩展引擎 v2 与双版本发布**：
  - 新增全能 / 开发 / 运维 / 极简四套场景预设与侧栏模块开关，并支持全能版与精简版双安装包产物及版本感知在线更新。
  - 升级扩展引擎 v2，支持 WASM 与原生 Sidecar 扩展、GitHub / Gitee / 自定义镜像数据源下拉切换、失败自动镜像回退、离线扩展包导入与异步卸载。
- **Windows Server 运维套件与多协议主机管理**：
  - 新增独立 `win-ops` 扩展（纯 Rust 内嵌 RDP 远程桌面 + WinRM/NTLMv2 协议），支持 Windows OpenSSH 盘符浏览、PowerShell 指标采集、事件日志、计划任务与 IIS 运维面板。
  - 重构新建/编辑主机弹窗为 **SSH / Windows RDP / Windows WinRM** 三协议模式，支持按协议真实探活、可复用凭据模板、侧栏与命令面板按默认协议自动分派，以及缺失 `win-ops` 扩展时的非阻塞引导与外部 RDP 兜底。
  - 新增多主机批量运维与集群巡检面板，支持分组筛选并行执行（自动适配 SSH/WinRM）及 Markdown/CSV 报告导出。
- **统一加密换机包与零服务器 E2EE 跨端同步**：
  - 新增「设置 → 同步与换机」分类，支持 `.shellax-bundle` 加密换机包（PBKDF2-HMAC-SHA256 + ChaCha20-Poly1305），一次性打包配置、凭据模板、密文、可选私钥（自动跨平台路径归一化）、命令片段、转发规则、查询、主题与扩展清单，新机导入支持按模块勾选、冲突策略与缺失扩展一键还原。
  - 新增本地同步目录（iCloud / OneDrive / Syncthing）、WebDAV（坚果云 / Nextcloud / NAS）与 Git 私有仓库三种零服务器端到端加密同步后端，以及本地自动备份与一键恢复。
- **智能命令补全引擎与终端高频手感升级**：
  - 命令历史改为延迟入库并自动过滤执行失败命令（OSC 133;D 退出码裁决 + 无集成 SSH 输出特征兜底 + 脏历史自愈）；排序算法升级为 Frecency + 同目录/同项目上下文 + Bigram 命令链 + 一次性命令降权 + 多词匹配与命令片段融合，下拉列表支持 `Shift+Delete` / 一键移除。
  - 重做终端内搜索条（支持粘贴、中文 IME、全屏高亮、正则/大小写/全词与滚动条命中刻度）；新增 OSC 133 命令区块跳转与一键复制输出、分屏临时最大化/还原（`Ctrl+Shift+Enter`）、真清屏清回滚与回到底部胶囊、Quick Select 键盘无鼠标快选及 `Cmd/Ctrl+Click` 本地文件路径直达。
- **常用命令编辑与开发运维工具箱增强**：
  - 常用命令支持 `{{name:default}}` 变量默认值、SQL / Shell 管道 / 多参数 CLI 一键格式化与语法高亮预览；新增/编辑页补齐变量语法提示、快捷插入胶囊与实时识别徽标，填写变量页新增实时替换高亮预览与回车直达执行。
  - 工具箱新增 JWT 解析验签、文本/JSON 对比、YAML/JSON/TOML 互转、Chmod 计算器、TLS 证书、DNS 查询与 HTTP 探活，支持工具侧栏右键关闭标签页；Agent 底栏排版进一步精简统一。

### 问题修复

- **配置安全与导入合并修复**：修复导出配置时 `ssh.proxy` 内嵌代理口令明文泄漏的安全隐患，补齐 `overlay_host()` 合并遗漏的主机扩展字段，并在 `config.toml` 解析损坏时自动留存原始备份。
- **工具箱与界面渲染修复**：修复新开工具页首帧双栏布局闪烁、长无空格哈希结果项截断缺提示以及部分网络/时间/加解密工具边界问题。

## 1.5.0

### 新增与优化

- **Obsidian 深黑下沉主题与全新默认深色外观**：
  - 新增 `Obsidian` 深黑下沉画布主题并设为默认深色主题，默认窗口调整为实色模式；重构侧栏与内容卡片边框、设置页色阶及浮层表面令牌，使外框与侧栏衔接更自然。
- **Agent 工作台全面重构**：
  - **项目与会话统一侧栏**：左侧栏整合实时会话与历史记录为按项目分组的统一列表，支持按项目「显示更多」、折叠搜索框、项目操作菜单与多色 Agent 品牌图标（Claude / Antigravity / Codex / Gemini / Grok / OpenCode），并以运行中、阻塞待确认与未读完成图标直观区分状态。
  - **右侧历史会话卡片**：新增按「今天 / 昨天 / 本周 / 更早」时间分组的历史会话停靠卡片，支持当前项目与全部项目切换、含归档与多 Agent 筛选、续接链折叠、单击行内预览以及双击/分屏/Worktree 一键恢复。
  - **默认欢迎页体验**：启动或切入 Agent 模块时默认停留在欢迎页，点击会话、历史记录或新建任务后再打开对应会话；精简底栏信息并支持点击直达历史会话。
- **模块化布局与标题栏现代化**：
  - 引入模块级布局配置与分模块右侧卡片记忆，右侧工具条仅展示与当前模块相关的卡片。
  - 导航型模块（Agent、Homebrew、工具箱、端口）在左侧栏展开时自动隐藏冗余顶部标签、展示上下文面包屑，收起侧栏后自动恢复顶部标签；标题栏右上角统一命令面板图标按钮，标签页升级为自适应宽度胶囊样式。
- **设置页与底部状态栏优化**：
  - 打开设置页时自动全宽纯净展示设置内容，临时隐藏左右工作区侧栏、底部面板与状态栏；支持再次点击顶栏齿轮图标切回工作区，按关闭快捷键直接关闭设置标签。
  - 统一底部状态栏上下留白与顶部标签栏对称，移除低频权限模式胶囊，并将右侧隐藏按钮改为悬停状态栏时显现。
  - 收敛 Homebrew 升级按钮、进程结束按钮、数据库单元格编辑条与 SFTP 空传输队列等行内噪音，改为按需或悬停展示。

### 问题修复

- **各 Agent 输出速率（`tok/s`）与 5h/24h 用量统计修复**：
  - 修复 Claude Code 多分块 `assistant` 响应与中间 `attachment` 行导致速率虚高或丢失，以及 5h/24h 用量重复累加的问题。
  - 修复 Codex 速率受中间流式输出行干扰、重复 `token_count` 事件重复计算以及 `cached_input_tokens` 双重计入的问题。
  - 修复 Antigravity 将用户阅读或异步系统消息等待时间误计入模型生成耗时的问题，收紧异常速率上限并升级历史缓存版本。
- **设置页与卡片渲染修复**：
  - 修复设置页根节点无圆角背景在四角外露以及左侧分类导航左下角露底的问题。
  - 移除停靠卡片外阴影，修复底部暗带与顶部圆角裁切问题。
- **纯净模式状态还原修复**：
  - 修复退出纯净模式后未正确还原进入前左侧栏展开态、右侧停靠卡片、底部面板及 Agent 底栏状态的问题。

## 1.4.4

### 问题修复

- **数据库表数据过滤输入框对齐修复**：修正表数据 `WHERE` 过滤框内边距与代码编辑器默认槽位叠加导致的文本垂直与水平错位问题，并同步对齐聚焦边框与等宽字体排版。
- **Agent 会话列表排序稳定性修复**：移除独立的「已打开」状态分组与打开态置顶权重，空闲会话归入「空闲」分组，避免打开或切换会话时引发会话行与项目分组跳动重排。

## 1.4.3

### 新增与优化

- **终端运行中任务探测与管理**：
  - Agent 工作台底栏新增运行中任务计数与交互弹窗，实时列出当前终端子树及脱离宿主运行（含 Antigravity 后台任务与 `nohup` / 后台启动进程）的守护任务，支持刷新、发送中断与停止/强杀任务。
- **待处理与已完成 Agent 标签页标识**：
  - 对应标签页在前置图标、标题文本、悬浮提示及尾部状态点上直观标识「等待输入」与「已完成 · 未读」状态，切入聚焦查看后自动消退。
- **界面选中态与弹窗排版规范化**：
  - 统一移除侧栏、文件列表、命令面板、设置导航及 Agent 会话列表的选中态边缘竖线指示条，并优化配额详情弹窗的自适应宽度与换行表现。

## 1.4.2

### 新增与优化

- **数据库模块体验优化**：
  - **新增行日期时间选择**：日期、日期时间及纯时间列支持使用选择器选取后自动回填格式值。
  - **侧栏吸顶与按库名搜索**：滚动数据库树时连接行吸顶固定，搜索框支持匹配已加载的数据库与模式名称。
  - **WHERE 字段补全**：数据筛选输入框支持补全当前表字段名与常用 SQL 条件关键字。
  - **SQL 查询布局与单句运行**：编辑器默认占比提升，每条语句首行左侧提供独立运行图标，查询出数据后平滑过渡为对半高度并保留手动拖拽比例；查询结果支持一键复制为 Markdown 表格。

### 问题修复

- **Agent 面板稳定性加固**：修复 Windows 路径缩写时的非 ASCII 字节切片越界风险，避免渲染期同步重绘并延迟模块切换配置的写入时机，配合启动 panic 日志刷盘提升诊断与容错能力。

## 1.4.1

### 新增与优化

- **新建 Agent 任务弹窗支持单选/多选切换**：默认采用单选模式切换目标 Agent，选择区右侧新增「多选」开关，开启后支持多选并行扇出，关闭时自动收敛为单选。
- **Agent 底栏模型与输出速度展示优化**：
  - 支持在模型详情弹窗切换状态栏展示模式（模型 / 速度 / 全部），并在弹窗内实时刷新输出速度与本轮耗时。
  - 改用毫秒级文件修改时间，提升亚秒级轮次输出速率计算精度。

## 1.3.22

### 新增与优化

- **数据库模块体验优化**：
  - **侧栏搜索**：搜索库名、表名时只展示匹配的库、表与分组，并高亮命中文字。
  - **新增行弹窗**：新增数据改为弹窗逐列填写（留空使用默认值），可「加入暂存」或「添加并提交」。
  - **删除与刷新提示**：含删除的提交需二次确认；提交后自动刷新并提示结果；表右键菜单新增「删除表」，清空表后自动刷新已打开的数据标签。
  - **筛选布局**：`WHERE` 筛选独立成行，顶部工具栏更清晰。
- **Agent 会话**：从终端屏幕识别当前模型名并显示推理强度。

### 修复

- **修复 vim 中 `Home` / `End` 键无效的问题**（#5）：这两个键现在会随应用光标模式（DECCKM）切换编码，与方向键一致。

## 1.3.21

### 新增与优化

- **界面隐藏开关与「纯净模式」**（#3）：
  - **纯净模式（`Ctrl+Shift+Z`）**：标题栏右上角设置齿轮旁新增一键切换按钮，开启后自动收起左侧栏与模块图标条、隐藏右侧工具图标栏、底部目录栏、全局状态栏及终端分屏悬浮按钮；在纯净模式下重新展开左侧栏时仍完整展示所有模块入口，退出后恢复各项独立设置。
  - **细粒度显隐开关**：在「设置 → 外观 / 终端」新增「收起左侧栏时隐藏图标栏」「隐藏右侧工具图标栏」「显示底部状态栏」「显示分屏悬浮操作按钮」独立开关，并在右侧工具栏底部、目录栏与全局状态栏右端增加快捷隐藏按钮。
- **终端命令推荐全面优化与 `Tab` 补全修复**（#3）：
  - **当前目录上下文优先与脚本补位**：历史记录新增工作目录（`cwd`）上下文，按「当前目录历史 → 当前目录脚本/可执行文件（`./` 与 `bash`/`sh`/`python`/`node` 等触发）→ 跨目录通用命令」分层推荐，并屏蔽其他目录的相对脚本命令，避免跨目录误推荐（如在其他目录运行过的 `bash install.sh`）。
  - **本地 & SSH 异步目录缓存**：本地终端与 SSH 会话均在后台异步刷新当前目录脚本列表（SSH 复用已有共享连接且不触发认证提示），弹窗中以时钟/文件图标区分历史命令与目录脚本，绝不阻塞键盘输入。

### 修复

- **修复终端 `Tab` 键重复发送与默认劫持 Shell 补全的问题**（#3）：
  - 修复 `gpui` 按键拦截器与 `Capture` 阶段重复派发导致每次按 `Tab` 发送两次 `\t` 的问题；将行内灰色建议的默认采纳按键从 `both` 调整为 `right`（仅 `→` 采纳），把 `Tab` 完整留给 Shell 原生文件名补全；未选中历史候选行时按 `Tab` 自动收起弹窗避免遮挡补全列表。
- **修复 SSH 下使用 `Tab` 补全或粘贴后命令未记入历史的问题**（#3）：
  - 为 `InputTracker` 增加提示符前缀锚点（`anchor`），在无 `OSC 133` 的远程 SSH 会话中使用 `Tab` 补全、方向键编辑或粘贴后，仍可准确采集完整命令并写入历史（密码等无回显提示符依然保持安全隔离）；同时收紧下拉匹配排序噪音并确保远端历史导入不会覆盖新近执行的记录。

## 1.3.20

### 新增与优化

- **Agent 工作台底部状态栏与会话列表全面重构**：
  - **上下文去圆环化**：将底部状态栏与左侧会话列表中的迷你圆环替换为纯 `div` 绘制的**水平微进度条**（`ui::micro_bar`），视觉辨识度更高并与「上下文构成」弹窗分段条风格统一；会话列表中的上下文条移至第二行右侧（对齐时间下方），为会话标题留出更宽裕空间。
  - **订阅额度与 5h 用量展示（优先 Antigravity，兼容 Claude Code / Codex）**：
    - 接入 Antigravity 官方只读命令 `agy -p "/usage" --output-format json`，后台异步获取 `Gemini Models` 与 `Claude and GPT models` 分组的 **5h / Weekly 剩余百分比与重置倒计时**，底栏自动匹配当前模型分组展示剩余微进度条，点击弹出「订阅额度与用量」卡片（支持手动刷新与近 5h/24h 本地 Token 汇总）。
    - 原生解析 Codex JSONL `rate_limits`（5h / 7d），并支持 Claude Code `/usage` 终端状态抓取。
    - **自动区分订阅与 API 模式**：检测 Claude（`ANTHROPIC_API_KEY` / `ANTHROPIC_AUTH_TOKEN` / `ANTHROPIC_BASE_URL` / `apiKeyHelper`）、Codex（`OPENAI_API_KEY` / 自定义 `base_url`）及 Antigravity（`GEMINI_API_KEY` / `authMethod`）的 API 调用配置；API 模式下自动隐藏订阅额度条并跳过配额轮询。
  - **模型、速度与服务商合一弹窗**：将原底部栏分散的模型名、输出速率与服务商状态合并为一个紧凑可点击的模型徽标（运行中显示旋转态），点击弹出模型详情卡，集中展示服务商、计费方式（订阅 / API）、模型 ID、上下文窗口、输出速度（`tok/s` 及上轮输出 token/耗时）与模型简介。
  - **底部栏 Git 分支提交记录弹窗**：点击底部栏分支名可弹出当前仓库的 Git 提交记录卡片，展示工作区未提交文件数与最近 20 条 commit（短哈希、标题、作者、引用标签、相对时间），支持手动刷新及点击复制 commit hash。
- **修复 `/clear` 后上下文默认窗口回落 200K 的问题**：
  - 当会话刚执行 `/clear` 尚未产生新回复且无明确窗口元数据时，上下文默认窗口调整为 `1M`（有明确窗口大小的模型仍按实际窗口显示）。

## 1.3.19

### 新增与优化

- **全场景 SFTP 拖拽上传支持**：
  - **右侧「目录」快捷卡片**：支持从系统文件管理器直接拖入多文件或文件夹到当前目录或列表中的具体子文件夹，支持递归上传与同名冲突队列处理（覆盖 / 跳过 / 保留副本 / 后续全部应用）。
  - **双栏 SFTP 浏览器**：支持将系统外部文件及对侧面板文件直接拖放到列表中的具体子文件夹行并高亮指示，完善拖入悬停高亮与未连接状态提示。
  - **SSH 终端窗格**：支持拖入本地文件后通过底部确认卡片一键上传至当前远程工作目录（`cwd`，同名自动保留副本并刷新右侧目录栏）或插入转义路径；本地终端拖入直接插入转义路径。
- **社区反馈与发布包规范完善**：
  - **设置页反馈与 Star 入口**：在「设置 → 通用」与「设置 → 关于」新增统一的开源仓库卡片，提供 `AGPL-3.0` 标识、仓库直达链接、**反馈建议**（GitHub Issues）与 **点个 Star** 快捷入口。
  - **GitHub Issue 表单模板**：新增 Bug 反馈与功能建议结构化模板并禁用空白 Issue，便于快速定位系统环境、版本与涉及模块。
  - **Release 安装包带版本号命名**：Windows / macOS 发布产物统一采用 `ShellAX-v<版本>-...` 命名，并同步适配应用内自动更新与本地打包脚本。

## 1.3.18

### 新增与优化

- **本地终端提示符主题检测与 4 套零依赖内置样式**：
  - 启动本地终端、首次引导向导及设置页时，纯只读检测默认 Shell（`zsh` / `bash` / `pwsh` / Windows PowerShell 5.1 / `cmd.exe`）是否已配置 `Starship`、`Oh My Posh`、`Oh My Zsh`、`Powerlevel10k`、`posh-git`、`Clink` 或自定义 `PS1`/`PROMPT`；若已配置则默认自动让位，不覆盖用户原有环境。
  - 针对未配置提示符主题的旧版 Windows 与新装 macOS，内置 **Pure 极简**、**Capsule 胶囊**、**DevOps 工程**、**Classic 经典** 4 套 ANSI 16 色预设（随深浅主题自动适配，通过纯文件读取 `.git/HEAD` 展示分支并兼容 Git worktree，无需拉起外部 `git` 进程、无需修改本机配置文件）。
  - 在首次启动向导与「设置 › 终端」提供实时终端效果预览、覆盖已有主题开关以及 `Starship` / `Oh My Posh` 安装命令快捷复制；老用户打开无主题的本地终端时会在顶部显示一次性可关闭的推荐提示条。
- **Agent 上下文窗口识别扩展**：
  - 支持识别 Claude `opus-4.7`、`sonnet-4.7`、`fable-5`、`haiku-5` 与 `[1M]` / `[512k]` 括号后缀上下文规格，并从 `~/.claude/settings.json`、`settings.local.json` 与环境变量动态读取模型窗口大小。

## 1.3.17

### 修复

- **彻底修复窗口高度受限时模态弹窗底栏按钮被裁切的问题**：
  - 在 [ui.rs](src/ui.rs) 新增统一可滚动主体容器 `ui::dialog_body`（`flex_1 + min_w_0 + min_h_0 + overflow_y_scroll`），并在 `ui::card` 补充 `min_w_0` / `min_h_0` 收缩约束，使弹窗主体在视口受限时自动纵向收缩并滚动，底栏操作按钮始终完整固定在底部可见。
  - 将「保存常用目录 / 更换图标 / 导入」等侧栏弹窗（`sidebar.rs`）、SSH 认证 / 主机指纹 / 工具审批 / 退出及更新确认弹窗（`main.rs`），以及数据库新建与导入导出、SQL / Mongo / Redis / MCP / Docker 确认与执行弹窗全部统一迁移至 `ui::dialog_body`。

## 1.3.16

### 修复

- **修复 Claude Code 执行 `/clear` 与 `/context` 后底部上下文（`ctx`）未同步切换而停留在旧会话的问题**：
  - 在终端视图记录显式清屏（`/clear`、`/new`、`/reset` 按键或粘贴提交）的旧 `session_id` 与清屏时间戳，阻止实时会话同步在磁盘新会话尚未生成时因旧屏幕/OSC 标题残留而回绑到清屏前的旧会话；对刚完成 `/clear`、带有 `ctx_reset` 标记但尚无提示词的新会话也支持即时绑定。
  - 支持在未触发 hooks 且旧会话无 `continued-in` 指针的情况下，识别同工作区内旧屏幕特征已清除的已绑定窗格，并依据屏幕新提示词或唯一匹配的 `/clear + Context Usage` 切换至新会话。
  - 补充解析 Claude Code `/context` 生成的 `isMeta: true` Markdown 摘要（`## Context Usage` 中的 `Model` 与 `Tokens`），在首轮 assistant 回复完成前即可准确更新上下文用量，并避免把 `/context` 输出计入对话正文估算。

## 1.3.15

### 修复

- **修复开启动画时所有模态弹窗底栏按钮被裁切与宽度被异常压缩的问题**：
  - 将视口 95% × 92% 限宽限高约束从 `ui::card` 上移至 `ui::modal` 的直接子节点，并在 `chrome::pop_in` 动画包装层透传父级尺寸约束（`max_w_full` / `max_h_full` / `min_w_0` / `min_h_0` + 纵向 flex）；`ui::card` 改为相对于外框满幅约束。
  - 修复 SSH 密码验证、确认框等普通弹窗在动画包装下把百分比限高解析为自身自然高度的 92% 而裁掉底部「取消 / 连接」按钮的问题，同时保持小窗口下长表单与固定大面板弹窗的自适应限高滚动。

## 1.3.14

### 新增与优化

- **全局界面质感重构、9 套深浅主题与 macOS 液态玻璃层次校准**：
  - 全面精调 **Light / Dark / Catppuccin Latte / Catppuccin Mocha / ShellAX Daylight / ShellAX Midnight** 配色，并新增 **Linear Carbon / Linear Paper / Tokyo Night** 三套内置主题（共 9 套内置主题，支持「跟随系统」双色分割缩略图）。
  - 接入 macOS 原生 `NSGlassEffectView` 与窗口外观同步（`sync_window_appearance`），校准外框 `chrome_bg` → 侧栏 `panel_bg` → 设置卡片 `settings_card_bg` → 主卡片 `card_bg` 单调透明阶梯，消除浅色模式下两侧/设置区比外框更暗灰的衔接断崖与窄缝割裂，提升边缘未选中图标可读性。
  - 修复所有模态弹窗、下拉菜单与悬浮栏因半透明导致的底层文字鬼影穿透（`overlay_card_bg` 统一采用 100% 实心抬升表面并配合背景压暗遮罩 `modal_scrim_bg`）。
- **工具箱专属化工作台与全业务交互深化**：
  - **工具箱（Toolbox）**：按功能属性重构正则（内联修饰符 + 预设 + 替换对比）、时间戳实时仪表盘、Cron 五域可视化拆解预设、色彩对比双预览、单位换算自动复位、生成器快捷规格与自动出值、单行查询精简条、对称加密双列 Key/IV 生成与 WebSocket 状态联动等 9 类专属工作台；支持目录分类筛选、折叠展开与整行点击复制反馈。
  - **数据库 / Redis / Docker / Homebrew / 端口转发**：
    - 数据库新建弹窗引擎选择升级为 **4 列品牌图标矩阵**并修复选项截断；数据库与 Redis 支持侧栏单击展开箭头直连，数据表新增「SQL 查询」联动、SQL 美化、分页加载与状态栏排序胶囊；Redis 支持内联 `dbN ▾` 逻辑库切换、类型过滤、TTL 快捷预设与 INFO KPI 搜索。
    - Docker 新增容器/镜像/端口实时筛选与语义着色日志复制；Homebrew 顶置更新、已安装筛选与安装入口；端口转发升级为独立一级模块，提供按 SSH 主机分组侧栏、常用服务预设及活动栏运行计数角标。
- **全局顶部悬浮 Toast 通知、控件自适应与会话恢复加固**：
  - 新增统一顶部居中悬浮 **Toast** 通知体系（支持 `Loading` 加载态、`SSH` 四步诊断实时进度、数据库/Redis/Docker/AI 测试反馈、自动倒计时消失与 `×` 手动关闭），替换藏于表单底部的内嵌提示。
  - 全局分段控件 `ui::segmented` 支持窄容器自动折行，所有核心模态窗支持视口自适应限高滚动与右上角关闭按钮；设置页统一主题选择矩阵、分组卡片底色表面（`settings_group_bg`）并清理紧邻间距错位。
  - 增强 Agent 会话结构化持久化恢复与按模块记忆激活标签（`agent_session` 与 `active_by_module`）。

## 1.3.13

### 新增与优化

- **点击上下文用量展示详细分类构成弹窗（Context Usage）**：
  - 点击 Agent 工作台底部状态栏 `ctx` 指标、左侧会话列表行的 `ctx` 圆环，或通过会话右键菜单「查看上下文构成」，即可弹出上下文构成明细卡片：展示当前模型、总占用比例与精确 Token 数、多段彩色堆叠进度条（悬停查看单段数值），以及各分类色块明细、空闲空间与自动压缩预留。
  - 新增按需流式分析与 `(mtime, size)` 缓存（不增加日常列表扫描开销），内置 CJK 感知 Token 估算并与真实 API 用量严格对齐：
    - **Claude Code**：基于 `api-request-shape` 与去重 `attachment` 拆出 `系统提示词`、`工具定义`、`规则与记忆`、`技能列表`、`MCP 与动态工具`、`子智能体定义` 及当前轮次 `对话与工具调用`（含对话轮数与工具输入输出估算）。
    - **Antigravity（`agy`）**：优先读取 `transcript_full.jsonl`（或 `transcript.jsonl`），拆分基础系统与工具底座、`规则与记忆` 及 `对话与工具调用`，同步适配 `CHECKPOINT` 压缩边界。
    - **Codex**：拆分 `规则与记忆`（`developer`/`system`/`<INSTRUCTIONS>`/`<environment_context>`）与 `对话与工具调用`。
- **柔和半透磨砂背景与高对比度界面层次**：
  - 默认窗口透明度设为 `0.90`（可在 **设置 → 外观 → 窗口透明度** 在 `0.5–1.0` 间自由调整，设为 `1.0` 恢复完全不透明）。
  - 统一外框层（`chrome_bg`）、卡片层（`card_bg`）与卡片底栏（`bar_bg`）透明度联动：macOS 开启系统原生高斯磨砂（`Blurred`）呈现通透而不失字迹锐利的磨砂玻璃质感；移除终端画布与空状态页的多层重复叠涂以透出真实半透层次，并将吸顶分组头、分段控件选中态等元素切换为实心底（`solid_card_bg`）避免滚动重影。

## 1.3.12

### 修复与优化

- **精准化 Agent 会话列表与底部栏上下文用量（`ctx`）统计，修复压缩与清除不生效问题**：
  - 统一列表与底部栏（`agent_center_bar`）数据源为同一解析链路（`resolve_context`）：优先采信对应会话 Transcript 的精确 token 账本；仅在无本地记录（如远端 SSH）时回退至严格的底部状态栏抓取，并在压缩/清除后尚无新回合时抑制从旧屏幕滚动输出回填，底部栏同步展示精确占用与窗口比例（如 `ctx 70% · 701k/1M`）。
  - 完善 Claude Code、Codex 与 Antigravity（`agy`）的压缩与清除边界解析：
    - Claude Code 识别 `compact_boundary` / `microcompact_boundary`、`isCompactSummary` 及 `local_command`（`/clear`、`/compact`），清除归 `0%`、压缩清空旧峰值并跟随最新模型上下文窗口（忽略 `<synthetic>` 占位模型），同时支持 `continued-in` 会话链自动重绑，并将尾部扫描扩展至最高 `2MB`，避免大文件末尾的 `api-request-blob` / 快照导致回退至第 1 轮上下文；缓存版本号升级至 `4` 自动重建旧缓存。
    - Codex 识别 `compacted` / `context_compacted` 重置事件并支持动态尾读扩展。
    - Antigravity（`agy`）新增按 `(mtime, size)` 增量缓存解析 `brain/<id>/.system_generated/logs/transcript.jsonl`，依据 `PLANNER_RESPONSE`（`input_tokens + cache_read_tokens`）与 `CHECKPOINT`（压缩摘要用量）计算实时上下文占用。
  - 修正屏幕状态栏抓取规则（`screen_context_usage`）：仅扫描末尾 8 行非空状态栏，优先匹配 `used/window` 显式比例，自动将 `context left` / `remaining` / `until auto-compact` 等“剩余比例”换算为实际已用比例（`100 - N`），过滤 `/context` 分类明细与单轮思考/流式输出 token 计数器（如 `↓ 2.5k tokens`、`Thought for ...`）。
  - 提升实时同步速度与会话重绑能力：活跃分屏每 3 秒按 `(mtime, size)` 轻量单文件刷新；在终端提交 `/clear`、`/new`、`/reset` 或 `/compact` 时立即解除旧绑定或触发刷新；Claude Hook 补充 `PreCompact` / `PostCompact` 生命周期事件并在 `ReportAgent` 到达时即时刷新。

## 1.3.11

### 修复与优化

- **修复多选 Agent 创建时的图标错配、会话标题不更新与列表合并问题**：
  - 为每个 Agent 分屏持久化启动目标身份（`launched_agent_id`），并在 macOS 原生 Hardened Runtime / 版本号软链进程（如 `~/.local/share/claude/versions/2.1.318`）中通过 `proc_pidpath` 回退识别真实 CLI 名称，修复多选创建后 Claude Code 图标退化为终端符号、停顿或滚动后图标丢失的问题（同步兼容 Windows ConPTY）。
  - 为新建的 `claude` 会话自动注入 `--session-id <uuid>` 实现零延迟确定性关联，并将实时会话绑定（`sync_live_agent_sessions`）扩展至 Claude Code、Codex、Antigravity 等全部 Agent；同时移除未填任务名时向 `Tab.name` 写入随机分支词（如 `brave-cloud-0a08`）的逻辑，对话开始后侧边栏、历史列表与标签页立即合并并更新为真实提问/生成标题，补全 Claude `custom-title` 历史解析。
  - 修复 Claude Code 2.1.x 双点动画（`✻ Fulling..`）及单分割线底部输入框（`───` + `❯`）的状态识别，提升对话进行中的后台历史增量同步与左侧列表刷新及时性，并支持左右分屏点击切换焦点时同步侧边栏选中高亮与标签标题。
  - 完善上下文圆环优先级（优先采用 JSONL 精确计算的总上下文百分比，不被屏幕单轮输出 Token 数覆盖），并扩展 OSC 状态旋转前缀清洗字符。

### 调整

- 顶部标签栏不再显示冗余的运行状态标签（如 `● Antigravity 运行中`），保留完整宽度展示会话标题。
- 新建 Agent 任务弹窗不再默认勾选 Git Worktree（仅在手动勾选后按需启用）。

## 1.3.10

### 优化

- **彻底解决 Windows 下会话列表滚动掉帧卡顿**：
  - 将 `ui::ring` 上下文进度圆环从 `paint_path` 矢量路径改为 GPU Sprite Atlas 缓存的单色 SVG 遮罩，消除 Windows `wgpu`/DX12 渲染器下因逐行圆环打断主渲染通道而反复触发的全屏 4x-MSAA 中间纹理清空与解析。
  - 将会话列表抽离为独立的 `AgentListView` 实体并采用精确前缀高度二分裁剪虚拟化，滚轮/触控板滚动仅局部重绘可见的十余行，完全不再触发顶层 `Root::render()` 整窗重建，解决首帧未测量项滚动卡边问题。
  - 消除渲染路径中的所有同步子进程与磁盘扫描：新增零子进程的 `.git/HEAD` 纯内存缓存读取（替代渲染帧同步拉起 `git.exe`），为 `%PATH` Agent CLI 探测、项目目录名解析与目录存在性检查增加内存缓存，并将 Windows 本地终端工作目录探测改为后台线程异步刷新。

## 1.3.9

### 优化

- **Agent 工作台列表虚拟化**：将历史会话列表重构为基于 `gpui::list` 的虚拟滚动与扁平项目树渲染，仅构造和绘制当前视口及缓冲区内的行卡片，解决会话较多时滚动卡顿掉帧的问题。
- **缓存分组快照与状态计算**：在 `AgentHub` 中缓存项目分组、筛选计数与扁平列表快照，滚轮滚动与窗口重绘期间不再重复克隆历史会话、重建分组树或反复扫描全部终端屏幕。
- **按需绘制与动画限频**：为 `ui::ring` 进度圆环增加视口裁剪判断以跳过屏幕外 CPU 路径三角剖分，将 `ui::tip` 的长文本省略推迟到 Tooltip 打开时计算，并将旋转与呼吸脉冲动画限制在 30fps，同时避免后台扫描无变化时的无效界面刷新。

## 1.3.8

### 新增

- 新增独立的 **Agent 工作台**（左侧活动栏独立入口）：支持扫描本地 Claude Code、Codex 与 Antigravity（`agy`）历史会话，直接恢复或一键新建至独立 Git worktree 中并发开发。
- 会话列表按项目目录分组并支持在滚动时自动吸顶固定当前目录，支持选择本地目录加入；各项目内部按状态（待处理、运行中、已完成、已打开、空闲、默认折叠的已归档）分组并支持右键/行内归档与还原。
- 顶部支持按 Agent 类型下拉统计筛选与关键字检索，并随正在运行及本地会话实时更新计数。
- 支持对话自动命名回显：新建空白任务或快速发起会话后，标签页与侧边栏会先回显首条用户提示词，待 CLI 生成标题（如 Antigravity 会话摘要）后自动同步更新；手动重命名标签页后会保留自定义名称。
- 为 Claude（小人偶）、Antigravity、Codex、Gemini、Grok 与 OpenCode 配备独立矢量品牌图标，侧边栏、底部状态栏与会话卡片统一以圆环进度展示上下文 / Token 用量。
- 扩展多 Agent 状态检测清单与远端/本地策略审批服务及 `shellax-cli` 配套命令支持。

### 调整

- 运行中会话采用标题旁连续旋转指示器与状态点呼吸脉冲动画，去掉左侧竖条保持图标列上下对齐。
- 取消 `F1` 默认打开关于/设置页面的全局快捷键绑定，避免与终端内 CLI 工具冲突。
- 移除原设置页主机下的托管 Agent 冗余配置项，统一收口到 Agent 工作台。

### 修复

- 修复 Antigravity CLI（`agy`）状态检测规则与实时通知刷新逻辑，返回提示符后实时切换回“空闲”而不是停留在“运行中”或“未知”。
- 修复 `claude-opus-5`、`claude-sonnet-5` 等 `1M` 长上下文窗口模型的占比计算，解决历史会话圆环显示超过 `100%` 的问题。
- 修复设置页通用设置中“在另一台电脑上使用”卡片标题的内边距与对齐异常。

## 1.3.7

### 新增

- MySQL 新建数据库时弹出对话框，可以选择字符集和排序规则。列表从当前服务器读取，输入关键字可以筛选；默认使用 `utf8mb4` 和该服务器上的默认排序规则。
- 数据库可以转储 SQL 文件。勾选要导出的表和视图，并选择是否包含结构、数据和 `DROP`。视图只导出结构。导出过程显示当前对象和已写入行数，可以停止。
- 数据库可以运行 SQL 文件。语句在这个库里逐条执行，出错即停，并显示失败的那条语句。已经执行成功的语句不会自动回滚。只读连接不能运行。

### 修复

- 侧边栏里的 AI 对话不再把 1M 上下文认成 200k。统计用量时遇到中文记录，不再把界面打崩。
- 上下文进度环快要画满时不再中断绘制。
- 新建数据库时，字符集和排序规则的下拉列表浮在表单上，不再把对话框撑高。

## 1.3.6

### 新增

- 网络工具增加「延迟测试」：对一个地址的一个端口做几次 TCP 连接，显示解析耗时以及最小、平均、最大延迟。
- SFTP 传送同名文件或文件夹时，可以选择覆盖、跳过或保留两者；一次传多个时，可以让后面的条目沿用这次的选择。
- SFTP 可以只读查看本机或远端文本文件，打开方式和目录里的「查看」相同。
- SFTP 支持勾选多选。打开后，勾选框在图标前面；点名称或勾选框都会切换这一项。
- SFTP 在列表空白处或「..」上右键，可以新建文件夹、刷新、多选、全选，以及粘贴到当前目录。
- 目录路径栏在复制按钮后增加「前往」。点击后，在这块目录对应的终端里执行切换目录。

### 调整

- SFTP 里的删除、重命名、修改权限、复制、剪切和粘贴都留在当前窗口，不再把命令填进终端。
- SFTP 右键不再提供 `tail`、`grep`、`less`、`diff`、压缩、解压和 `chmod +x`。这些命令仍留在终端的右键菜单里。
- 新的传送会从头写入已有文件。只有队列里暂停或失败后点「继续」，才从已有字节接着传。
- 每个文件传送完成后刷新目标目录，刷新时保留当前列表，新结果回来再替换。

### 修复

- 发布构建的 macOS 任务改用 macOS 15 运行器。
