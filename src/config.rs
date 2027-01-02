//! Settings: `~/.config/shellax/config.toml` (override path with SHELLAX_CONFIG).
//! Every key is optional; missing keys take the defaults below. The settings page edits
//! a copy and writes the whole file back (comments in a hand-edited file are not kept).
//! Generic access by dotted path ("terminal.copy_on_select") goes through toml::Value.
use std::collections::BTreeMap;
use std::path::PathBuf;
use std::sync::{Arc, RwLock};

use serde::{Deserialize, Serialize};
pub use ssh_term_proto::ext::ExtDataSource;
use ssh_term_proto::hosts::HostEntry;
use ssh_term_proto::policy::{Effect, Mode, Rule};

macro_rules! d {
    ($name:ident, $t:ty, $v:expr) => {
        fn $name() -> $t {
            $v
        }
    };
}
d!(t, bool, true);
d!(s_restore, String, "local".into());
d!(s_stable, String, "stable".into());
d!(s_system, String, "system".into());
d!(s_block, String, "block".into());
d!(s_visual, String, "visual".into());
d!(s_auto, String, "auto".into());
d!(s_right, String, "right".into());
d!(s_ask, String, "ask".into());
d!(s_kh, String, "~/.ssh/known_hosts".into());
d!(s_sc, String, "~/.ssh/config".into());
d!(s_screen, String, "screen".into());
d!(s_deny, String, "deny".into());
d!(s_r1, String, "R1".into());
d!(s_off, String, "off".into());
d!(s_auditdir, String, "~/.local/share/shellax/audit".into());
d!(f_size, f32, 13.5);
d!(f_lh, f32, 1.0);
d!(f_pad, f32, 8.0);
d!(f_opacity, f32, 1.0);
d!(f_ui, f32, 13.0);
d!(u_scroll, usize, 10_000);
d!(u_22, u16, 22);
d!(u_30, u64, 30);
d!(u_15, u64, 15);
d!(u_120, u64, 120);
d!(u_90, u64, 90);
d!(u_40, u64, 40);
d!(u_10, u64, 10);

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(default)]
pub struct General {
    pub language: String,
    pub startup: String,
    pub check_updates: bool,
    pub update_channel: String,
    pub update_url: String,
    /// Preferred extension catalog & artifact download source (`github` | `gitee` | `custom`).
    #[serde(default)]
    pub ext_source: ExtDataSource,
    /// Custom extension catalog URL / mirror (used when `ext_source = "custom"`).
    #[serde(default)]
    pub ext_url: String,
    /// 发现新版本后在后台自动下载（需开启自动检查）
    pub auto_download: bool,
    /// system tray icon with the running-agent count (Linux StatusNotifierItem)
    pub tray: bool,
}
impl Default for General {
    fn default() -> Self {
        Self {
            language: s_system(),
            startup: s_restore(),
            check_updates: t(),
            update_channel: s_stable(),
            update_url: String::new(),
            ext_source: ExtDataSource::default(),
            ext_url: String::new(),
            auto_download: false,
            tray: t(),
        }
    }
}
impl General {
    /// Custom manifest URL template (SHELLAX_UPDATE_URL > general.update_url); None = GitHub Releases.
    pub fn custom_update_url(&self) -> Option<String> {
        std::env::var("SHELLAX_UPDATE_URL")
            .ok()
            .filter(|s| !s.is_empty())
            .or_else(|| (!self.update_url.is_empty()).then(|| self.update_url.clone()))
    }
    /// Custom extension catalog URL / mirror (SHELLAX_EXT_URL > general.ext_url); None = default catalog.
    pub fn custom_ext_url(&self) -> Option<String> {
        std::env::var("SHELLAX_EXT_URL")
            .ok()
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty())
            .or_else(|| {
                let u = self.ext_url.trim();
                (!u.is_empty()).then(|| u.to_string())
            })
    }
    /// Effective extension catalog URL considering `SHELLAX_EXT_URL`, `ext_source`, and `ext_url`.
    #[allow(dead_code)]
    pub fn effective_ext_catalog_url(&self) -> String {
        let custom = (!self.ext_url.trim().is_empty()).then_some(self.ext_url.trim());
        ssh_term_proto::ext::catalog_url_for_source(self.ext_source, custom)
    }
    /// Where updates come from, for display.
    pub fn update_source(&self) -> String {
        match self.custom_update_url() {
            Some(u) => ssh_term_proto::update::url_for(&u, &self.update_channel),
            None => ssh_term_proto::update::DEFAULT_SOURCE.to_string(),
        }
    }
    /// Run the update check for the configured channel and source (blocking).
    pub fn check_update(&self) -> anyhow::Result<Option<ssh_term_proto::update::Manifest>> {
        ssh_term_proto::update::check_source(
            self.custom_update_url().as_deref(),
            &self.update_channel,
        )
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(default)]
pub struct Appearance {
    pub theme: String,
    pub light_theme: String,
    pub dark_theme: String,
    /// Kept so older config files still parse. Terminal colors follow the active UI theme.
    pub scheme: String,
    pub light_scheme: String,
    pub dark_scheme: String,
    pub opacity: f32,
    pub ui_font_size: f32,
    /// Skip non-essential animations (menus, dialogs, toasts, skeleton pulses).
    pub reduce_motion: bool,
    /// Clean / Zen mode: hides icon rails, bottom bars, and floating pane buttons at once.
    pub clean_mode: bool,
}
impl Default for Appearance {
    fn default() -> Self {
        Self {
            theme: s_system(),
            light_theme: "ShellAX Daylight".into(),
            dark_theme: "Obsidian".into(),
            scheme: s_system(),
            light_scheme: "Catppuccin Latte".into(),
            dark_scheme: "Catppuccin Mocha".into(),
            opacity: f_opacity(),
            ui_font_size: f_ui(),
            reduce_motion: false,
            clean_mode: false,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(default)]
pub struct Font {
    pub family: String,
    pub fallbacks: Vec<String>,
    pub size: f32,
    pub line_height: f32,
    /// Terminal font weight: "light" | "normal" | "medium" (bold cells always stay bold).
    #[serde(default = "s_normal")]
    pub weight: String,
    pub ligatures: bool,
}
impl Default for Font {
    fn default() -> Self {
        let (family, fallbacks): (&str, &[&str]) = if cfg!(target_os = "macos") {
            (
                "Menlo",
                &["PingFang SC", "Symbols Nerd Font Mono", "Apple Color Emoji"],
            )
        } else if cfg!(target_os = "windows") {
            (
                "Cascadia Mono",
                &[
                    "Microsoft YaHei UI",
                    "Symbols Nerd Font Mono",
                    "Segoe UI Symbol",
                    "Segoe Fluent Icons",
                    "Segoe MDL2 Assets",
                    "Segoe UI Emoji",
                ],
            )
        } else {
            (
                "JetBrains Mono",
                &[
                    "Noto Sans Mono CJK SC",
                    "Symbols Nerd Font Mono",
                    "Noto Color Emoji",
                    "DejaVu Sans Mono",
                ],
            )
        };
        Self {
            family: family.into(),
            fallbacks: fallbacks.iter().map(|s| s.to_string()).collect(),
            size: f_size(),
            line_height: f_lh(),
            weight: s_normal(),
            ligatures: false,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(default)]
pub struct Terminal {
    /// empty = $SHELL
    pub shell: String,
    pub scrollback: usize,
    pub cursor_style: String,
    pub cursor_blink: bool,
    pub bell: String,
    pub copy_on_select: bool,
    pub right_click_paste: bool,
    pub paste_confirm: bool,
    pub mouse_reporting: bool,
    /// auto = inject OSC 133 hooks for bash/zsh; off = never
    pub shell_integration: String,
    /// Kept so older config files still parse. The app no longer reads this:
    /// program clipboard writes are always allowed (over 1 MiB refused).
    pub osc52_write: String,
    /// Kept so older config files still parse. Program clipboard reads are always ignored.
    pub osc52_read: bool,
    /// modifier for rectangular selection drag: alt (default) | ctrl (for desktops whose window
    /// manager grabs Alt+drag, e.g. Xfwm / many Linux WMs)
    pub block_select: String,
    /// Characters treated as word boundaries on terminal double-click selection.
    /// Empty string uses the built-in filename-friendly default separators.
    #[serde(default)]
    pub word_separators: String,
    /// Keyword highlighting on/off and the rules (regex, colour role or #rrggbb, bold).
    pub keyword_highlight: bool,
    pub highlights: Vec<HighlightRule>,
    /// Space between the pane edge and the text grid, in px (all sides).
    pub padding: f32,
    /// Clickable current-directory bar at the bottom of the terminal card.
    pub show_cwd: bool,
    /// Compact CPU / memory / disk / load / latency readout on the right of the path bar.
    pub show_host_stats: bool,
    /// Bottom-most status bar (local terminal button, connection status, size, encoding, theme, mode).
    #[serde(default = "t")]
    pub show_statusbar: bool,
    /// Hovering split/close floating action bar at the top-right of each terminal pane.
    #[serde(default = "t")]
    pub show_pane_actions: bool,
    /// Softly dim non-focused panes in a split layout so the active pane stands out clearly.
    #[serde(default = "t")]
    pub dim_unfocused_pane: bool,
    /// On connect, turn on ls/grep colors for this session only. Does not edit remote shell rc files.
    #[serde(default = "t")]
    pub style: bool,
    /// Built-in local shell prompt theme: system | pure | capsule | devops | classic.
    #[serde(default = "s_system")]
    pub prompt_style: String,
    /// When false, built-in prompt yields if the user already configured a prompt theme.
    #[serde(default)]
    pub prompt_override: bool,
    /// Whether the one-time "no terminal prompt theme detected" banner was dismissed.
    #[serde(default)]
    pub prompt_recommend_dismissed: bool,
}
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Default)]
#[serde(default)]
pub struct HighlightRule {
    pub pattern: String,
    pub color: String,
    pub bold: bool,
}
fn default_highlights() -> Vec<HighlightRule> {
    ssh_term_proto::highlight::DEFAULTS
        .iter()
        .map(|(p, c, b)| HighlightRule {
            pattern: p.to_string(),
            color: c.to_string(),
            bold: *b,
        })
        .collect()
}
impl Default for Terminal {
    fn default() -> Self {
        Self {
            padding: f_pad(),
            show_cwd: t(),
            show_host_stats: t(),
            show_statusbar: t(),
            show_pane_actions: t(),
            dim_unfocused_pane: t(),
            style: t(),
            prompt_style: s_system(),
            prompt_override: false,
            prompt_recommend_dismissed: false,
            keyword_highlight: t(),
            highlights: default_highlights(),
            shell: String::new(),
            scrollback: u_scroll(),
            cursor_style: s_block(),
            cursor_blink: t(),
            bell: s_visual(),
            copy_on_select: false,
            right_click_paste: false,
            paste_confirm: t(),
            mouse_reporting: t(),
            shell_integration: s_auto(),
            osc52_write: "allow".into(),
            osc52_read: false,
            block_select: "alt".into(),
            word_separators: String::new(),
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(default)]
pub struct Suggest {
    pub enabled: bool,
    pub accept: String,
    pub local_history: bool,
    pub remote_history: bool,
    pub filter_patterns: Vec<String>,
    pub ai: bool,
    /// history dropdown under the cursor while typing
    pub popup: bool,
    /// Prioritize commands run in the current working directory and suppress cross-directory relative scripts
    #[serde(default = "t")]
    pub dir_aware: bool,
    /// Suggest scripts / executable files from the current working directory for `./` or script runners
    #[serde(default = "t")]
    pub dir_files: bool,
    /// Do not record failed commands in autosuggestion history
    #[serde(default = "t")]
    pub ignore_failed: bool,
    /// Include saved command snippets in autosuggestion dropdown
    #[serde(default = "t")]
    pub include_snippets: bool,
}
impl Default for Suggest {
    fn default() -> Self {
        Self {
            enabled: t(),
            accept: s_right(),
            local_history: t(),
            remote_history: t(),
            filter_patterns: vec!["(?i)vault +login".into()],
            ai: false,
            popup: t(),
            dir_aware: t(),
            dir_files: t(),
            ignore_failed: t(),
            include_snippets: t(),
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(default)]
pub struct Ssh {
    pub default_user: String,
    pub default_port: u16,
    pub keepalive_secs: u64,
    pub connect_timeout_secs: u64,
    pub known_hosts: String,
    pub host_key_policy: String,
    pub jump_host: String,
    pub ciphers: Vec<String>,
    pub read_ssh_config: bool,
    pub ssh_config: String,
    pub agent_forwarding: bool,
    pub kex: Vec<String>,
    pub reconnect: bool,
    pub reuse_connections: bool,
    pub remote_agent_hooks: bool,
    /// Remote program writes to this computer's clipboard: allow | ask | deny. Ask by default
    /// so an SSH session cannot silently replace what the user just copied.
    pub osc52_write: String,
    /// Remote program may read this computer's clipboard (so vim/tmux can paste). On by default.
    pub osc52_read: bool,
    /// Outbound proxy URL (`socks5://` or `http://`). Empty = none.
    /// SSH uses it only for connections that opt in. AI requests and update checks use it whenever it is set.
    pub proxy: String,
    /// Hosts that bypass the proxy (globs, comma separated)
    pub no_proxy: String,
}
impl Default for Ssh {
    fn default() -> Self {
        Self {
            default_user: String::new(),
            default_port: u_22(),
            keepalive_secs: u_30(),
            connect_timeout_secs: u_15(),
            known_hosts: s_kh(),
            host_key_policy: s_ask(),
            jump_host: String::new(),
            ciphers: vec![
                "chacha20-poly1305@openssh.com".into(),
                "aes256-gcm@openssh.com".into(),
                "aes128-ctr".into(),
            ],
            read_ssh_config: t(),
            ssh_config: s_sc(),
            agent_forwarding: false,
            kex: vec![],
            reconnect: t(),
            reuse_connections: t(),
            remote_agent_hooks: t(),
            osc52_write: "ask".into(),
            osc52_read: true,
            proxy: String::new(),
            no_proxy: String::new(),
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(default)]
pub struct Credentials {
    pub use_keychain: bool,
    pub use_ssh_agent: bool,
    pub extra_keys: Vec<String>,
}
impl Default for Credentials {
    fn default() -> Self {
        Self {
            use_keychain: t(),
            use_ssh_agent: t(),
            extra_keys: vec![],
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(default)]
pub struct Ai {
    pub enabled: bool,
    /// id of the default provider in `providers`
    pub default_provider: String,
    /// API keys are NOT here: they live in the OS keychain (or the encrypted fallback file)
    pub providers: Vec<ssh_term_proto::ai::Provider>,
    pub redact: bool,
    pub context: String,
    pub context_lines: u64,
    pub send_output: bool,
    /// natural-language prefix typed at the prompt, e.g. "# list big files"
    pub nl_prefix: String,
    /// hide embedding / audio / image models in the model picker
    pub chat_models_only: bool,
    /// model list cache lifetime
    pub models_cache_hours: u64,
    /// The user acknowledged the "data leaves this machine" notice before the first AI request.
    pub first_send_ack: bool,
    /// Hosts (names / addresses, glob, comma separated) whose terminal output is never sent to
    /// AI, even with send_output on: only typed commands are included.
    pub no_output_hosts: String,
    /// After an AI plan finishes, send each step's exit code (and redacted output, unless the
    /// host may not share output) back to the model as the next turn.
    pub feed_back_results: bool,
}
impl Default for Ai {
    fn default() -> Self {
        Self {
            enabled: t(),
            default_provider: String::new(),
            providers: vec![],
            redact: t(),
            context: s_screen(),
            context_lines: u_40(),
            send_output: false,
            nl_prefix: "#".into(),
            chat_models_only: t(),
            models_cache_hours: 24,
            first_send_ack: false,
            no_output_hosts: String::new(),
            feed_back_results: true,
        }
    }
}
impl Ai {
    /// May terminal output of this host (any of the given names) be sent to AI?
    pub fn output_allowed(&self, names: &[&str]) -> bool {
        self.send_output
            && !self
                .no_output_hosts
                .split(',')
                .map(str::trim)
                .filter(|p| !p.is_empty())
                .any(|p| {
                    names
                        .iter()
                        .any(|n| !n.is_empty() && (p == *n || ssh_term_proto::policy::glob(p, n)))
                })
    }
    pub fn default_provider(&self) -> Option<&ssh_term_proto::ai::Provider> {
        self.providers
            .iter()
            .find(|p| p.id == self.default_provider)
            .or(self.providers.first())
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(default)]
pub struct Agents {
    pub detect_claude: bool,
    pub detect_codex: bool,
    pub detect_grok: bool,
    /// Per-agent detection toggle map (`id -> enabled`); falls back to `detect_*` / `true`.
    #[serde(default)]
    pub detect: std::collections::BTreeMap<String, bool>,
    /// Periodically fetch updated agent detection manifests.
    #[serde(default = "t")]
    pub manifest_update: bool,
    /// Optional custom manifest catalog URL (empty = default herdr catalog).
    #[serde(default)]
    pub manifest_catalog_url: String,
    pub notify_state: bool,
    pub approval_timeout_secs: u64,
    pub on_timeout: String,
    pub policy_port: u16,
    /// AI typing into a pane running an external agent: ask | ask_first | allow | deny
    pub write_to_pty: String,
    /// Agent API spawning child panes/agents: allow | ask | deny
    #[serde(default = "s_allow")]
    pub api_spawn: String,
    /// Root directory for agent git worktrees (empty = `~/.shellax/worktrees`).
    #[serde(default)]
    pub worktree_root: String,
    /// Collapsed section IDs in the Agent workbench left panel.
    #[serde(default)]
    pub ui_collapsed: Vec<String>,
    /// Recently used project directories in the Agent workbench.
    #[serde(default)]
    pub recent_projects: Vec<String>,
    /// Agent quick launch entries (palette, AI / Agent panel): name + command typed into a new pane
    pub quick_launch: Vec<QuickLaunch>,
    /// Favorite/pinned agent CLI IDs shown directly as chips in the "New Agent Task" dialog.
    /// Empty means automatic defaults (up to 4 installed CLIs).
    #[serde(default)]
    pub pinned_clis: Vec<String>,
    /// Host sidebar Agents card. Off until the user turns it on.
    pub show_panel: bool,
    /// Bottom status-bar model pill display mode (`model` / `speed` / `both`).
    #[serde(default)]
    pub model_bar_mode: AgentModelBarMode,
    /// Sidebar project visual mark: "dot" (color dot) | "letter" (monogram) | "folder" (folder icon).
    #[serde(default = "s_dot")]
    pub project_mark: String,
}

/// What the bottom status-bar model pill displays (`model`, `speed`, or `both`).
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq, Default)]
#[serde(rename_all = "snake_case")]
pub enum AgentModelBarMode {
    Model,
    Speed,
    #[default]
    Both,
}

impl AgentModelBarMode {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Model => "model",
            Self::Speed => "speed",
            Self::Both => "both",
        }
    }

    pub fn from_str_lossy(s: &str) -> Self {
        match s {
            "model" => Self::Model,
            "speed" => Self::Speed,
            _ => Self::Both,
        }
    }
}
fn s_allow() -> String {
    "allow".into()
}
fn s_normal() -> String {
    "normal".into()
}
fn s_dot() -> String {
    "dot".into()
}
impl Agents {
    pub fn is_detect_enabled(&self, id: &str) -> bool {
        if let Some(&v) = self.detect.get(id) {
            return v;
        }
        match id {
            "claude" => self.detect_claude,
            "codex" => self.detect_codex,
            "grok" => self.detect_grok,
            _ => true,
        }
    }
}
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Default)]
#[serde(default)]
pub struct QuickLaunch {
    pub name: String,
    pub command: String,
}
pub fn default_quick_launch() -> Vec<QuickLaunch> {
    [
        ("Claude Code", "claude"),
        ("Codex", "codex"),
        ("Grok", "grok"),
    ]
    .iter()
    .map(|(n, c)| QuickLaunch {
        name: n.to_string(),
        command: c.to_string(),
    })
    .collect()
}
impl Default for Agents {
    fn default() -> Self {
        Self {
            detect_claude: t(),
            detect_codex: t(),
            detect_grok: t(),
            detect: Default::default(),
            manifest_update: t(),
            manifest_catalog_url: String::new(),
            notify_state: t(),
            approval_timeout_secs: u_120(),
            on_timeout: s_deny(),
            policy_port: 0,
            write_to_pty: "ask".into(),
            api_spawn: s_allow(),
            worktree_root: String::new(),
            ui_collapsed: Vec::new(),
            recent_projects: Vec::new(),
            quick_launch: default_quick_launch(),
            pinned_clis: Vec::new(),
            show_panel: false,
            model_bar_mode: AgentModelBarMode::default(),
            project_mark: s_dot(),
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(default)]
pub struct Permissions {
    pub mode: Mode,
    pub max_auto_risk: String,
    pub prod_confirm: bool,
    pub dangerous_confirm: bool,
    pub rules: Vec<Rule>,
}
impl Default for Permissions {
    fn default() -> Self {
        let r = |id: &str, cmd: &str, e: Effect, why: &str| Rule {
            id: id.into(),
            principal: "*".into(),
            action: "exec".into(),
            command: cmd.into(),
            effect: e,
            reason: why.into(),
        };
        Self {
            mode: Mode::Ask,
            max_auto_risk: s_r1(),
            prod_confirm: t(),
            dangerous_confirm: t(),
            rules: vec![
                r("read-only", "ls*", Effect::Allow, "只读命令"),
                r("git-read", "git status*", Effect::Allow, "只读 git"),
                r(
                    "no-force-push",
                    "git push*--force*",
                    Effect::Deny,
                    "禁止强推",
                ),
                r("pkg-install", "*install*", Effect::Ask, "安装依赖需确认"),
            ],
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(default)]
pub struct Audit {
    pub dir: String,
    pub retention_days: u64,
    pub log_commands: bool,
}
impl Default for Audit {
    fn default() -> Self {
        Self {
            dir: s_auditdir(),
            retention_days: u_90(),
            log_commands: false,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(default)]
pub struct SessionCfg {
    pub persistent: String,
    pub restore_layout: bool,
    pub confirm_close: bool,
    pub auto_reconnect: bool,
    pub local_daemon: bool,
    /// SFTP split pane follows the neighbouring terminal's cwd (OSC 7 / prompt).
    pub sftp_follow_cwd: bool,
    /// Double-click on a sidebar host asks before opening another tab (PRD 5.24).
    pub confirm_new_tab: bool,
    /// After a layout restore, ask before re-running the last Agent command. Off by default.
    pub prompt_resume_agent: bool,
}
impl Default for SessionCfg {
    fn default() -> Self {
        Self {
            confirm_new_tab: t(),
            persistent: s_off(),
            restore_layout: t(),
            confirm_close: t(),
            auto_reconnect: t(),
            local_daemon: false,
            sftp_follow_cwd: t(),
            prompt_resume_agent: false,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(default)]
pub struct Notify {
    pub desktop: bool,
    pub agent_blocked: bool,
    pub long_command_secs: u64,
    pub sound: bool,
    /// Keyword-triggered notifications: regex matched against each output line (rate-limited 10s per rule).
    pub keywords: Vec<KeywordNotify>,
}
impl Default for Notify {
    fn default() -> Self {
        Self {
            desktop: t(),
            agent_blocked: t(),
            long_command_secs: u_10(),
            sound: false,
            keywords: default_keywords(),
        }
    }
}
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Default)]
#[serde(default)]
pub struct KeywordNotify {
    pub pattern: String,
    pub title: String,
}
fn default_keywords() -> Vec<KeywordNotify> {
    vec![
        KeywordNotify {
            pattern: r"(?i)\b(build|deploy|deployment) (failed|succeeded|finished|done)\b".into(),
            title: "Build/Deploy".into(),
        },
        KeywordNotify {
            pattern: r"(?i)\b(out of memory|segmentation fault|kernel panic)\b".into(),
            title: "Crash".into(),
        },
    ]
}
/// Recording (asciicast v2).
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(default)]
pub struct Recording {
    pub redact: bool,
    pub dir: String,
}
impl Default for Recording {
    fn default() -> Self {
        Self {
            redact: true,
            dir: String::new(),
        }
    }
}

/// Finder-style color tags (PRD 5.23): custom names per color; one color means "production"
/// for the permission engine (stricter confirmation, `env:prod` rules).
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(default)]
pub struct Tags {
    pub production: String,
    pub names: std::collections::BTreeMap<String, String>,
    /// User-defined tags (id, name, "#rrggbb").
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub custom: Vec<TagDef>,
    /// Built-in color tags the user deleted.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub hidden: Vec<String>,
}
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Default)]
#[serde(default)]
pub struct TagDef {
    pub id: String,
    pub name: String,
    pub color: String,
}
impl Default for Tags {
    fn default() -> Self {
        Self {
            production: "red".into(),
            names: Default::default(),
            custom: vec![],
            hidden: vec![],
        }
    }
}
impl Tags {
    /// Display name: custom name, else "production" for the production color, else the color name.
    pub fn name(&self, id: &str) -> String {
        if let Some(d) = self.custom.iter().find(|d| d.id == id) {
            return d.name.clone();
        }
        if let Some(n) = self.names.get(id).filter(|n| !n.trim().is_empty()) {
            return n.clone();
        }
        if id == self.production {
            return ssh_term_proto::i18n::t("tag.production").to_string();
        }
        ssh_term_proto::i18n::t(&format!("tag.{id}")).to_string()
    }
    /// Dot color of a tag id.
    pub fn rgb(&self, id: &str) -> u32 {
        self.custom
            .iter()
            .find(|d| d.id == id)
            .and_then(|d| ssh_term_proto::hosttree::parse_hex(&d.color))
            .unwrap_or_else(|| ssh_term_proto::hosttree::color_rgb(id))
    }
    /// Defined tags in display order: built-in colors (minus deleted ones), then custom tags.
    pub fn all(&self) -> Vec<(String, String)> {
        ssh_term_proto::hosttree::COLORS
            .iter()
            .filter(|c| !self.hidden.iter().any(|h| h == *c))
            .map(|c| (c.to_string(), self.name(c)))
            .chain(self.custom.iter().map(|d| (d.id.clone(), d.name.clone())))
            .collect()
    }
}

/// Core sidebar modules that are always enabled and cannot be disabled.
pub const CORE_MODULES: &[&str] = &["hosts", "remote", "sftp", "ports", "tools"];

/// Optional sidebar modules that can be toggled per workspace profile or individually in Settings.
pub const OPTIONAL_MODULES: &[&str] = &["agents", "database", "redis", "docker", "brew"];

pub fn is_core_module(id: &str) -> bool {
    CORE_MODULES.contains(&id)
}

/// Workspace role profile preset controlling which optional sidebar modules are enabled.
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq, Default)]
#[serde(rename_all = "lowercase")]
pub enum AppProfile {
    #[default]
    Full,
    Dev,
    Ops,
    Base,
    Custom,
}

impl AppProfile {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Full => "full",
            Self::Dev => "dev",
            Self::Ops => "ops",
            Self::Base => "base",
            Self::Custom => "custom",
        }
    }

    /// Optional module IDs disabled by default for this preset.
    pub fn default_disabled(self) -> &'static [&'static str] {
        match self {
            Self::Full | Self::Dev | Self::Custom => &[],
            Self::Ops | Self::Base => OPTIONAL_MODULES,
        }
    }
}

/// Sidebar state persisted across runs.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(default)]
pub struct Sidebar {
    /// Active workspace profile preset (`full` | `dev` | `ops` | `base` | `custom`).
    #[serde(default)]
    pub profile: AppProfile,
    /// Optional sidebar module IDs hidden from the activity strip and command palette.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub disabled_modules: Vec<String>,
    pub collapsed: Vec<String>,
    /** px, 180–480 */
    pub width: f32,
    /** px, 280–560; missing config uses AI_DOCK_W */
    #[serde(default = "default_ai_width")]
    pub ai_width: f32,
    /// Active tool window of the left activity strip (`hosts`, `sftp`, `database`, …).
    pub tool: String,
    /// Bottom tool window (transfers / logs) open, its height in px and active tab.
    pub bottom_open: bool,
    pub bottom_height: f32,
    pub bottom_tab: String,
    /// Left tool window collapsed (activity strip only).
    pub panel_hidden: bool,
    /// Also hide the left 36px activity icon strip when the left sidebar panel is collapsed.
    pub hide_strip_when_collapsed: bool,
    /// Hide the right 36px session tool icon strip.
    pub right_rail_hidden: bool,
    /// 工具模块：收藏与最近使用的工具 id。
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub tools_fav: Vec<String>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub tools_recent: Vec<String>,
    /// Shortcuts dismissed from a module's empty state (`tool:`, `db:`, `redis:`, `docker:`, `sftp:`).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub empty_hide: Vec<String>,
    /// 右侧栏：允许多张卡片同时展开（默认）；关闭后同一时间只保留一张。
    pub dock_multi: bool,
    /// 右侧栏已打开的卡片 id（`host-dock` / `ai-dock` / `snip-dock` / `hist-dock` / `dir-dock`），按打开先后排列，最后一个最近打开。
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub dock_open: Vec<String>,
    /// 右侧栏中折叠为标题行的卡片 id。
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub dock_min: Vec<String>,
    /// 按模块记忆的右侧栏已打开卡片（键为 `Tool::id()`）。
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub dock_open_by_tool: BTreeMap<String, Vec<String>>,
    /// 按模块记忆的右侧栏已折叠卡片（键为 `Tool::id()`）。
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub dock_min_by_tool: BTreeMap<String, Vec<String>>,
    /// 是否在导航型模块（Agent、Homebrew、工具箱、端口）中强制显示顶部标签。
    #[serde(default)]
    pub show_nav_tabs: bool,
    /// 进入纯净模式前左侧栏的展开状态；退出纯净模式时据此完整还原（跨重启保持一致）。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub clean_prev_sidebar: Option<bool>,
    /// 两张卡片展开时上方卡片占的高度比例（0.15–0.85）。
    pub dock_split: f32,
    /// 工具箱里输入与输出两个大文本区的分配比例（输入占的份额，0.2–0.8），所有工具共用一个值。
    pub tools_split: f32,
}
impl Default for Sidebar {
    fn default() -> Self {
        Self {
            profile: AppProfile::Full,
            disabled_modules: vec![],
            collapsed: vec![],
            width: SIDEBAR_W,
            ai_width: AI_DOCK_W,
            tool: "hosts".into(),
            bottom_open: false,
            bottom_height: BOTTOM_H,
            bottom_tab: "transfers".into(),
            panel_hidden: false,
            hide_strip_when_collapsed: false,
            right_rail_hidden: false,
            tools_fav: vec![],
            tools_recent: vec![],
            empty_hide: vec![],
            dock_multi: true,
            dock_open: vec![],
            dock_min: vec![],
            dock_open_by_tool: BTreeMap::new(),
            dock_min_by_tool: BTreeMap::new(),
            show_nav_tabs: false,
            clean_prev_sidebar: None,
            dock_split: 0.5,
            tools_split: 0.5,
        }
    }
}
impl Sidebar {
    /** left tool window starts collapsed */
    pub fn collapsed_panel(&self) -> bool {
        self.panel_hidden
    }

    /// Whether a sidebar module ID is enabled. Core modules are always enabled.
    pub fn is_module_enabled(&self, id: &str) -> bool {
        if is_core_module(id) {
            return true;
        }
        !self.disabled_modules.iter().any(|m| m == id)
    }

    /// Apply a workspace profile preset, resetting `disabled_modules` to that preset's defaults.
    pub fn apply_profile(&mut self, profile: AppProfile) {
        self.profile = profile;
        if profile != AppProfile::Custom {
            self.disabled_modules = profile
                .default_disabled()
                .iter()
                .map(|s| (*s).to_string())
                .collect();
        }
        if !self.is_module_enabled(&self.tool) {
            self.tool = "hosts".into();
        }
    }

    /// Toggle an optional module on/off without removing any user data.
    /// Core modules ignore disable requests. Updates `profile` to a matching preset or `Custom`.
    pub fn set_module_enabled(&mut self, id: &str, enabled: bool) {
        if is_core_module(id) {
            return;
        }
        if enabled {
            self.disabled_modules.retain(|m| m != id);
        } else if !self.disabled_modules.iter().any(|m| m == id) {
            self.disabled_modules.push(id.to_string());
        }
        // Keep disabled_modules in canonical optional-module order for deterministic config output.
        self.disabled_modules.retain(|m| !is_core_module(m));
        self.disabled_modules.sort_by_key(|m| {
            OPTIONAL_MODULES
                .iter()
                .position(|opt| opt == m)
                .unwrap_or(usize::MAX)
        });
        self.disabled_modules.dedup();

        let all_opt_disabled = OPTIONAL_MODULES
            .iter()
            .all(|opt| self.disabled_modules.iter().any(|m| m == opt));
        let none_disabled = self.disabled_modules.is_empty();
        if none_disabled {
            if !matches!(self.profile, AppProfile::Full | AppProfile::Dev) {
                self.profile = AppProfile::Full;
            }
        } else if all_opt_disabled {
            if !matches!(self.profile, AppProfile::Ops | AppProfile::Base) {
                self.profile = AppProfile::Base;
            }
        } else {
            self.profile = AppProfile::Custom;
        }

        if !self.is_module_enabled(&self.tool) {
            self.tool = "hosts".into();
        }
    }

    /// Resolve the remembered `(open, minimized)` right-dock card IDs for a given module.
    /// Falls back to legacy `dock_open`/`dock_min` for `hosts`, or `default_dock` on first visit.
    pub fn docks_for(&self, tool_id: &str, default_dock: Option<&str>) -> (Vec<String>, Vec<String>) {
        if let Some(open) = self.dock_open_by_tool.get(tool_id) {
            let min = self
                .dock_min_by_tool
                .get(tool_id)
                .cloned()
                .unwrap_or_default();
            return (open.clone(), min);
        }
        if tool_id == "hosts" {
            return (self.dock_open.clone(), self.dock_min.clone());
        }
        let open = default_dock.into_iter().map(String::from).collect();
        (open, vec![])
    }
}
/// Default bottom tool window height.
pub const BOTTOM_H: f32 = 220.0;
/// Default sidebar width (double-click on its edge resets to this).
pub const SIDEBAR_W: f32 = 260.0;
/// Default AI dock width (double-click on its edge resets to this).
pub const AI_DOCK_W: f32 = 380.0;
fn default_ai_width() -> f32 {
    AI_DOCK_W
}

/// A directory the user wants one click away. `host` empty means the local shell;
/// otherwise it is the sidebar host name.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Default)]
#[serde(default)]
pub struct Place {
    pub name: String,
    pub path: String,
    pub host: String,
    /// Sidebar group path. Empty means the top level of Connections.
    pub group: String,
    /// 自定义图标：文件夹字形 id（`iconset::FOLDER_GLYPHS`），缺省为纯文件夹。
    #[serde(skip_serializing_if = "Option::is_none")]
    pub icon: Option<String>,
    /// 自定义图标颜色 id（`iconset::COLORS`），缺省为蓝色。
    #[serde(skip_serializing_if = "Option::is_none")]
    pub icon_color: Option<String>,
}

/// Zero-server E2EE sync configuration. Passwords / passphrases NEVER live here
/// (they are stored exclusively in `SecretStore`).
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(default)]
pub struct SyncSettings {
    /// Sync backend: `""` / `"off"` | `"local_dir"` | `"webdav"` | `"git"`.
    pub kind: String,
    /// Local folder path for `"local_dir"` backend (machine-local; cleared on export).
    pub local_dir: String,
    /// WebDAV base URL for `"webdav"` backend.
    pub webdav_url: String,
    /// WebDAV username (password lives ONLY in `SecretStore`).
    pub webdav_user: String,
    /// Git repository URL for `"git"` backend.
    pub git_repo_url: String,
    /// Git branch for `"git"` backend (default `"main"`).
    pub git_branch: String,
    /// Include E2EE encrypted secrets vault in sync bundles (default `true`).
    pub include_secrets: bool,
    /// Include SSH private keys in the E2EE vault (default `false`).
    pub include_private_keys: bool,
    /// Automatically check / pull sync on startup (default `false`).
    pub auto_sync_on_start: bool,
    /// RFC3339 timestamp of the last successful sync (machine-local; cleared on export).
    pub last_sync_at: String,
    /// Content hash of the last synced bundle (machine-local; cleared on export).
    pub last_sync_hash: String,
    /// Stable per-device UUID (machine-local; cleared on export).
    pub device_id: String,
}

impl Default for SyncSettings {
    fn default() -> Self {
        Self {
            kind: s_off(),
            local_dir: String::new(),
            webdav_url: String::new(),
            webdav_user: String::new(),
            git_repo_url: String::new(),
            git_branch: "main".into(),
            include_secrets: true,
            include_private_keys: false,
            auto_sync_on_start: false,
            last_sync_at: String::new(),
            last_sync_hash: String::new(),
            device_id: String::new(),
        }
    }
}

/// P2P remote control & remote Agent workbench configuration.
/// Secrets (`Server Key`, fixed host access password hash) NEVER live here — they are stored
/// exclusively in `SecretStore` (`remote:server_key`, `remote:host_pw_hash`).
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(default)]
pub struct RemoteConfig {
    pub enabled: bool,
    pub server_url: String,
    pub udp_port: u16,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cert_pin_sha256: Option<String>,
    pub tls_mode: String,
    pub host_enabled: bool,
    pub host_locked: bool,
    pub access_mode: String,
    pub network_mode: String,
    pub proxy_mode: String,
    pub proxy_url: String,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub allowed_dirs: Vec<String>,
    pub device_alias: String,
    /// Indicator only (true once host password hash is stored in SecretStore).
    pub default_password_set: bool,
}

