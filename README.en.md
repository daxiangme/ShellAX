<p align="center">
  <img src="assets/brand/shellax-icon.svg" alt="ShellAX" width="128" />
</p>

# ShellAX

[中文](README.md) · [Download](https://github.com/daxiangme/ShellAX/releases) · [Screenshots](#interface) · [Build](#build) · [Changelog](CHANGELOG.md) · [LINUX DO](https://linux.do/)

[![Release](https://img.shields.io/github/v/release/daxiangme/ShellAX?style=flat-square)](https://github.com/daxiangme/ShellAX/releases)
[![License](https://img.shields.io/github/license/daxiangme/ShellAX?style=flat-square)](LICENSE)
[![Built with Rust](https://img.shields.io/badge/Rust-GPUI-orange?style=flat-square)](https://github.com/daxiangme/ShellAX)
[![Platforms](https://img.shields.io/badge/Platform-Windows%20%7C%20macOS%20%7C%20Linux-blue?style=flat-square)](#install)

**ShellAX** is a cross-platform terminal and infrastructure workbench powered by **Rust + GPUI** native GPU rendering (not Electron or WebView). One native window combines **Terminal / SSH**, an **Agent Workbench**, **SFTP**, **12 databases (including Dameng) with Database MCP**, **Redis**, **Docker**, **Homebrew (macOS)**, **Port Forwarding**, and **50 built-in utilities**.

### Highlights
- **Native & Fast**: Hardware-accelerated Rust + GPUI UI with frosted glass translucency (native `NSGlassEffectView` on macOS) and a one-click **Clean mode (`Ctrl+Shift+Z`)** plus per-bar visibility toggles.
- **Built for AI Coding Agents**: Scans Claude Code, Codex, and Antigravity sessions; tracks exact `ctx` context breakdowns, 5h/weekly subscription quotas, output speed, and parallel Git worktree tasks with policy & audit controls.
- **All-in-One Ops Workbench**: Pooled SSH with drag-and-drop uploads, two-pane SFTP, MySQL/PostgreSQL/Dameng/SQL Server/ClickHouse/MongoDB + Database MCP, Redis, Docker, port forwarding, and 50 sandboxed Wasm utilities.
- **Directory-Aware Suggestions**: Prioritizes history from the current working directory, suggests matching scripts in `cwd` (`./` and `bash`/`sh`/`python`/`node`), suppresses cross-directory relative script noise, and leaves `Tab` for native shell completion (`→` accepts inline suggestions by default).
- **Local-First Security**: Key passphrases and API keys stay in the OS keychain (or encrypted fallback), never in plain config files; secrets are redacted before leaving the machine.

> **Platforms**: Ready-to-run installers for **Windows x64** and **macOS (Apple Silicon)**; **Linux** (X11 / Wayland + system tray) builds directly from source via `cargo build --release`. See [CHANGELOG.md](CHANGELOG.md) for release history.

## Interface

> The screenshots below show the Chinese UI; you can switch the interface between English and Chinese anytime in Settings → General.

<img src="assets/screenshots/agent-workbench.png" alt="Agent Workbench" width="100%" />

**Agent Workbench**: sessions grouped by project directory, horizontal context micro-bars (`ctx`), and the status-bar Subscription Quota & Usage popover, model speed badge, and Git branch indicator.

<img src="assets/screenshots/terminal.png" alt="Hosts and SSH terminal" width="100%" />

**Hosts & SSH Terminal**: host tree on the left, SSH session with live path/CPU/memory/disk/load/latency strip along the bottom (drag-and-drop local files to upload directly to the remote `cwd`), and **Host tools** live monitoring & process control on the right.

<img src="assets/screenshots/database.png" alt="Database and Database MCP" width="100%" />

**Database & Database MCP**: schema/table/query tree on the left, paged data grid in the center, and **Database MCP** per-database/table access control on the right.

<img src="assets/screenshots/sftp.png" alt="Two-pane SFTP" width="100%" />

**Two-pane SFTP**: local-to-remote or remote-to-remote transfers, drag-and-drop from the OS file manager or opposite pane directly onto subfolders, and a bottom transfer queue with resume support.

<img src="assets/screenshots/toolbox.png" alt="Built-in Toolbox" width="100%" />

**Built-in Toolbox**: 50 utilities across 10 categories with dedicated workbenches (color converter, Crontab breakdown, network latency probe, JSON-to-TypeScript, and more) and one-click row copy.

<details>
<summary>More screenshots (macOS Homebrew & Terminal prompt settings)</summary>

<img src="assets/screenshots/homebrew.png" alt="Homebrew" width="100%" />

**Homebrew (macOS only)**: pinned outdated packages and service status, with All / Formulae / Casks filtering and batch or single upgrades.

<img src="assets/screenshots/settings-terminal.png" alt="Terminal prompt settings" width="100%" />

**Settings (18 categories)**: 4 built-in zero-dependency local prompt styles (Pure, Capsule, DevOps, Classic) ready out of the box when Starship or Oh My Posh is not configured.

</details>

## Features

### Modules on the left
The activity bar switches modules. Each module keeps its own tabs and remembers the last active tab. Click the current module again to collapse its tool window.

| Module | What it does |
|---|---|
| **Hosts / Terminal** | Host tree and terminals: a local shell and SSH sessions. The path bar and CPU, memory, disk, load, and latency appear only in this module |
| **Agent Workbench** | Scan and resume local coding-agent sessions, run parallel Git worktree tasks, and inspect context breakdown and subscription quotas |
| **SFTP** | Two-pane file manager. Each side is this computer or any saved host |
| **Database** | Connections, table browsing, and a SQL editor, plus a document browser |
| **Redis** | Key tree, typed viewers and editors, and a console |
| **Docker** | The local engine, or an engine reached through SSH |
| **Homebrew** | macOS only. Manage installed formulae, casks, and services; upgrade, uninstall, or search and install |
| **Ports** | Port forwarding grouped by SSH host, with common service presets and an activity-bar running-count badge |
| **Tools** | 50 built-in utilities, plus downloadable WebAssembly extension packs |

The bottom tool window has two tabs: **Transfers** and **Execution log** (what each module has run).

### Agent Workbench
- **Multi-agent session scanning & resume**: automatically scans local **Claude Code**, **Codex**, and **Antigravity (`agy`)** history; groups by project directory (with sticky folder headers, state groups, and collapsible archive), filters by agent type and keyword, and updates tab titles automatically from prompts/summaries.
- **Parallel Git worktree tasks**: launch a task into an isolated Git worktree with one click (supporting multi-agent fan-out and an optional companion terminal), then finish and clean up safely after dirty-state and diff-stat checks.
- **22 CLI agent state manifests**: built-in detection rules under `agents/` (Claude, Codex, Antigravity, Gemini, Cursor, Grok, Cline, Devin, OpenCode, Kimi, Qwen, and more) distinguish idle, working, and waiting-for-approval states in real time, with desktop notifications and configurable approval timeout handling.
- **Context micro-bars & Context Usage breakdown (`ctx`)**: horizontal micro-bars in both the status bar and session list track exact context usage from session transcripts (handling `/clear` and `/compact` boundaries). Click `ctx` to open the **Context Usage** segmented breakdown popover (system prompt, tool definitions, rules & memory, skills, MCP, conversation/tool calls, and auto-compact reserve).
- **Subscription quota & 5h usage tracking**: automatically distinguishes subscription vs. API-key billing; fetches Antigravity (`agy -p "/usage"`) 5h / weekly remaining percentages and reset countdowns, and parses Codex `rate_limits` and Claude Code `/usage` alongside local 5h / 24h token totals.
- **Model speed & Git commit popovers**: click the status-bar model badge to inspect provider, billing mode, model ID, context window, and output speed (`tok/s`); click the Git branch to inspect uncommitted file count and the last 20 commits (with one-click hash copy).

### Terminal and SSH
- **Terminal**: local shell and SSH sessions, tabs, splits (drag a tab to a pane edge), regex search, rectangular selection, URL detection, OSC 52, keyword highlighting, Sixel / Kitty graphics, asciicast v2 recording and playback (recordings are redacted by default and skip hidden input), broadcast input (confirm when a target is a production host), layout snapshots and rollback, and restoring the last layout on startup.
- **Local terminal prompt themes**: read-only detection of `Starship`, `Oh My Posh`, `Oh My Zsh`, `Powerlevel10k`, `posh-git`, `Clink`, or custom prompts on `zsh` / `bash` / `pwsh` / Windows PowerShell / `cmd.exe`. When unconfigured, 4 zero-dependency ANSI-16 presets (**Pure**, **Capsule**, **DevOps**, **Classic**) adapt to light/dark themes and read `.git/HEAD` (including worktrees) without touching local dotfiles, with live preview in onboarding and Settings.
- **Suggestions and history**: directory-aware gray ghost suggestions (`→` accepts by default, keeping `Tab` for native shell completion). Prioritizes commands previously run in the current working directory plus matching scripts/executables in `cwd` (for `./` and `bash`/`sh`/`python`/`node`), while suppressing relative script commands from other directories. A cursor-anchored dropdown lets you pick with Up/Down, fill with Enter or Tab, and dismiss with Esc (configurable in Settings). Sensitive commands containing secrets are filtered automatically.
- **Terminal drag-and-drop upload**: drop local files onto an SSH terminal pane to upload them straight into the remote `cwd` (auto-renaming conflicts and refreshing the Directory card) or insert escaped paths; local terminals insert escaped paths directly.
- **SSH**: public key, password, ssh-agent, and keyboard-interactive (2FA); `known_hosts` checks; `ProxyJump`; HTTP CONNECT and SOCKS5 proxies; connection reuse; automatic reconnect; optional remote `tmux` to keep the session.
- **Hosts**: nested groups (`a/b/c`), color tags, a production mark, and a menu to change the group, place, or icon (8 colors, 12 folder glyphs, 11 host icons). Import from `~/.ssh/config`, open `ssh://` and `sftp://` links, and generate or import keys. Key passphrases and API keys go into the OS keychain, or an encrypted file if the keychain is unavailable. They are not written into the config file.

### SFTP
SFTP opens in its own tab. Each side is this computer or any saved host, so you can transfer between local and remote or between two remotes. Supports dragging external files/folders or opposite-pane items directly onto the list or specific subfolder rows (with hover highlighting), plus conflict resolution (overwrite / skip / keep both, optionally applied to remaining items). New transfers start from offset 0; paused or failed items in the queue resume from existing bytes. Includes read-only text viewing, a text editor with conflict detection, checkbox multi-select, and one-way or two-way directory sync (preview diffs first; deletes require confirmation). All file operations stay in the current window.

### Database
- **Connections**: MySQL, MariaDB, StarRocks, OceanBase, PostgreSQL, openGauss, Kingbase, Dameng, SQLite, SQL Server, ClickHouse, and MongoDB (its own document tab). New-connection dialog uses a 4-column brand-icon matrix; connect directly or through an SSH tunnel, and mark connections read-only or production. Expand arrows in the sidebar connect with one click, and tree search highlights matching connections and open tables.
- **Tables & design**: server-side paging, filter, and sort (with a sort pill in the status bar); staged edits (submitted after confirmation); structure and DDL views; table design (columns, indexes, foreign keys); and one-click jump from a table to a linked SQL query.
- **SQL editor & scripts**: syntax highlighting, completion, SQL formatting, multiple result tabs, query history, and saved queries. Creating a MySQL database supports filtering and picking charset/collation. Supports **dumping SQL files** (pick tables/views, structure/data/`DROP`, stop anytime) and **running SQL files** (statement-by-statement, stop on first error with statement highlight; blocked on read-only connections).
- **Import / export**: export CSV / JSON / SQL INSERT; import CSV / JSON.
- **MongoDB**: database and collection tree, paged documents with JSON filter / sort / projection, tree or JSON view, edit / insert / delete, indexes, a basic aggregation pipeline editor, and JSON export.
- DuckDB is an optional compile feature (`--features duckdb`) and is not in release builds.
- **Database MCP**: a local MCP server on `127.0.0.1`, currently for MySQL and Dameng. Access is granted per database and table. Writes must be confirmed and are audited. The port is chosen once and kept (or fixed manually). Copy the token and client config from the right-hand card into Cursor, Claude Code, or Codex.

### Redis
Standalone, sentinel, or cluster, with ACL users and TLS, through an SSH tunnel if you want. The key tree uses SCAN (not KEYS), supports one-click expand to connect, an inline `dbN ▾` logical DB switcher, and key-type filtering. View and edit string, hash, list, set, zset, and stream values, with TTL quick presets, rename, delete, server info (with KPI search), slow log, and a command console that warns on dangerous commands.

### Docker
The local engine, or a remote engine through SSH. Containers are grouped by Compose project with live container / image / port filtering. Start, stop, restart, pause, remove, inspect, semantic-colored logs (with copy) and exec (each in its own tab), plus Compose actions, images (pull / remove), volumes, and networks.

### Port forwarding
A dedicated top-level module with an SSH-host-grouped sidebar, common service presets, and an activity-bar running-count badge. Supports local (`-L`), remote (`-R`), and dynamic SOCKS5 (`-D`) forwards. Saved forwards can be started manually or automatically when connecting to the host, showing live status, connection count, and traffic.

### Tools and extension packs
50 built-in tools in 10 categories: units and finance, text, development, network (latency test, IP lookup, CIDR, etc.), crypto and encoding, date and time, generators, Chinese and time zones, images and barcodes, and PDF. Includes dedicated workbenches for regex, live timestamp dashboard, 5-field Cron breakdown, color contrast dual preview, symmetric crypto Key/IV generation, and WebSocket testing; supports category filtering, collapse/expand, favorites, recent tools, persistent multi-row results (click row to copy), and auto-sizing input/output panes with a drag handle.

Some tools require downloading an extension pack. Packs are WebAssembly modules downloaded to `<config dir>/ext/<id>/` and run in a sandbox (no imports, limited instructions and memory, a new instance per call). Source lives in [extensions/](extensions/).

| Pack | Tools |
|---|---|
| `lang-zh` | Pinyin, simplified / traditional Chinese |
| `worldtime` | World clock, time-zone conversion |
| `image` | QR codes, barcodes, image compression, watermarks |
| `pdf` | Merge, split, rotate, delete pages, reorder, watermark, page numbers, images to PDF, extract text, strip metadata |
| `pdf-render` | PDF to images |

### Right-hand column
Six cards: **Host tools**, **AI assistant**, **Snippets**, **History**, **Directory**, and **Database MCP**. In Settings → Appearance you can allow several cards open at once, or only one (opening a card replaces the current one). While Database MCP is listening, a dot stays on its icon after the card is collapsed or closed.
- **Host tools**: monitoring, processes, systemd services, and Docker containers for the current machine (local or SSH), plus kill, service, and container actions. Writes go through the permission engine and the audit log. On a local Windows machine only the overview and processes are available.
- **AI assistant**: streaming multi-turn chat, with optional context from the current terminal. After a failed command, “explain this failure” is one click. Database, Redis, and Docker views have their own context and prompts. A generated command is inserted (no Enter) or run, and the permission mode decides whether it is allowed.
- **Snippets**: one list for every module, grouped, with `{{variables}}` filled in before insert or run. Focus in the SQL editor, Redis console, or terminal inserts there (the Redis console runs only after a click). Otherwise the text is copied. Multi-line scripts ask first. An empty list can be filled with terminal, SQL, Redis, and Docker examples.
- **History**: this host or all hosts, with search. Insert, copy, save as a snippet, delete one row, or clear this host.
- **Directory**: the current directory of a terminal tab (local paths read from disk; SSH uses the open SFTP session). Includes a **Go** button to `cd` in the linked terminal and supports dropping multiple local files or folders onto the current path or any subfolder for recursive upload (with conflict queue).
- **Database MCP**: see above. The card holds the token, listen address, timeout, max rows, and per-table permissions.

### AI and agent control
- **Built-in AI (your own key)**: OpenAI-compatible and Anthropic APIs, several providers, model list and selection, and a connection test. The API key stays in the OS keychain. At a prompt, `# request` then Enter (or `Ctrl+Shift+G`) drafts a command from plain language.
- **Privacy**: secrets and tokens are redacted before anything is sent. Choose how much context to send (nothing / last command / selection / current screen) and whether to include command output. Host-name patterns can block output. The first send tells you what will leave the machine.
- **Permission engine**: three modes (ask / read-only plan / auto), risk levels, and allow / ask / deny rules. Writes on production hosts and dangerous commands can require a confirmation. `Ctrl+Shift+M` cycles the mode.
- **External agents**: ShellAX notices command-line agents in the terminal (idle / working / waiting for approval) and can notify on a state change. An approval can be denied on timeout, or left waiting.
- **`shellax-cli` and the local policy server**: install command hooks so every command is judged by the permission engine. Agents can also `exec`, `upload`, and `download` on saved hosts by name (credentials stay inside ShellAX), or orchestrate companion panes and child agents via `pane` and `agent` subcommands with redacted output.
- **Audit**: append-only JSONL with a SHA-256 hash chain. Retention is configurable. `Ctrl+Shift+L` opens the viewer.
- **Managed policy**: `/etc/shellax/managed-policy.yaml` (read-only, highest priority) can force hard denies, cap the permission mode, limit risk on production hosts, and set a minimum audit retention.

### Interface and settings
- **9 built-in themes & frosted glass**: Light, Dark, Catppuccin Latte, Catppuccin Mocha, ShellAX Daylight, ShellAX Midnight, Linear Carbon, Linear Paper, and Tokyo Night (plus follow-the-system split preview), along with imported terminal palettes (ShellAX TOML, `.itermcolors`, and generic TOML). Windows use a soft translucent backdrop by default (`0.5–1.0` adjustable opacity, with native `NSGlassEffectView` glass layering on macOS), and solid elevated surfaces with scrims for modals and popovers.
- **Global UX & Clean mode**: one-click **Clean mode (`Ctrl+Shift+Z`)** and independent toggles for icon strips, directory bar, bottom status bar, and pane hover actions (hides the left icon strip when collapsed while restoring full module icons when expanded); top-centered floating Toast notifications (with loading spinners and 4-step SSH diagnostics), Chinese and English UI, optional reduced motion, a Linux system tray showing running agent count, command palette (`Ctrl+Shift+P`), and customizable context menu and shortcuts.
- **18 Settings categories**: General, Appearance, Terminal, Suggestions, SSH, Proxy, Credentials and keys, AI, External agents, Permissions, Tags, Audit, Session and layout, Shortcuts, Notifications, Context menu, Extensions, and About (General and About also include repository, issue feedback, and Star links).

### Updates
- Updates come from GitHub Releases by default, on a stable or preview channel. A custom manifest URL is `general.update_url` or `SHELLAX_UPDATE_URL`.
- Download by hand or automatically. The file is verified against `SHA256SUMS.txt`, then installed after you quit. The Windows installer updates silently and restarts. On Mac, ShellAX replaces the app when the folder is writable; otherwise it reveals the package. A portable build shows the package in its folder.

## Install

### Windows
Download `ShellAX-v<version>-Setup-x64.exe` (installer) or `ShellAX-v<version>-portable-x64.zip` (portable) from the releases page. The installer is unsigned. SmartScreen may say it protected your PC; choose More info → Run anyway.

### Mac
Open `ShellAX-v<version>-macos-aarch64.dmg` (or the `.zip` of the same name) and drag ShellAX to Applications. The app is ad-hoc signed and not notarized. If the first launch says the developer cannot be verified:
- In Applications, right-click ShellAX → Open; or
- System Settings → Privacy & Security → Open Anyway; or
- In a terminal: `xattr -dr com.apple.quarantine /Applications/ShellAX.app`.

## Programs and directories
- GUI: `shellax` (`shellax.exe` on Windows).
- CLI: `shellax-cli`:
  - `status`: local policy server status
  - `check`: permission result for one command (exit 0 allow / 1 ask / 2 deny)
  - `hook`, `install`: command hooks for external agents, and install / uninstall
  - `serve`: run the policy server without a window
  - `hosts`, `exec`, `upload`, `download`: list, run, and transfer on saved hosts
  - `pane`: `list` / `split` / `send` / `keys` / `read` / `close` for inspecting panes, splitting companion terminals, sending input/keys, and reading redacted output
  - `agent`: `start` / `wait` / `prompt` to spawn child agents in panes, wait for `done`/`blocked`, and send follow-up prompts
  - `skill`: print the built-in multi-agent orchestration skill (`SKILL.md`)
  - `play`: play an asciicast recording
  - `daemon`: keep local shells alive after the window closes (turn this on under Session and layout; Linux and Mac only)
- Config: `~/.config/shellax/config.toml` (Windows: `%APPDATA%\ShellAX`). Data: `~/.local/share/shellax` (Windows: `%LOCALAPPDATA%\shellax`).
- Environment: `SHELLAX_CONFIG` selects the config file, `SHELLAX_NO_ANIM=1` turns animation off, `SHELLAX_SERVER_DECORATIONS=1` uses the system title bar, `SHELLAX_UPDATE_URL` sets a custom update manifest.

## Build
Rust stable (CI and releases use stable).
```bash
cargo build --release
cargo build --profile dist        # release build: LTO + strip
```
Windows packages: `tools/package_win.ps1` (on Windows) or `tools/package_win.sh` (cross-compile). Extension packs live in the separate [extensions/](extensions/) workspace.

## Tests
```bash
testenv/setup.sh                  # one-off local keys and paths
/usr/sbin/sshd -f $PWD/testenv/sshd_config   # loopback sshd (127.0.0.1:2222)
source testenv/test.env
cargo test --release
```
The test account, port, and password are only for the loopback environment.

## Self-Hosted Relay Server (Docker)
`shellax-server` lives in [server/](server/) and provides self-hosted P2P signaling and encrypted relay services. Multi-arch images (`linux/amd64`, `linux/arm64`) are published at `ghcr.io/daxiangme/shellax-server:latest`.

### Deploy with an AI Agent (Copy & Paste to Claude Code / Codex / Gemini CLI)
```text
Please deploy the ShellAX self-hosted relay server (ghcr.io/daxiangme/shellax-server:latest) on this Linux server using Docker by following these steps:
1. Check if Docker is installed and running; install and start it if missing.
2. Detect this server's public IPv4 address (e.g. curl -4s ifconfig.me), or use my domain if provided, as PUBLIC_HOST.
3. Check if 443/tcp and 3478/udp are in use:
   - If 443/tcp is free, map -p 443:8443/tcp.
   - If 443/tcp is already in use, do NOT stop existing services; pick a free port (e.g. 8443), map -p <PORT>:8443/tcp, and pass -e SHELLAX_PUBLIC_TCP_PORT=<PORT>.
4. Allow the chosen TCP port and 3478/udp in the local firewall (ufw / firewalld) without disturbing other rules, and remind me to open them in my cloud security group.
5. Start the container (runs non-root with built-in TLS, SPKI certificate pinning, and auto-generated keys—no extra SSL or Nginx reverse proxy needed):
   docker run -d --name shellax-server --restart unless-stopped \
     -p <TCP_PORT>:8443/tcp -p 3478:3478/udp -v shellax-data:/data \
     -e SHELLAX_PUBLIC_HOST=<PUBLIC_HOST> \
     [-e SHELLAX_PUBLIC_TCP_PORT=<TCP_PORT if not 443>] \
     ghcr.io/daxiangme/shellax-server:latest
6. Run `docker logs shellax-server` and return the full `shellax://v1/...` URI so I can paste it into ShellAX -> Remote.
```

### Manual Deploy or Build from Source
```bash
docker run -d --name shellax-server --restart unless-stopped \
  -p 443:8443/tcp -p 3478:3478/udp -v shellax-data:/data \
  -e SHELLAX_PUBLIC_HOST=<YOUR_VPS_IP> \
  ghcr.io/daxiangme/shellax-server:latest

docker logs shellax-server   # copy the printed shellax:// URI into the client
```
You can also use [server/docker-compose.yml](server/docker-compose.yml), or build from source directly inside `server/`: `cd server && docker build -t shellax-server .`.

## Community & Acknowledgements

- Thanks to the [LINUX DO](https://linux.do/) community for feedback and discussion
- Bug reports and feature requests are welcome via [GitHub Issues](https://github.com/daxiangme/ShellAX/issues); if you find ShellAX useful, consider leaving a Star

## License
ShellAX is AGPL-3.0. See [LICENSE](LICENSE). Third-party notices are in [THIRD_PARTY_NOTICES.md](THIRD_PARTY_NOTICES.md) and [licenses/](licenses/).
