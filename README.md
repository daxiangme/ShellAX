<div align="center">

<img src="assets/brand/shellax-icon.svg" alt="ShellAX" width="112" />

# ShellAX

**Native GPU-Accelerated Terminal, AI Agent Workbench & P2P Remote Ops Suite**

Built with **Rust + GPUI** (no Electron, no WebView) · Fast, Lightweight, Local-First

[![Release](https://img.shields.io/github/v/release/daxiangme/ShellAX?style=flat-square)](https://github.com/daxiangme/ShellAX/releases)
[![License](https://img.shields.io/github/license/daxiangme/ShellAX?style=flat-square)](LICENSE)
[![Built with Rust](https://img.shields.io/badge/Rust-GPUI-orange?style=flat-square)](https://github.com/daxiangme/ShellAX)
[![Platforms](https://img.shields.io/badge/Platform-Windows%20%7C%20macOS%20%7C%20Linux-blue?style=flat-square)](#quick-install)

[中文](README.zh-CN.md) · [Download](https://github.com/daxiangme/ShellAX/releases) · [Quick Install](#quick-install) · [P2P Remote](#p2p-remote-connect--self-hosted-relay) · [Screenshots](#screenshots) · [Changelog](CHANGELOG.md) · [LINUX DO](https://linux.do/)

</div>

---

<p align="center">
  <img src="assets/screenshots/agent-workbench.png" alt="ShellAX Agent Workbench" width="100%" />
</p>

## Why ShellAX?

- **Native Speed & Polish**: Hardware-accelerated Rust + GPUI rendering with translucent frosted glass (native `NSGlassEffectView` on macOS), 9 built-in themes, and one-click **Clean mode (`Ctrl+Shift+Z`)**.
- **First-Class AI Agent Workbench**: Deep read-only integration with **Claude Code**, **Codex**, **Antigravity (`agy`)**, and **OpenCode**—tracking live `ctx` context breakdowns, 5h/weekly quotas, token throughput, and parallel Git worktree tasks alongside 22 CLI agent state manifests.
- **P2P Cross-Device Remote Workflows**: Connect your machines directly over encrypted P2P (or a self-hosted Docker relay) with no public IP required—controlling remote terminals, SFTP, host trees, and live remote AI Agents with synchronized `ctx` usage and breakdowns.
- **All-in-One Ops Workbench**: Pooled SSH with drag-and-drop uploads, two-pane SFTP, 12 databases (including Dameng) with Database MCP, Redis, Docker, Homebrew (macOS), port forwarding, and 50 sandboxed Wasm utilities in one native window.
- **Local-First Security**: SSH passphrases and API keys stay in the OS keychain (or encrypted fallback), secrets are redacted before leaving the machine, and actions flow through a 3-mode permission engine with SHA-256 hash-chained audit logs.

| Workflow | How ShellAX Helps |
| --- | --- |
| **Parallel AI Coding Agents** | Group Claude Code, Codex, Antigravity, and OpenCode sessions by project, launch isolated Git worktree tasks, and inspect live `ctx` breakdowns and quotas |
| **Cross-Device Remote Coding** | Switch into another machine via the top-left P2P switcher to use its native Hosts tree and Agent Workbench—complete with remote `ctx` bars and session resume |
| **Full-Stack Ops in One App** | Replace separate SSH, SFTP, DB, Redis, Docker, and utility apps with a single native Rust workspace |

---

## Quick Install

> Ready-to-run installers are provided for **Windows x64** and **macOS (Apple Silicon)**. **Linux** (X11 / Wayland + system tray) builds directly from source via `cargo build --release`. Built-in updater checks GitHub Releases with `SHA256SUMS.txt` verification.

- **Windows**: Download `ShellAX-v<version>-Setup-x64.exe` (installer) or `ShellAX-v<version>-portable-x64.zip` (portable) from [Releases](https://github.com/daxiangme/ShellAX/releases).
- **macOS (Apple Silicon)**: Download `ShellAX-v<version>-macos-aarch64.dmg` (or `.zip`) from [Releases](https://github.com/daxiangme/ShellAX/releases) and drag ShellAX into Applications.
- **Linux**: Build with Rust stable via `cargo build --release`.

<details>
<summary>First-launch unsigned app warning? (Windows SmartScreen / macOS Gatekeeper)</summary>

- **Windows**: The installer is unsigned. If SmartScreen appears, choose **More info → Run anyway**.
- **macOS**: The app is ad-hoc signed and not notarized. To allow the first launch, use any one of:
  1. Right-click ShellAX in Applications → **Open**;
  2. **System Settings → Privacy & Security → Open Anyway**;
  3. Or run in Terminal:
     ```bash
     xattr -dr com.apple.quarantine /Applications/ShellAX.app
     ```

</details>

---

## Core Capabilities

### AI Agent Workbench

- **Deep Integration for 4 Leading Agents**: Automatically scans **Claude Code**, **Codex**, **Antigravity (`agy`)**, and **OpenCode** (read-only WAL-aware SQLite reader); groups sessions by project with sticky headers, filters, search, single/batch archive & permanent deletion, and one-click session resume.
- **Exact Context Micro-Bars & Breakdown (`ctx`)**: Tracks accurate context occupancy from transcripts/databases (honoring `/clear` and `/compact` boundaries). Click `ctx` to open the segmented **Context Usage** popover breaking down system prompt, tool definitions, rules & memory, skills, MCP tools, subagents, and conversation/tool I/O.
- **OpenCode Multi-Session & Title Support**: Strips OpenCode OSC title prefixes (`OC | ...`), groups subagent child sessions cleanly out of the top-level list (while counting them in Subagents breakdown), and supports bidirectional re-binding when creating or switching sessions (`/new`, `/sessions`) inside the same pane.
- **Quotas, Throughput & Reasoning Effort**: Distinguishes subscription vs. API billing, displays 5h / weekly quota countdowns and rolling 5h / 24h local token usage, reports output speed (`tok/s`), and lets you inspect/switch reasoning effort in-place.
- **Parallel Git Worktrees & 22 State Manifests**: Spin up isolated Git worktree tasks (with multi-agent fan-out and safe dirty-state cleanup), plus real-time idle / working / waiting-for-approval detection and desktop notifications across **22 CLI agents** (`agents/`).

---

### P2P Remote Connect & Self-Hosted Relay

Link your machines over decentralized P2P (direct QUIC first, seamless fallback to encrypted relay):

- **Native Remote Parity**: Switch peers from the top-left switcher with full `context_peer` isolation; remote mode reuses the native Hosts tree, deferred exact-viewport PTY attach (with deduplicated reattach replay), and the full Agent Workbench.
- **Remote Live Agent Context**: When both ends run desktop ShellAX, remote OpenCode, Claude Code, Codex, and Antigravity sessions stream live `ctx` bars, on-demand remote Context Usage breakdowns, auto-updating titles, and session resume. A lightweight headless `shellax-daemon` is also available for Linux servers.
- **Security & Proxy Friendly**: Supports one-paste `shellax://` URIs, TLS SPKI certificate pinning, TOFU trust & password auth, plus Direct / System / manual HTTP & SOCKS5 proxy modes (filtering Clash Fake-IP and virtual NICs).

#### Self-Hosted Relay Server (Docker)

`shellax-server` lives in [server/](server/), with multi-arch images (`linux/amd64` / `linux/arm64`) at `ghcr.io/daxiangme/shellax-server:latest`. Built-in TLS & SPKI pinning—no Nginx or external SSL setup required.

<details open>
<summary><strong>Deploy with an AI Agent (Copy & Paste to OpenCode / Claude Code / Codex / Gemini CLI)</strong></summary>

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

</details>

<details>
<summary>Manual Docker deploy or build from source</summary>

```bash
docker run -d --name shellax-server --restart unless-stopped \
  -p 443:8443/tcp -p 3478:3478/udp -v shellax-data:/data \
  -e SHELLAX_PUBLIC_HOST=<YOUR_VPS_IP> \
  ghcr.io/daxiangme/shellax-server:latest

docker logs shellax-server   # copy the printed shellax:// URI into the client
```

You can also use [server/docker-compose.yml](server/docker-compose.yml), or build from source in `server/`: `cd server && docker build -t shellax-server .`.

</details>

---

### Terminal, SSH & Two-Pane SFTP

- **Modern Terminal**: Multi-tab & drag-to-split panes, regex search, rectangular selection, URL detection, OSC 52, Sixel / Kitty graphics, redacted asciicast v2 recording & playback, production-confirmed broadcast input, layout snapshots, and accurate CJK / wide-character rendering.
- **Directory-Aware Suggestions**: Prioritizes history from the current working directory plus matching scripts in `cwd`, suppresses cross-directory relative script noise, keeps `Tab` for native shell completion (`→` accepts ghost suggestions), and filters sensitive commands automatically.
- **Zero-Dependency Prompt Themes**: Read-only detection of Starship / Oh My Posh / Oh My Zsh / Powerlevel10k; ships with 4 zero-dependency ANSI-16 presets (**Pure / Capsule / DevOps / Classic**) that read `.git/HEAD` without modifying dotfiles.
- **SSH & Host Management**: Public key, password, ssh-agent, 2FA, ProxyJump, HTTP/SOCKS5 proxy, connection pooling, auto-reconnect, optional remote `tmux`, `~/.ssh/config` import, live path/CPU/memory/disk/load/latency strip, and **drag-and-drop file upload straight to remote `cwd`**.
- **Two-Pane SFTP**: Local ↔ remote and remote ↔ remote transfers, drag-and-drop directly onto subfolders, conflict resolution (overwrite / skip / keep both), resumable transfer queue, built-in text editor with conflict detection, and one-way / two-way directory sync.

---

### Full-Stack Ops Suite & Built-in Utilities

| Module | Highlights |
| --- | --- |
| **Database (12 engines) & DB MCP** | Supports **MySQL, MariaDB, StarRocks, OceanBase, PostgreSQL, openGauss, Kingbase, Dameng, SQLite, SQL Server, ClickHouse, and MongoDB** (DuckDB optional). Server-side paging/filter/sort, staged edits, batch/conditional delete mode with `SELECT COUNT(*)` preview, structure/DDL + quick column-name copy, caret-anchored SQL completion, SQL dump & script runner, CSV/JSON/SQL import/export, and a local **Database MCP** server (MySQL & Dameng) with per-database/table grants for Claude Code / Cursor / Codex. |
| **Redis** | Standalone, sentinel, and cluster over TLS / ACL / SSH tunnel; `SCAN`-based key tree, inline `dbN` switcher, typed editors, TTL presets, slow log, and risk-aware console. |
| **Docker** | Local or SSH-tunneled engine; Compose-grouped containers, live filtering, semantic-colored logs, `exec` tabs, Compose actions, images, volumes, and networks. |
| **Port Forwarding** | Dedicated top-level module grouped by SSH host supporting `-L` / `-R` / `-D`, presets, auto-start on connect, and live connection/traffic metrics. |
| **Homebrew (macOS)** | Pinned outdated packages and service status with All / Formulae / Casks filtering, search & install, and batch/single upgrades. |
| **Built-in Toolbox (50 tools)** | 10 categories with dedicated workbenches (regex, live timestamp, Cron, color contrast, crypto, latency probe, WebSocket, QR/barcode, PDF, etc.); heavy packs run in sandboxed Wasm ([extensions/](extensions/)). |
| **6 Right-Hand Utility Cards** | **Host tools** (monitoring/processes/systemd/Docker), **AI assistant** (BYOK, `# request`, one-click failure explain), **Snippets** (`{{variables}}`), **History**, **Directory** (one-click `cd` & drag-drop upload), and **Database MCP**. |

---

## Screenshots

> Screenshots show the Chinese UI; switch between English and Chinese anytime in **Settings → General**.

<img src="assets/screenshots/terminal.png" alt="Hosts and SSH terminal" width="100%" />

**Hosts & SSH Terminal**: nested host tree on the left, SSH terminal with live system telemetry and drag-drop upload, and **Host tools** live monitoring on the right.

<img src="assets/screenshots/database.png" alt="Database and Database MCP" width="100%" />

**Database & Database MCP**: schema/table tree on the left, paged data grid in the center, and **Database MCP** per-table access control on the right.

<img src="assets/screenshots/sftp.png" alt="Two-pane SFTP" width="100%" />

**Two-Pane SFTP**: local or remote on either side, subfolder drag-and-drop, and resumable transfer queue.

<details>
<summary>More screenshots (Built-in Toolbox, macOS Homebrew, Terminal Prompt Settings)</summary>

<br />

<img src="assets/screenshots/toolbox.png" alt="Built-in Toolbox" width="100%" />

**Built-in Toolbox**: 50 utilities across 10 categories with dedicated workbenches and one-click row copy.

<img src="assets/screenshots/homebrew.png" alt="Homebrew" width="100%" />

**Homebrew (macOS only)**: pinned outdated packages and service status with single or batch upgrades.

<img src="assets/screenshots/settings-terminal.png" alt="Terminal prompt settings" width="100%" />

**Settings (18 categories)**: 4 zero-dependency local prompt styles with live preview and 9 built-in themes.

</details>

---

## Security, Privacy & Governance

- **Keychain-Backed Credentials**: SSH passphrases, host passwords, and API keys stay in the OS keychain (with encrypted-file fallback), never in plain config files.
- **Automatic Redaction**: Secrets and tokens are scrubbed before context leaves the machine; configure per-host output blocks and review first-send consent notices.
- **Permission Engine & Hash-Chained Audit**: Three modes (`ask` / `read-only plan` / `auto`, `Ctrl+Shift+M`), forced confirmation for production writes and dangerous commands, and append-only JSONL audit logs with a SHA-256 hash chain (`Ctrl+Shift+L`).
- **Managed Policy**: Optional read-only `/etc/shellax/managed-policy.yaml` enforces organization-wide hard denies, mode caps, and minimum audit retention.

---

## CLI & Developer Guide

### Build from Source
Requires Rust stable:
```bash
cargo build --release
cargo build --profile dist        # release build: LTO + strip
```

<details>
<summary>Expand: <code>shellax-cli</code> subcommands, paths, environment variables & tests</summary>

#### Binaries & `shellax-cli`
- **GUI**: `shellax` (`shellax.exe` on Windows)
- **Headless Remote Host**: `shellax-daemon` (for headless Linux servers joining P2P remote workspaces)
- **CLI (`shellax-cli`)**:
  - `status` / `check` / `serve`: policy server status, single-command permission check (`0` allow / `1` ask / `2` deny), and headless server
  - `hook` / `install` / `agy-telemetry`: external agent hooks, installer/uninstaller, and telemetry collection
  - `hosts` / `exec` / `upload` / `download`: run commands and transfer files on saved hosts while keeping credentials inside ShellAX
  - `pane` / `agent` / `skill`: inspect/split/read panes, orchestrate child agents, and print the built-in `SKILL.md`
  - `play` / `daemon`: replay asciicast recordings and keep local shells alive in the background (Linux / macOS)

#### Directories & Environment
- Config: `~/.config/shellax/config.toml` (Windows: `%APPDATA%\ShellAX`)
- Data: `~/.local/share/shellax` (Windows: `%LOCALAPPDATA%\shellax`)
- Env vars: `SHELLAX_CONFIG`, `SHELLAX_NO_ANIM=1`, `SHELLAX_SERVER_DECORATIONS=1`, `SHELLAX_UPDATE_URL`

#### Wasm Extension Packs
Source lives in [extensions/](extensions/). Packs are downloaded to `<config dir>/ext/<id>/` and executed in a sandboxed Wasm runtime (no imports, bounded instructions & memory):

| Pack | Tools |
| --- | --- |
| `lang-zh` | Pinyin, simplified / traditional Chinese |
| `worldtime` | World clock, time-zone conversion |
| `image` | QR codes, barcodes, image compression, watermarks |
| `pdf` | Merge, split, rotate, delete pages, reorder, watermark, page numbers, images to PDF, extract text, strip metadata |
| `pdf-render` | PDF to images |

#### Packaging & Tests
- Windows packages: `tools/package_win.ps1` (native) or `tools/package_win.sh` (cross-compile)
- Loopback integration tests:
  ```bash
  testenv/setup.sh                              # one-off local keys and paths
  /usr/sbin/sshd -f $PWD/testenv/sshd_config    # loopback sshd (127.0.0.1:2222)
  source testenv/test.env
  cargo test --release
  ```

</details>

---

## Community & Acknowledgements

- Thanks to the [LINUX DO](https://linux.do/) community for feedback and discussion
- Bug reports and feature requests are welcome via [GitHub Issues](https://github.com/daxiangme/ShellAX/issues); if you find ShellAX useful, consider leaving a Star

## License

ShellAX is licensed under **AGPL-3.0**. See [LICENSE](LICENSE), [THIRD_PARTY_NOTICES.md](THIRD_PARTY_NOTICES.md), and [licenses/](licenses/).