fn strip_local_suffix(name: &str) -> String {
    let trimmed = name.trim();
    if trimmed.len() > 6 && trimmed[trimmed.len() - 6..].eq_ignore_ascii_case(".local") {
        trimmed[..trimmed.len() - 6].trim().to_string()
    } else {
        trimmed.to_string()
    }
}

pub fn default_device_alias() -> String {
    #[cfg(target_os = "macos")]
    if let Ok(out) = std::process::Command::new("scutil")
        .args(["--get", "ComputerName"])
        .output()
    {
        if out.status.success() {
            let name = String::from_utf8_lossy(&out.stdout).trim().to_string();
            if !name.is_empty() {
                return name;
            }
        }
    }
    if let Some(name) = sysinfo::System::host_name()
        .map(|s| strip_local_suffix(&s))
        .filter(|s| !s.is_empty())
    {
        return name;
    }
    std::env::var("HOSTNAME")
        .or_else(|_| std::env::var("COMPUTERNAME"))
        .ok()
        .map(|s| strip_local_suffix(&s))
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| "ShellAX".into())
}

impl Default for RemoteConfig {
    fn default() -> Self {
        Self {
            enabled: false,
            server_url: String::new(),
            udp_port: 3478,
            cert_pin_sha256: None,
            tls_mode: "pin".into(),
            host_enabled: false,
            host_locked: false,
            access_mode: "password_and_tofu".into(),
            network_mode: "auto".into(),
            proxy_mode: "direct".into(),
            proxy_url: String::new(),
            allowed_dirs: Vec::new(),
            device_alias: default_device_alias(),
            default_password_set: false,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Default)]
#[serde(default)]
pub struct Settings {
    pub general: General,
    pub recording: Recording,
    pub appearance: Appearance,
    pub font: Font,
    pub terminal: Terminal,
    pub suggest: Suggest,
    pub ssh: Ssh,
    pub credentials: Credentials,
    pub ai: Ai,
    pub agents: Agents,
    pub permissions: Permissions,
    pub audit: Audit,
    pub session: SessionCfg,
    /// action id -> keystroke, e.g. "split" = "ctrl-shift-d"; missing = default
    pub keys: std::collections::BTreeMap<String, String>,
    pub notify: Notify,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub hosts: Vec<HostEntry>,
    /// Host tree groups (PRD 5.23), sidebar order.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub groups: Vec<ssh_term_proto::hosttree::GroupEntry>,
    pub tags: Tags,
    pub sidebar: Sidebar,
    /// Saved directories opened from the sidebar.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub places: Vec<Place>,
    /// Database connections (`[[db]]`, v0.2): share the host group tree and tags.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub db: Vec<ssh_term_proto::assets::DbConn>,
    /// Redis connections (`[[redis]]`, v0.2 PRD §6.4).
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub redis: Vec<ssh_term_proto::assets::RedisConn>,
    /// Docker engines (`[[docker]]`, v0.2 PRD §6.5).
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub docker: Vec<ssh_term_proto::assets::DockerEndpoint>,
    /// Local database MCP server. Omitted from config.toml until the user changes it.
    #[serde(
        default,
        skip_serializing_if = "ssh_term_proto::db_mcp::McpConfig::is_default"
    )]
    pub db_mcp: ssh_term_proto::db_mcp::McpConfig,
    /// Zero-server E2EE sync settings (never contains passwords or passphrases).
    #[serde(default)]
    pub sync: SyncSettings,
    /// P2P remote control & remote Agent workbench settings (never contains secrets).
    #[serde(default)]
    pub remote: RemoteConfig,
    /// legacy top-level keys (v0.5 files); folded into sections on load
    #[serde(skip_serializing)]
    pub theme: Option<String>,
    #[serde(skip_serializing)]
    pub known_hosts: Option<String>,
    #[serde(skip_serializing)]
    pub ssh_config: Option<String>,
}

pub fn config_path() -> PathBuf {
    if let Ok(p) = std::env::var("SHELLAX_CONFIG") {
        return p.into();
    }
    ssh_term_proto::platform::config_dir().join("config.toml")
}

impl Settings {
    pub fn parse(src: &str) -> anyhow::Result<Settings> {
        let mut s: Settings = toml::from_str(src)?;
        if let Some(v) = s.theme.take() {
            s.appearance.theme = v;
        }
        if let Some(v) = s.known_hosts.take() {
            s.ssh.known_hosts = v;
        }
        if let Some(v) = s.ssh_config.take() {
            s.ssh.ssh_config = v;
        }
        for h in &mut s.hosts {
            h.source = "config";
        }
        // PRD 5.23: production flag -> production color tag; groups referenced by hosts exist
        let prod = s.tags.production.clone();
        ssh_term_proto::hosttree::migrate_production(&mut s.hosts, &prod);
        // font.line_height is now a multiplier of the font's own line metrics (ascent + descent);
        // the old default 1.4 (a multiplier of the point size) maps to 1.0
        if (s.font.line_height - 1.4).abs() < 1e-4 {
            s.font.line_height = 1.0;
        }
        // built-in themes renamed with the product (AgentShell → shellax)
        for t in [
            &mut s.appearance.theme,
            &mut s.appearance.light_theme,
            &mut s.appearance.dark_theme,
        ] {
            for old in ["AgentShell ", "coossh "] {
                if let Some(rest) = t.strip_prefix(old) {
                    *t = format!("ShellAX {rest}");
                }
            }
            if let Some(rest) = t.strip_prefix("macOS ") {
                *t = rest.to_string();
            }
        }
        ssh_term_proto::hosttree::ensure_groups(&s.hosts, &mut s.groups);
        ssh_term_proto::assets::normalize_dbs(&mut s.db);
        ssh_term_proto::assets::normalize_kv_docker(&mut s.redis, &mut s.docker);
        ssh_term_proto::assets::ensure_asset_groups(&s.db, &mut s.groups);
        s.sidebar.disabled_modules.retain(|m| !is_core_module(m));
        if s.sidebar.tool.is_empty() || !s.sidebar.is_module_enabled(&s.sidebar.tool) {
            s.sidebar.tool = "hosts".into();
        }
        s.sidebar.dock_split = s.sidebar.dock_split.clamp(0.15, 0.85);
        s.sidebar.tools_split = if s.sidebar.tools_split.is_finite() {
            s.sidebar.tools_split.clamp(0.2, 0.8)
        } else {
            0.5
        };
        Ok(s)
    }
    pub fn load() -> (Settings, Option<String>) {
        let path = config_path();
        let bytes = match std::fs::read(&path) {
            Ok(b) => b,
            Err(_) => return (Settings::default(), None),
        };
        let err = match std::str::from_utf8(&bytes) {
            Ok(src) => match Settings::parse(src) {
                Ok(s) => return (s, None),
                Err(e) => e.to_string(),
            },
            Err(e) => e.to_string(),
        };
        let backups_dir = ssh_term_proto::ext::app_data_dir().join("backups");
        let backup_path = backup_corrupt_config(&bytes, &backups_dir);
        let msg = match backup_path {
            Some(p) => format!("config.toml 解析失败（已备份至 {}）：{err}", p.display()),
            None => format!("config.toml 解析失败：{err}"),
        };
        (Settings::default(), Some(msg))
    }
    pub fn save(&self) -> anyhow::Result<()> {
        let p = config_path();
        if let Some(d) = p.parent() {
            std::fs::create_dir_all(d)?;
        }
        let fresh = tidy_floats(&toml::to_string_pretty(self)?);
        // keep the user's comments, key order and formatting: merge into the existing document
        let body = match std::fs::read_to_string(&p) {
            Ok(old) => merge_preserving(&old, &fresh).unwrap_or_else(|_| {
                format!("# ShellAX settings — written by the settings page\n{fresh}")
            }),
            Err(_) => format!("# ShellAX settings — written by the settings page\n{fresh}"),
        };
        let tmp = p.with_extension("toml.tmp");
        std::fs::write(&tmp, body)?;
        std::fs::rename(tmp, p)?;
        Ok(())
    }

    /// Return a portable copy suitable for export or sync: strips any embedded proxy password
    /// and clears machine-local runtime state (`sync.local_dir`, `sync.last_sync_*`,
    /// `sync.device_id`, `agents.recent_projects`).
    pub fn sanitized_for_export(&self) -> Settings {
        let mut copy = self.clone();
        copy.ssh.proxy = sanitize_proxy_url(&copy.ssh.proxy).0;
        copy.remote.proxy_url = sanitize_proxy_url(&copy.remote.proxy_url).0;
        copy.agents.recent_projects.clear();
        copy.sync.local_dir.clear();
        copy.sync.last_sync_at.clear();
        copy.sync.last_sync_hash.clear();
        copy.sync.device_id.clear();
        copy.remote.host_locked = false;
        copy.remote.default_password_set = false;
        copy
    }

    /// A copy of the settings file for another machine. Strips embedded proxy passwords and
    /// refuses if any secret field or plaintext proxy credential remains present.
    pub fn export_text(&self) -> anyhow::Result<String> {
        let sanitized = self.sanitized_for_export();
        let fresh = tidy_floats(&toml::to_string_pretty(&sanitized)?);
        let value: toml::Value = toml::from_str(&fresh)?;
        if let Some(path) = secret_field(&value, "") {
            anyhow::bail!("refusing to export secret field {path}");
        }
        Ok(format!("# ShellAX settings export\n{fresh}"))
    }
}

/// Best-effort backup of an unparseable `config.toml` into `<backups_dir>/corrupt-<timestamp>.toml`.
/// Never panics; returns the written backup path on success.
fn backup_corrupt_config(raw: &[u8], backups_dir: &std::path::Path) -> Option<PathBuf> {
    std::fs::create_dir_all(backups_dir).ok()?;
    let ts = chrono::Local::now().format("%Y%m%d-%H%M%S-%3f");
    let dest = backups_dir.join(format!("corrupt-{ts}.toml"));
    let tmp = dest.with_extension("toml.tmp");
    if std::fs::write(&tmp, raw).is_ok() && std::fs::rename(&tmp, &dest).is_ok() {
        return Some(dest);
    }
    let _ = std::fs::remove_file(&tmp);
    std::fs::write(&dest, raw).ok()?;
    Some(dest)
}

/// Strip any embedded `user:pass@` password from a proxy URL, returning
/// `(sanitized_url, extracted_password)`. Preserves scheme, username, host, port, and suffix.
pub fn sanitize_proxy_url(raw: &str) -> (String, Option<String>) {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return (String::new(), None);
    }
    let Some((scheme, after_scheme)) = trimmed.split_once("://") else {
        return (trimmed.to_string(), None);
    };
    let (authority, suffix) = match after_scheme.find('/') {
        Some(idx) => (&after_scheme[..idx], &after_scheme[idx..]),
        None => (after_scheme, ""),
    };
    let Some((userinfo, hostport)) = authority.rsplit_once('@') else {
        return (trimmed.to_string(), None);
    };
    let Some((user, pass)) = userinfo.split_once(':') else {
        return (trimmed.to_string(), None);
    };
    let clean = if user.is_empty() {
        format!("{scheme}://{hostport}{suffix}")
    } else {
        format!("{scheme}://{user}@{hostport}{suffix}")
    };
    let extracted = (!pass.is_empty()).then(|| pass.to_string());
    (clean, extracted)
}

/// Strategy when an imported item matches an existing local item.
#[allow(dead_code)]
#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub enum ConflictPolicy {
    /// Overlay non-empty incoming fields onto local item; preserve local non-empty values when
    /// incoming is empty, and keep local-only items.
    #[default]
    MergeKeepLocal,
    /// Replace matching local item completely with incoming; keep local-only items.
    OverwriteIncoming,
    /// Keep matching local item completely unchanged; only add new incoming items.
    SkipExisting,
}

/// Granular per-module toggle controlling which sections are imported from a config or bundle.
#[allow(dead_code)]
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ImportModuleSelection {
    pub hosts: bool,
    pub links: bool,
    pub preferences: bool,
    pub credentials: bool,
    pub snippets: bool,
    pub forwards: bool,
    pub queries: bool,
    pub themes: bool,
    pub extensions: bool,
    pub secrets: bool,
    pub private_keys: bool,
}

#[allow(dead_code)]
impl ImportModuleSelection {
    pub fn all() -> Self {
        Self {
            hosts: true,
            links: true,
            preferences: true,
            credentials: true,
            snippets: true,
            forwards: true,
            queries: true,
            themes: true,
            extensions: true,
            secrets: true,
            private_keys: true,
        }
    }
}

impl Default for ImportModuleSelection {
    fn default() -> Self {
        Self::all()
    }
}

/// What an import will change. `next` is the settings to write after the user confirms.
pub struct ImportPlan {
    pub added_hosts: usize,
    pub updated_hosts: usize,
    pub kept_hosts: usize,
    pub added_links: usize,
    pub updated_links: usize,
    pub kept_links: usize,
    pub setting_changes: Vec<String>,
    pub next: Settings,
}

#[allow(dead_code)]
pub fn plan_import(current: &Settings, incoming: &Settings) -> ImportPlan {
    plan_import_with_options(
        current,
        incoming,
        ConflictPolicy::MergeKeepLocal,
        &ImportModuleSelection::all(),
    )
}

#[allow(dead_code)]
pub fn plan_import_with_options(
    current: &Settings,
    incoming: &Settings,
    policy: ConflictPolicy,
    sel: &ImportModuleSelection,
) -> ImportPlan {
    let mut next = if sel.preferences {
        let mut s = incoming.clone();
        // Preserve machine-local sync runtime state and device identity.
        s.sync.local_dir = current.sync.local_dir.clone();
        s.sync.last_sync_at = current.sync.last_sync_at.clone();
        s.sync.last_sync_hash = current.sync.last_sync_hash.clone();
        if !current.sync.device_id.trim().is_empty() {
            s.sync.device_id = current.sync.device_id.clone();
        }
        if s.agents.recent_projects.is_empty() {
            s.agents.recent_projects = current.agents.recent_projects.clone();
        }
        // Preserve local proxy credentials when incoming carries the same sanitized proxy URL.
        if !current.ssh.proxy.is_empty() {
            let (cur_sanitized, cur_pw) = sanitize_proxy_url(&current.ssh.proxy);
            if cur_pw.is_some() && cur_sanitized == s.ssh.proxy {
                s.ssh.proxy = current.ssh.proxy.clone();
            }
        }
        if !current.remote.proxy_url.is_empty() {
            let (cur_sanitized, cur_pw) = sanitize_proxy_url(&current.remote.proxy_url);
            if cur_pw.is_some() && cur_sanitized == s.remote.proxy_url {
                s.remote.proxy_url = current.remote.proxy_url.clone();
            }
        }
        s
    } else {
        current.clone()
    };

    let (added_hosts, updated_hosts, kept_hosts) = if sel.hosts {
        let (hosts, added, updated, kept) =
            merge_hosts_with_policy(&current.hosts, &incoming.hosts, policy);
        next.hosts = hosts;
        (added, updated, kept)
    } else {
        next.hosts = current.hosts.clone();
        (0, 0, current.hosts.len())
    };

    let (added_links, updated_links, kept_links) = if sel.links {
        let (db, a, u, k) = merge_json_list_with_policy(&current.db, &incoming.db, policy);
        next.db = db;
        let (redis, a2, u2, k2) =
            merge_json_list_with_policy(&current.redis, &incoming.redis, policy);
        next.redis = redis;
        let (docker, a3, u3, k3) =
            merge_json_list_with_policy(&current.docker, &incoming.docker, policy);
        next.docker = docker;
        (a + a2 + a3, u + u2 + u3, k + k2 + k3)
    } else {
        next.db = current.db.clone();
        next.redis = current.redis.clone();
        next.docker = current.docker.clone();
        (
            0,
            0,
            current.db.len() + current.redis.len() + current.docker.len(),
        )
    };

    if sel.hosts || sel.links {
        let (groups, _, _, _) =
            merge_groups_with_policy(&current.groups, &incoming.groups, policy);
        next.groups = groups;
        ssh_term_proto::hosttree::ensure_groups(&next.hosts, &mut next.groups);
        ssh_term_proto::assets::ensure_asset_groups(&next.db, &mut next.groups);
    } else {
        next.groups = current.groups.clone();
    }

    let mut setting_changes = Vec::new();
    if let (Ok(a), Ok(b)) = (
        toml::Value::try_from(current),
        toml::Value::try_from(&next),
    ) {
        diff_settings("", &a, &b, &mut setting_changes);
    }
    ImportPlan {
        added_hosts,
        updated_hosts,
        kept_hosts,
        added_links,
        updated_links,
        kept_links,
        setting_changes,
        next,
    }
}

fn secret_field(v: &toml::Value, path: &str) -> Option<String> {
    match v {
        toml::Value::Table(t) => {
            for (k, child) in t {
                let p = if path.is_empty() {
                    k.clone()
                } else {
                    format!("{path}.{k}")
                };
                if matches!(
                    k.to_ascii_lowercase().as_str(),
                    "password"
                        | "api_key"
                        | "secret"
                        | "access_token"
                        | "private_key"
                        | "passphrase"
                        | "webdav_password"
                        | "proxy_password"
                ) {
                    return Some(p);
                }
                if p == "ssh.proxy" || p == "remote.proxy_url" {
                    if let toml::Value::String(raw) = child {
                        if sanitize_proxy_url(raw).1.is_some() {
                            return Some(p);
                        }
                    }
                }
                if let Some(found) = secret_field(child, &p) {
                    return Some(found);
                }
            }
            None
        }
        toml::Value::Array(items) => items.iter().find_map(|c| secret_field(c, path)),
        _ => None,
    }
}

fn host_key(h: &ssh_term_proto::hosts::HostEntry) -> String {
    let proto = h.effective_default_connect();
    let port = match proto {
        "rdp" => h.effective_rdp_port(),
        "winrm" => h.effective_winrm_port(),
        _ => h.port.filter(|p| *p > 0).unwrap_or(22),
    };
    format!(
        "{}|{}|{}|{}|{}",
        proto,
        h.host.trim().to_lowercase(),
        port,
        h.user.as_deref().unwrap_or("").trim().to_lowercase(),
        h.credential_id
            .as_deref()
            .unwrap_or("")
            .trim()
            .to_lowercase()
    )
}

fn merge_hosts_with_policy(
    local: &[ssh_term_proto::hosts::HostEntry],
    incoming: &[ssh_term_proto::hosts::HostEntry],
    policy: ConflictPolicy,
) -> (Vec<ssh_term_proto::hosts::HostEntry>, usize, usize, usize) {
    let mut out = Vec::new();
    let mut used = vec![false; local.len()];
    let mut added = 0;
    let mut updated = 0;
    let mut kept = 0;
    for inc in incoming {
        let inc_key = host_key(inc);
        if let Some(i) = local
            .iter()
            .enumerate()
            .position(|(idx, h)| !used[idx] && host_key(h) == inc_key)
        {
            used[i] = true;
            match policy {
                ConflictPolicy::MergeKeepLocal => {
                    out.push(overlay_host(&local[i], inc));
                    updated += 1;
                }
                ConflictPolicy::OverwriteIncoming => {
                    let mut h = inc.clone();
                    h.source = "config";
                    out.push(h);
                    updated += 1;
                }
                ConflictPolicy::SkipExisting => {
                    out.push(local[i].clone());
                    kept += 1;
                }
            }
        } else {
            let mut h = inc.clone();
            h.source = "config";
            out.push(h);
            added += 1;
        }
    }
    for (i, h) in local.iter().enumerate() {
        if !used[i] {
            out.push(h.clone());
            kept += 1;
        }
    }
    (out, added, updated, kept)
}

fn take_owned(dst: &mut String, src: &str) {
    if !src.trim().is_empty() {
        *dst = src.to_string();
    }
}
fn take_opt(dst: &mut Option<String>, src: &Option<String>) {
    if let Some(s) = src {
        if !s.trim().is_empty() {
            *dst = Some(s.clone());
        }
    }
}

fn overlay_host(
    local: &ssh_term_proto::hosts::HostEntry,
    inc: &ssh_term_proto::hosts::HostEntry,
) -> ssh_term_proto::hosts::HostEntry {
    // Exhaustive destructuring guarantees new fields added to `HostEntry` cannot be silently dropped.
    let ssh_term_proto::hosts::HostEntry {
        name,
        host,
        user,
        port,
        identity_file,
        group,
        auth,
        production,
        tags,
        jump,
        use_proxy,
        cert,
        icon,
        icon_color,
        os,
        shell,
        encoding,
        rdp_port,
        winrm_port,
        winrm_tls,
        credential_id,
        default_connect,
        source: _,
    } = inc;
    let mut h = local.clone();
    take_owned(&mut h.name, name);
    take_owned(&mut h.host, host);
    take_opt(&mut h.user, user);
    if let Some(p) = port.filter(|p| *p > 0) {
        h.port = Some(p);
    }
    take_opt(&mut h.identity_file, identity_file);
    take_opt(&mut h.group, group);
    take_opt(&mut h.auth, auth);
    if *production {
        h.production = true;
    }
    if !tags.is_empty() {
        h.tags = tags.clone();
    }
    take_opt(&mut h.jump, jump);
    if *use_proxy {
        h.use_proxy = true;
    }
    take_opt(&mut h.cert, cert);
    take_opt(&mut h.icon, icon);
    take_opt(&mut h.icon_color, icon_color);
    if let Some(inc_os) = *os {
        if inc_os != ssh_term_proto::hosts::HostOs::Auto || h.os.is_none() {
            h.os = Some(inc_os);
        }
    }
    take_opt(&mut h.shell, shell);
    take_opt(&mut h.encoding, encoding);
    if let Some(p) = rdp_port.filter(|p| *p > 0) {
        h.rdp_port = Some(p);
    }
    if let Some(p) = winrm_port.filter(|p| *p > 0) {
        h.winrm_port = Some(p);
    }
    if winrm_tls.is_some() {
        h.winrm_tls = *winrm_tls;
    }
    take_opt(&mut h.credential_id, credential_id);
    take_opt(&mut h.default_connect, default_connect);
    h.source = "config";
    h
}

fn merge_json_list_with_policy<T>(
    local: &[T],
    incoming: &[T],
    policy: ConflictPolicy,
) -> (Vec<T>, usize, usize, usize)
where
    T: serde::Serialize + serde::de::DeserializeOwned + Clone,
{
    let to_val = |item: &T| serde_json::to_value(item).unwrap_or(serde_json::Value::Null);
    let local_v: Vec<_> = local.iter().map(to_val).collect();
    let incoming_v: Vec<_> = incoming.iter().map(to_val).collect();
    let id = |v: &serde_json::Value| {
        v.get("id")
            .and_then(|x| x.as_str())
            .unwrap_or("")
            .to_string()
    };
    let mut out = Vec::new();
    let mut used = vec![false; local_v.len()];
    let mut added = 0;
    let mut updated = 0;
    let mut kept = 0;
    for inc in &incoming_v {
        let key = id(inc);
        if !key.is_empty() {
            if let Some(i) = local_v
                .iter()
                .enumerate()
                .position(|(idx, h)| !used[idx] && id(h) == key)
            {
                used[i] = true;
                match policy {
                    ConflictPolicy::MergeKeepLocal => {
                        out.push(overlay_json(local_v[i].clone(), inc.clone()));
                        updated += 1;
                    }
                    ConflictPolicy::OverwriteIncoming => {
                        out.push(inc.clone());
                        updated += 1;
                    }
                    ConflictPolicy::SkipExisting => {
                        out.push(local_v[i].clone());
                        kept += 1;
                    }
                }
                continue;
            }
        }
        out.push(inc.clone());
        added += 1;
    }
    for (i, item) in local_v.iter().enumerate() {
        if !used[i] {
            out.push(item.clone());
            kept += 1;
        }
    }
    let parsed = out
        .into_iter()
        .filter_map(|v| serde_json::from_value(v).ok())
        .collect();
    (parsed, added, updated, kept)
}

fn overlay_json(mut base: serde_json::Value, inc: serde_json::Value) -> serde_json::Value {
    if let (serde_json::Value::Object(a), serde_json::Value::Object(b)) = (&mut base, inc) {
        for (k, v) in b {
            if v.is_null() {
                continue;
            }
            if let serde_json::Value::String(s) = &v {
                if s.trim().is_empty() {
                    continue;
                }
            }
            if let serde_json::Value::Array(items) = &v {
                if items.is_empty() {
                    continue;
                }
            }
            a.insert(k, v);
        }
    }
    base
}

fn merge_groups_with_policy(
    local: &[ssh_term_proto::hosttree::GroupEntry],
    incoming: &[ssh_term_proto::hosttree::GroupEntry],
    policy: ConflictPolicy,
) -> (Vec<ssh_term_proto::hosttree::GroupEntry>, usize, usize, usize) {
    let mut out = Vec::new();
    let mut used = vec![false; local.len()];
    let mut added = 0;
    let mut updated = 0;
    let mut kept = 0;
    for inc in incoming {
        if let Some(i) = local
            .iter()
            .enumerate()
            .position(|(idx, g)| !used[idx] && g.path == inc.path)
        {
            used[i] = true;
            match policy {
                ConflictPolicy::MergeKeepLocal => {
                    let mut g = local[i].clone();
                    if !inc.tags.is_empty() {
                        g.tags = inc.tags.clone();
                    }
                    if inc.icon.is_some() {
                        g.icon = inc.icon.clone();
                    }
                    if inc.icon_color.is_some() {
                        g.icon_color = inc.icon_color.clone();
                    }
                    out.push(g);
                    updated += 1;
                }
                ConflictPolicy::OverwriteIncoming => {
                    out.push(inc.clone());
                    updated += 1;
                }
                ConflictPolicy::SkipExisting => {
                    out.push(local[i].clone());
                    kept += 1;
                }
            }
        } else {
            out.push(inc.clone());
            added += 1;
        }
    }
    for (i, g) in local.iter().enumerate() {
        if !used[i] {
            out.push(g.clone());
            kept += 1;
        }
    }
    (out, added, updated, kept)
}

fn diff_settings(path: &str, old: &toml::Value, new: &toml::Value, out: &mut Vec<String>) {
    if out.len() >= 24 {
        return;
    }
    match (old, new) {
        (toml::Value::Table(a), toml::Value::Table(b)) => {
            let mut keys: Vec<&String> = a.keys().chain(b.keys()).collect();
            keys.sort();
            keys.dedup();
            for k in keys {
                if path.is_empty()
                    && matches!(
                        k.as_str(),
                        "hosts" | "groups" | "db" | "redis" | "docker" | "theme" | "known_hosts"
                            | "ssh_config"
                    )
                {
                    continue;
                }
                let child = if path.is_empty() {
                    k.clone()
                } else {
                    format!("{path}.{k}")
                };
                match (a.get(k), b.get(k)) {
                    (Some(x), Some(y)) if x != y => diff_settings(&child, x, y, out),
                    (None, Some(y)) => out.push(format!("{child}: — → {}", brief(y))),
                    (Some(x), None) => out.push(format!("{child}: {} → —", brief(x))),
                    _ => {}
                }
            }
        }
        (a, b) if a != b => out.push(format!("{path}: {} → {}", brief(a), brief(b))),
        _ => {}
    }
}

fn brief(v: &toml::Value) -> String {
    let s = match v {
        toml::Value::String(s) => s.clone(),
        other => other.to_string(),
    };
    let s = s.replace('\n', " ");
    if s.chars().count() > 40 {
        format!("{}…", s.chars().take(40).collect::<String>())
    } else {
        s
    }
}

impl Settings {
    // ---- generic dotted-path access used by the settings page
    pub fn get(&self, path: &str) -> Option<toml::Value> {
        let v = toml::Value::try_from(self).ok()?;
        path.split('.').try_fold(v, |v, k| v.get(k).cloned())
    }
    pub fn set(&mut self, path: &str, val: toml::Value) -> anyhow::Result<()> {
        let mut root = toml::Value::try_from(&*self)?;
        let mut cur = &mut root;
        let keys: Vec<&str> = path.split('.').collect();
        for k in &keys[..keys.len() - 1] {
            cur = cur
                .get_mut(*k)
                .ok_or_else(|| anyhow::anyhow!("no key {k}"))?;
        }
        let tbl = cur
            .as_table_mut()
            .ok_or_else(|| anyhow::anyhow!("not a table"))?;
        let last = keys[keys.len() - 1];
        // keep the existing type: parse strings into numbers where the field is numeric
        let val = match (tbl.get(last), val) {
            (Some(toml::Value::Integer(_)), toml::Value::String(s)) => {
                toml::Value::Integer(s.trim().parse()?)
            }
            (Some(toml::Value::Float(_)), toml::Value::String(s)) => {
                toml::Value::Float(s.trim().parse()?)
            }
            (Some(toml::Value::Array(_)), toml::Value::String(s)) => toml::Value::Array(
                s.split(',')
                    .map(|x| x.trim())
                    .filter(|x| !x.is_empty())
                    .map(|x| toml::Value::String(x.into()))
                    .collect(),
            ),
            (_, v) => v,
        };
        tbl.insert(last.into(), val);
        let hosts = std::mem::take(&mut self.hosts);
        let groups = std::mem::take(&mut self.groups);
        let mut new: Settings = root.try_into()?;
        new.hosts = hosts;
        new.groups = groups;
        *self = new;
        Ok(())
    }
    pub fn get_str(&self, path: &str) -> String {
        match self.get(path) {
            Some(toml::Value::String(s)) => s,
            Some(toml::Value::Array(a)) => a
                .iter()
                .filter_map(|v| v.as_str())
                .collect::<Vec<_>>()
                .join(", "),
            Some(toml::Value::Float(f)) => format!("{}", (f * 100.0).round() / 100.0),
            Some(v) => v.to_string(),
            None => String::new(),
        }
    }
    pub fn get_bool(&self, path: &str) -> bool {
        matches!(self.get(path), Some(toml::Value::Boolean(true)))
    }

    pub fn left_strip_auto_hide(&self) -> bool {
        self.appearance.clean_mode || self.sidebar.hide_strip_when_collapsed
    }
    pub fn right_rail_hidden(&self) -> bool {
        self.appearance.clean_mode || self.sidebar.right_rail_hidden
    }
    pub fn cwd_bar_visible(&self) -> bool {
        !self.appearance.clean_mode && self.terminal.show_cwd
    }
    pub fn statusbar_visible(&self) -> bool {
        !self.appearance.clean_mode && self.terminal.show_statusbar
    }
    pub fn pane_actions_visible(&self) -> bool {
        !self.appearance.clean_mode && self.terminal.show_pane_actions
    }

    /// Production = carries the production tag itself or through a group.
    pub fn host_is_production(&self, h: &HostEntry) -> bool {
        ssh_term_proto::hosttree::is_production(h, &self.groups, &self.tags.production)
    }
    /// Hosts of ~/.ssh/config (for import; they are no longer listed automatically).
    pub fn ssh_config_hosts(&self) -> Vec<HostEntry> {
        use ssh_term_proto::hosts::{expand_tilde, load_ssh_config};
        let path =
            std::env::var("SHELLAX_SSH_CONFIG").unwrap_or_else(|_| self.ssh.ssh_config.clone());
        load_ssh_config(&expand_tilde(&path))
    }
    /// Hosts for connection resolution (jump hosts, agents broker): config.toml entries first,
    /// then ~/.ssh/config (if enabled), defaults applied, production computed from tags.
    /// The sidebar shows only `self.hosts` (PRD 5.23).
    pub fn all_hosts(&self) -> Vec<HostEntry> {
        use ssh_term_proto::hosts::expand_tilde;
        let mut hosts: Vec<HostEntry> = self.hosts.clone();
        for h in &mut hosts {
            h.production = self.host_is_production(h);
        }
        let path =
            std::env::var("SHELLAX_SSH_CONFIG").unwrap_or_else(|_| self.ssh.ssh_config.clone());
        if self.ssh.read_ssh_config {
            for h in ssh_config_cached(&expand_tilde(&path)).iter() {
                if !hosts.iter().any(|x| x.name == h.name) {
                    hosts.push(h.clone());
                }
            }
        }
        for h in &mut hosts {
            if h.user.is_none() && !self.ssh.default_user.is_empty() {
                h.user = Some(self.ssh.default_user.clone());
            }
            if h.port.is_none() && self.ssh.default_port != 22 {
                h.port = Some(self.ssh.default_port);
            }
        }
        hosts
    }
    pub fn known_hosts_path(&self) -> PathBuf {
        ssh_term_proto::hosts::expand_tilde(
            &std::env::var("SHELLAX_KNOWN_HOSTS").unwrap_or_else(|_| self.ssh.known_hosts.clone()),
        )
    }
    pub fn ssh_opts(&self) -> ssh_term_proto::hosts::SshOpts {
        ssh_term_proto::hosts::SshOpts {
            default_user: self.ssh.default_user.clone(),
            default_port: self.ssh.default_port,
            agent_forward: self.ssh.agent_forwarding,
            kex: self.ssh.kex.clone(),
            ciphers: self.ssh.ciphers.clone(),
            jump: self.ssh.jump_host.clone(),
            remote_hooks: self.ssh.remote_agent_hooks,
            no_agent: !self.credentials.use_ssh_agent,
            extra_keys: self.credentials.extra_keys.clone(),
        }
    }
    /// Audit log path. The default directory follows `$XDG_DATA_HOME/shellax/audit`
    /// (same base as the GUI's data dir); an explicitly configured dir is used as is.
    pub fn audit_path(&self) -> PathBuf {
        audit_dir(&self.audit.dir).join("audit.jsonl")
    }
}

impl Settings {
    /// Inputs for the local policy service.
    pub fn policy_ctx(&self) -> ssh_term_proto::policy_server::PolicyCtx {
        use ssh_term_proto::policy::Risk;
        let mut prod_hosts = Vec::new();
        for h in self.hosts.iter().filter(|h| self.host_is_production(h)) {
            prod_hosts.push(h.name.clone());
            if !h.host.is_empty() {
                prod_hosts.push(h.host.clone());
            }
        }
        ssh_term_proto::policy_server::PolicyCtx {
            mode: self.permissions.mode,
            max_auto: self.permissions.max_auto_risk.parse().unwrap_or(Risk::R1),
            rules: self.permissions.rules.clone(),
            dangerous_confirm: self.permissions.dangerous_confirm,
            prod_confirm: self.permissions.prod_confirm,
            prod_hosts,
            approval_timeout: std::time::Duration::from_secs(
                self.agents.approval_timeout_secs.clamp(5, 3600),
            ),
            timeout_deny: self.agents.on_timeout != "ask",
            write_to_pty: ssh_term_proto::managed::get()
                .map(|m| m.cap_pty_write(&self.agents.write_to_pty))
                .unwrap_or_else(|| self.agents.write_to_pty.clone()),
            api_spawn: ssh_term_proto::managed::get()
                .map(|m| m.cap_agent_api_spawn(&self.agents.api_spawn))
                .unwrap_or_else(|| self.agents.api_spawn.clone()),
        }
    }
}

// ---- process-wide current settings (read from paint code, written by the settings page)
static CURRENT: RwLock<Option<Arc<Settings>>> = RwLock::new(None);
static GEN: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);

pub fn get() -> Arc<Settings> {
    if let Some(s) = CURRENT.read().unwrap().as_ref() {
        return s.clone();
    }
    let s = Arc::new(Settings::default());
    *CURRENT.write().unwrap() = Some(s.clone());
    s
}
/// Bumped whenever settings change; paint caches include it in their key.
pub fn generation() -> u64 {
    GEN.load(std::sync::atomic::Ordering::Relaxed)
}

pub fn install(mut s: Settings) {
    if let Ok(v) = std::env::var("THEME") {
        s.appearance.theme = v;
    }
    if let Ok(v) = std::env::var("TERM_FONT") {
        s.font.family = v;
    }
    if let Some(v) = std::env::var("TERM_FONT_SIZE")
        .ok()
        .and_then(|v| v.parse().ok())
    {
        s.font.size = v;
    }
    if s.remote.device_alias.trim().is_empty() || s.remote.device_alias.trim() == "ShellAX" {
        s.remote.device_alias = default_device_alias();
    }
    apply_runtime(&s);
    *CURRENT.write().unwrap() = Some(Arc::new(s));
    GEN.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
}

/// Push settings into library-level knobs (new sessions / connections pick them up).
fn apply_runtime(s: &Settings) {
    ssh_term_proto::i18n::set_language(&s.general.language);
    use std::sync::atomic::Ordering::Relaxed;
    ssh_term_proto::term::SCROLLBACK.store(s.terminal.scrollback.clamp(100, 1_000_000), Relaxed);
    ssh_term_proto::ssh::KEEPALIVE_SECS.store(s.ssh.keepalive_secs, Relaxed);
    ssh_term_proto::ssh::CONNECT_TIMEOUT_SECS.store(s.ssh.connect_timeout_secs, Relaxed);
    ssh_term_proto::ssh::RECONNECT.store(s.ssh.reconnect && s.session.auto_reconnect, Relaxed);
    ssh_term_proto::ssh::REUSE.store(s.ssh.reuse_connections, Relaxed);
    *ssh_term_proto::proxy::URL.lock().unwrap() = s.ssh.proxy.clone();
    *ssh_term_proto::proxy::NO_PROXY.lock().unwrap() = s.ssh.no_proxy.clone();
    ssh_term_proto::ssh::HOST_KEY_POLICY.store(
        match s.ssh.host_key_policy.as_str() {
            "strict" => 1,
            "accept-new" => 2,
            _ => 0,
        },
        Relaxed,
    );
    ssh_term_proto::local::INTEGRATE.store(
        if s.terminal.shell_integration == "off" {
            0
        } else if s.terminal.shell.is_empty() {
            1
        } else {
            2
        },
        Relaxed,
    );
    ssh_term_proto::ssh::STYLE.store(s.terminal.style, Relaxed);
    ssh_term_proto::prompt::set_runtime(
        ssh_term_proto::prompt::PromptStyle::parse(&s.terminal.prompt_style),
        s.terminal.prompt_override,
    );
    let _ = ssh_term_proto::suggest::set_extra_filters(&s.suggest.filter_patterns);
}

/// Update in-memory settings for live drag preview without writing `config.toml` to disk.
pub fn preview(f: impl FnOnce(&mut Settings)) {
    let mut s = (*get()).clone();
    f(&mut s);
    if s.remote.device_alias.trim().is_empty() || s.remote.device_alias.trim() == "ShellAX" {
        s.remote.device_alias = default_device_alias();
    }
    apply_runtime(&s);
    *CURRENT.write().unwrap() = Some(Arc::new(s));
    GEN.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
}

/// Edit, persist and publish. Returns an error message for the UI when saving failed.
pub fn update(f: impl FnOnce(&mut Settings)) -> Option<String> {
    let mut s = (*get()).clone();
    f(&mut s);
    let err = s.save().err().map(|e| format!("保存失败：{e}"));
    if s.remote.device_alias.trim().is_empty() || s.remote.device_alias.trim() == "ShellAX" {
        s.remote.device_alias = default_device_alias();
    }
    apply_runtime(&s);
    *CURRENT.write().unwrap() = Some(Arc::new(s));
    GEN.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    err
}

/// f32 settings serialize with binary noise (0.82 → 0.8199999928474426): write the shortest
/// decimal that round-trips through f32 instead.
pub fn tidy_floats(text: &str) -> String {
    use toml_edit::{DocumentMut, Item, Value};
    let Ok(mut doc) = text.parse::<DocumentMut>() else {
        return text.to_string();
    };
    fn fix_v(v: &mut Value) {
        match v {
            Value::Float(f) => {
                let x = *f.value();
                let short: f64 = format!("{}", x as f32).parse().unwrap_or(x);
                if short != x {
                    *v = Value::from(short);
                }
            }
            Value::Array(a) => a.iter_mut().for_each(fix_v),
            Value::InlineTable(t) => t.iter_mut().for_each(|(_, v)| fix_v(v)),
            _ => {}
        }
    }
    fn fix(i: &mut Item) {
        match i {
            Item::Value(v) => fix_v(v),
            Item::Table(t) => t.iter_mut().for_each(|(_, i)| fix(i)),
            Item::ArrayOfTables(a) => a
                .iter_mut()
                .for_each(|t| t.iter_mut().for_each(|(_, i)| fix(i))),
            Item::None => {}
        }
    }
    fix(doc.as_item_mut());
    doc.to_string()
}

/// Write `fresh` (a full serialization of the settings) into the existing TOML text `old`, keeping
/// comments, blank lines and key order of `old`. Changed values keep their trailing comment;
/// keys no longer present are dropped; new keys are appended to their table.
pub fn merge_preserving(old: &str, fresh: &str) -> anyhow::Result<String> {
    use toml_edit::{DocumentMut, Item};
    let mut doc: DocumentMut = old.parse()?;
    let new: DocumentMut = fresh.parse()?;
    fn same(a: &Item, b: &Item) -> bool {
        match (a.as_value(), b.as_value()) {
            (Some(x), Some(y)) => {
                let (mut x, mut y) = (x.clone(), y.clone());
                x.decor_mut().clear();
                y.decor_mut().clear();
                x.to_string().trim() == y.to_string().trim()
            }
            _ => a.to_string() == b.to_string(),
        }
    }
    fn merge(dst: &mut toml_edit::Table, src: &toml_edit::Table) {
        let gone: Vec<String> = dst
            .iter()
            .map(|(k, _)| k.to_string())
            .filter(|k| !src.contains_key(k))
            .collect();
        for k in gone {
            dst.remove(&k);
        }
        for (k, v) in src.iter() {
            match (dst.get_mut(k), v) {
                (Some(Item::Table(dt)), Item::Table(st)) => merge(dt, st),
                (Some(old), new) if same(old, new) => {}
                (Some(old), new) => {
                    let mut new = new.clone();
                    if let (Some(ov), Some(nv)) = (old.as_value(), new.as_value_mut()) {
                        *nv.decor_mut() = ov.decor().clone();
                    }
                    *old = new;
                }
                (None, new) => {
                    dst.insert(k, new.clone());
                }
            }
        }
    }
    merge(doc.as_table_mut(), new.as_table());
    Ok(doc.to_string())
}

#[cfg(test)]
mod ai_output_tests {
    #[test]
    fn quick_launch_and_new_defaults() {
        let a = super::Agents::default();
        assert_eq!(
            a.quick_launch
                .iter()
                .map(|q| q.command.as_str())
                .collect::<Vec<_>>(),
            ["claude", "codex", "grok"]
        );
        assert_eq!(a.write_to_pty, "ask");
        let parsed: super::Agents =
            toml::from_str("[[quick_launch]]\nname = \"Aider\"\ncommand = \"aider --yes\"\n")
                .unwrap();
        assert_eq!(parsed.quick_launch.len(), 1);
        assert!(
            super::Terminal::default().keyword_highlight
                && !super::Terminal::default().highlights.is_empty()
        );
        assert!(super::Ai::default().feed_back_results);
    }
    #[test]
    fn no_output_hosts() {
        let mut a = super::Ai {
            send_output: true,
            no_output_hosts: "prod-*, 10.0.0.9".into(),
            ..Default::default()
        };
        assert!(a.output_allowed(&["local"]));
        assert!(!a.output_allowed(&["prod-web", "deploy@10.20.0.5:22"]));
        assert!(!a.output_allowed(&["x", "10.0.0.9"]));
        a.send_output = false;
        assert!(!a.output_allowed(&["local"]));
        assert!(!super::Ai::default().first_send_ack);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn parses_legacy_and_sections() {
        let src = "theme = \"system\"\nknown_hosts = \"~/kh\"\n[font]\nsize = 14.0\n[terminal]\ncopy_on_select = true\n[[hosts]]\nname = \"prod\"\nhost = \"10.0.0.5\"\nuser = \"deploy\"\nport = 2200\nproduction = true\n";
        let s = Settings::parse(src).unwrap();
        assert_eq!(s.ssh.known_hosts, "~/kh");
        assert_eq!(s.font.size, 14.0);
        assert!(s.terminal.copy_on_select && s.terminal.mouse_reporting);
        assert_eq!(
            (
                s.hosts[0].name.as_str(),
                s.hosts[0].port,
                s.host_is_production(&s.hosts[0])
            ),
            ("prod", Some(2200), true)
        );
        // PRD 5.23: legacy production flag migrated to the production tag
        assert_eq!(
            (s.hosts[0].production, s.hosts[0].tags.as_slice()),
            (false, &["red".to_string()][..])
        );
        assert!(
            s.all_hosts()[0].production && s.policy_ctx().prod_hosts.contains(&"prod".to_string())
        );
    }
    #[test]
    fn v01_config_upgrades_to_asset_model() {
        // a v0.1 file: hosts, groups and the old sidebar section only
        let src = "[[hosts]]\nname = \"web\"\nhost = \"10.0.0.1\"\ngroup = \"prod\"\n[[groups]]\npath = \"prod\"\ntags = [\"red\"]\n[sidebar]\ncollapsed = [\"prod\"]\nwidth = 300.0\n";
        let s = Settings::parse(src).unwrap();
        assert!(s.db.is_empty());
        assert_eq!(
            (
                s.sidebar.tool.as_str(),
                s.sidebar.width,
                s.sidebar.ai_width,
                s.sidebar.bottom_open
            ),
            ("hosts", 300.0, AI_DOCK_W, false)
        );
        assert_eq!(s.sidebar.collapsed, vec!["prod".to_string()]);
        // 右侧栏新字段缺省：允许多卡片、无已打开卡片、分割 0.5
        assert!(
            s.sidebar.dock_multi
                && s.sidebar.dock_open.is_empty()
                && s.sidebar.dock_min.is_empty()
                && s.sidebar.dock_split == 0.5
                && s.sidebar.tools_split == 0.5
        );
        // writing it back and reading again is lossless and adds no [[db]] noise
        let text = toml::to_string_pretty(&s).unwrap();
        assert!(!text.contains("[[db]]"));
        assert_eq!(Settings::parse(&text).unwrap(), s);
    }
    #[test]
    fn clean_mode_and_suggest_defaults() {
        let mut s = Settings::default();
        assert_eq!(s.suggest.accept, "right");
        assert!(!s.appearance.clean_mode);
        assert!(!s.sidebar.hide_strip_when_collapsed);
        assert!(!s.sidebar.right_rail_hidden);
        assert!(s.terminal.show_cwd);
        assert!(s.terminal.show_statusbar);
        assert!(s.terminal.show_pane_actions);
        assert!(!s.left_strip_auto_hide());
        assert!(!s.right_rail_hidden());
        assert!(s.cwd_bar_visible());
        assert!(s.statusbar_visible());
        assert!(s.pane_actions_visible());

        s.appearance.clean_mode = true;
        s.sidebar.clean_prev_sidebar = Some(true);
        assert!(s.left_strip_auto_hide());
        assert!(s.right_rail_hidden());
        assert!(!s.cwd_bar_visible());
        assert!(!s.statusbar_visible());
        assert!(!s.pane_actions_visible());
        let text = toml::to_string_pretty(&s).unwrap();
        let parsed = Settings::parse(&text).unwrap();
        assert_eq!(parsed.sidebar.clean_prev_sidebar, Some(true));
    }
    #[test]
    fn per_module_dock_persistence_and_fallback() {
        let mut s = Settings::default();
        s.sidebar.dock_open = vec!["ai-dock".into()];
        // hosts falls back to legacy dock_open until explicitly stored per-tool
        assert_eq!(
            s.sidebar.docks_for("hosts", None),
            (vec!["ai-dock".into()], vec![])
        );
        // agents receives its default_dock on first visit
        assert_eq!(
            s.sidebar.docks_for("agents", Some("agent-hist-dock")),
            (vec!["agent-hist-dock".into()], vec![])
        );
        // explicitly closing agents docks persists an empty list and suppresses default_dock
        s.sidebar.dock_open_by_tool.insert("agents".into(), vec![]);
        assert_eq!(
            s.sidebar.docks_for("agents", Some("agent-hist-dock")),
            (vec![], vec![])
        );
        // round-trip TOML preserves empty per-tool list
        let text = toml::to_string_pretty(&s).unwrap();
        let parsed = Settings::parse(&text).unwrap();
        assert_eq!(
            parsed.sidebar.docks_for("agents", Some("agent-hist-dock")),
            (vec![], vec![])
        );
    }
    #[test]
    fn db_assets_share_groups() {
        let src = "[[groups]]\npath = \"prod\"\ntags = [\"red\"]\n[[db]]\nname = \"orders\"\nkind = \"mysql\"\nhost = \"10.0.3.12\"\nuser = \"app\"\ngroup = \"prod/east\"\nssh_via = \"web\"\n[[db]]\nkind = \"sqlite\"\nfile = \"/tmp/a.db\"\n";
        let s = Settings::parse(src).unwrap();
        assert_eq!(s.db.len(), 2);
        assert!(s.groups.iter().any(|g| g.path == "prod/east"));
        assert!(!s.db[0].id.is_empty() && s.db[0].id != s.db[1].id);
        assert_eq!(s.db[1].name, "a.db");
        assert!(ssh_term_proto::assets::db_is_production(
            &s.db[0],
            &s.groups,
            &s.tags.production
        ));
        // ids are persisted so secrets stay attached after a reload
        let back = Settings::parse(&toml::to_string_pretty(&s).unwrap()).unwrap();
        assert_eq!(back.db, s.db);
        let src = "[[redis]]\nname = \"cache\"\nhost = \"10.0.0.5\"\ndb = 2\ntags = [\"red\"]\n[[docker]]\nendpoint = \"ssh\"\nssh_host = \"web\"\n";
        let mut s: Settings = toml::from_str(src).unwrap();
        ssh_term_proto::assets::normalize_kv_docker(&mut s.redis, &mut s.docker);
        assert_eq!(
            (
                s.redis[0].db,
                s.redis[0].effective_port(),
                s.docker[0].name.as_str(),
                s.docker[0].socket_path()
            ),
            (2, 6379, "web", "/var/run/docker.sock")
        );
        assert!(ssh_term_proto::assets::is_production(
            &s.redis[0].tags,
            &s.redis[0].group_path(),
            &s.groups,
            "red"
        ));
        let back: Settings = toml::from_str(&toml::to_string(&s).unwrap()).unwrap();
        assert_eq!(
            (back.redis, back.docker),
            (s.redis.clone(), s.docker.clone())
        );
    }
    #[test]
    fn dotted_get_set_roundtrip() {
        let mut s = Settings::default();
        s.set("terminal.copy_on_select", toml::Value::Boolean(true))
            .unwrap();
        s.set("font.size", toml::Value::String("15.5".into()))
            .unwrap();
        s.set("terminal.scrollback", toml::Value::String("5000".into()))
            .unwrap();
        s.set("permissions.mode", toml::Value::String("plan".into()))
            .unwrap();
        s.set("font.fallbacks", toml::Value::String("A, B".into()))
            .unwrap();
        assert!(s.get_bool("terminal.copy_on_select"));
        assert!(!s.terminal.right_click_paste);
        s.set("terminal.right_click_paste", toml::Value::Boolean(true))
            .unwrap();
        assert!(s.get_bool("terminal.right_click_paste"));
        assert_eq!(
            (s.font.size, s.terminal.scrollback, s.permissions.mode),
            (15.5, 5000, Mode::Plan)
        );
        assert_eq!(s.font.fallbacks, vec!["A".to_string(), "B".to_string()]);
        assert!(!s.session.prompt_resume_agent);
        s.set("session.prompt_resume_agent", toml::Value::Boolean(true))
            .unwrap();
        assert!(s.get_bool("session.prompt_resume_agent"));
        // old config files may still carry the removed SFTP open-mode key: ignored
        assert!(
            Settings::parse("[session]\nsftp_mode = \"window\"\nrestore_layout = true\n")
                .unwrap()
                .session
                .restore_layout
        );
        let old = Settings::parse("[session]\nrestore_layout = true\n").unwrap();
        assert!(!old.session.prompt_resume_agent);
        assert!(s
            .set("font.size", toml::Value::String("abc".into()))
            .is_err());
        let back = Settings::parse(&toml::to_string_pretty(&s).unwrap()).unwrap();
        assert_eq!(back, s);
    }

    #[test]
    fn import_keeps_local_hosts_and_takes_file_settings() {
        use ssh_term_proto::hosts::HostEntry;
        let mut cur = super::Settings::default();
        cur.hosts.push(HostEntry {
            name: "keep".into(),
            host: "1.1.1.1".into(),
            user: Some("a".into()),
            ..Default::default()
        });
        cur.hosts.push(HostEntry {
            name: "old".into(),
            host: "2.2.2.2".into(),
            user: Some("a".into()),
            ..Default::default()
        });
        cur.terminal.scrollback = 1000;
        let mut inc = super::Settings::default();
        inc.hosts.push(HostEntry {
            name: "renamed".into(),
            host: "2.2.2.2".into(),
            user: Some("a".into()),
            ..Default::default()
        });
        inc.hosts.push(HostEntry {
            name: "added".into(),
            host: "3.3.3.3".into(),
            ..Default::default()
        });
        inc.terminal.scrollback = 5000;
        let plan = super::plan_import(&cur, &inc);
        assert_eq!((plan.added_hosts, plan.updated_hosts, plan.kept_hosts), (1, 1, 1));
        assert!(plan.next.hosts.iter().any(|h| h.host == "1.1.1.1"));
        assert!(plan.next.hosts.iter().any(|h| h.name == "renamed"));
        assert_eq!(plan.next.terminal.scrollback, 5000);
        assert!(plan
            .setting_changes
            .iter()
            .any(|s| s.contains("scrollback")));
        assert!(cur.export_text().unwrap().contains("1.1.1.1"));
    }

    #[test]
    fn api_key_never_written_to_config() {
        let dir = std::env::temp_dir().join(format!("as-cfg-key-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let mut s = Settings::default();
        let p = ssh_term_proto::ai::Provider {
            id: "p1".into(),
            name: "Mock".into(),
            base_url: "http://127.0.0.1:18080/v1".into(),
            ..Default::default()
        };
        let store = ssh_term_proto::secrets::SecretStore::file_only(&dir);
        store
            .set(&p.secret_name(), "sk-NEVER-IN-CONFIG-4242")
            .unwrap();
        s.ai.default_provider = "p1".into();
        s.ai.providers.push(p);
        let text = toml::to_string_pretty(&s).unwrap();
        assert!(text.contains("[[ai.providers]]") && text.contains("127.0.0.1:18080"));
        assert!(!text.contains("NEVER-IN-CONFIG") && !text.contains("4242"));
        assert!(!text.to_lowercase().contains("api_key"));
        // and the audit log written through the real writer contains no key either
        let log = ssh_term_proto::audit::AuditLog::new(dir.join("audit.jsonl"));
        log.append(
            "ai.request",
            "user",
            "provider=Mock model=gpt request=\"list files\" redactions=0",
        )
        .unwrap();
        let audit = std::fs::read_to_string(dir.join("audit.jsonl")).unwrap();
        assert!(!audit.contains("NEVER-IN-CONFIG"));
        let enc = std::fs::read_to_string(dir.join("secrets.enc")).unwrap();
        assert!(!enc.contains("NEVER-IN-CONFIG"));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn floats_written_without_f32_noise() {
        let mut s = Settings::default();
        s.set("appearance.opacity", toml::Value::Float(0.82f32 as f64))
            .unwrap();
        let out = tidy_floats(&toml::to_string_pretty(&s).unwrap());
        assert!(out.contains("opacity = 0.82\n"), "{out}");
        // line_height is a multiplier of the font metrics (default 1.0)
        assert!(out.contains("line_height = 1.0\n"), "{out}");
        assert_eq!(Settings::parse(&out).unwrap(), s);
    }

    #[test]
    fn host_tree_round_trip() {
        // groups + tags + collapsed state survive a save (merge) / reload; legacy key dropped
        let old = "# mine\n[general]\nlanguage = \"en\"\n\n[[hosts]]\nname = \"db\"\nhost = \"10.0.0.9\"\ngroup = \"prod/db\"\nproduction = true\n";
        let mut s = super::Settings::parse(old).unwrap();
        assert_eq!(
            s.groups.iter().map(|g| g.path.as_str()).collect::<Vec<_>>(),
            ["prod", "prod/db"]
        );
        s.groups[0].tags.push("orange".into());
        s.sidebar.collapsed.push("prod".into());
        s.tags.names.insert("orange".into(), "预发".into());
        let body = super::merge_preserving(old, &toml::to_string_pretty(&s).unwrap()).unwrap();
        assert!(
            body.starts_with("# mine") && !body.contains("production = true"),
            "{body}"
        );
        let r = super::Settings::parse(&body).unwrap();
        assert_eq!(
            (
                r.groups[0].tags.clone(),
                r.sidebar.collapsed.clone(),
                r.tags.name("orange")
            ),
            (
                vec!["orange".to_string()],
                vec!["prod".to_string()],
                "预发".to_string()
            )
        );
        assert!(r.host_is_production(&r.hosts[0]));
        // production mapped to another color: red no longer means production
        let mut r2 = r.clone();
        r2.tags.production = "orange".into();
        r2.hosts[0].tags.clear();
        assert!(
            r2.host_is_production(&r2.hosts[0]),
            "inherits orange from group prod"
        );
    }
    #[test]
    fn custom_icons_round_trip_and_old_configs_load() {
        use ssh_term_proto::iconset;
        // 没有图标字段的旧配置：照常加载，字段为空，写回时不产生 icon 噪音
        let old = "# mine\n[[hosts]]\nname = \"web\"\nhost = \"10.0.0.1\"\ngroup = \"prod\"\n\n[[groups]]\npath = \"prod\"\ntags = [\"red\"]\n\n[[places]]\nname = \"logs\"\npath = \"/var/log\"\n";
        let mut s = Settings::parse(old).unwrap();
        assert_eq!(
            (s.hosts[0].icon.clone(), s.hosts[0].icon_color.clone()),
            (None, None)
        );
        assert_eq!(
            (s.groups[0].icon.clone(), s.groups[0].icon_color.clone()),
            (None, None)
        );
        assert_eq!(
            (s.places[0].icon.clone(), s.places[0].icon_color.clone()),
            (None, None)
        );
        let plain = toml::to_string_pretty(&s).unwrap();
        assert!(!plain.contains("icon"), "{plain}");
        assert_eq!(Settings::parse(&plain).unwrap(), s);
        // 带图标字段：往返无损，经 merge_preserving 写回既有文本后仍在
        s.hosts[0].icon = Some("router".into());
        s.hosts[0].icon_color = Some("green".into());
        s.groups[0].icon = Some("database".into());
        s.groups[0].icon_color = Some("purple".into());
        s.places[0].icon = Some("terminal".into());
        s.places[0].icon_color = Some("yellow".into());
        let text = toml::to_string_pretty(&s).unwrap();
        assert_eq!(Settings::parse(&text).unwrap(), s);
        let merged = merge_preserving(old, &text).unwrap();
        assert!(
            !plain.contains("icon = ") && !plain.contains("icon_color"),
            "{plain}"
        );
        assert_eq!(Settings::parse(&merged).unwrap(), s);
        // 恢复默认后字段从文件里消失
        s.hosts[0].icon = None;
        s.hosts[0].icon_color = None;
        let back = merge_preserving(&merged, &toml::to_string_pretty(&s).unwrap()).unwrap();
        assert!(
            !back.contains("router") && !back.contains("green") && back.contains("database"),
            "{back}"
        );
        // 手改成未知 id 时照常加载并保留，但渲染回到默认
        let odd = Settings::parse(
            "[[hosts]]\nname = \"h\"\nhost = \"h\"\nicon = \"apple\"\nicon_color = \"pink\"\n",
        )
        .unwrap();
        assert_eq!(
            iconset::pick(&odd.hosts[0].icon, iconset::is_host_icon),
            None
        );
        assert_eq!(
            iconset::pick(&odd.hosts[0].icon_color, iconset::is_color),
            None
        );
    }
    #[test]
    fn save_preserves_comments() {
        let old = "# my settings\n\n[font]\n# I like big text\nsize = 15.0 # bigger\nfamily = \"JetBrains Mono\"\n\n[general]\nlanguage = \"zh-CN\"\n";
        let mut s = Settings::parse(old).unwrap();
        s.set("font.size", toml::Value::Float(16.0)).unwrap();
        let fresh = toml::to_string_pretty(&s).unwrap();
        let out = merge_preserving(old, &fresh).unwrap();
        assert!(out.contains("# my settings\n\n[font]"), "{out}");
        assert!(
            out.contains("# I like big text\nsize = 16.0 # bigger"),
            "{out}"
        );
        assert!(out.contains("language = \"zh-CN\""));
        // round-trips to the same settings
        assert_eq!(Settings::parse(&out).unwrap(), s);
    }
    #[test]
    fn preview_updates_memory_and_generation_without_persisting() {
        let before = generation();
        preview(|s| s.appearance.opacity = 0.72);
        assert!(generation() > before);
        assert!((get().appearance.opacity - 0.72).abs() < 1e-5);
    }
    #[test]
    fn agent_model_bar_mode_defaults_and_roundtrips() {
        let def = Settings::parse("").unwrap();
        assert_eq!(def.agents.model_bar_mode, AgentModelBarMode::Both);
        assert_eq!(AgentModelBarMode::from_str_lossy("unknown"), AgentModelBarMode::Both);

        for (raw, expected) in [
            ("model", AgentModelBarMode::Model),
            ("speed", AgentModelBarMode::Speed),
            ("both", AgentModelBarMode::Both),
        ] {
            let src = format!("[agents]\nmodel_bar_mode = \"{raw}\"\n");
            let parsed = Settings::parse(&src).unwrap();
            assert_eq!(parsed.agents.model_bar_mode, expected);
            assert_eq!(parsed.agents.model_bar_mode.as_str(), raw);
            let encoded = toml::to_string_pretty(&parsed).unwrap();
            assert_eq!(Settings::parse(&encoded).unwrap().agents.model_bar_mode, expected);
        }
    }

    #[test]
    fn app_profile_and_sidebar_module_filtering() {
        // Default keeps all modules enabled for backward compatibility.
        let def = Settings::parse("").unwrap();
        assert_eq!(def.sidebar.profile, AppProfile::Full);
        assert!(def.sidebar.disabled_modules.is_empty());
        assert!(def.general.ext_url.is_empty());
        for id in CORE_MODULES.iter().chain(OPTIONAL_MODULES.iter()) {
            assert!(def.sidebar.is_module_enabled(id), "expected {id} enabled");
        }

        // Applying Ops disables optional dev modules while keeping all core modules on.
        let mut sb = Sidebar::default();
        sb.tool = "agents".into();
        sb.apply_profile(AppProfile::Ops);
        assert_eq!(sb.profile, AppProfile::Ops);
        assert_eq!(sb.tool, "hosts");
        for id in CORE_MODULES {
            assert!(sb.is_module_enabled(id));
        }
        for id in OPTIONAL_MODULES {
            assert!(!sb.is_module_enabled(id));
        }

        // Core modules cannot be disabled even when requested directly or present in TOML.
        sb.set_module_enabled("hosts", false);
        sb.set_module_enabled("sftp", false);
        sb.set_module_enabled("ports", false);
        sb.set_module_enabled("tools", false);
        for id in CORE_MODULES {
            assert!(sb.is_module_enabled(id));
        }

        // Toggling a single optional module transitions to Custom; restoring matches preset.
        sb.set_module_enabled("docker", true);
        assert_eq!(sb.profile, AppProfile::Custom);
        assert!(sb.is_module_enabled("docker"));
        assert!(!sb.is_module_enabled("redis"));

        sb.set_module_enabled("docker", false);
        assert_eq!(sb.profile, AppProfile::Base);
        assert!(!sb.is_module_enabled("docker"));

        // Re-enabling every optional module restores Full; Dev preset keeps all enabled.
        sb.apply_profile(AppProfile::Dev);
        assert_eq!(sb.profile, AppProfile::Dev);
        assert!(sb.disabled_modules.is_empty());
        sb.set_module_enabled("redis", false);
        assert_eq!(sb.profile, AppProfile::Custom);
        sb.set_module_enabled("redis", true);
        assert_eq!(sb.profile, AppProfile::Full);

        // Parse sanitizes core modules out of disabled_modules and resets disabled active tool.
        let raw = r#"
[general]
ext_url = "https://mirror.example.com/extensions-v2.json"

[sidebar]
profile = "ops"
tool = "database"
disabled_modules = ["hosts", "agents", "database", "redis", "docker", "brew"]
"#;
        let parsed = Settings::parse(raw).unwrap();
        assert_eq!(
            parsed.general.ext_url,
            "https://mirror.example.com/extensions-v2.json"
        );
        assert_eq!(parsed.sidebar.profile, AppProfile::Ops);
        assert_eq!(parsed.sidebar.tool, "hosts");
        assert!(parsed.sidebar.is_module_enabled("hosts"));
        assert!(!parsed.sidebar.is_module_enabled("database"));
        assert!(!parsed.sidebar.disabled_modules.iter().any(|m| m == "hosts"));

        let encoded = toml::to_string_pretty(&parsed).unwrap();
        assert_eq!(Settings::parse(&encoded).unwrap(), parsed);
    }

    #[test]
    fn remote_config_defaults_and_roundtrip() {
        let def = Settings::parse("").unwrap();
        assert!(!def.remote.enabled);
        assert_eq!(def.remote.udp_port, 3478);
        assert_eq!(def.remote.access_mode, "password_and_tofu");
        assert_eq!(def.remote.network_mode, "auto");

        let raw = r#"
[remote]
enabled = true
server_url = "https://1.2.3.4:443"
udp_port = 3478
tls_mode = "pin"
cert_pin_sha256 = "abc"
host_enabled = true
access_mode = "password_only"
network_mode = "relay_only"
allowed_dirs = ["/tmp"]
device_alias = "WorkStation"
"#;
        let parsed = Settings::parse(raw).unwrap();
        assert!(parsed.remote.enabled);
        assert_eq!(parsed.remote.server_url, "https://1.2.3.4:443");
        assert_eq!(parsed.remote.access_mode, "password_only");
        assert_eq!(parsed.remote.allowed_dirs, vec!["/tmp"]);
        let out = toml::to_string_pretty(&parsed).unwrap();
        assert_eq!(Settings::parse(&out).unwrap(), parsed);
    }

    #[test]
    fn ext_data_source_defaults_and_roundtrips() {
        let def = Settings::parse("").unwrap();
        assert_eq!(def.general.ext_source, ExtDataSource::Github);
        assert_eq!(
            def.general.effective_ext_catalog_url(),
            ssh_term_proto::ext::GITHUB_CATALOG_URL
        );

        let gitee = Settings::parse("[general]\next_source = \"gitee\"\n").unwrap();
        assert_eq!(gitee.general.ext_source, ExtDataSource::Gitee);
        assert_eq!(
            gitee.general.effective_ext_catalog_url(),
            ssh_term_proto::ext::GITEE_CATALOG_URL
        );

        let mut custom = Settings::parse(
            "[general]\next_source = \"custom\"\next_url = \"https://ext.corp.local/v2.json\"\n",
        )
        .unwrap();
        assert_eq!(custom.general.ext_source, ExtDataSource::Custom);
        assert_eq!(
            custom.general.effective_ext_catalog_url(),
            "https://ext.corp.local/v2.json"
        );
        custom
            .set("general.ext_source", toml::Value::String("gitee".into()))
            .unwrap();
        assert_eq!(custom.general.ext_source, ExtDataSource::Gitee);
        let encoded = toml::to_string_pretty(&custom).unwrap();
        assert_eq!(Settings::parse(&encoded).unwrap().general.ext_source, ExtDataSource::Gitee);
    }

    #[test]
    fn export_text_strips_proxy_password_and_never_leaks() {
        // Direct sanitize_proxy_url cases
        assert_eq!(
            sanitize_proxy_url("socks5://alice:s3cr3t@proxy.corp:1080"),
            (
                "socks5://alice@proxy.corp:1080".to_string(),
                Some("s3cr3t".to_string())
            )
        );
        assert_eq!(
            sanitize_proxy_url("http://alice:p@ss:word@proxy.corp:8080/"),
            (
                "http://alice@proxy.corp:8080/".to_string(),
                Some("p@ss:word".to_string())
            )
        );
        assert_eq!(
            sanitize_proxy_url("socks5://:onlypass@[::1]:1080"),
            (
                "socks5://[::1]:1080".to_string(),
                Some("onlypass".to_string())
            )
        );
        assert_eq!(
            sanitize_proxy_url("socks5://alice@proxy.corp:1080"),
            ("socks5://alice@proxy.corp:1080".to_string(), None)
        );
        assert_eq!(
            sanitize_proxy_url("socks5://proxy.corp:1080"),
            ("socks5://proxy.corp:1080".to_string(), None)
        );
        assert_eq!(
            sanitize_proxy_url("socks5://alice:@proxy.corp:1080"),
            ("socks5://alice@proxy.corp:1080".to_string(), None)
        );
        assert_eq!(sanitize_proxy_url("  "), (String::new(), None));

        // sanitized_for_export & export_text strip proxy password and machine-local runtime state
        let mut s = Settings::default();
        s.ssh.proxy = "socks5://alice:TopSecretProxyPw99@proxy.corp:1080".into();
        s.agents.recent_projects = vec!["/Users/alice/work/app".into()];
        s.sync.kind = "webdav".into();
        s.sync.webdav_url = "https://dav.example.com/shellax/".into();
        s.sync.webdav_user = "alice".into();
        s.sync.git_repo_url = "git@github.com:alice/dotfiles.git".into();
        s.sync.git_branch = "sync".into();
        s.sync.local_dir = "/Users/alice/iCloud/shellax".into();
        s.sync.last_sync_at = "2026-12-06T00:00:00Z".into();
        s.sync.last_sync_hash = "deadbeef".into();
        s.sync.device_id = "device-uuid-123".into();

        let sanitized = s.sanitized_for_export();
        assert_eq!(sanitized.ssh.proxy, "socks5://alice@proxy.corp:1080");
        assert!(sanitized.agents.recent_projects.is_empty());
        assert!(sanitized.sync.local_dir.is_empty());
        assert!(sanitized.sync.last_sync_at.is_empty());
        assert!(sanitized.sync.last_sync_hash.is_empty());
        assert!(sanitized.sync.device_id.is_empty());
        assert_eq!(sanitized.sync.kind, "webdav");
        assert_eq!(sanitized.sync.webdav_url, "https://dav.example.com/shellax/");
        assert_eq!(sanitized.sync.webdav_user, "alice");
        assert_eq!(sanitized.sync.git_repo_url, "git@github.com:alice/dotfiles.git");
        assert_eq!(sanitized.sync.git_branch, "sync");

        let exported = s.export_text().unwrap();
        assert!(exported.contains("socks5://alice@proxy.corp:1080"), "{exported}");
        assert!(!exported.contains("TopSecretProxyPw99"), "{exported}");
        assert!(!exported.contains("/Users/alice/iCloud/shellax"), "{exported}");
        assert!(!exported.contains("deadbeef"), "{exported}");

        // Defense-in-depth: secret_field directly rejects a TOML value with plaintext proxy password
        let bad_toml: toml::Value =
            toml::from_str("[ssh]\nproxy = \"socks5://alice:RawLeak@proxy.corp:1080\"\n").unwrap();
        assert_eq!(
            secret_field(&bad_toml, ""),
            Some("ssh.proxy".to_string())
        );
        let safe_toml: toml::Value =
            toml::from_str("[ssh]\nproxy = \"socks5://alice@proxy.corp:1080\"\n").unwrap();
        assert_eq!(secret_field(&safe_toml, ""), None);
    }

    #[test]
    fn overlay_host_preserves_all_windows_and_extended_fields() {
        use ssh_term_proto::hosts::{HostEntry, HostOs};

        // 1. Incoming brings every extended & Windows field onto a minimal local entry.
        let local_min = HostEntry {
            name: "win-old".into(),
            host: "10.0.0.10".into(),
            user: Some("Administrator".into()),
            ..Default::default()
        };
        let inc_full = HostEntry {
            name: "win-prod".into(),
            host: "10.0.0.10".into(),
            user: Some("Administrator".into()),
            port: Some(2222),
            identity_file: Some("~/.ssh/id_ed25519".into()),
            group: Some("prod/windows".into()),
            auth: Some("cert".into()),
            production: true,
            tags: vec!["red".into(), "blue".into()],
            jump: Some("bastion".into()),
            use_proxy: true,
            cert: Some("~/.ssh/id_ed25519-cert.pub".into()),
            icon: Some("windows".into()),
            icon_color: Some("blue".into()),
            os: Some(HostOs::Windows),
            shell: Some("powershell".into()),
            encoding: Some("gbk".into()),
            rdp_port: Some(13389),
            winrm_port: Some(5986),
            winrm_tls: Some(true),
            credential_id: Some("cred-win-admin".into()),
            default_connect: Some("winrm".into()),
            source: "ssh_config",
        };

        let merged = overlay_host(&local_min, &inc_full);
        assert_eq!(merged.name, "win-prod");
        assert_eq!(merged.host, "10.0.0.10");
        assert_eq!(merged.user.as_deref(), Some("Administrator"));
        assert_eq!(merged.port, Some(2222));
        assert_eq!(merged.identity_file.as_deref(), Some("~/.ssh/id_ed25519"));
        assert_eq!(merged.group.as_deref(), Some("prod/windows"));
        assert_eq!(merged.auth.as_deref(), Some("cert"));
        assert!(merged.production);
        assert_eq!(merged.tags, vec!["red".to_string(), "blue".to_string()]);
        assert_eq!(merged.jump.as_deref(), Some("bastion"));
        assert!(merged.use_proxy);
        assert_eq!(merged.cert.as_deref(), Some("~/.ssh/id_ed25519-cert.pub"));
        assert_eq!(merged.icon.as_deref(), Some("windows"));
        assert_eq!(merged.icon_color.as_deref(), Some("blue"));
        assert_eq!(merged.os, Some(HostOs::Windows));
        assert_eq!(merged.shell.as_deref(), Some("powershell"));
        assert_eq!(merged.encoding.as_deref(), Some("gbk"));
        assert_eq!(merged.rdp_port, Some(13389));
        assert_eq!(merged.winrm_port, Some(5986));
        assert_eq!(merged.winrm_tls, Some(true));
        assert_eq!(merged.credential_id.as_deref(), Some("cred-win-admin"));
        assert_eq!(merged.default_connect.as_deref(), Some("winrm"));
        assert_eq!(merged.source, "config");

        // 2. Sparse incoming entry must NOT wipe existing local extended & Windows fields.
        let inc_sparse = HostEntry {
            name: "win-renamed".into(),
            host: "10.0.0.10".into(),
            ..Default::default()
        };
        let kept = overlay_host(&merged, &inc_sparse);
        assert_eq!(kept.name, "win-renamed");
        assert!(kept.use_proxy);
        assert_eq!(kept.cert.as_deref(), Some("~/.ssh/id_ed25519-cert.pub"));
        assert_eq!(kept.icon.as_deref(), Some("windows"));
        assert_eq!(kept.icon_color.as_deref(), Some("blue"));
        assert_eq!(kept.os, Some(HostOs::Windows));
        assert_eq!(kept.shell.as_deref(), Some("powershell"));
        assert_eq!(kept.encoding.as_deref(), Some("gbk"));
        assert_eq!(kept.rdp_port, Some(13389));
        assert_eq!(kept.winrm_port, Some(5986));
        assert_eq!(kept.winrm_tls, Some(true));
        assert_eq!(kept.credential_id.as_deref(), Some("cred-win-admin"));
        assert_eq!(kept.default_connect.as_deref(), Some("winrm"));
        assert_eq!(kept.source, "config");
    }

    #[test]
    fn host_key_distinguishes_ssh_rdp_winrm_same_ip() {
        use std::collections::BTreeSet;
        use ssh_term_proto::hosts::HostEntry;

        let ssh = HostEntry {
            name: "srv-ssh".into(),
            host: "10.0.0.10".into(),
            ..Default::default()
        };
        let rdp_default = HostEntry {
            name: "srv-rdp".into(),
            host: "10.0.0.10".into(),
            default_connect: Some("rdp".into()),
            ..Default::default()
        };
        let rdp_custom = HostEntry {
            name: "srv-rdp-alt".into(),
            host: "10.0.0.10".into(),
            default_connect: Some("rdp".into()),
            rdp_port: Some(13389),
            ..Default::default()
        };
        let winrm_http = HostEntry {
            name: "srv-winrm".into(),
            host: "10.0.0.10".into(),
            default_connect: Some("winrm".into()),
            ..Default::default()
        };
        let winrm_https = HostEntry {
            name: "srv-winrm-tls".into(),
            host: "10.0.0.10".into(),
            default_connect: Some("winrm".into()),
            winrm_tls: Some(true),
            ..Default::default()
        };
        let ssh_cred_a = HostEntry {
            name: "srv-ssh-cred-a".into(),
            host: "10.0.0.10".into(),
            credential_id: Some("cred-a".into()),
            ..Default::default()
        };
        let ssh_cred_b = HostEntry {
            name: "srv-ssh-cred-b".into(),
            host: "10.0.0.10".into(),
            credential_id: Some("cred-b".into()),
            ..Default::default()
        };

        let all = [
            ssh.clone(),
            rdp_default.clone(),
            rdp_custom.clone(),
            winrm_http.clone(),
            winrm_https.clone(),
            ssh_cred_a.clone(),
            ssh_cred_b.clone(),
        ];
        let keys: BTreeSet<String> = all.iter().map(host_key).collect();
        assert_eq!(keys.len(), all.len(), "expected unique keys: {keys:?}");

        // Importing RDP + WinRM + distinct-cred entries onto an existing SSH entry keeps all.
        let mut cur = Settings::default();
        cur.hosts = vec![ssh, ssh_cred_a];
        let mut inc = Settings::default();
        inc.hosts = vec![rdp_default, rdp_custom, winrm_http, winrm_https, ssh_cred_b];
        let plan = plan_import(&cur, &inc);
        assert_eq!((plan.added_hosts, plan.updated_hosts, plan.kept_hosts), (5, 0, 2));
        assert_eq!(plan.next.hosts.len(), 7);
    }

    #[test]
    fn plan_import_with_options_respects_conflict_policies_and_module_flags() {
        use ssh_term_proto::assets::DbConn;
        use ssh_term_proto::hosts::HostEntry;
        use ssh_term_proto::hosttree::GroupEntry;

        let mut cur = Settings::default();
        cur.terminal.scrollback = 1234;
        cur.general.language = "zh-CN".into();
        cur.sync.local_dir = "/local/sync/dir".into();
        cur.sync.last_sync_at = "2026-12-01T00:00:00Z".into();
        cur.sync.last_sync_hash = "abc123".into();
        cur.sync.device_id = "dev-local-1".into();
        cur.hosts = vec![
            HostEntry {
                name: "local-only".into(),
                host: "10.0.0.1".into(),
                ..Default::default()
            },
            HostEntry {
                name: "shared-local".into(),
                host: "10.0.0.2".into(),
                user: Some("ops".into()),
                icon: Some("database".into()),
                rdp_port: Some(13389),
                ..Default::default()
            },
        ];
        cur.db = vec![DbConn {
            id: "db-1".into(),
            name: "local-db".into(),
            host: "10.0.0.2".into(),
            user: "local_user".into(),
            group: Some("prod".into()),
            ..Default::default()
        }];
        cur.groups = vec![GroupEntry {
            path: "prod".into(),
            tags: vec!["red".into()],
            icon: Some("server".into()),
            icon_color: None,
        }];

        let mut inc = Settings::default();
        inc.terminal.scrollback = 9999;
        inc.general.language = "en".into();
        inc.sync.kind = "webdav".into();
        inc.sync.webdav_url = "https://dav.corp/sync".into();
        inc.sync.local_dir = "/other/machine/dir".into();
        inc.sync.last_sync_at = "2026-12-05T00:00:00Z".into();
        inc.sync.last_sync_hash = "zzz999".into();
        inc.sync.device_id = "dev-remote-2".into();
        inc.hosts = vec![
            HostEntry {
                name: "shared-inc".into(),
                host: "10.0.0.2".into(),
                user: Some("ops".into()),
                shell: Some("powershell".into()),
                ..Default::default()
            },
            HostEntry {
                name: "incoming-new".into(),
                host: "10.0.0.3".into(),
                ..Default::default()
            },
        ];
        inc.db = vec![
            DbConn {
                id: "db-1".into(),
                name: "incoming-db".into(),
                host: "10.0.0.2".into(),
                user: String::new(), // empty in incoming
                group: None,
                ..Default::default()
            },
            DbConn {
                id: "db-2".into(),
                name: "new-db".into(),
                host: "10.0.0.4".into(),
                ..Default::default()
            },
        ];

        // 1. MergeKeepLocal + all modules: overlays non-empty incoming fields, preserves local
        // non-empty fields where incoming is empty, and preserves machine-local sync fields.
        let merge = plan_import_with_options(
            &cur,
            &inc,
            ConflictPolicy::MergeKeepLocal,
            &ImportModuleSelection::all(),
        );
        assert_eq!((merge.added_hosts, merge.updated_hosts, merge.kept_hosts), (1, 1, 1));
        assert_eq!((merge.added_links, merge.updated_links, merge.kept_links), (1, 1, 0));
        let merged_h = merge.next.hosts.iter().find(|h| h.host == "10.0.0.2").unwrap();
        assert_eq!(merged_h.name, "shared-inc");
        assert_eq!(merged_h.icon.as_deref(), Some("database"));
        assert_eq!(merged_h.rdp_port, Some(13389));
        assert_eq!(merged_h.shell.as_deref(), Some("powershell"));
        let merged_db = merge.next.db.iter().find(|d| d.id == "db-1").unwrap();
        assert_eq!(merged_db.name, "incoming-db");
        assert_eq!(merged_db.user, "local_user");
        // Preferences imported, machine-local sync runtime preserved
        assert_eq!(merge.next.terminal.scrollback, 9999);
        assert_eq!(merge.next.sync.kind, "webdav");
        assert_eq!(merge.next.sync.webdav_url, "https://dav.corp/sync");
        assert_eq!(merge.next.sync.local_dir, "/local/sync/dir");
        assert_eq!(merge.next.sync.last_sync_at, "2026-12-01T00:00:00Z");
        assert_eq!(merge.next.sync.last_sync_hash, "abc123");
        assert_eq!(merge.next.sync.device_id, "dev-local-1");

        // 2. OverwriteIncoming replaces matching local items completely, keeps local-only items.
        let overwrite = plan_import_with_options(
            &cur,
            &inc,
            ConflictPolicy::OverwriteIncoming,
            &ImportModuleSelection::all(),
        );
        assert_eq!(
            (overwrite.added_hosts, overwrite.updated_hosts, overwrite.kept_hosts),
            (1, 1, 1)
        );
        let ow_h = overwrite.next.hosts.iter().find(|h| h.host == "10.0.0.2").unwrap();
        assert_eq!(ow_h.name, "shared-inc");
        assert_eq!(ow_h.icon, None);
        assert_eq!(ow_h.rdp_port, None);
        assert_eq!(ow_h.shell.as_deref(), Some("powershell"));
        let ow_db = overwrite.next.db.iter().find(|d| d.id == "db-1").unwrap();
        assert_eq!(ow_db.name, "incoming-db");
        assert!(ow_db.user.is_empty());

        // 3. SkipExisting keeps matching local items untouched and only adds new incoming items.
        let skip = plan_import_with_options(
            &cur,
            &inc,
            ConflictPolicy::SkipExisting,
            &ImportModuleSelection::all(),
        );
        assert_eq!((skip.added_hosts, skip.updated_hosts, skip.kept_hosts), (1, 0, 2));
        assert_eq!((skip.added_links, skip.updated_links, skip.kept_links), (1, 0, 1));
        let sk_h = skip.next.hosts.iter().find(|h| h.host == "10.0.0.2").unwrap();
        assert_eq!(sk_h.name, "shared-local");
        assert_eq!(sk_h.shell, None);
        assert_eq!(sk_h.icon.as_deref(), Some("database"));
        let sk_db = skip.next.db.iter().find(|d| d.id == "db-1").unwrap();
        assert_eq!(sk_db.name, "local-db");
        assert_eq!(sk_db.user, "local_user");

        // 4. Selective module flags: hosts-only import leaves preferences and links untouched.
        let mut sel = ImportModuleSelection::all();
        sel.preferences = false;
        sel.links = false;
        let hosts_only =
            plan_import_with_options(&cur, &inc, ConflictPolicy::MergeKeepLocal, &sel);
        assert_eq!(hosts_only.next.terminal.scrollback, 1234);
        assert_eq!(hosts_only.next.general.language, "zh-CN");
        assert!(hosts_only.setting_changes.is_empty());
        assert_eq!(hosts_only.next.db, cur.db);
        assert_eq!((hosts_only.added_links, hosts_only.updated_links, hosts_only.kept_links), (0, 0, 1));
        assert_eq!((hosts_only.added_hosts, hosts_only.updated_hosts, hosts_only.kept_hosts), (1, 1, 1));

        // 5. Hosts disabled leaves local hosts untouched.
        let mut sel_no_hosts = ImportModuleSelection::all();
        sel_no_hosts.hosts = false;
        let no_hosts =
            plan_import_with_options(&cur, &inc, ConflictPolicy::OverwriteIncoming, &sel_no_hosts);
        assert_eq!(no_hosts.next.hosts, cur.hosts);
        assert_eq!((no_hosts.added_hosts, no_hosts.updated_hosts, no_hosts.kept_hosts), (0, 0, 2));
    }

    #[test]
    fn sync_settings_defaults_and_roundtrip_without_passwords() {
        let def = Settings::parse("").unwrap();
        assert_eq!(def.sync.kind, "off");
        assert!(def.sync.local_dir.is_empty());
        assert!(def.sync.webdav_url.is_empty());
        assert!(def.sync.webdav_user.is_empty());
        assert!(def.sync.git_repo_url.is_empty());
        assert_eq!(def.sync.git_branch, "main");
        assert!(def.sync.include_secrets);
        assert!(!def.sync.include_private_keys);
        assert!(!def.sync.auto_sync_on_start);
        assert!(def.sync.last_sync_at.is_empty());
        assert!(def.sync.last_sync_hash.is_empty());
        assert!(def.sync.device_id.is_empty());

        let mut s = def;
        s.set("sync.kind", toml::Value::String("webdav".into()))
            .unwrap();
        s.set(
            "sync.webdav_url",
            toml::Value::String("https://dav.example.com/shellax".into()),
        )
        .unwrap();
        s.set("sync.webdav_user", toml::Value::String("alice".into()))
            .unwrap();
        s.set("sync.include_private_keys", toml::Value::Boolean(true))
            .unwrap();
        s.set("sync.auto_sync_on_start", toml::Value::Boolean(true))
            .unwrap();

        let encoded = toml::to_string_pretty(&s).unwrap();
        assert!(encoded.contains("[sync]"), "{encoded}");
        assert!(!encoded.to_ascii_lowercase().contains("password"), "{encoded}");
        assert!(!encoded.to_ascii_lowercase().contains("passphrase"), "{encoded}");

        let roundtripped = Settings::parse(&encoded).unwrap();
        assert_eq!(roundtripped.sync, s.sync);
        // Must pass export_text() without triggering secret_field false positives.
        let exported = s.export_text().unwrap();
        assert!(exported.contains("webdav_user = \"alice\""), "{exported}");
        assert!(exported.contains("include_secrets = true"), "{exported}");
        assert!(exported.contains("include_private_keys = true"), "{exported}");
    }

    #[test]
    fn corrupt_config_backup_preserves_raw_bytes() {
        let dir = std::env::temp_dir().join(format!(
            "shellax-corrupt-backup-test-{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        let raw = b"[general\nnot valid toml = ???\n";
        let backed_up = backup_corrupt_config(raw, &dir).expect("backup path created");
        assert!(backed_up.starts_with(&dir));
        let fname = backed_up.file_name().unwrap().to_string_lossy();
        assert!(fname.starts_with("corrupt-") && fname.ends_with(".toml"), "{fname}");
        assert_eq!(std::fs::read(&backed_up).unwrap(), raw);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn suggest_ignore_failed_and_include_snippets_defaults_and_roundtrip() {
        let def = Settings::parse("").unwrap();
        assert!(def.suggest.ignore_failed);
        assert!(def.suggest.include_snippets);
        assert!(def.get_bool("suggest.ignore_failed"));
        assert!(def.get_bool("suggest.include_snippets"));

        let mut s = def;
        s.set("suggest.ignore_failed", toml::Value::Boolean(false))
            .unwrap();
        s.set("suggest.include_snippets", toml::Value::Boolean(false))
            .unwrap();
        assert!(!s.suggest.ignore_failed);
        assert!(!s.suggest.include_snippets);
        assert!(!s.get_bool("suggest.ignore_failed"));
        assert!(!s.get_bool("suggest.include_snippets"));

        let encoded = toml::to_string_pretty(&s).unwrap();
        let roundtripped = Settings::parse(&encoded).unwrap();
        assert_eq!(roundtripped.suggest.ignore_failed, false);
        assert_eq!(roundtripped.suggest.include_snippets, false);

        // Omitting the new keys in an existing [suggest] table must fall back to true.
        let legacy = Settings::parse("[suggest]\nenabled = true\n").unwrap();
        assert!(legacy.suggest.ignore_failed);
        assert!(legacy.suggest.include_snippets);
    }
}

/// Resolve the audit dir: the built-in default honours XDG_DATA_HOME.
pub fn audit_dir(dir: &str) -> PathBuf {
    if dir.is_empty() || dir == s_auditdir() {
        if let Some(x) = std::env::var_os("XDG_DATA_HOME").filter(|x| !x.is_empty()) {
            return PathBuf::from(x).join("shellax/audit");
        }
    }
    ssh_term_proto::hosts::expand_tilde(dir)
}
#[cfg(test)]
mod audit_dir_tests {
    #[test]
    fn default_follows_xdg() {
        std::env::set_var("XDG_DATA_HOME", "/tmp/xdgx");
        assert_eq!(
            super::audit_dir(&super::s_auditdir()),
            std::path::PathBuf::from("/tmp/xdgx/shellax/audit")
        );
        assert_eq!(
            super::audit_dir("/var/aud"),
            std::path::PathBuf::from("/var/aud")
        );
    }
}

/// Parsed ~/.ssh/config, re-read only when its path or mtime changes (mtime checked at most
/// every 2 s), so rendering the sidebar never touches the disk.
struct SshCfgCache {
    path: PathBuf,
    mtime: Option<std::time::SystemTime>,
    checked: std::time::Instant,
    hosts: Arc<Vec<HostEntry>>,
    stamp: u64,
}
static SSH_CFG: std::sync::Mutex<Option<SshCfgCache>> = std::sync::Mutex::new(None);
static SSH_CFG_STAMP: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

fn ssh_config_cached(path: &std::path::Path) -> Arc<Vec<HostEntry>> {
    let mut g = SSH_CFG.lock().unwrap();
    let now = std::time::Instant::now();
    if let Some(c) = g.as_mut() {
        if c.path == path {
            if now.duration_since(c.checked) < std::time::Duration::from_secs(2) {
                return c.hosts.clone();
            }
            c.checked = now;
            let m = std::fs::metadata(path).and_then(|m| m.modified()).ok();
            if m == c.mtime {
                return c.hosts.clone();
            }
        }
    }
    let mtime = std::fs::metadata(path).and_then(|m| m.modified()).ok();
    let hosts = Arc::new(ssh_term_proto::hosts::load_ssh_config(path));
    let stamp = SSH_CFG_STAMP.fetch_add(1, std::sync::atomic::Ordering::Relaxed) + 1;
    *g = Some(SshCfgCache {
        path: path.to_path_buf(),
        mtime,
        checked: now,
        hosts: hosts.clone(),
        stamp,
    });
    hosts
}

static CRED_GEN: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

/// Invalidates the cached `resolved_hosts()` list after credential templates are created/deleted.
pub fn bump_credentials_generation() {
    CRED_GEN.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
}

/// Every host resolved to a connection target, cached until settings, ~/.ssh/config, or
/// credential templates change (sidebar, SFTP host picker, Ports).
/// Applies non-secret template metadata (`username`, `domain`, `key_path`, `auth`) without
/// touching the OS keychain; secrets are attached at connection time.
pub fn resolved_hosts() -> Arc<Vec<(HostEntry, ssh_term_proto::ssh::SshTarget)>> {
    type R = Arc<Vec<(HostEntry, ssh_term_proto::ssh::SshTarget)>>;
    static CACHE: std::sync::Mutex<Option<(u64, u64, u64, R)>> = std::sync::Mutex::new(None);
    let s = get();
    let all = s.all_hosts(); // cheap now; also refreshes the ssh_config stamp
    let key = (
        generation(),
        SSH_CFG
            .lock()
            .unwrap()
            .as_ref()
            .map(|c| c.stamp)
            .unwrap_or(0),
        CRED_GEN.load(std::sync::atomic::Ordering::Relaxed),
    );
    let mut g = CACHE.lock().unwrap();
    if let Some((a, b, c, r)) = g.as_ref() {
        if (*a, *b, *c) == key {
            return r.clone();
        }
    }
    let kh = s.known_hosts_path();
    let o = s.ssh_opts();
    let needs_tpl = all
        .iter()
        .any(|h| h.credential_id.as_deref().is_some_and(|id| !id.trim().is_empty()));
    let tpls = if needs_tpl {
        ssh_term_proto::credentials::load_templates()
    } else {
        Vec::new()
    };
    let r: R = Arc::new(
        all.iter()
            .map(|h| {
                let mut tg = ssh_term_proto::hosts::resolve(h, &kh, &all, &o);
                if h.credential_id
                    .as_deref()
                    .is_some_and(|id| !id.trim().is_empty())
                {
                    ssh_term_proto::credentials::apply_credentials_to_target(
                        h, &mut tg, &tpls, None,
                    );
                }
                (h.clone(), tg)
            })
            .collect(),
    );
    *g = Some((key.0, key.1, key.2, r.clone()));
    r
}
