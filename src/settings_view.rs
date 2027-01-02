//! Settings page: categories on the left (searchable), form on the right.
//! Every control reads/writes `config::get()` by dotted path and persists config.toml
//! immediately; the root view re-applies what can take effect live.
use ssh_term_proto::i18n::{t, tf};
use std::cell::Cell;
use std::collections::HashMap;
use std::rc::Rc;

use gpui::{
    div, prelude::*, px, AnyElement, Context, Entity, EventEmitter, FontWeight, SharedString,
    Subscription, Window,
};
use gpui_component::input::{InputEvent, InputState};
use gpui_component::slider::{Slider, SliderEvent, SliderScale, SliderState};
use gpui_component::switch::Switch;
use gpui_component::Sizable;
use ssh_term_proto::ai::{Kind, Provider};
use ssh_term_proto::models::{self, ModelInfo};
use ssh_term_proto::policy::{self, Effect, Mode, Risk, Rule};
use ssh_term_proto::secrets::{self, Location};

use crate::actions::{self, Action};
use crate::config;
use crate::migration;
use crate::theme::{c, cur};
use crate::ui::{self, icon, IconName};

#[derive(Clone, Copy, PartialEq, Eq, Debug, Hash)]
pub enum Cat {
    General,
    Sync,
    Appearance,
    Terminal,
    Suggest,
    Ssh,
    Proxy,
    Credentials,
    Ai,
    Agents,
    Permissions,
    Tags,
    Audit,
    Session,
    Keys,
    Notify,
    ContextMenu,
    Extensions,
    About,
}

impl Cat {
    pub const ALL: [Cat; 19] = [
        Cat::General,
        Cat::Sync,
        Cat::Appearance,
        Cat::Terminal,
        Cat::Suggest,
        Cat::Ssh,
        Cat::Proxy,
        Cat::Credentials,
        Cat::Ai,
        Cat::Agents,
        Cat::Permissions,
        Cat::Tags,
        Cat::Audit,
        Cat::Session,
        Cat::Keys,
        Cat::Notify,
        Cat::ContextMenu,
        Cat::Extensions,
        Cat::About,
    ];
    pub fn name(self) -> &'static str {
        match self {
            Cat::General => t("ui.general"),
            Cat::Sync => t("mig.cat_name"),
            Cat::Appearance => t("ui.appearance"),
            Cat::Terminal => t("ui.terminal"),
            Cat::Suggest => t("ui.suggestions"),
            Cat::Ssh => "SSH",
            Cat::Proxy => t("ui.proxy"),
            Cat::Credentials => t("ui.credentials_keys"),
            Cat::Ai => "AI",
            Cat::Agents => t("ui.external_agents"),
            Cat::Permissions => t("ui.permissions_security"),
            Cat::Tags => t("tag.tags"),
            Cat::Audit => t("ui.audit"),
            Cat::Session => t("ui.sessions_layout"),
            Cat::Keys => t("ui.keyboard_shortcuts"),
            Cat::Notify => t("ui.notifications"),
            Cat::ContextMenu => t("cm.settings_title"),
            Cat::Extensions => t("settings.modules_extensions"),
            Cat::About => t("ui.about"),
        }
    }
    pub fn is_visible(self) -> bool {
        let sb = &config::get().sidebar;
        match self {
            Cat::Agents => sb.is_module_enabled("agents"),
            Cat::Extensions => true,
            _ => true,
        }
    }
    fn icon(self) -> IconName {
        match self {
            Cat::General => IconName::SlidersHorizontal,
            Cat::Sync => IconName::RefreshCw,
            Cat::Appearance => IconName::Palette,
            Cat::Terminal => IconName::SquareTerminal,
            Cat::Suggest => IconName::Lightbulb,
            Cat::Ssh => IconName::Server,
            Cat::Proxy => IconName::Globe,
            Cat::Credentials => IconName::KeyRound,
            Cat::Ai => IconName::Sparkles,
            Cat::Agents => IconName::BrainCircuit,
            Cat::Permissions => IconName::ShieldCheck,
            Cat::Tags => IconName::Tag,
            Cat::Audit => IconName::ScrollText,
            Cat::Session => IconName::Layers,
            Cat::Keys => IconName::Keyboard,
            Cat::Notify => IconName::Bell,
            Cat::ContextMenu => IconName::FileText,
            Cat::Extensions => IconName::Puzzle,
            Cat::About => IconName::Info,
        }
    }
    fn desc(self) -> &'static str {
        match self {
            Cat::General => t("ui.language_startup_behaviour_and_updates"),
            Cat::Sync => t("mig.cat_desc"),
            Cat::Appearance => t("ui.theme_fonts_and_window_appearance"),
            Cat::Terminal => t("ui.terminal_behaviour_cursor_copy_paste"),
            Cat::Suggest => t("ui.history_based_grey_command_suggestions"),
            Cat::Ssh => t("ui.ssh_defaults_and_host_key"),
            Cat::Proxy => t("ui.proxy_desc"),
            Cat::Credentials => t("ui.private_keys_ssh_agent_and"),
            Cat::Ai => t("ui.built_in_ai_bring_your"),
            Cat::Agents => t("ui.detect_claude_code_codex_grok"),
            Cat::Permissions => t("ui.permission_mode_and_rules_for"),
            Cat::Tags => t("tag.settings_desc"),
            Cat::Audit => t("ui.append_only_jsonl_audit_log"),
            Cat::Session => t("ui.persistent_sessions_layout_restore_and"),
            Cat::Keys => t("ui.app_shortcuts_type_e_g"),
            Cat::Notify => t("ui.desktop_notifications_and_sounds"),
            Cat::ContextMenu => t("cm.settings_desc"),
            Cat::Extensions => t("settings.modules_extensions_desc"),
            Cat::About => t("ui.version_information_and_third_party"),
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum SliderKind {
    FontSize,
    LineHeight,
    UiFontSize,
    TermPadding,
    Scrollback,
    ApprovalTimeout,
    AiTemperature,
}

impl SliderKind {
    fn bounds(self) -> (f32, f32, f32, bool) {
        match self {
            SliderKind::FontSize => (8.0, 32.0, 0.5, false),
            SliderKind::LineHeight => (1.00, 2.00, 0.05, false),
            SliderKind::UiFontSize => (10.0, 20.0, 1.0, false),
            SliderKind::TermPadding => (0.0, 40.0, 1.0, false),
            SliderKind::Scrollback => (100.0, 1_000_000.0, 100.0, true),
            SliderKind::ApprovalTimeout => (5.0, 3600.0, 5.0, true),
            SliderKind::AiTemperature => (0.0, 2.0, 0.05, false),
        }
    }

    fn normalize(self, raw: f32) -> f32 {
        match self {
            SliderKind::FontSize => ((raw * 2.0).round() / 2.0).clamp(8.0, 32.0),
            SliderKind::LineHeight => ((raw * 20.0).round() / 20.0).clamp(1.0, 2.0),
            SliderKind::UiFontSize => raw.round().clamp(10.0, 20.0),
            SliderKind::TermPadding => raw.round().clamp(0.0, 40.0),
            SliderKind::Scrollback => {
                let v = raw.clamp(100.0, 1_000_000.0);
                let step = if v <= 1000.0 {
                    100.0
                } else if v <= 10_000.0 {
                    500.0
                } else if v <= 100_000.0 {
                    5_000.0
                } else {
                    50_000.0
                };
                ((v / step).round() * step).clamp(100.0, 1_000_000.0)
            }
            SliderKind::ApprovalTimeout => {
                let v = raw.clamp(5.0, 3600.0);
                let step = if v <= 60.0 {
                    5.0
                } else if v <= 600.0 {
                    30.0
                } else {
                    60.0
                };
                ((v / step).round() * step).clamp(5.0, 3600.0)
            }
            SliderKind::AiTemperature => ((raw * 20.0).round() / 20.0).clamp(0.0, 2.0),
        }
    }

    fn format(self, v: f32) -> String {
        match self {
            SliderKind::FontSize => {
                if (v - v.round()).abs() < 0.01 {
                    format!("{:.0} pt", v)
                } else {
                    format!("{:.1} pt", v)
                }
            }
            SliderKind::LineHeight | SliderKind::AiTemperature => format!("{v:.2}"),
            SliderKind::UiFontSize => format!("{:.0} pt", v),
            SliderKind::TermPadding => format!("{:.0} px", v),
            SliderKind::Scrollback => format!("{}", v.round() as u64),
            SliderKind::ApprovalTimeout => format!("{} s", v.round() as u64),
        }
    }

    fn to_toml(self, v: f32) -> toml::Value {
        match self {
            SliderKind::Scrollback | SliderKind::ApprovalTimeout => {
                toml::Value::Integer(v.round() as i64)
            }
            _ => toml::Value::Float(v as f64),
        }
    }

    fn read_config(self, s: &config::Settings) -> f32 {
        match self {
            SliderKind::FontSize => s.font.size,
            SliderKind::LineHeight => s.font.line_height,
            SliderKind::UiFontSize => s.appearance.ui_font_size,
            SliderKind::TermPadding => s.terminal.padding,
            SliderKind::Scrollback => s.terminal.scrollback as f32,
            SliderKind::ApprovalTimeout => s.agents.approval_timeout_secs as f32,
            SliderKind::AiTemperature => 0.2,
        }
    }
}

enum Ctl {
    Toggle(&'static str),
    Choice(&'static str, Vec<(String, String)>),
    Text(&'static str, &'static str),
    Slider(&'static str, SliderKind),
    Font(&'static str),
    Info(String),
}

struct Row {
    cat: Cat,
    label: &'static str,
    desc: &'static str,
    ctl: Ctl,
}

fn opts(v: &[(&str, &str)]) -> Vec<(String, String)> {
    v.iter()
        .map(|(a, b)| (a.to_string(), b.to_string()))
        .collect()
}

pub enum SettingsEvent {
    Preview(String),
    Changed(String),
    Close,
    OpenAudit,
    ThemesChanged,
    ApplyUpdate(ssh_term_proto::updater::Record),
    InstallAgentCli {
        id: String,
        label: String,
        command: String,
    },
    Toast {
        key: Option<&'static str>,
        kind: crate::ToastKind,
        msg: String,
    },
}

pub struct SettingsView {
    pub cat: Cat,
    search: Entity<InputState>,
    inputs: HashMap<String, Entity<InputState>>,
    sliders: HashMap<String, Entity<SliderState>>,
    slider_save_seq: HashMap<String, u64>,
    pending_sliders: HashMap<String, (SliderKind, f32)>,
    errors: HashMap<String, String>,
    theme_names: Vec<(String, bool)>,
    /// Theme thumbnails for the appearance card grid: name -> (bg, surface, text, accent).
    theme_swatch: HashMap<String, [u32; 4]>,
    scheme_names: Vec<(String, bool)>,
    // rule editor
    new_rule: [Entity<InputState>; 4],
    new_effect: Effect,
    tester: Entity<InputState>,
    notice: Option<String>,
    notice_seq: u64,
    // ---- Sync & Migration (Cat::Sync) ----
    export_include_secrets: bool,
    export_include_private_keys: bool,
    export_include_extensions: bool,
    export_include_extras: bool,
    export_pass: Entity<InputState>,
    import_unlock_pass: Entity<InputState>,
    import_bundle: Option<(ssh_term_proto::sync_vault::MigrationBundle, bool)>,
    import_bundle_plan: Option<migration::BundleImportPlan>,
    import_active_pass: Option<String>,
    import_skip_vault: bool,
    import_policy: config::ConflictPolicy,
    import_policy_dropdown: bool,
    import_policy_anchor: Rc<Cell<Option<gpui::Bounds<gpui::Pixels>>>>,
    import_sel: config::ImportModuleSelection,
    import_busy: bool,
    import_note: Option<(bool, String)>,
    pending_restore_exts: Vec<String>,
    sync_backend_dropdown: bool,
    sync_backend_anchor: Rc<Cell<Option<gpui::Bounds<gpui::Pixels>>>>,
    sync_policy: config::ConflictPolicy,
    sync_policy_dropdown: bool,
    sync_policy_anchor: Rc<Cell<Option<gpui::Bounds<gpui::Pixels>>>>,
    sync_local_dir: Entity<InputState>,
    sync_webdav_url: Entity<InputState>,
    sync_webdav_user: Entity<InputState>,
    sync_webdav_pass: Entity<InputState>,
    sync_git_url: Entity<InputState>,
    sync_git_branch: Entity<InputState>,
    sync_passphrase: Entity<InputState>,
    last_synced_sync_fields: (String, String, String, String, String),
    sync_secrets_loaded: bool,
    sync_secrets_loading: bool,
    sync_busy: bool,
    sync_status: Option<(bool, String)>,
    local_backups: Vec<ssh_term_proto::sync_vault::BackupEntry>,
    backups_loaded: bool,
    backup_busy: bool,
    /// Newer release found by "Check now".
    update_found: Option<ssh_term_proto::update::Manifest>,
    update_err_open: bool,
    // AI providers
    ai_sel: Option<String>,
    ai_key: Entity<InputState>,
    /// provider id -> (masked key, location) ; None = no key stored. Cached: keychain calls are D-Bus round-trips.
    ai_keys: HashMap<String, Option<(String, Location)>>,
    ai_note: Option<(bool, String)>,
    ai_test: HashMap<String, (bool, String)>,
    ai_testing: Option<String>,
    lang_seen: u8,
    ai_models: HashMap<String, ModelState>,
    ai_dropdown: Option<&'static str>,
    ai_model_search: Entity<InputState>,
    ai_url_gen: u64,
    key_pass: Entity<InputState>,
    key_import: Entity<InputState>,
    theme_import: Entity<InputState>,
    /// context_menu.toml editor (created when the section is first shown) and last save result.
    cm_editor: Option<Entity<gpui_component::input::EditorState>>,
    cm_note: Option<(bool, String)>,
    proxy_http: bool,
    proxy_auth: bool,
    proxy_host: Entity<InputState>,
    proxy_port: Entity<InputState>,
    proxy_user: Entity<InputState>,
    proxy_pass: Entity<InputState>,
    proxy_candidates: Vec<ssh_term_proto::proxy::Candidate>,
    proxy_bypass_suggest: String,
    proxy_detecting: bool,
    proxy_started: bool,
    proxy_note: Option<(bool, String)>,
    font_dropdown: bool,
    font_search: Entity<InputState>,
    font_show_all: bool,
    font_anchor: Rc<Cell<Option<gpui::Bounds<gpui::Pixels>>>>,
    system_term_font: Option<ssh_term_proto::platform::DetectedTerminalFont>,
    ai_add_dropdown: bool,
    ai_template_dropdown: bool,
    /// Window-space bounds of the add / template buttons, recorded during prepaint.
    /// The menu anchors to these so it can flip above the button instead of being
    /// clipped by the settings sheet.
    ai_add_anchor: Rc<Cell<Option<gpui::Bounds<gpui::Pixels>>>>,
    ai_tpl_anchor: Rc<Cell<Option<gpui::Bounds<gpui::Pixels>>>>,
    /// Click point used only when the button has not been measured yet.
    ai_menu_at: Option<gpui::Point<gpui::Pixels>>,
    ai_advanced: bool,
    /// 扩展管理（由主窗口创建后注入，与工具面板共用）。
    pub ext: Option<Entity<crate::ext_ui::ExtManager>>,
    ext_url_input: Entity<InputState>,
    last_synced_ext_url: String,
    ext_source_dropdown: bool,
    ext_source_anchor: Rc<Cell<Option<gpui::Bounds<gpui::Pixels>>>>,
    ext_source_at: Option<gpui::Point<gpui::Pixels>>,
    cred_templates: Vec<ssh_term_proto::credentials::CredentialTemplate>,
    cred_loaded: bool,
    cred_adding: bool,
    cred_editing_id: Option<String>,
    cred_confirm_delete: Option<String>,
    cred_saving: bool,
    cred_kind: ssh_term_proto::credentials::CredentialKind,
    cred_name: Entity<InputState>,
    cred_user: Entity<InputState>,
    cred_domain: Entity<InputState>,
    cred_key_path: Entity<InputState>,
    cred_secret: Entity<InputState>,
    cred_note: Entity<InputState>,
    scanned_keys: Vec<(String, String, String)>,
    scanned_keys_loaded: bool,
    prompt_detection: ssh_term_proto::prompt::PromptDetection,
    agent_install_open: Option<String>,
    agent_install_method: HashMap<String, usize>,
    agent_install_env: ssh_term_proto::agent_install::InstallEnv,
    win_shell: ssh_term_proto::platform::WinShellIntegration,
    _subs: Vec<Subscription>,
}

impl EventEmitter<SettingsEvent> for SettingsView {}

impl SettingsView {
    pub fn new(
        cat: Cat,
        theme_names: Vec<(String, bool)>,
        scheme_names: Vec<(String, bool)>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let search = cx.new(|cx| InputState::new(window, cx).placeholder(t("ui.search_settings")));
        let mk = |ph: &str, v: &str, window: &mut Window, cx: &mut Context<Self>| {
            let (ph, v) = (ph.to_string(), v.to_string());
            cx.new(|cx| InputState::new(window, cx).placeholder(ph).default_value(v))
        };
        let new_rule = [
            mk(t("ui.rule_id_e_g_allow"), "", window, cx),
            mk(t("ui.principal_ai_claude"), "*", window, cx),
            mk(t("ui.command_glob_e_g_make"), "", window, cx),
            mk(t("ui.reason_optional"), "", window, cx),
        ];
        let tester = mk(
            t("ui.type_a_command_to_test"),
            "git push --force origin main",
            window,
            cx,
        );
        let init_ext_url = config::get().general.ext_url.clone();
        let ext_url_input = mk(
            ssh_term_proto::ext::GITHUB_CATALOG_URL,
            &init_ext_url,
            window,
            cx,
        );
        let cred_name = mk(t("cred.ph_name"), "", window, cx);
        let cred_user = mk(t("cred.ph_user"), "", window, cx);
        let cred_domain = mk(t("cred.ph_domain"), "", window, cx);
        let cred_key_path = mk("~/.ssh/id_ed25519", "", window, cx);
        let cred_secret = cx.new(|cx| {
            InputState::new(window, cx)
                .masked(true)
                .placeholder(t("cred.ph_secret"))
        });
        let cred_note = mk(t("cred.ph_note"), "", window, cx);
        let mut subs = vec![
            cx.subscribe_in(&search, window, |_, _, ev: &InputEvent, _, cx| {
                if matches!(ev, InputEvent::Change) {
                    cx.notify()
                }
            }),
        ];
        subs.push(cx.subscribe_in(
            &ext_url_input,
            window,
            |this, _, ev: &InputEvent, _, cx| {
                if matches!(ev, InputEvent::PressEnter { .. }) {
                    this.apply_ext_custom_url(cx);
                }
            },
        ));
        subs.push(
            cx.subscribe_in(&tester, window, |_, _, ev: &InputEvent, _, cx| {
                if matches!(ev, InputEvent::Change) {
                    cx.notify()
                }
            }),
        );
        let ai_key = cx.new(|cx| {
            InputState::new(window, cx)
                .masked(true)
                .placeholder(t("ai.key_placeholder"))
        });
        let ai_model_search =
            cx.new(|cx| InputState::new(window, cx).placeholder(t("models.search")));
        subs.push(
            cx.subscribe_in(&ai_model_search, window, |_, _, ev: &InputEvent, _, cx| {
                if matches!(ev, InputEvent::Change) {
                    cx.notify()
                }
            }),
        );
        let key_pass = cx.new(|cx| {
            InputState::new(window, cx)
                .masked(true)
                .placeholder(t("ui.key_passphrase_optional"))
        });
        let key_import =
            cx.new(|cx| InputState::new(window, cx).placeholder(t("ui.key_import_path")));
        let theme_import =
            cx.new(|cx| InputState::new(window, cx).placeholder(t("ui.theme_import_path")));
        let font_search =
            cx.new(|cx| InputState::new(window, cx).placeholder(t("ui.search_fonts")));
        subs.push(
            cx.subscribe_in(&font_search, window, |_, _, ev: &InputEvent, _, cx| {
                if matches!(ev, InputEvent::Change) {
                    cx.notify()
                }
            }),
        );
        let installed_fonts = cx.text_system().all_font_names();
        let system_term_font =
            ssh_term_proto::platform::detect_system_terminal_font(&installed_fonts);
        let prompt_detection =
            ssh_term_proto::prompt::detect_default_shell(&config::get().terminal.shell);
        let agent_install_env =
            ssh_term_proto::agent_install::InstallEnv::detect(&config::get().terminal.shell);
        let win_shell = ssh_term_proto::platform::query_win_shell_integration();
        let saved = ssh_term_proto::proxy::parse(config::get().ssh.proxy.trim()).ok();
        let proxy_http = matches!(
            saved.as_ref().map(|p| &p.kind),
            Some(ssh_term_proto::proxy::Kind::Http)
        );
        let proxy_auth = saved.as_ref().is_some_and(|p| p.user.is_some());
        let proxy_host = mk(
            t("proxy.addr"),
            saved
                .as_ref()
                .map(|p| p.host.as_str())
                .unwrap_or("127.0.0.1"),
            window,
            cx,
        );
        let proxy_port = mk(
            "7890",
            &saved
                .as_ref()
                .map(|p| p.port.to_string())
                .unwrap_or_default(),
            window,
            cx,
        );
        let proxy_user = mk(
            t("proxy.user"),
            &saved
                .as_ref()
                .and_then(|p| p.user.as_ref())
                .map(|u| u.0.as_str())
                .unwrap_or(""),
            window,
            cx,
        );
        let proxy_pass = cx.new(|cx| {
            InputState::new(window, cx)
                .masked(true)
                .placeholder(t("proxy.pass"))
                .default_value(
                    saved
                        .as_ref()
                        .and_then(|p| p.user.as_ref())
                        .map(|u| u.1.clone())
                        .unwrap_or_default(),
                )
        });
        let init_sync = config::get().sync.clone();
        let export_pass = cx.new(|cx| {
            InputState::new(window, cx)
                .masked(true)
                .placeholder(t("mig.export_pass_ph"))
        });
        let import_unlock_pass = cx.new(|cx| {
            InputState::new(window, cx)
                .masked(true)
                .placeholder(t("mig.unlock_pass_ph"))
        });
        let sync_local_dir = mk(t("mig.local_dir_ph"), &init_sync.local_dir, window, cx);
        let sync_webdav_url = mk(
            "https://dav.jianguoyun.com/dav/shellax/",
            &init_sync.webdav_url,
            window,
            cx,
        );
        let sync_webdav_user = mk(t("mig.webdav_user_ph"), &init_sync.webdav_user, window, cx);
        let sync_webdav_pass = cx.new(|cx| {
            InputState::new(window, cx)
                .masked(true)
                .placeholder(t("mig.webdav_pass_ph"))
        });
        let sync_git_url = mk(
            "git@github.com:user/shellax-sync.git",
            &init_sync.git_repo_url,
            window,
            cx,
        );
        let sync_git_branch = mk(
            "main",
            if init_sync.git_branch.trim().is_empty() {
                "main"
            } else {
                init_sync.git_branch.as_str()
            },
            window,
            cx,
        );
        let sync_passphrase = cx.new(|cx| {
            InputState::new(window, cx)
                .masked(true)
                .placeholder(t("mig.sync_pass_ph"))
        });
        for inp in [
            &sync_local_dir,
            &sync_webdav_url,
            &sync_webdav_user,
            &sync_git_url,
            &sync_git_branch,
        ] {
            subs.push(cx.subscribe_in(inp, window, |this, _, ev: &InputEvent, _, cx| {
                if matches!(ev, InputEvent::Blur | InputEvent::PressEnter { .. }) {
                    this.persist_sync_fields(cx);
                }
            }));
        }
        subs.push(cx.subscribe_in(
            &sync_webdav_pass,
            window,
            |this, _, ev: &InputEvent, _, cx| {
                if matches!(ev, InputEvent::Blur | InputEvent::PressEnter { .. }) {
                    this.persist_sync_secret(
                        migration::SYNC_WEBDAV_PASSWORD_KEY,
                        this.sync_webdav_pass.read(cx).value().to_string(),
                        cx,
                    );
                }
            },
        ));
        subs.push(cx.subscribe_in(
            &sync_passphrase,
            window,
            |this, _, ev: &InputEvent, _, cx| {
                if matches!(ev, InputEvent::Blur | InputEvent::PressEnter { .. }) {
                    this.persist_sync_secret(
                        migration::SYNC_PASSPHRASE_KEY,
                        this.sync_passphrase.read(cx).value().to_string(),
                        cx,
                    );
                }
            },
        ));
        subs.push(cx.subscribe_in(
            &import_unlock_pass,
            window,
            |this, _, ev: &InputEvent, _, cx| {
                if matches!(ev, InputEvent::PressEnter { .. }) {
                    this.unlock_import_bundle(cx);
                }
            },
        ));
        let mut me = Self {
            cm_editor: None,
            cm_note: None,
            key_pass,
            key_import,
            theme_import,
            cat,
            search,
            inputs: HashMap::new(),
            sliders: HashMap::new(),
            slider_save_seq: HashMap::new(),
            pending_sliders: HashMap::new(),
            errors: HashMap::new(),
            theme_swatch: crate::theme::load_all()
                .iter()
                .map(|t| (t.name.clone(), [t.base, t.crust, t.text, t.accent]))
                .collect(),
            theme_names,
            scheme_names,
            new_rule,
            new_effect: Effect::Allow,
            tester,
            notice: None,
            notice_seq: 0,
            export_include_secrets: true,
            export_include_private_keys: false,
            export_include_extensions: true,
            export_include_extras: true,
            export_pass,
            import_unlock_pass,
            import_bundle: None,
            import_bundle_plan: None,
            import_active_pass: None,
            import_skip_vault: false,
            import_policy: config::ConflictPolicy::MergeKeepLocal,
            import_policy_dropdown: false,
            import_policy_anchor: Rc::new(Cell::new(None)),
            import_sel: config::ImportModuleSelection::all(),
            import_busy: false,
            import_note: None,
            pending_restore_exts: Vec::new(),
            sync_backend_dropdown: false,
            sync_backend_anchor: Rc::new(Cell::new(None)),
            sync_policy: config::ConflictPolicy::MergeKeepLocal,
            sync_policy_dropdown: false,
            sync_policy_anchor: Rc::new(Cell::new(None)),
            sync_local_dir,
            sync_webdav_url,
            sync_webdav_user,
            sync_webdav_pass,
            sync_git_url,
            sync_git_branch,
            sync_passphrase,
            last_synced_sync_fields: Self::sync_fields_tuple(&init_sync),
            sync_secrets_loaded: false,
            sync_secrets_loading: false,
            sync_busy: false,
            sync_status: None,
            local_backups: Vec::new(),
            backups_loaded: false,
            backup_busy: false,
            update_found: None,
            update_err_open: false,
            ai_sel: config::get().ai.default_provider().map(|p| p.id.clone()),
            ai_key,
            ai_keys: HashMap::new(),
            ai_note: None,
            ai_test: HashMap::new(),
            ai_testing: None,
            lang_seen: ssh_term_proto::i18n::current() as u8,
            ai_models: HashMap::new(),
            ai_dropdown: None,
            ai_model_search,
            ai_url_gen: 0,
            proxy_http,
            proxy_auth,
            proxy_host,
            proxy_port,
            proxy_user,
            proxy_pass,
            proxy_candidates: Vec::new(),
            proxy_bypass_suggest: String::new(),
            proxy_detecting: false,
            proxy_started: false,
            proxy_note: None,
            font_dropdown: false,
            font_search,
            font_show_all: false,
            font_anchor: Rc::new(Cell::new(None)),
            system_term_font,
            ai_add_dropdown: false,
            ai_template_dropdown: false,
            ai_add_anchor: Rc::new(Cell::new(None)),
            ai_tpl_anchor: Rc::new(Cell::new(None)),
            ai_menu_at: None,
            ai_advanced: false,
            ext: None,
            ext_url_input,
            last_synced_ext_url: init_ext_url,
            ext_source_dropdown: false,
            ext_source_anchor: Rc::new(Cell::new(None)),
            ext_source_at: None,
            cred_templates: Vec::new(),
            cred_loaded: false,
            cred_adding: false,
            cred_editing_id: None,
            cred_confirm_delete: None,
            cred_saving: false,
            cred_kind: ssh_term_proto::credentials::CredentialKind::Password,
            cred_name,
            cred_user,
            cred_domain,
            cred_key_path,
            cred_secret,
            cred_note,
            scanned_keys: Vec::new(),
            scanned_keys_loaded: false,
            prompt_detection,
            agent_install_open: None,
            agent_install_method: HashMap::new(),
            agent_install_env,
            win_shell,
            _subs: subs,
        };
        if let Some(id) = me.ai_sel.clone() {
            me.load_models(&id, false, cx);
        }
        me.refresh_keys();
        if cat == Cat::Proxy {
            me.start_proxy_detect(false, cx);
        }
        if cat == Cat::Credentials {
            me.refresh_cred_templates(cx);
            me.refresh_scanned_keys(cx);
        }
        if cat == Cat::Sync {
            me.ensure_sync_loaded(window, cx);
        }
        if cat == Cat::Agents {
            ssh_term_proto::agent::refresh_installed_agent_clis();
            me.refresh_agent_install_env();
        }
        me
    }

    pub fn refresh_agent_install_env(&mut self) {
        self.agent_install_env =
            ssh_term_proto::agent_install::InstallEnv::detect(&config::get().terminal.shell);
    }

    fn refresh_scanned_keys(&mut self, cx: &mut Context<Self>) {
        self.scanned_keys_loaded = true;
        let task = cx.background_executor().spawn(async move { scan_keys() });
        cx.spawn(async move |this, cx| {
            let keys = task.await;
            let _ = this.update(cx, |s, cx| {
                s.scanned_keys = keys;
                cx.notify();
            });
        })
        .detach();
    }

    fn refresh_cred_templates(&mut self, cx: &mut Context<Self>) {
        self.cred_loaded = true;
        let task = cx
            .background_executor()
            .spawn(async move { ssh_term_proto::credentials::load_templates() });
        cx.spawn(async move |this, cx| {
            let list = task.await;
            let _ = this.update(cx, |s, cx| {
                s.cred_templates = list;
                cx.notify();
            });
        })
        .detach();
    }

    fn apply_ext_custom_url(&mut self, cx: &mut Context<Self>) {
        let url = self.ext_url_input.read(cx).value().trim().to_string();
        if let Some(e) = config::update(|s| {
            s.general.ext_source = config::ExtDataSource::Custom;
            s.general.ext_url = url.clone();
        }) {
            cx.emit(SettingsEvent::Toast {
                key: None,
                kind: crate::ToastKind::Error,
                msg: e,
            });
            return;
        }
        self.last_synced_ext_url = url;
        cx.emit(SettingsEvent::Changed("general.ext_url".into()));
        if let Some(e) = &self.ext {
            e.update(cx, |m, cx| m.refresh_force(cx));
        }
        cx.notify();
    }

    fn save_new_cred_template(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        use ssh_term_proto::credentials::{self, CredentialKind, CredentialTemplate};

        if self.cred_saving {
            return;
        }
        let name = self.cred_name.read(cx).value().trim().to_string();
        let username = self.cred_user.read(cx).value().trim().to_string();
        if name.is_empty() {
            cx.emit(SettingsEvent::Toast {
                key: None,
                kind: crate::ToastKind::Error,
                msg: t("cred.err_name_required").to_string(),
            });
            return;
        }
        let domain = {
            let d = self.cred_domain.read(cx).value().trim().to_string();
            (!d.is_empty()).then_some(d)
        };
        let key_path = if self.cred_kind == CredentialKind::PrivateKey {
            let kp = self.cred_key_path.read(cx).value().trim().to_string();
            (!kp.is_empty()).then_some(kp)
        } else {
            None
        };
        let secret = self.cred_secret.read(cx).value().to_string();
        let note = self.cred_note.read(cx).value().trim().to_string();
        let edit_id = self.cred_editing_id.clone().unwrap_or_default();
        let tpl = CredentialTemplate {
            id: edit_id,
            name: name.clone(),
            username,
            domain,
            kind: self.cred_kind,
            key_path,
            note,
        };
        self.cred_saving = true;
        cx.notify();
        let task = cx.background_executor().spawn(async move {
            let mut list = credentials::load_templates();
            let sec_opt = (!secret.is_empty()).then_some(secret.as_str());
            let saved = credentials::upsert_template(
                &mut list,
                tpl,
                sec_opt,
                ssh_term_proto::ssh::SECRETS.get(),
            )?;
            credentials::save_templates(&list)?;
            Ok::<(Vec<CredentialTemplate>, String), String>((list, saved.name))
        });

        cx.spawn_in(window, async move |this, cx| {
            let res = task.await;
            let _ = this.update_in(cx, |s, window, cx| {
                s.cred_saving = false;
                match res {
                    Ok((list, saved_name)) => {
                        s.cred_templates = list;
                        s.cred_editing_id = None;
                        s.cred_name.update(cx, |i, cx| i.set_value("", window, cx));
                        s.cred_user.update(cx, |i, cx| i.set_value("", window, cx));
                        s.cred_domain.update(cx, |i, cx| i.set_value("", window, cx));
                        s.cred_key_path
                            .update(cx, |i, cx| i.set_value("", window, cx));
                        s.cred_secret.update(cx, |i, cx| i.set_value("", window, cx));
                        s.cred_note.update(cx, |i, cx| i.set_value("", window, cx));
                        s.cred_adding = false;
                        config::bump_credentials_generation();
                        cx.emit(SettingsEvent::Toast {
                            key: None,
                            kind: crate::ToastKind::Success,
                            msg: tf("cred.saved_toast", &[("name", &saved_name)]),
                        });
                        cx.notify();
                    }
                    Err(e) => {
                        cx.emit(SettingsEvent::Toast {
                            key: None,
                            kind: crate::ToastKind::Error,
                            msg: e,
                        });
                        cx.notify();
                    }
                }
            });
        })
        .detach();
    }

    fn delete_cred_template(&mut self, id: String, name: String, cx: &mut Context<Self>) {
        use ssh_term_proto::credentials;
        let task = cx.background_executor().spawn(async move {
            let mut list = credentials::load_templates();
            credentials::delete_template(&mut list, &id, ssh_term_proto::ssh::SECRETS.get());
            credentials::save_templates(&list)?;
            Ok::<Vec<credentials::CredentialTemplate>, String>(list)
        });
        cx.spawn(async move |this, cx| {
            let res = task.await;
            let _ = this.update(cx, |s, cx| match res {
                Ok(list) => {
                    s.cred_templates = list;
                    config::bump_credentials_generation();
                    cx.emit(SettingsEvent::Toast {
                        key: None,
                        kind: crate::ToastKind::Success,
                        msg: tf("cred.deleted_toast", &[("name", &name)]),
                    });
                    cx.notify();
                }
                Err(e) => {
                    cx.emit(SettingsEvent::Toast {
                        key: None,
                        kind: crate::ToastKind::Error,
                        msg: e,
                    });
                }
            });
        })
        .detach();
    }

    pub fn set_ext(
        &mut self,
        extm: Entity<crate::ext_ui::ExtManager>,
        cx: &mut Context<Self>,
    ) {
        self._subs.push(cx.observe(&extm, |_, _, cx| cx.notify()));
        self.ext = Some(extm);
    }

    pub fn focus_search(&self, window: &mut Window, cx: &mut Context<Self>) {
        self.search.update(cx, |s, cx| s.focus(window, cx));
    }

    /// Switch category in place when the settings tab is already open (no second page, no lost
    /// search/category state).
    pub fn select_category(&mut self, cat: Cat, window: &mut Window, cx: &mut Context<Self>) {
        self.cat = if cat.is_visible() {
            cat
        } else {
            Cat::Extensions
        };
        self.search.update(cx, |s, cx| s.set_value("", window, cx));
        if self.cat == Cat::Proxy {
            self.start_proxy_detect(false, cx);
        }
        if self.cat == Cat::Credentials {
            self.refresh_cred_templates(cx);
        }
        if self.cat == Cat::Sync {
            self.ensure_sync_loaded(window, cx);
        }
        if self.cat == Cat::Agents {
            ssh_term_proto::agent::refresh_installed_agent_clis();
            self.refresh_agent_install_env();
        }
        if self.cat == Cat::General {
            self.win_shell = ssh_term_proto::platform::query_win_shell_integration();
        }
        self.focus_search(window, cx);
        cx.notify();
    }

    fn rows(&self) -> Vec<Row> {
        let themes: Vec<(String, String)> =
            std::iter::once(("system".to_string(), t("ui.follow_system").to_string()))
                .chain(
                    self.theme_names
                        .iter()
                        .map(|n| (n.0.clone(), crate::theme::display_name(&n.0))),
                )
                .collect();
        let light: Vec<(String, String)> = self
            .theme_names
            .iter()
            .filter(|n| !n.1)
            .map(|n| (n.0.clone(), crate::theme::display_name(&n.0)))
            .collect();
        let dark: Vec<(String, String)> = self
            .theme_names
            .iter()
            .filter(|n| n.1)
            .map(|n| (n.0.clone(), crate::theme::display_name(&n.0)))
            .collect();
        let r = |cat, label, desc, ctl| Row {
            cat,
            label,
            desc,
            ctl,
        };
        use Cat::*;
        vec![
            r(
                General,
                t("ui.interface_language"),
                t("ui.applies_immediately_follow_system_reads"),
                Ctl::Choice(
                    "general.language",
                    opts(&[
                        ("system", t("ui.follow_system")),
                        ("zh-CN", "简体中文"),
                        ("en", "English"),
                    ]),
                ),
            ),
            r(
                General,
                t("ui.on_startup"),
                t("ui.what_to_open_when_the"),
                Ctl::Choice(
                    "general.startup",
                    opts(&[
                        ("local", t("ui.local_terminal")),
                        ("restore", t("ui.restore_layout")),
                        ("blank", t("ui.blank")),
                    ]),
                ),
            ),
            r(
                General,
                t("ui.check_for_updates_automatically"),
                "",
                Ctl::Toggle("general.check_updates"),
            ),
            r(
                General,
                t("update.auto_download"),
                "",
                Ctl::Toggle("general.auto_download"),
            ),
            r(
                General,
                t("ui.update_channel"),
                "",
                Ctl::Choice(
                    "general.update_channel",
                    opts(&[("stable", t("ui.stable")), ("beta", t("ui.beta"))]),
                ),
            ),
            r(
                General,
                t("ui.tray"),
                t("ui.tray_desc"),
                Ctl::Toggle("general.tray"),
            ),
            r(
                General,
                t("ui.config_file"),
                t("ui.all_settings_are_stored_here"),
                Ctl::Info(config::config_path().display().to_string()),
            ),
            r(
                Appearance,
                t("ui.theme"),
                t("ui.follow_system_switches_with_the"),
                Ctl::Choice("appearance.theme", themes),
            ),
            r(
                Appearance,
                t("ui.light_theme"),
                t("ui.used_in_light_mode_when"),
                Ctl::Choice("appearance.light_theme", light),
            ),
            r(
                Appearance,
                t("ui.dark_theme"),
                t("ui.used_in_dark_mode_when"),
                Ctl::Choice("appearance.dark_theme", dark),
            ),
            r(
                Appearance,
                t("ui.reduce_motion"),
                t("ui.reduce_motion_desc"),
                Ctl::Toggle("appearance.reduce_motion"),
            ),
            r(
                Appearance,
                t("ui.clean_mode"),
                t("ui.clean_mode_desc"),
                Ctl::Toggle("appearance.clean_mode"),
            ),
            r(
                Appearance,
                t("ui.hide_left_strip_collapsed"),
                t("ui.hide_left_strip_collapsed_desc"),
                Ctl::Toggle("sidebar.hide_strip_when_collapsed"),
            ),
            r(
                Appearance,
                t("ui.hide_right_rail"),
                t("ui.hide_right_rail_desc"),
                Ctl::Toggle("sidebar.right_rail_hidden"),
            ),
            r(
                Appearance,
                t("ui.dock_multi"),
                t("ui.dock_multi_desc"),
                Ctl::Toggle("sidebar.dock_multi"),
            ),
            r(
                Appearance,
                t("ag.show_tabs_opt"),
                t("ag.show_tabs_desc"),
                Ctl::Toggle("sidebar.show_nav_tabs"),
            ),
            r(
                Appearance,
                t("ui.terminal_font"),
                t("ui.primary_font_monospace"),
                Ctl::Font("font.family"),
            ),
            r(
                Appearance,
                t("ui.fallback_fonts"),
                t("ui.comma_separated_used_in_order"),
                Ctl::Text("font.fallbacks", "Noto Sans Mono CJK SC, …"),
            ),
            r(
                Appearance,
                t("ui.font_size"),
                t("ui.in_pt_8_32"),
                Ctl::Slider("font.size", SliderKind::FontSize),
            ),
            r(
                Appearance,
                t("ui.line_height"),
                t("ui.multiple_of_the_font_size"),
                Ctl::Slider("font.line_height", SliderKind::LineHeight),
            ),
            r(
                Appearance,
                t("ui.font_weight"),
                t("ui.font_weight_desc"),
                Ctl::Choice(
                    "font.weight",
                    vec![
                        ("light".into(), t("ui.font_weight_light").into()),
                        ("normal".into(), t("ui.font_weight_normal").into()),
                        ("medium".into(), t("ui.font_weight_medium").into()),
                    ],
                ),
            ),
            r(
                Appearance,
                t("ui.ligatures"),
                t("ui.show_etc_as_ligatures"),
                Ctl::Toggle("font.ligatures"),
            ),
            r(
                Appearance,
                t("ui.window_opacity"),
                t("ui.window_opacity_desc"),
                Ctl::Toggle("appearance.opacity"),
            ),
            r(
                Appearance,
                t("ui.ui_font_size"),
                t("ui.sidebar_tabs_and_other_ui"),
                Ctl::Slider("appearance.ui_font_size", SliderKind::UiFontSize),
            ),
            r(
                Terminal,
                t("ui.default_shell"),
                t("ui.empty_uses_shell_applies_to"),
                Ctl::Text("terminal.shell", "/bin/zsh"),
            ),
            r(
                Terminal,
                t("ui.term_padding"),
                t("ui.term_padding_desc"),
                Ctl::Slider("terminal.padding", SliderKind::TermPadding),
            ),
            r(
                Terminal,
                t("ui.show_cwd"),
                t("ui.show_cwd_desc"),
                Ctl::Toggle("terminal.show_cwd"),
            ),
            r(
                Terminal,
                t("ui.show_host_stats"),
                t("ui.show_host_stats_desc"),
                Ctl::Toggle("terminal.show_host_stats"),
            ),
            r(
                Terminal,
                t("ui.show_statusbar"),
                t("ui.show_statusbar_desc"),
                Ctl::Toggle("terminal.show_statusbar"),
            ),
            r(
                Terminal,
                t("ui.show_pane_actions"),
                t("ui.show_pane_actions_desc"),
                Ctl::Toggle("terminal.show_pane_actions"),
            ),
            r(
                Terminal,
                t("ui.dim_unfocused_pane"),
                t("ui.dim_unfocused_pane_desc"),
                Ctl::Toggle("terminal.dim_unfocused_pane"),
            ),
            r(
                Terminal,
                t("ui.style_optimize"),
                t("ui.style_optimize_desc"),
                Ctl::Toggle("terminal.style"),
            ),
            r(
                Terminal,
                t("prompt.title"),
                t("prompt.desc"),
                Ctl::Choice(
                    "terminal.prompt_style",
                    opts(&[
                        ("system", t("prompt.style.system")),
                        ("pure", t("prompt.style.pure")),
                        ("capsule", t("prompt.style.capsule")),
                        ("devops", t("prompt.style.devops")),
                        ("classic", t("prompt.style.classic")),
                    ]),
                ),
            ),
            r(
                Terminal,
                t("prompt.override"),
                t("prompt.override.desc"),
                Ctl::Toggle("terminal.prompt_override"),
            ),
            r(
                Terminal,
                t("ui.scrollback_lines"),
                t("ui.applies_to_new_sessions"),
                Ctl::Slider("terminal.scrollback", SliderKind::Scrollback),
            ),
            r(
                Terminal,
                t("ui.cursor_style"),
                "",
                Ctl::Choice(
                    "terminal.cursor_style",
                    opts(&[
                        ("block", t("ui.block")),
                        ("bar", t("ui.bar")),
                        ("underline", t("ui.underline")),
                    ]),
                ),
            ),
            r(
                Terminal,
                t("ui.cursor_blink"),
                t("ui.stops_blinking_after_10_s"),
                Ctl::Toggle("terminal.cursor_blink"),
            ),
            r(
                Terminal,
                t("ui.bell"),
                t("ui.on_bel"),
                Ctl::Choice(
                    "terminal.bell",
                    opts(&[
                        ("none", t("ui.off")),
                        ("visual", t("ui.flash_border")),
                        ("sound", t("ui.sound")),
                    ]),
                ),
            ),
            r(
                Terminal,
                t("ui.block_select"),
                t("ui.block_select_desc"),
                Ctl::Choice(
                    "terminal.block_select",
                    opts(&[("alt", "Alt"), ("ctrl", "Ctrl")]),
                ),
            ),
            r(
                Terminal,
                t("ui.copy_on_select"),
                t("ui.copy_to_the_clipboard_on"),
                Ctl::Toggle("terminal.copy_on_select"),
            ),
            r(
                Terminal,
                t("ui.right_click_paste"),
                t("ui.right_click_paste_desc"),
                Ctl::Toggle("terminal.right_click_paste"),
            ),
            r(
                Terminal,
                t("ui.confirm_multi_line_paste"),
                t("ui.confirm_before_pasting_multiple_lines"),
                Ctl::Toggle("terminal.paste_confirm"),
            ),
            r(
                Terminal,
                t("ui.mouse_reporting"),
                t("ui.let_vim_htop_etc_receive"),
                Ctl::Toggle("terminal.mouse_reporting"),
            ),
            r(
                Terminal,
                t("ui.shell_integration_osc_133"),
                t("ui.inject_prompt_marks_into_bash"),
                Ctl::Choice(
                    "terminal.shell_integration",
                    opts(&[("auto", t("ui.auto_inject")), ("off", t("ui.off"))]),
                ),
            ),
            r(
                Suggest,
                t("ui.enable_suggestions"),
                "",
                Ctl::Toggle("suggest.enabled"),
            ),
            r(
                Suggest,
                t("ui.hist_popup"),
                t("ui.hist_popup.d"),
                Ctl::Toggle("suggest.popup"),
            ),
            r(
                Suggest,
                t("ui.suggest_dir_aware"),
                t("ui.suggest_dir_aware_desc"),
                Ctl::Toggle("suggest.dir_aware"),
            ),
            r(
                Suggest,
                t("ui.suggest_dir_files"),
                t("ui.suggest_dir_files_desc"),
                Ctl::Toggle("suggest.dir_files"),
            ),
            r(
                Suggest,
                t("ui.suggest_ignore_failed"),
                t("ui.suggest_ignore_failed_desc"),
                Ctl::Toggle("suggest.ignore_failed"),
            ),
            r(
                Suggest,
                t("ui.suggest_include_snippets"),
                t("ui.suggest_include_snippets_desc"),
                Ctl::Toggle("suggest.include_snippets"),
            ),
            r(
                Suggest,
                t("ui.accept_key"),
                "",
                Ctl::Choice(
                    "suggest.accept",
                    opts(&[
                        ("both", t("ui.or_tab")),
                        ("right", t("ui.only")),
                        ("tab", t("ui.tab_only")),
                    ]),
                ),
            ),
            r(
                Suggest,
                t("ui.local_history"),
                t("ui.record_commands_typed_in_this"),
                Ctl::Toggle("suggest.local_history"),
            ),
            r(
                Suggest,
                t("ui.remote_history"),
                t("ui.read_remote_bash_history_and"),
                Ctl::Toggle("suggest.remote_history"),
            ),
            r(
                Suggest,
                t("ui.ai_suggest"),
                t("ui.ai_suggest.d"),
                Ctl::Toggle("suggest.ai"),
            ),
            r(
                Suggest,
                t("ui.sensitive_command_filters"),
                t("ui.regexes_comma_separated_combined_with"),
                Ctl::Text("suggest.filter_patterns", "(?i)vault +login"),
            ),
            r(
                Proxy,
                t("ui.proxy"),
                t("ui.proxy_desc"),
                Ctl::Info(
                    match ssh_term_proto::proxy::parse(config::get().ssh.proxy.trim()) {
                        Ok(p) => ssh_term_proto::proxy::candidate_label(
                            &ssh_term_proto::proxy::Candidate {
                                kind: p.kind,
                                host: p.host,
                                port: p.port,
                                user: p.user,
                                source: ssh_term_proto::proxy::DetectSource::System,
                            },
                        ),
                        Err(_) => t("proxy.current_none").into(),
                    },
                ),
            ),
            r(
                Ssh,
                t("ui.default_user"),
                t("ui.used_when_a_host_has"),
                Ctl::Text("ssh.default_user", "$USER"),
            ),
            r(
                Ssh,
                t("ui.default_port"),
                "",
                Ctl::Text("ssh.default_port", "22"),
            ),
            r(
                Ssh,
                t("ui.keepalive_interval_s"),
                t("ui.0_disables"),
                Ctl::Text("ssh.keepalive_secs", "30"),
            ),
            r(
                Ssh,
                t("ui.connect_timeout_s"),
                t("ui.tcp_connect_phase"),
                Ctl::Text("ssh.connect_timeout_secs", "15"),
            ),
            r(
                Ssh,
                t("ui.known_hosts_file"),
                "",
                Ctl::Text("ssh.known_hosts", "~/.ssh/known_hosts"),
            ),
            r(
                Ssh,
                t("ui.unknown_host_keys"),
                t("ui.what_to_do_on_first"),
                Ctl::Choice(
                    "ssh.host_key_policy",
                    opts(&[
                        ("ask", t("ui.ask")),
                        ("strict", t("ui.strict_reject")),
                        ("accept-new", t("ui.accept_new_hosts")),
                    ]),
                ),
            ),
            r(
                Ssh,
                t("ui.read_ssh_config"),
                t("ui.list_its_host_entries_in"),
                Ctl::Toggle("ssh.read_ssh_config"),
            ),
            r(
                Ssh,
                t("ui.ssh_config_path"),
                "",
                Ctl::Text("ssh.ssh_config", "~/.ssh/config"),
            ),
            r(
                Ssh,
                t("ui.default_jump_host"),
                t("ui.proxyjump_e_g_bastion"),
                Ctl::Text("ssh.jump_host", "user@bastion:22"),
            ),
            r(
                Ssh,
                t("ui.cipher_preference"),
                t("ui.comma_separated_by_priority"),
                Ctl::Text("ssh.ciphers", ""),
            ),
            r(
                Ssh,
                t("ui.kex_preference"),
                t("ui.comma_separated_by_priority"),
                Ctl::Text("ssh.kex", "curve25519-sha256"),
            ),
            r(
                Ssh,
                t("ui.agent_forwarding"),
                "",
                Ctl::Toggle("ssh.agent_forwarding"),
            ),
            r(
                Ssh,
                t("ssh.clip_write"),
                t("ssh.clip_write.d"),
                Ctl::Choice(
                    "ssh.osc52_write",
                    opts(&[
                        ("allow", t("ui.allow")),
                        ("ask", t("ui.ask")),
                        ("deny", t("ui.deny")),
                    ]),
                ),
            ),
            r(
                Ssh,
                t("ssh.clip_read"),
                t("ssh.clip_read.d"),
                Ctl::Toggle("ssh.osc52_read"),
            ),
            r(
                Credentials,
                t("ui.use_system_keychain"),
                t("ui.store_key_passphrases_and_api"),
                Ctl::Toggle("credentials.use_keychain"),
            ),
            r(
                Credentials,
                t("ui.use_ssh_agent"),
                "",
                Ctl::Toggle("credentials.use_ssh_agent"),
            ),
            r(
                Credentials,
                t("ui.extra_private_keys"),
                t("ui.comma_separated_paths_tried_after"),
                Ctl::Text("credentials.extra_keys", "~/.ssh/work_ed25519"),
            ),
            r(
                Ai,
                t("ui.enable_built_in_ai"),
                t("ai.enable.d"),
                Ctl::Toggle("ai.enabled"),
            ),
            r(
                Ai,
                t("ui.redact_before_sending"),
                t("ui.strip_passwords_tokens_private_keys"),
                Ctl::Toggle("ai.redact"),
            ),
            r(
                Ai,
                t("ui.context_scope"),
                t("ai.context.d"),
                Ctl::Choice(
                    "ai.context",
                    opts(&[
                        ("none", t("ai.ctx_none")),
                        ("command", t("ui.last_command")),
                        ("selection", t("ui.selection_only")),
                        ("screen", t("ui.current_screen")),
                    ]),
                ),
            ),
            r(
                Ai,
                t("ai.context_lines"),
                t("ai.context_lines.d"),
                Ctl::Text("ai.context_lines", "40"),
            ),
            r(
                Ai,
                t("ui.allow_sending_command_output"),
                t("ui.when_off_only_the_command"),
                Ctl::Toggle("ai.send_output"),
            ),
            r(
                Terminal,
                t("ui.keyword_highlight"),
                t("ui.keyword_highlight_desc"),
                Ctl::Toggle("terminal.keyword_highlight"),
            ),
            r(
                Ai,
                t("ui.ai_no_output_hosts"),
                t("ui.ai_no_output_hosts_desc"),
                Ctl::Text("ai.no_output_hosts", "prod-*, db-*"),
            ),
            r(
                Ai,
                t("ui.ai_feed_back"),
                t("ui.ai_feed_back_desc"),
                Ctl::Toggle("ai.feed_back_results"),
            ),
            r(
                Ai,
                t("ui.ai_first_send_ack"),
                t("ui.ai_first_send_ack_desc"),
                Ctl::Toggle("ai.first_send_ack"),
            ),
            r(
                Ai,
                t("ai.nl_prefix"),
                t("ai.nl_prefix.d"),
                Ctl::Text("ai.nl_prefix", "#"),
            ),
            r(
                Agents,
                t("ui.detect_claude_code"),
                "",
                Ctl::Toggle("agents.detect_claude"),
            ),
            r(
                Agents,
                t("ui.detect_codex"),
                "",
                Ctl::Toggle("agents.detect_codex"),
            ),
            r(
                Agents,
                t("ui.detect_grok"),
                "",
                Ctl::Toggle("agents.detect_grok"),
            ),
            r(
                Agents,
                t("ag.project_mark"),
                t("ag.project_mark_desc"),
                Ctl::Choice(
                    "agents.project_mark",
                    vec![
                        ("dot".into(), t("ag.project_mark_dot").into()),
                        ("letter".into(), t("ag.project_mark_letter").into()),
                        ("folder".into(), t("ag.project_mark_folder").into()),
                    ],
                ),
            ),
            r(
                Agents,
                t("ui.notify_on_state_change"),
                t("ui.desktop_notification_when_an_agent"),
                Ctl::Toggle("agents.notify_state"),
            ),
            r(
                Agents,
                t("ag.manifest_update"),
                t("ag.manifest_update_desc"),
                Ctl::Toggle("agents.manifest_update"),
            ),
            r(
                Agents,
                t("ui.approval_timeout_s"),
                t("ui.how_long_to_wait_after"),
                Ctl::Slider("agents.approval_timeout_secs", SliderKind::ApprovalTimeout),
            ),
            r(
                Agents,
                t("ui.on_timeout"),
                "",
                Ctl::Choice(
                    "agents.on_timeout",
                    opts(&[("deny", t("ui.deny")), ("ask", t("ui.keep_waiting"))]),
                ),
            ),
            r(
                Agents,
                t("ui.write_to_pty"),
                t("ui.write_to_pty_desc"),
                Ctl::Choice(
                    "agents.write_to_pty",
                    opts(&[
                        ("ask", "ask"),
                        ("ask_first", "ask_first"),
                        ("allow", "allow"),
                        ("deny", "deny"),
                    ]),
                ),
            ),
            r(
                Permissions,
                t("ui.default_mode"),
                t("ui.also_switchable_from_the_status"),
                Ctl::Choice(
                    "permissions.mode",
                    opts(&[
                        ("ask", t("ui.ask_2")),
                        ("plan", t("ui.plan_read_only")),
                        ("auto", t("ui.auto")),
                    ]),
                ),
            ),
            r(
                Permissions,
                t("ui.max_auto_risk_in_auto"),
                t("ui.actions_at_or_below_this"),
                Ctl::Choice(
                    "permissions.max_auto_risk",
                    opts(&[("R0", "R0"), ("R1", "R1"), ("R2", "R2")]),
                ),
            ),
            r(
                Permissions,
                t("ui.confirm_writes_on_production_hosts"),
                t("ui.always_ask_for_r1_actions"),
                Ctl::Toggle("permissions.prod_confirm"),
            ),
            r(
                Permissions,
                t("ui.double_confirm_dangerous_commands"),
                t("ui.r4_actions_need_confirmation_even"),
                Ctl::Toggle("permissions.dangerous_confirm"),
            ),
            r(
                Audit,
                t("ui.log_directory"),
                "",
                Ctl::Text("audit.dir", "~/.local/share/shellax/audit"),
            ),
            r(
                Audit,
                t("ui.retention_days"),
                "",
                Ctl::Text("audit.retention_days", "90"),
            ),
            r(
                Audit,
                t("ui.log_manually_typed_commands"),
                t("ui.by_default_only_connections_permissions"),
                Ctl::Toggle("audit.log_commands"),
            ),
            r(
                Session,
                t("ui.persistent_sessions"),
                t("ui.resume_via_remote_tmux_after"),
                Ctl::Choice(
                    "session.persistent",
                    opts(&[("off", t("ui.off")), ("tmux", "tmux")]),
                ),
            ),
            r(
                Session,
                t("sftp.follow_cwd"),
                t("sftp.follow_cwd.d"),
                Ctl::Toggle("session.sftp_follow_cwd"),
            ),
            r(
                Session,
                t("ui.local_daemon"),
                t("ui.local_daemon.d"),
                Ctl::Toggle("session.local_daemon"),
            ),
            r(
                Session,
                t("ui.restore_layout_on_startup"),
                "",
                Ctl::Toggle("session.restore_layout"),
            ),
            r(
                Session,
                t("ui.prompt_resume_agent"),
                t("ui.prompt_resume_agent.d"),
                Ctl::Toggle("session.prompt_resume_agent"),
            ),
            r(
                Session,
                t("sb.confirm_new_tab_setting"),
                t("sb.confirm_new_tab_desc"),
                Ctl::Toggle("session.confirm_new_tab"),
            ),
            r(
                Session,
                t("ui.confirm_before_closing"),
                t("ui.confirm_closing_a_tab_while"),
                Ctl::Toggle("session.confirm_close"),
            ),
            r(
                Session,
                t("ui.auto_reconnect"),
                "",
                Ctl::Toggle("session.auto_reconnect"),
            ),
            r(
                Notify,
                t("ui.desktop_notifications"),
                "",
                Ctl::Toggle("notify.desktop"),
            ),
            r(
                Notify,
                t("ui.notify_when_an_agent_waits"),
                "",
                Ctl::Toggle("notify.agent_blocked"),
            ),
            r(
                Notify,
                t("ui.long_command_notification_s"),
                t("ui.when_a_command_runs_longer"),
                Ctl::Text("notify.long_command_secs", "10"),
            ),
            r(Notify, t("ui.sound"), "", Ctl::Toggle("notify.sound")),
        ]
    }

    fn set(&mut self, path: &str, v: toml::Value, cx: &mut Context<Self>) {
        let p = path.to_string();
        let mut err = None;
        let save_err = config::update(|s| {
            if let Err(e) = s.set(&p, v) {
                err = Some(tf("settings.invalid_value", &[("e", &e)]));
            }
        });
        match err.or(save_err) {
            Some(e) => {
                self.errors.insert(p.clone(), e);
            }
            None => {
                self.errors.remove(&p);
                validate(&p, &mut self.errors);
            }
        }
        if p == "general.language" {
            self.inputs.clear();
        }
        if p == "terminal.shell" {
            self.prompt_detection =
                ssh_term_proto::prompt::detect_default_shell(&config::get().terminal.shell);
        }
        if p == "terminal.prompt_style" {
            let _ = config::update(|s| s.terminal.prompt_recommend_dismissed = true);
        }
        cx.emit(SettingsEvent::Changed(p));
        cx.notify();
    }

    fn input(
        &mut self,
        key: &str,
        placeholder: &str,
        initial: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Entity<InputState> {
        if let Some(e) = self.inputs.get(key) {
            return e.clone();
        }
        let ph = placeholder.to_string();
        let e = cx.new(|cx| {
            InputState::new(window, cx)
                .placeholder(ph)
                .default_value(initial)
        });
        let k = key.to_string();
        self._subs.push(
            cx.subscribe_in(&e, window, move |this, st, ev: &InputEvent, _w, cx| {
                if !matches!(ev, InputEvent::Change) {
                    return;
                }
                let v = st.read(cx).value().to_string();
                if let Some(rest) = k.strip_prefix("tagdef.") {
                    // tagdef.<name|color>.<id>
                    let (field, id) = rest
                        .split_once('.')
                        .map(|(a, b)| (a.to_string(), b.to_string()))
                        .unwrap_or_default();
                    let builtin = ssh_term_proto::hosttree::COLORS.contains(&id.as_str());
                    if field == "color" && ssh_term_proto::hosttree::parse_hex(&v).is_none() {
                        this.errors.insert(k.clone(), t("tag.bad_hex").into());
                        cx.notify();
                        return;
                    }
                    this.errors.remove(&k);
                    let err = config::update(|s| {
                        if builtin {
                            if v.trim().is_empty() {
                                s.tags.names.remove(&id);
                            } else {
                                s.tags.names.insert(id.clone(), v.trim().to_string());
                            }
                        } else if let Some(d) = s.tags.custom.iter_mut().find(|d| d.id == id) {
                            if field == "color" {
                                d.color =
                                    format!("#{}", v.trim().trim_start_matches('#').to_lowercase());
                            } else {
                                d.name = v.trim().to_string();
                            }
                        }
                    });
                    if let Some(e) = err {
                        this.errors.insert(k.clone(), e);
                    }
                    cx.emit(SettingsEvent::Changed("tags".into()));
                    cx.notify();
                } else if let Some(id) = k.strip_prefix("keys.") {
                    let id = id.to_string();
                    if !v.trim().is_empty() && !actions::valid_binding(&v) {
                        this.errors
                            .insert(k.clone(), t("ui.must_include_ctrl_alt_cmd").into());
                        cx.notify();
                        return;
                    }
                    this.errors.remove(&k);
                    let err = config::update(|s| {
                        if v.trim().is_empty() {
                            s.keys.remove(&id);
                        } else {
                            s.keys.insert(id.clone(), actions::normalize(&v));
                        }
                    });
                    if let Some(e) = err {
                        this.errors.insert(k.clone(), e);
                    }
                    cx.emit(SettingsEvent::Changed(k.clone()));
                    cx.notify();
                } else {
                    this.set(&k, toml::Value::String(v), cx);
                }
            }),
        );
        self.inputs.insert(key.to_string(), e.clone());
        e
    }

    fn slider_state(
        &mut self,
        key: &str,
        kind: SliderKind,
        initial: f32,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Entity<SliderState> {
        if let Some(e) = self.sliders.get(key) {
            return e.clone();
        }
        let (min, max, step, log) = kind.bounds();
        let clamped = initial.clamp(min, max);
        let e = cx.new(|_| {
            let mut st = SliderState::new().min(min).max(max).step(step);
            if log {
                st = st.scale(SliderScale::Logarithmic);
            }
            st.default_value(clamped)
        });
        let k = key.to_string();
        self._subs.push(cx.subscribe_in(
            &e,
            window,
            move |this, st, ev: &SliderEvent, w, cx| match ev {
                SliderEvent::Change(val) => {
                    let v = kind.normalize(val.end());
                    this.apply_slider_value(&k, kind, v, false, cx);
                }
                SliderEvent::Release(val) => {
                    let v = kind.normalize(val.end());
                    st.update(cx, |s, cx| s.set_value(v, w, cx));
                    this.apply_slider_value(&k, kind, v, true, cx);
                }
            },
        ));
        self.sliders.insert(key.to_string(), e.clone());
        e
    }

    fn apply_slider_value(
        &mut self,
        key: &str,
        kind: SliderKind,
        v: f32,
        persist_now: bool,
        cx: &mut Context<Self>,
    ) {
        let seq = {
            let entry = self.slider_save_seq.entry(key.to_string()).or_default();
            *entry = entry.wrapping_add(1);
            *entry
        };
        if persist_now {
            self.pending_sliders.remove(key);
            self.persist_slider_value(key, kind, v, cx);
            return;
        }
        self.pending_sliders.insert(key.to_string(), (kind, v));
        if kind == SliderKind::AiTemperature {
            if let Some(pid) = key
                .strip_prefix("aip.")
                .and_then(|rest| rest.strip_suffix(".temperature"))
            {
                config::preview(|s| {
                    if let Some(p) = s.ai.providers.iter_mut().find(|p| p.id == pid) {
                        p.temperature = v;
                    }
                });
            }
        } else {
            config::preview(|s| {
                let _ = s.set(key, kind.to_toml(v));
            });
        }
        cx.emit(SettingsEvent::Preview(key.to_string()));
        cx.notify();
        let key_owned = key.to_string();
        cx.spawn(async move |this, cx| {
            cx.background_executor()
                .timer(std::time::Duration::from_millis(180))
                .await;
            let _ = this.update(cx, |this, cx| {
                if this.slider_save_seq.get(&key_owned).copied() == Some(seq) {
                    this.persist_slider_value(&key_owned, kind, v, cx);
                }
            });
        })
        .detach();
    }

    pub fn flush_pending_sliders(&mut self, cx: &mut Context<Self>) {
        let pending: Vec<(String, SliderKind, f32)> = self
            .pending_sliders
            .drain()
            .map(|(k, (kind, v))| (k, kind, v))
            .collect();
        for (k, kind, v) in pending {
            let entry = self.slider_save_seq.entry(k.clone()).or_default();
            *entry = entry.wrapping_add(1);
            self.persist_slider_value(&k, kind, v, cx);
        }
    }

    fn persist_slider_value(
        &mut self,
        key: &str,
        kind: SliderKind,
        v: f32,
        cx: &mut Context<Self>,
    ) {
        self.pending_sliders.remove(key);
        if kind == SliderKind::AiTemperature {
            if let Some(pid) = key
                .strip_prefix("aip.")
                .and_then(|rest| rest.strip_suffix(".temperature"))
            {
                self.update_provider(pid, |p| p.temperature = v, cx);
            }
        } else {
            self.set(key, kind.to_toml(v), cx);
        }
    }

    fn slider_control(
        &mut self,
        key: &str,
        kind: SliderKind,
        initial: f32,
        total_w: f32,
        badge_w: f32,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let th = cur();
        let st = self.slider_state(key, kind, initial, window, cx);
        let cur_val = kind.normalize(st.read(cx).value().end());
        div()
            .w(px(total_w))
            .flex_shrink_0()
            .flex()
            .items_center()
            .gap(px(10.))
            .child(div().flex_1().min_w_0().child(Slider::new(&st)))
            .child(
                div()
                    .w(px(badge_w))
                    .flex_shrink_0()
                    .px(px(6.))
                    .py(px(3.))
                    .rounded(px(ui::R_MD))
                    .bg(crate::theme::sub_bg())
                    .border_1()
                    .border_color(crate::theme::divider())
                    .text_align(gpui::TextAlign::Right)
                    .font_family(ui::mono_family())
                    .text_size(px(ui::fs_small()))
                    .font_weight(FontWeight::MEDIUM)
                    .text_color(c(th.text))
                    .child(kind.format(cur_val)),
            )
            .into_any_element()
    }

    fn control(&mut self, ctl: &Ctl, window: &mut Window, cx: &mut Context<Self>) -> AnyElement {
        let s = config::get();
        let th = cur();
        match ctl {
            Ctl::Toggle(path) => {
                let p = *path;
                let checked = if p == "appearance.opacity" {
                    s.appearance.opacity < 0.999
                } else {
                    s.get_bool(p)
                };
                Switch::new(SharedString::from(format!("sw-{p}")))
                    .checked(checked)
                    .on_click(cx.listener(move |this, checked: &bool, _w, cx| {
                        let val = if p == "appearance.opacity" {
                            toml::Value::Float(if *checked { 0.90 } else { 1.0 })
                        } else {
                            toml::Value::Boolean(*checked)
                        };
                        this.set(p, val, cx)
                    }))
                    .into_any_element()
            }
            Ctl::Choice(path, options) => {
                let p = *path;
                let me = cx.entity().downgrade();
                let on = move |v: String, _w: &mut Window, cx: &mut gpui::App| {
                    let _ = me.update(cx, |this, cx| this.set(p, toml::Value::String(v), cx));
                };
                if Self::uses_choice_grid(p, options) {
                    let sw = self.theme_swatch.clone();
                    ui::choice_grid(p, options, &s.get_str(p), move |v| sw.get(v).copied(), on)
                        .into_any_element()
                } else {
                    ui::segmented(p, options, &s.get_str(p), on).into_any_element()
                }
            }
            Ctl::Text(path, ph) => {
                let e = self.input(path, ph, s.get_str(path), window, cx);
                // width follows content: lists 320, other text 260
                let w = match *path {
                    "font.fallbacks" => 320.,
                    _ => 260.,
                };
                div()
                    .w(px(w))
                    .flex_shrink_0()
                    .child(ui::text_field(&e, false))
                    .into_any_element()
            }
            Ctl::Slider(path, kind) => {
                let initial = kind.read_config(&s);
                self.slider_control(path, *kind, initial, 260., 72., window, cx)
            }
            Ctl::Font(path) => self.font_picker(path, window, cx).into_any_element(),
            Ctl::Info(text) => div()
                .max_w(px(360.))
                .min_w_0()
                .whitespace_normal()
                .text_size(px(ui::fs_small()))
                .text_color(c(th.subtext))
                .text_align(gpui::TextAlign::Right)
                .child(text.clone())
                .into_any_element(),
        }
    }

    fn font_picker(
        &mut self,
        path: &'static str,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) -> gpui::Div {
        let th = cur();
        let s = config::get();
        let current = s.get_str(path);
        let current_display = if current.trim().is_empty() {
            "Cascadia Mono".to_string()
        } else {
            current.clone()
        };
        let open = self.font_dropdown;
        let installed = cx.text_system().all_font_names();
        let query = self.font_search.read(cx).value().trim().to_lowercase();
        let show_all = self.font_show_all;

        let is_mono = |name: &str| -> bool {
            let l = name.to_lowercase();
            l.contains("mono")
                || l.contains("nerd font")
                || l.contains("code")
                || l.contains("consolas")
                || l.contains("courier")
                || l.contains("fixed")
                || l.contains("terminal")
                || l.contains("hack")
                || l.contains("fira")
                || l.contains("jetbrains")
                || l.contains("cascadia")
                || l.contains("inconsolata")
                || l.contains("menlo")
                || l.contains("source code")
                || l.ends_with(" nf")
                || l.ends_with(" nfm")
                || l.ends_with(" nfp")
        };

        let mut filtered: Vec<String> = installed
            .into_iter()
            .filter(|f| show_all || is_mono(f))
            .filter(|f| query.is_empty() || f.to_lowercase().contains(&query))
            .collect();
        filtered.sort_by(|a, b| {
            let a_mono = is_mono(a);
            let b_mono = is_mono(b);
            if a_mono != b_mono {
                b_mono.cmp(&a_mono)
            } else {
                a.cmp(b)
            }
        });
        filtered.dedup();

        let record = self.font_anchor.clone();
        let mut trigger = div().relative().w(px(260.));
        let button = div()
            .id("font-select-btn")
            .w_full()
            .h(px(ui::H_DEFAULT))
            .px_3()
            .rounded(px(ui::R_MD))
            .bg(crate::theme::input_bg())
            .border_1()
            .border_color(if open {
                c(th.accent)
            } else {
                crate::theme::input_border()
            })
            .flex()
            .items_center()
            .justify_between()
            .cursor_pointer()
            .hover(|d| d.bg(crate::theme::hover_bg()))
            .on_click(cx.listener(move |this, _, window, cx| {
                this.font_dropdown = !this.font_dropdown;
                if this.font_dropdown {
                    this.font_search.update(cx, |s, cx| {
                        s.set_value("", window, cx);
                        s.focus(window, cx);
                    });
                }
                cx.notify();
            }))
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap_2()
                    .min_w_0()
                    .child(icon(IconName::SquareTerminal, ui::IC_SM, c(th.accent)))
                    .child(
                        div()
                            .text_size(px(ui::fs_body()))
                            .text_color(c(th.text))
                            .overflow_hidden()
                            .text_ellipsis()
                            .whitespace_nowrap()
                            .child(current_display),
                    ),
            )
            .child(icon(
                if open {
                    IconName::ChevronUp
                } else {
                    IconName::ChevronDown
                },
                ui::IC_XS,
                c(th.overlay1),
            ));
        trigger = trigger.child(
            div()
                .w_full()
                .on_children_prepainted(move |bounds, _, _| {
                    if let Some(b) = bounds.first().copied() {
                        record.set(Some(b));
                    }
                })
                .child(button),
        );

        if open {
            let mut popover = ui::popover()
                .id("font-picker-popover")
                .occlude()
                .w(px(340.))
                .max_h(px(360.))
                .p(px(8.))
                .flex()
                .flex_col()
                .gap(px(6.))
                .on_mouse_down_out(cx.listener(|this, _, _, cx| {
                    this.font_dropdown = false;
                    cx.notify();
                }));

            // Search input
            popover = popover.child(
                div()
                    .w_full()
                    .child(ui::search_field(&self.font_search, false)),
            );

            // Filter bar: Monospace toggle
            let show_all_val = self.font_show_all;
            popover = popover.child(
                div()
                    .flex()
                    .items_center()
                    .justify_between()
                    .px_1()
                    .py(px(2.))
                    .child(
                        div()
                            .text_size(px(ui::fs_mono()))
                            .text_color(c(th.subtext))
                            .child(t("ui.monospace_only")),
                    )
                    .child(
                        Switch::new("font-mono-only")
                            .small()
                            .checked(!show_all_val)
                            .on_click(cx.listener(|this, on: &bool, _, cx| {
                                this.font_show_all = !*on;
                                cx.notify();
                            })),
                    ),
            );

            // Detected system terminal font suggestion if available
            if let Some(det) = &self.system_term_font {
                let det_fam = det.family.clone();
                let det_src = det.source.clone();
                let is_current = det.family.eq_ignore_ascii_case(&current);
                popover = popover.child(
                    div()
                        .id("font-detected-item")
                        .px_2()
                        .py(px(5.))
                        .rounded(px(ui::R_MD))
                        .bg(crate::theme::selected_bg())
                        .border_1()
                        .border_color(c(th.accent).opacity(0.35))
                        .flex()
                        .items_center()
                        .justify_between()
                        .cursor_pointer()
                        .hover(|d| d.bg(c(th.accent).opacity(0.2)))
                        .on_click(cx.listener(move |this, _, _, cx| {
                            this.set(path, toml::Value::String(det_fam.clone()), cx);
                            this.font_dropdown = false;
                            cx.notify();
                        }))
                        .child(
                            div()
                                .flex()
                                .flex_col()
                                .gap(px(1.))
                                .min_w_0()
                                .child(
                                    div()
                                        .flex()
                                        .items_center()
                                        .gap_1()
                                        .child(icon(IconName::Sparkles, ui::IC_XS, c(th.accent)))
                                        .child(
                                            div()
                                                .text_size(px(ui::fs_small()))
                                                .font_weight(FontWeight::SEMIBOLD)
                                                .text_color(c(th.accent))
                                                .child(format!(
                                                    "{} ({})",
                                                    t("ui.system_terminal_font"),
                                                    det_src
                                                )),
                                        ),
                                )
                                .child(
                                    div()
                                        .text_size(px(ui::fs_body()))
                                        .font_weight(FontWeight::MEDIUM)
                                        .text_color(c(th.text))
                                        .child(det.family.clone()),
                                ),
                        )
                        .child(if is_current {
                            icon(IconName::Check, ui::IC_SM, c(th.accent)).into_any_element()
                        } else {
                            ui::tag(t("ui.use_detected"), c(th.accent)).into_any_element()
                        }),
                );
            }

            // Font list
            let mut list = div()
                .id("font-list-scroll")
                .max_h(px(200.))
                .overflow_y_scroll()
                .flex()
                .flex_col()
                .gap(px(2.));
            if filtered.is_empty() {
                list = list.child(
                    div()
                        .p_3()
                        .text_center()
                        .text_size(px(ui::fs_small()))
                        .text_color(c(th.overlay1))
                        .child(t("ui.no_matching_fonts")),
                );
            } else {
                for (i, font_name) in filtered.into_iter().take(200).enumerate() {
                    let fam = font_name.clone();
                    let is_active = font_name.eq_ignore_ascii_case(&current);
                    let is_nerd = font_name.to_lowercase().contains("nerd font")
                        || font_name.ends_with(" NF")
                        || font_name.ends_with(" NFM");
                    list = list.child(
                        div()
                            .id(("font-opt", i))
                            .px_2()
                            .py(px(5.))
                            .rounded(px(ui::R_MD))
                            .flex()
                            .items_center()
                            .justify_between()
                            .cursor_pointer()
                            .when(is_active, |d| d.bg(crate::theme::selected_bg()))
                            .hover(|d| d.bg(crate::theme::hover_bg()))
                            .on_click(cx.listener(move |this, _, _, cx| {
                                this.set(path, toml::Value::String(fam.clone()), cx);
                                this.font_dropdown = false;
                                cx.notify();
                            }))
                            .child(
                                div()
                                    .flex()
                                    .items_center()
                                    .gap_2()
                                    .min_w_0()
                                    .child(
                                        div()
                                            .text_size(px(ui::fs_body()))
                                            .text_color(if is_active {
                                                c(th.accent)
                                            } else {
                                                c(th.text)
                                            })
                                            .overflow_hidden()
                                            .text_ellipsis()
                                            .whitespace_nowrap()
                                            .child(font_name),
                                    )
                                    .when(is_nerd, |d| d.child(ui::tag("NF", c(th.info)))),
                            )
                            .when(is_active, |d| {
                                d.child(icon(IconName::Check, ui::IC_XS, c(th.accent)))
                            }),
                    );
                }
            }
            popover = popover.child(list);

            // Option to use the typed custom name if query is not empty
            if !query.is_empty() {
                let custom_q = self.font_search.read(cx).value().trim().to_string();
                let custom_label = tf("ui.use_custom_font_name", &[("name", &custom_q)]);
                popover = popover.child(
                    div()
                        .id("font-custom-use")
                        .px_2()
                        .py(px(4.))
                        .rounded(px(ui::R_MD))
                        .border_t_1()
                        .border_color(crate::theme::divider())
                        .flex()
                        .items_center()
                        .gap_2()
                        .cursor_pointer()
                        .hover(|d| d.bg(crate::theme::hover_bg()))
                        .on_click(cx.listener(move |this, _, _, cx| {
                            this.set(path, toml::Value::String(custom_q.clone()), cx);
                            this.font_dropdown = false;
                            cx.notify();
                        }))
                        .child(icon(IconName::Plus, ui::IC_XS, c(th.subtext)))
                        .child(
                            div()
                                .text_size(px(ui::fs_small()))
                                .text_color(c(th.subtext))
                                .child(custom_label),
                        ),
                );
            }

            let pos = self
                .font_anchor
                .get()
                .map(|b| gpui::point(b.right(), b.bottom() + px(4.)))
                .unwrap_or_else(|| gpui::point(px(400.), px(180.)));
            trigger = trigger.child(
                gpui::deferred(
                    gpui::anchored()
                        .anchor(gpui::Anchor::TopRight)
                        .position(pos)
                        .snap_to_window_with_margin(px(ui::EDGE_MARGIN))
                        .child(popover),
                )
                .with_priority(3),
            );
        }

        trigger
    }

    fn uses_choice_grid(path: &str, options: &[(String, String)]) -> bool {
        options.len() > 4
            || matches!(
                path,
                "appearance.theme"
                    | "appearance.light_theme"
                    | "appearance.dark_theme"
                    | "appearance.scheme"
                    | "appearance.light_scheme"
                    | "appearance.dark_scheme"
            )
    }

    fn row_el(
        &mut self,
        row: &Row,
        idx: usize,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let th = cur();
        let is_grid = matches!(
            &row.ctl,
            Ctl::Choice(p, opts) if Self::uses_choice_grid(p, opts)
        );
        let ctl = self.control(&row.ctl, window, cx);
        let path = match &row.ctl {
            Ctl::Toggle(p)
            | Ctl::Choice(p, _)
            | Ctl::Text(p, _)
            | Ctl::Slider(p, _)
            | Ctl::Font(p) => Some(*p),
            _ => None,
        };
        let err = path.and_then(|p| self.errors.get(p).cloned());
        let mut left = div()
            .when(!is_grid, |d| d.flex_1())
            .min_w_0()
            .flex()
            .flex_col()
            .gap(px(2.))
            .child(
                div()
                    .text_size(px(ui::fs_body()))
                    .font_weight(FontWeight::MEDIUM)
                    .text_color(c(th.text))
                    .whitespace_normal()
                    .child(row.label),
            );
        if !row.desc.is_empty() {
            left = left.child(
                div()
                    .text_size(px(ui::fs_small()))
                    .text_color(c(th.subtext))
                    .whitespace_normal()
                    .child(row.desc),
            );
        }
        if let Some(e) = err {
            left = left.child(
                div()
                    .text_size(px(ui::fs_body()))
                    .text_color(c(th.error))
                    .whitespace_normal()
                    .child(e),
            );
        }
        if is_grid {
            return div()
                .id(("row", idx))
                .px(px(16.))
                .py(px(12.))
                .flex()
                .flex_col()
                .gap(px(10.))
                .child(left)
                .child(div().w_full().child(ctl))
                .into_any_element();
        }
        div()
            .id(("row", idx))
            .px(px(16.))
            .py(px(10.))
            .min_h(px(48.))
            .flex()
            .items_center()
            .justify_between()
            .gap(px(16.))
            .child(left)
            .child(
                div()
                    .flex_shrink_0()
                    .max_w(gpui::relative(0.58))
                    .flex()
                    .items_center()
                    .justify_end()
                    .child(ctl),
            )
            .into_any_element()
    }
    /// Grouped inset card (System Settings): rows separated by inset hairlines.
    fn group_card(rows: Vec<AnyElement>) -> gpui::Div {
        let mut card = div()
            .mt_2()
            .rounded(px(ui::R_LG))
            .bg(crate::theme::settings_group_bg())
            .border_1()
            .border_color(crate::theme::glass_edge().unwrap_or_else(crate::theme::divider))
            .flex()
            .flex_col()
            .overflow_hidden();
        let n = rows.len();
        for (i, r) in rows.into_iter().enumerate() {
            card = card.child(r);
            if i + 1 < n {
                card = card.child(div().mx(px(12.)).h(px(1.)).bg(crate::theme::divider()));
            }
        }
        card
    }

    // ---------------------------------------------------------------- custom sections
    fn section_title(t: &str) -> impl IntoElement {
        let th = cur();
        div()
            .pt_5()
            .pb_1()
            .px(px(12.))
            .text_size(px(ui::fs_small()))
            .font_weight(FontWeight::SEMIBOLD)
            .text_color(c(th.subtext))
            .child(t.to_string())
    }

    fn section_header_row(title: &str, right: impl IntoElement) -> gpui::Div {
        let th = cur();
        div()
            .pt_5()
            .pb_1()
            .px(px(4.))
            .flex()
            .items_center()
            .justify_between()
            .gap_3()
            .child(
                div()
                    .px(px(8.))
                    .text_size(px(ui::fs_small()))
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(c(th.subtext))
                    .child(title.to_string()),
            )
            .child(right)
    }

    /// Tag definitions (PRD 5.23): built-in color tags (rename / delete) and custom tags
    /// (name + "#rrggbb" color with preset swatches; add / delete). Deleting removes the tag from
    /// every host and group.
    fn tags_extra(&mut self, window: &mut Window, cx: &mut Context<Self>) -> AnyElement {
        let th = cur();
        let s = config::get();
        let mut out = div().flex().flex_col().gap(px(6.)).mt_2();
        for (id, name) in s.tags.all() {
            let builtin = ssh_term_proto::hosttree::COLORS.contains(&id.as_str());
            let used = s.hosts.iter().filter(|h| h.tags.contains(&id)).count()
                + s.groups.iter().filter(|g| g.tags.contains(&id)).count();
            let name_in = self.input(
                &format!("tagdef.name.{id}"),
                &name,
                if builtin {
                    s.tags.names.get(&id).cloned().unwrap_or_default()
                } else {
                    name.clone()
                },
                window,
                cx,
            );
            let mut row = div()
                .flex()
                .flex_wrap()
                .items_center()
                .gap_2()
                .px_3()
                .py(px(6.))
                .rounded(px(ui::R_MD))
                .bg(crate::theme::sub_bg())
                .child(
                    div()
                        .size(px(14.))
                        .flex_shrink_0()
                        .rounded_full()
                        .bg(c(s.tags.rgb(&id))),
                )
                .child(div().w(px(180.)).child(ui::text_field(&name_in, false)));
            if !builtin {
                let cur_hex = s
                    .tags
                    .custom
                    .iter()
                    .find(|d| d.id == id)
                    .map(|d| d.color.clone())
                    .unwrap_or_default();
                let hex_in = self.input(
                    &format!("tagdef.color.{id}"),
                    "#rrggbb",
                    cur_hex,
                    window,
                    cx,
                );
                row = row.child(div().w(px(96.)).child(ui::text_field(&hex_in, false)));
                // preset swatches: click to set the color
                for (k, rgb) in [
                    0xff3b30u32,
                    0xff9500,
                    0xffcc00,
                    0x34c759,
                    0x00c7be,
                    0x5ac8fa,
                    0x007aff,
                    0x5856d6,
                    0xaf52de,
                    0xff2d55,
                    0xa2845e,
                    0x8e8e93,
                ]
                .into_iter()
                .enumerate()
                {
                    let idc = id.clone();
                    row = row.child(
                        div()
                            .id(SharedString::from(format!("sw-{id}-{k}")))
                            .size(px(14.))
                            .flex_shrink_0()
                            .rounded_full()
                            .cursor_pointer()
                            .bg(c(rgb))
                            .hover(|d| d.opacity(0.75))
                            .on_click(cx.listener(move |this, _, _w, cx| {
                                let hex = format!("#{rgb:06x}");
                                this.notice = config::update(|s| {
                                    if let Some(d) = s.tags.custom.iter_mut().find(|d| d.id == idc)
                                    {
                                        d.color = hex.clone();
                                    }
                                });
                                this.inputs.remove(&format!("tagdef.color.{idc}"));
                                cx.emit(SettingsEvent::Changed("tags".into()));
                                cx.notify();
                            })),
                    );
                }
            }
            let idd = id.clone();
            row = row
                .child(div().flex_1())
                .child(
                    div()
                        .text_size(px(ui::fs_small()))
                        .text_color(c(th.overlay0))
                        .child(tf("tag.used_n", &[("n", &used)])),
                )
                .when(id != s.tags.production, |r| {
                    r.child(
                        ui::button(
                            SharedString::from(format!("tagdel-{id}")),
                            t("sb.delete"),
                            2,
                        )
                        .on_click(cx.listener(move |this, _, _w, cx| {
                            let idd = idd.clone();
                            this.notice = config::update(|s| {
                                for h in s.hosts.iter_mut() {
                                    h.tags.retain(|x| *x != idd);
                                }
                                for g in s.groups.iter_mut() {
                                    g.tags.retain(|x| *x != idd);
                                }
                                if ssh_term_proto::hosttree::COLORS.contains(&idd.as_str()) {
                                    if !s.tags.hidden.contains(&idd) {
                                        s.tags.hidden.push(idd.clone());
                                    }
                                } else {
                                    s.tags.custom.retain(|d| d.id != idd);
                                }
                            });
                            cx.emit(SettingsEvent::Changed("tags".into()));
                            cx.notify();
                        })),
                    )
                });
            out = out.child(row);
        }
        let hidden = !s.tags.hidden.is_empty();
        out.child(
            div()
                .flex()
                .gap_2()
                .mt_1()
                .child(ui::button("tag-add", t("tag.add"), 1).on_click(cx.listener(
                    |this, _, _w, cx| {
                        this.notice = config::update(|s| {
                            let n = (1..)
                                .find(|n| !s.tags.custom.iter().any(|d| d.id == format!("tag{n}")))
                                .unwrap_or(1);
                            s.tags.custom.push(config::TagDef {
                                id: format!("tag{n}"),
                                name: format!("{} {n}", t("tag.new_name")),
                                color: "#5ac8fa".into(),
                            });
                        });
                        cx.emit(SettingsEvent::Changed("tags".into()));
                        cx.notify();
                    },
                )))
                .when(hidden, |d| {
                    d.child(
                        ui::button("tag-restore", t("tag.restore_builtin"), 0).on_click(
                            cx.listener(|this, _, _w, cx| {
                                this.notice = config::update(|s| s.tags.hidden.clear());
                                cx.emit(SettingsEvent::Changed("tags".into()));
                                cx.notify();
                            }),
                        ),
                    )
                }),
        )
        .into_any_element()
    }

    fn permissions_extra(&mut self, window: &mut Window, cx: &mut Context<Self>) -> AnyElement {
        let th = cur();
        let s = config::get();
        let mut out = div().flex().flex_col();
        // mode cards
        let mut modes = div().flex().gap_2();
        for m in Mode::ALL {
            let active = s.permissions.mode == m;
            modes = modes.child(
                div()
                    .id(("mode-card", m as usize))
                    .flex_1()
                    .p_3()
                    .rounded(px(ui::R_SUB))
                    .cursor_pointer()
                    .border_1()
                    .border_color(if active {
                        c(th.accent)
                    } else {
                        crate::theme::divider()
                    })
                    .bg(if active {
                        crate::theme::selected_bg()
                    } else {
                        crate::theme::sub_bg()
                    })
                    .on_click(cx.listener(move |this, _, _w, cx| {
                        this.set(
                            "permissions.mode",
                            toml::Value::String(format!("{m:?}").to_lowercase()),
                            cx,
                        )
                    }))
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap_2()
                            .child(icon(
                                IconName::Shield,
                                ui::IC_SM,
                                if active { c(th.accent) } else { c(th.overlay1) },
                            ))
                            .child(
                                div()
                                    .text_size(px(ui::fs_body()))
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .text_color(c(th.text))
                                    .child(m.label()),
                            ),
                    )
                    .child(
                        div()
                            .pt_1()
                            .text_size(px(ui::fs_small()))
                            .text_color(c(th.overlay1))
                            .child(m.desc()),
                    ),
            );
        }
        out = out
            .child(Self::section_title(t("ui.permission_mode")))
            .child(modes);

        // rule table
        out = out.child(Self::section_title(t("ui.rules_evaluated_top_to_bottom")));
        let header = ui::table_header()
            .gap_2()
            .px_3()
            .child(div().w(px(24.)).child("#"))
            .child(div().w(px(130.)).child("ID"))
            .child(div().w(px(70.)).child(t("ui.principal")))
            .child(div().w(px(60.)).child(t("ui.action")))
            .child(div().flex_1().child(t("ui.command_glob")))
            .child(div().w(px(176.)).child(t("ui.effect")))
            .child(div().w(px(56.)));
        let mut table = div()
            .flex()
            .flex_col()
            .rounded(px(ui::R_SUB))
            .border_1()
            .border_color(crate::theme::divider())
            .overflow_hidden()
            .child(header);
        let tester_cmd = self.tester.read(cx).value().to_string();
        let hit = policy::evaluate(&s.permissions.rules, "ai", "exec", &tester_cmd).map(|(i, _)| i);
        for (i, rule) in s.permissions.rules.iter().enumerate() {
            let me = cx.entity().downgrade();
            let eff_opts = opts(&[
                ("allow", t("ui.allow")),
                ("ask", t("ui.ask")),
                ("deny", t("ui.deny")),
            ]);
            let cur_eff = format!("{:?}", rule.effect).to_lowercase();
            let seg_id: &'static str = Box::leak(format!("rule-eff-{i}").into_boxed_str());
            let eff_col = match rule.effect {
                Effect::Allow => c(th.success),
                Effect::Ask => c(th.warning),
                Effect::Deny => c(th.error),
            };
            table = table.child(
                div()
                    .flex()
                    .items_center()
                    .gap_2()
                    .px_3()
                    .py(px(6.))
                    .border_t_1()
                    .border_color(crate::theme::divider())
                    .text_size(px(ui::fs_body()))
                    .text_color(c(th.text))
                    .when(hit == Some(i), |d| d.bg(c(th.accent).opacity(0.08)))
                    .child(
                        div()
                            .w(px(24.))
                            .flex()
                            .items_center()
                            .child(div().size(px(6.)).rounded_full().bg(eff_col))
                            .child(
                                div()
                                    .pl_1()
                                    .text_color(c(th.overlay1))
                                    .child(format!("{}", i + 1)),
                            ),
                    )
                    .child(div().w(px(130.)).overflow_hidden().child(rule.id.clone()))
                    .child(
                        div()
                            .w(px(70.))
                            .text_color(c(th.subtext))
                            .child(rule.principal.clone()),
                    )
                    .child(
                        div()
                            .w(px(60.))
                            .text_color(c(th.subtext))
                            .child(rule.action.clone()),
                    )
                    .child(
                        div()
                            .flex_1()
                            .flex()
                            .flex_col()
                            .min_w_0()
                            .child(
                                div()
                                    .font_family(SharedString::from(s.font.family.clone()))
                                    .text_size(px(ui::fs_mono()))
                                    .child(rule.command.clone()),
                            )
                            .when(!rule.reason.is_empty(), |d| {
                                d.child(
                                    div()
                                        .text_size(px(ui::fs_small()))
                                        .text_color(c(th.overlay0))
                                        .child(rule.reason.clone()),
                                )
                            }),
                    )
                    .child(div().flex_shrink_0().child(ui::segmented(
                        seg_id,
                        &eff_opts,
                        &cur_eff,
                        move |v, _w, cx| {
                            let _ = me.update(cx, |this, cx| {
                                let e = match v.as_str() {
                                    "allow" => Effect::Allow,
                                    "deny" => Effect::Deny,
                                    _ => Effect::Ask,
                                };
                                let err = config::update(|s| s.permissions.rules[i].effect = e);
                                this.notice = err;
                                cx.emit(SettingsEvent::Changed("permissions.rules".into()));
                                cx.notify();
                            });
                        },
                    )))
                    .child(
                        div()
                            .w(px(56.))
                            .flex()
                            .gap_1()
                            .child(
                                div()
                                    .id(("rule-up", i))
                                    .size(px(22.))
                                    .rounded(px(ui::R_MD))
                                    .flex()
                                    .items_center()
                                    .justify_center()
                                    .cursor_pointer()
                                    .text_color(c(th.overlay1))
                                    .hover(|d| d.bg(crate::theme::hover_bg()))
                                    .on_click(cx.listener(move |this, _, _w, cx| {
                                        if i > 0 {
                                            this.notice = config::update(|s| {
                                                s.permissions.rules.swap(i, i - 1)
                                            });
                                            cx.emit(SettingsEvent::Changed(
                                                "permissions.rules".into(),
                                            ));
                                            cx.notify();
                                        }
                                    }))
                                    .child("↑"),
                            )
                            .child(
                                div()
                                    .id(("rule-del", i))
                                    .size(px(22.))
                                    .rounded(px(ui::R_MD))
                                    .flex()
                                    .items_center()
                                    .justify_center()
                                    .cursor_pointer()
                                    .hover(|d| d.bg(c(cur().error).opacity(0.15)))
                                    .on_click(cx.listener(move |this, _, _w, cx| {
                                        this.notice = config::update(|s| {
                                            s.permissions.rules.remove(i);
                                        });
                                        cx.emit(SettingsEvent::Changed("permissions.rules".into()));
                                        cx.notify();
                                    }))
                                    .child(icon(IconName::Trash, ui::IC_SM, c(th.error))),
                            ),
                    ),
            );
        }
        // add-rule row
        let me = cx.entity().downgrade();
        let new_eff = format!("{:?}", self.new_effect).to_lowercase();
        table = table.child(
            div()
                .flex()
                .items_center()
                .gap_2()
                .px_3()
                .py(px(8.))
                .border_t_1()
                .border_color(crate::theme::divider())
                .bg(crate::theme::sub_bg())
                .child(
                    div()
                        .w(px(24.))
                        .child(icon(IconName::Plus, ui::IC_SM, c(th.overlay1))),
                )
                .child(
                    div()
                        .w(px(130.))
                        .child(ui::text_field(&self.new_rule[0], false)),
                )
                .child(
                    div()
                        .w(px(70.))
                        .child(ui::text_field(&self.new_rule[1], false)),
                )
                .child(
                    div()
                        .w(px(60.))
                        .text_size(px(ui::fs_small()))
                        .text_color(c(th.subtext))
                        .child("exec"),
                )
                .child(
                    div()
                        .flex_1()
                        .child(ui::text_field(&self.new_rule[2], false)),
                )
                .child(div().flex_shrink_0().child(ui::segmented(
                    "new-eff",
                    &opts(&[
                        ("allow", t("ui.allow")),
                        ("ask", t("ui.ask")),
                        ("deny", t("ui.deny")),
                    ]),
                    &new_eff,
                    move |v, _w, cx| {
                        let _ = me.update(cx, |this, cx| {
                            this.new_effect = match v.as_str() {
                                "allow" => Effect::Allow,
                                "deny" => Effect::Deny,
                                _ => Effect::Ask,
                            };
                            cx.notify();
                        });
                    },
                )))
                .child(
                    div()
                        .w(px(56.))
                        .child(ui::button("rule-add", t("ui.add"), 1).on_click(
                            cx.listener(|this, _, window, cx| this.add_rule(window, cx)),
                        )),
                ),
        );
        out = out.child(table);
        out = out.child(
            div()
                .pt_2()
                .flex()
                .items_center()
                .gap_2()
                .child(
                    div()
                        .w(px(300.))
                        .child(ui::text_field(&self.new_rule[3], false)),
                )
                .child(
                    div()
                        .text_size(px(ui::fs_small()))
                        .text_color(c(th.overlay0))
                        .child(t("ui.glob_matches_anything_one_character")),
                ),
        );
        if let Some(n) = &self.notice {
            out = out.child(
                div()
                    .pt_1()
                    .text_size(px(ui::fs_body()))
                    .text_color(c(th.error))
                    .child(n.clone()),
            );
        }

        // tester
        let max_auto: Risk = s.permissions.max_auto_risk.parse().unwrap_or(Risk::R1);
        let (eff, why) = policy::decide(
            s.permissions.mode,
            max_auto,
            &s.permissions.rules,
            "ai",
            "exec",
            &tester_cmd,
            s.permissions.dangerous_confirm,
        );
        let eff_col = match eff {
            Effect::Allow => c(th.success),
            Effect::Ask => c(th.warning),
            Effect::Deny => c(th.error),
        };
        out = out.child(Self::section_title(t("ui.rule_tester"))).child(
            div()
                .p_3()
                .rounded(px(ui::R_SUB))
                .bg(crate::theme::settings_group_bg())
                .border_1()
                .border_color(crate::theme::divider())
                .flex()
                .flex_col()
                .gap_2()
                .child(
                    div()
                        .flex()
                        .items_center()
                        .gap_3()
                        .child(div().flex_1().child(ui::text_field(&self.tester, false)))
                        .child(
                            div()
                                .flex()
                                .items_center()
                                .gap_2()
                                .child(ui::tag(policy::classify(&tester_cmd).label(), c(th.info)))
                                .child(ui::tag(eff.label(), eff_col)),
                        ),
                )
                .child(
                    div()
                        .text_size(px(ui::fs_small()))
                        .text_color(c(th.subtext))
                        .child(tf(
                            "settings.tester_result",
                            &[
                                ("mode", &s.permissions.mode.label()),
                                ("effect", &eff.label()),
                                ("why", &why),
                            ],
                        )),
                ),
        );

        // risk levels
        out = out.child(Self::section_title(t("ui.risk_levels")));
        let mut risks = div()
            .flex()
            .flex_col()
            .rounded(px(ui::R_SUB))
            .border_1()
            .border_color(crate::theme::divider());
        for (i, r) in [Risk::R0, Risk::R1, Risk::R2, Risk::R3, Risk::R4, Risk::Hard]
            .into_iter()
            .enumerate()
        {
            let col = match r {
                Risk::R0 => c(th.success),
                Risk::R1 => c(th.info),
                Risk::R2 => c(th.accent),
                Risk::R3 => c(th.warning),
                _ => c(th.error),
            };
            risks = risks.child(
                div()
                    .flex()
                    .items_center()
                    .gap_3()
                    .px_3()
                    .py(px(7.))
                    .when(i > 0, |d| {
                        d.border_t_1().border_color(crate::theme::divider())
                    })
                    .child(div().w(px(44.)).flex().child(ui::tag(r.label(), col)))
                    .child(
                        div()
                            .text_size(px(ui::fs_body()))
                            .text_color(c(th.text))
                            .child(r.desc()),
                    ),
            );
        }
        out = out.child(risks);
        let _ = window;
        out.into_any_element()
    }

    fn add_rule(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let vals: Vec<String> = self
            .new_rule
            .iter()
            .map(|e| e.read(cx).value().trim().to_string())
            .collect();
        if vals[2].is_empty() {
            self.notice = Some(t("ui.please_enter_a_command_glob").into());
            cx.notify();
            return;
        }
        let id = if vals[0].is_empty() {
            format!("rule-{}", config::get().permissions.rules.len() + 1)
        } else {
            vals[0].clone()
        };
        let rule = Rule {
            id,
            principal: if vals[1].is_empty() {
                "*".into()
            } else {
                vals[1].clone()
            },
            action: "exec".into(),
            command: vals[2].clone(),
            effect: self.new_effect,
            reason: vals[3].clone(),
        };
        self.notice = config::update(|s| s.permissions.rules.push(rule));
        for (i, e) in self.new_rule.iter().enumerate() {
            if i != 1 {
                e.update(cx, |s, cx| s.set_value("", window, cx));
            }
        }
        cx.emit(SettingsEvent::Changed("permissions.rules".into()));
        cx.notify();
    }

    /// 成功确认。两秒后收起；失败或新提示会换掉序号。
    fn flash_notice(&mut self, msg: String, cx: &mut Context<Self>) {
        self.notice_seq = self.notice_seq.wrapping_add(1);
        let seq = self.notice_seq;
        self.notice = Some(msg.clone());
        ui::flash_after(
            cx,
            seq,
            |v| v.notice_seq,
            move |v| {
                if v.notice.as_deref() == Some(msg.as_str()) {
                    v.notice = None;
                }
            },
        );
        cx.notify();
    }

    fn credentials_extra(&mut self, cx: &mut Context<Self>) -> AnyElement {
        use ssh_term_proto::credentials::CredentialKind;

        if !self.cred_loaded {
            self.refresh_cred_templates(cx);
        }
        if !self.scanned_keys_loaded {
            self.refresh_scanned_keys(cx);
        }
        let th = cur();

        // ---- Credential Templates Section ----
        let tpl_add_btn = ui::button_sm(
            "cred-tpl-add-toggle",
            if self.cred_adding {
                t("ui.cancel")
            } else {
                t("cred.new_btn")
            },
            if self.cred_adding { 0 } else { 1 },
        )
        .on_click(cx.listener(|this, _, window, cx| {
            if this.cred_adding {
                this.cred_adding = false;
                this.cred_editing_id = None;
            } else {
                this.cred_adding = true;
                this.cred_editing_id = None;
                this.cred_kind = CredentialKind::Password;
                this.cred_name.update(cx, |i, cx| i.set_value("", window, cx));
                this.cred_user.update(cx, |i, cx| i.set_value("", window, cx));
                this.cred_domain
                    .update(cx, |i, cx| i.set_value("", window, cx));
                this.cred_key_path
                    .update(cx, |i, cx| i.set_value("", window, cx));
                this.cred_secret
                    .update(cx, |i, cx| i.set_value("", window, cx));
                this.cred_note.update(cx, |i, cx| i.set_value("", window, cx));
            }
            cx.notify();
        }));

        let tpl_form = self.cred_adding.then(|| {
            let kind_opts = [
                ("password".to_string(), t("ui.password").to_string()),
                ("private_key".to_string(), t("ui.private_key").to_string()),
            ];
            let me_k = cx.entity();
            let kind_seg = ui::segmented(
                "cred-kind-seg",
                &kind_opts,
                self.cred_kind.as_str(),
                move |v, _w, cx| {
                    let k = if v == "private_key" {
                        CredentialKind::PrivateKey
                    } else {
                        CredentialKind::Password
                    };
                    me_k.update(cx, |s, cx| {
                        s.cred_kind = k;
                        cx.notify();
                    });
                },
            );
            let field_row = |lbl: &'static str, inp: &Entity<InputState>, mask_toggle: bool| {
                let field = if mask_toggle {
                    ui::text_field(inp, false).mask_toggle()
                } else {
                    ui::text_field(inp, false)
                };
                div()
                    .flex()
                    .items_center()
                    .gap_3()
                    .child(
                        div()
                            .w(px(96.))
                            .flex_shrink_0()
                            .text_size(px(ui::fs_small()))
                            .text_color(c(th.subtext))
                            .child(lbl),
                    )
                    .child(div().flex_1().min_w_0().child(field))
            };
            let is_edit = self.cred_editing_id.is_some();
            div()
                .mb_2()
                .p_3()
                .rounded(px(ui::R_LG))
                .bg(crate::theme::settings_group_bg())
                .border_1()
                .border_color(crate::theme::divider())
                .flex()
                .flex_col()
                .gap(px(8.))
                .when(is_edit, |d| {
                    d.child(
                        div()
                            .text_size(px(ui::fs_small()))
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(c(th.accent))
                            .child(t("cred.editing_hint")),
                    )
                })
                .child(field_row(t("cred.field_name"), &self.cred_name, false))
                .child(
                    div()
                        .flex()
                        .items_center()
                        .gap_3()
                        .child(
                            div()
                                .w(px(96.))
                                .flex_shrink_0()
                                .text_size(px(ui::fs_small()))
                                .text_color(c(th.subtext))
                                .child(t("cred.field_kind")),
                        )
                        .child(kind_seg),
                )
                .child(field_row(t("host.username"), &self.cred_user, false))
                .child(field_row(t("cred.field_domain"), &self.cred_domain, false))
                .when(self.cred_kind == CredentialKind::PrivateKey, |d| {
                    d.child(field_row(
                        t("cred.field_key_path"),
                        &self.cred_key_path,
                        false,
                    ))
                })
                .child(field_row(
                    if self.cred_kind == CredentialKind::PrivateKey {
                        t("cred.field_passphrase")
                    } else {
                        t("cred.field_password")
                    },
                    &self.cred_secret,
                    true,
                ))
                .child(field_row(t("cred.field_note"), &self.cred_note, false))
                .child(
                    div()
                        .pt_1()
                        .flex()
                        .items_center()
                        .justify_between()
                        .gap_2()
                        .child(
                            div()
                                .text_size(px(ui::fs_caption()))
                                .text_color(c(th.overlay1))
                                .child(if is_edit {
                                    t("cred.edit_secret_keep_note")
                                } else {
                                    t("cred.secret_storage_note")
                                }),
                        )
                        .child(
                            ui::button_sm("cred-tpl-save", t("ui.save"), 1).on_click(cx.listener(
                                |this, _, window, cx| this.save_new_cred_template(window, cx),
                            )),
                        ),
                )
        });

        let mut tpl_list = div()
            .flex()
            .flex_col()
            .rounded(px(ui::R_SUB))
            .border_1()
            .border_color(crate::theme::divider());
        if self.cred_templates.is_empty() {
            tpl_list = tpl_list.child(
                div()
                    .p_3()
                    .text_size(px(ui::fs_small()))
                    .text_color(c(th.overlay1))
                    .child(t("cred.empty_list")),
            );
        } else {
            for (i, tpl) in self.cred_templates.iter().enumerate() {
                let kind_lbl = match tpl.kind {
                    CredentialKind::Password => t("ui.password"),
                    CredentialKind::PrivateKey => t("ui.private_key"),
                };
                let user_disp = tpl.effective_username();
                let mut meta_parts: Vec<String> = Vec::new();
                if !user_disp.is_empty() {
                    meta_parts.push(user_disp);
                }
                if let Some(kp) = &tpl.key_path {
                    meta_parts.push(kp.clone());
                }
                if !tpl.note.is_empty() {
                    meta_parts.push(tpl.note.clone());
                }
                let del_id = tpl.id.clone();
                let del_id2 = tpl.id.clone();
                let del_name = tpl.name.clone();
                let edit_tpl = tpl.clone();
                let confirming_del = self.cred_confirm_delete.as_deref() == Some(tpl.id.as_str());
                tpl_list = tpl_list.child(
                    div()
                        .flex()
                        .items_center()
                        .gap_3()
                        .px_3()
                        .py(px(8.))
                        .when(i > 0, |d| {
                            d.border_t_1().border_color(crate::theme::divider())
                        })
                        .child(icon(
                            if tpl.kind == CredentialKind::PrivateKey {
                                IconName::Key
                            } else {
                                IconName::KeyRound
                            },
                            ui::IC_SM,
                            c(th.accent),
                        ))
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .flex()
                                .flex_col()
                                .gap(px(2.))
                                .child(
                                    div()
                                        .flex()
                                        .items_center()
                                        .gap(px(6.))
                                        .child(
                                            div()
                                                .text_size(px(ui::fs_body()))
                                                .font_weight(FontWeight::MEDIUM)
                                                .text_color(c(th.text))
                                                .overflow_hidden()
                                                .text_ellipsis()
                                                .whitespace_nowrap()
                                                .child(tpl.name.clone()),
                                        )
                                        .child(ui::tag(kind_lbl, c(th.accent))),
                                )
                                .when(!meta_parts.is_empty(), |d| {
                                    d.child(
                                        div()
                                            .text_size(px(ui::fs_small()))
                                            .text_color(c(th.overlay1))
                                            .overflow_hidden()
                                            .text_ellipsis()
                                            .whitespace_nowrap()
                                            .child(meta_parts.join(" · ")),
                                    )
                                }),
                        )
                        .child(
                            div()
                                .flex()
                                .items_center()
                                .gap_1()
                                .when(!confirming_del, |d| {
                                    d.child(
                                        ui::button_sm(("cred-tpl-edit", i), t("ui.edit"), 0)
                                            .on_click(cx.listener(move |this, _, window, cx| {
                                                this.cred_editing_id = Some(edit_tpl.id.clone());
                                                this.cred_kind = edit_tpl.kind;
                                                let n = edit_tpl.name.clone();
                                                let u = edit_tpl.username.clone();
                                                let dom =
                                                    edit_tpl.domain.clone().unwrap_or_default();
                                                let kp =
                                                    edit_tpl.key_path.clone().unwrap_or_default();
                                                let nt = edit_tpl.note.clone();
                                                this.cred_name
                                                    .update(cx, |inp, cx| inp.set_value(n, window, cx));
                                                this.cred_user
                                                    .update(cx, |inp, cx| inp.set_value(u, window, cx));
                                                this.cred_domain.update(cx, |inp, cx| {
                                                    inp.set_value(dom, window, cx)
                                                });
                                                this.cred_key_path.update(cx, |inp, cx| {
                                                    inp.set_value(kp, window, cx)
                                                });
                                                this.cred_secret.update(cx, |inp, cx| {
                                                    inp.set_value("", window, cx)
                                                });
                                                this.cred_note.update(cx, |inp, cx| {
                                                    inp.set_value(nt, window, cx)
                                                });
                                                this.cred_adding = true;
                                                this.cred_confirm_delete = None;
                                                cx.notify();
                                            })),
                                    )
                                    .child(
                                        ui::button_sm(("cred-tpl-del", i), t("ui.delete"), 2)
                                            .on_click(cx.listener(move |this, _, _, cx| {
                                                this.cred_confirm_delete = Some(del_id2.clone());
                                                cx.notify();
                                            })),
                                    )
                                })
                                .when(confirming_del, |d| {
                                    d.child(
                                        ui::button_sm(
                                            ("cred-tpl-del-cancel", i),
                                            t("ui.cancel"),
                                            3,
                                        )
                                        .on_click(cx.listener(|this, _, _, cx| {
                                            this.cred_confirm_delete = None;
                                            cx.notify();
                                        })),
                                    )
                                    .child(
                                        ui::button_sm(
                                            ("cred-tpl-del-ok", i),
                                            t("ui.confirm_delete"),
                                            2,
                                        )
                                        .on_click(cx.listener(move |this, _, _, cx| {
                                            this.cred_confirm_delete = None;
                                            if this.cred_editing_id.as_deref()
                                                == Some(del_id.as_str())
                                            {
                                                this.cred_editing_id = None;
                                                this.cred_adding = false;
                                            }
                                            this.delete_cred_template(
                                                del_id.clone(),
                                                del_name.clone(),
                                                cx,
                                            );
                                        })),
                                    )
                                }),
                        ),
                );
            }
        }

        let mut list = div()
            .flex()
            .flex_col()
            .rounded(px(ui::R_SUB))
            .border_1()
            .border_color(crate::theme::divider());
        let keys = &self.scanned_keys;
        if keys.is_empty() {
            list = list.child(
                div()
                    .p_3()
                    .text_size(px(ui::fs_small()))
                    .text_color(c(th.overlay1))
                    .child(t("ui.no_private_keys_found_in")),
            );
        }
        for (i, (name, kind, fp)) in keys.iter().enumerate() {
            let copy_name = name.clone();
            list = list.child(
                div()
                    .flex()
                    .items_center()
                    .gap_3()
                    .px_3()
                    .py(px(8.))
                    .when(i > 0, |d| {
                        d.border_t_1().border_color(crate::theme::divider())
                    })
                    .child(icon(IconName::KeyRound, ui::IC_SM, c(th.warning)))
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .flex()
                            .flex_col()
                            .child(
                                div()
                                    .text_size(px(ui::fs_body()))
                                    .text_color(c(th.text))
                                    .overflow_hidden()
                                    .text_ellipsis()
                                    .whitespace_nowrap()
                                    .child(name.clone()),
                            )
                            .child(
                                div()
                                    .text_size(px(ui::fs_small()))
                                    .text_color(c(th.overlay1))
                                    .overflow_hidden()
                                    .text_ellipsis()
                                    .whitespace_nowrap()
                                    .child(fp.clone()),
                            ),
                    )
                    .child(
                        ui::button_sm(("key-copy", i), t("settings.copy_pubkey"), 0).on_click(
                            cx.listener(move |this, _, _, cx| {
                                let stem = copy_name
                                    .rsplit(['/', '\\'])
                                    .next()
                                    .unwrap_or(copy_name.as_str())
                                    .to_string();
                                let path = std::path::PathBuf::from(
                                    std::env::var("HOME").unwrap_or_default(),
                                )
                                .join(".ssh")
                                .join(format!("{stem}.pub"));
                                let msg = match std::fs::read_to_string(&path) {
                                    Ok(text) => {
                                        let line = text
                                            .lines()
                                            .map(str::trim)
                                            .find(|l| !l.is_empty())
                                            .unwrap_or("")
                                            .to_string();
                                        if line.is_empty() {
                                            t("settings.pubkey_empty").into()
                                        } else {
                                            cx.write_to_clipboard(gpui::ClipboardItem::new_string(
                                                line,
                                            ));
                                            t("settings.pubkey_copied").into()
                                        }
                                    }
                                    Err(e) => tf("settings.key_failed", &[("e", &e)]),
                                };
                                if msg == t("settings.pubkey_copied") {
                                    this.flash_notice(msg, cx);
                                } else {
                                    this.notice_seq = this.notice_seq.wrapping_add(1);
                                    this.notice = Some(msg);
                                    cx.notify();
                                }
                            }),
                        ),
                    )
                    .child(ui::tag(kind.clone(), c(th.info))),
            );
        }
        let agent = std::env::var("SSH_AUTH_SOCK")
            .ok()
            .filter(|p| std::path::Path::new(p).exists());
        let ssh_dir =
            std::path::PathBuf::from(std::env::var("HOME").unwrap_or_default()).join(".ssh");
        let (d1, d2) = (ssh_dir.clone(), ssh_dir);
        div()
            .flex()
            .flex_col()
            .child(Self::section_header_row(
                t("cred.section_title"),
                tpl_add_btn,
            ))
            .child(
                div()
                    .px(px(12.))
                    .pb_2()
                    .text_size(px(ui::fs_small()))
                    .text_color(c(th.subtext))
                    .child(t("cred.section_desc")),
            )
            .children(tpl_form)
            .child(tpl_list)
            .child(Self::section_header_row(
                t("ui.local_private_keys"),
                ui::icon_button(
                    "ssh-keys-refresh",
                    IconName::RefreshCw,
                    ui::IconBtn::Sm,
                    t("ui.refresh"),
                )
                .on_click(cx.listener(|this, _, _, cx| this.refresh_scanned_keys(cx))),
            ))
            .child(list)
            .child(Self::section_title(t("ui.generate_new_key")))
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap_2()
                    .child(
                        div()
                            .flex_1()
                            .max_w(px(260.))
                            .child(ui::text_field(&self.key_pass, false).mask_toggle()),
                    )
                    .child(ui::button("key-gen", t("ui.generate_ed25519"), 1).on_click(
                        cx.listener(move |this, _, window, cx| {
                            let pass = this.key_pass.read(cx).value().to_string();
                            let path = ssh_term_proto::keygen::free_path(&d1, "shellax_ed25519");
                            let comment =
                                format!("{}@shellax", std::env::var("USER").unwrap_or_default());
                            this.notice = Some(
                                match ssh_term_proto::keygen::generate(&path, &comment, Some(&pass))
                                {
                                    Ok((p, _, fp)) => {
                                        let _ = crate::audit_log().append(
                                            "ssh.keygen",
                                            "user",
                                            &format!(
                                                "{} {fp} encrypted={}",
                                                p.display(),
                                                !pass.is_empty()
                                            ),
                                        );
                                        this.refresh_scanned_keys(cx);
                                        tf(
                                            "settings.key_generated",
                                            &[("path", &p.display()), ("fp", &fp)],
                                        )
                                    }
                                    Err(e) => tf("settings.key_failed", &[("e", &e)]),
                                },
                            );
                            this.key_pass
                                .update(cx, |i, cx| i.set_value("", window, cx));
                            cx.notify();
                        }),
                    )),
            )
            .child(Self::section_title(t("ui.import")))
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap_2()
                    .child(
                        div()
                            .flex_1()
                            .child(ui::text_field(&self.key_import, false)),
                    )
                    .child(
                        ui::button("key-import", t("ui.import"), 0).on_click(cx.listener(
                            move |this, _, window, cx| {
                                let src = ssh_term_proto::hosts::expand_tilde(
                                    this.key_import.read(cx).value().trim(),
                                );
                                this.notice =
                                    Some(match ssh_term_proto::keygen::import(&src, &d2) {
                                        Ok((p, fp)) => {
                                            let _ = crate::audit_log().append(
                                                "ssh.keyimport",
                                                "user",
                                                &format!(
                                                    "{} -> {} {fp}",
                                                    src.display(),
                                                    p.display()
                                                ),
                                            );
                                            this.refresh_scanned_keys(cx);
                                            tf(
                                                "settings.key_imported",
                                                &[("path", &p.display()), ("fp", &fp)],
                                            )
                                        }
                                        Err(e) => {
                                            tf("settings.key_failed", &[("e", &format!("{e:#}"))])
                                        }
                                    });
                                this.key_import
                                    .update(cx, |i, cx| i.set_value("", window, cx));
                                cx.notify();
                            },
                        )),
                    ),
            )
            .children(self.notice.clone().map(|n| {
                div()
                    .pt_2()
                    .text_size(px(ui::fs_small()))
                    .text_color(c(th.subtext))
                    .child(n)
            }))
            .child(Self::section_title("ssh-agent"))
            .child(
                div()
                    .text_size(px(ui::fs_small()))
                    .text_color(c(th.subtext))
                    .child(match agent {
                        Some(p) => tf("settings.agent_sock", &[("p", &p)]),
                        None => t("ui.no_running_ssh_agent_detected").into(),
                    }),
            )
            .into_any_element()
    }

    fn agents_extra(&self, cx: &mut Context<Self>) -> AnyElement {
        use ssh_term_proto::hooks::{self, Agent};
        let th = cur();
        let home = std::path::PathBuf::from(std::env::var("HOME").unwrap_or_default());
        let mut list = div()
            .flex()
            .flex_col()
            .rounded(px(ui::R_SUB))
            .border_1()
            .border_color(crate::theme::divider());
        for (i, (agent, name)) in [
            (Agent::Claude, "Claude Code"),
            (Agent::Codex, "Codex"),
            (Agent::Grok, "Grok Build"),
        ]
        .into_iter()
        .enumerate()
        {
            let ok = hooks::installed(agent, &home);
            let path = hooks::config_path(agent, &home);
            let h2 = home.clone();
            list = list.child(
                div()
                    .flex()
                    .items_center()
                    .gap_3()
                    .px_3()
                    .py(px(8.))
                    .when(i > 0, |d| {
                        d.border_t_1().border_color(crate::theme::divider())
                    })
                    .child(ui::icon_svg("shellax/agent.svg", ui::IC_SM, c(th.accent)))
                    .child(
                        div()
                            .flex_1()
                            .flex()
                            .flex_col()
                            .child(
                                div()
                                    .text_size(px(ui::fs_body()))
                                    .text_color(c(th.text))
                                    .child(name),
                            )
                            .child(
                                div()
                                    .text_size(px(ui::fs_small()))
                                    .text_color(c(th.overlay1))
                                    .child(path.display().to_string()),
                            ),
                    )
                    .child(if ok {
                        ui::tag(t("ui.hook_installed"), c(th.success)).into_any_element()
                    } else {
                        ui::tag(t("ui.hook_not_installed"), c(th.overlay1)).into_any_element()
                    })
                    .child(
                        ui::button(
                            ("hook-install", i),
                            if ok {
                                t("ui.uninstall")
                            } else {
                                t("ui.install")
                            },
                            if ok { 0 } else { 1 },
                        )
                        .on_click(cx.listener(move |this, _, _w, cx| {
                            let cli = std::env::current_exe()
                                .ok()
                                .and_then(|p| {
                                    p.parent().map(|d| {
                                        d.join(format!(
                                            "shellax-cli{}",
                                            std::env::consts::EXE_SUFFIX
                                        ))
                                    })
                                })
                                .filter(|p| p.exists())
                                .map(|p| p.display().to_string())
                                .unwrap_or_else(|| "shellax-cli".into());
                            let timeout = config::get().agents.approval_timeout_secs + 15;
                            this.notice =
                                Some(match hooks::install(agent, &h2, &cli, timeout, ok, false) {
                                    Ok(r) => {
                                        let _ = crate::audit_log().append(
                                            if ok { "hook.uninstall" } else { "hook.install" },
                                            "user",
                                            &format!(
                                                "{} {} backup={:?}",
                                                agent.id(),
                                                r.path.display(),
                                                r.backup
                                            ),
                                        );
                                        tf(
                                            if ok {
                                                "settings.hook_removed"
                                            } else {
                                                "settings.hook_installed"
                                            },
                                            &[
                                                ("agent", &name),
                                                ("path", &r.path.display()),
                                                (
                                                    "backup",
                                                    &r.backup
                                                        .map(|b| b.display().to_string())
                                                        .unwrap_or_else(|| "-".into()),
                                                ),
                                            ],
                                        )
                                    }
                                    Err(e) => {
                                        tf("settings.hook_failed", &[("agent", &name), ("e", &e)])
                                    }
                                });
                            cx.notify();
                        })),
                    ),
            );
        }
        {
            let agy_ok = hooks::agy_telemetry_installed(&home);
            let agy_path = hooks::agy_settings_path(&home);
            let h2 = home.clone();
            list = list.child(
                div()
                    .flex()
                    .items_center()
                    .gap_3()
                    .px_3()
                    .py(px(8.))
                    .border_t_1()
                    .border_color(crate::theme::divider())
                    .child(crate::file_icon::agent_color_icon("agy", ui::IC_SM))
                    .child(
                        div()
                            .flex_1()
                            .flex()
                            .flex_col()
                            .child(
                                div()
                                    .text_size(px(ui::fs_body()))
                                    .text_color(c(th.text))
                                    .child("Antigravity"),
                            )
                            .child(
                                div()
                                    .text_size(px(ui::fs_small()))
                                    .text_color(c(th.overlay1))
                                    .child(agy_path.display().to_string()),
                            ),
                    )
                    .child(if agy_ok {
                        ui::tag(t("ui.hook_installed"), c(th.success)).into_any_element()
                    } else {
                        ui::tag(t("ui.hook_not_installed"), c(th.overlay1)).into_any_element()
                    })
                    .child(
                        ui::button(
                            ("hook-install", 3usize),
                            if agy_ok {
                                t("ui.uninstall")
                            } else {
                                t("ui.install")
                            },
                            if agy_ok { 0 } else { 1 },
                        )
                        .on_click(cx.listener(move |this, _, _w, cx| {
                            let cli = hooks::shellax_cli_binary_path()
                                .unwrap_or_else(|| "shellax-cli".into());
                            this.notice = Some(
                                match hooks::install_agy_telemetry(&h2, &cli, agy_ok, false) {
                                    Ok(r) => {
                                        let _ = crate::audit_log().append(
                                            if agy_ok {
                                                "agy_telemetry.uninstall"
                                            } else {
                                                "agy_telemetry.install"
                                            },
                                            "user",
                                            &format!(
                                                "agy {} backup={:?}",
                                                r.path.display(),
                                                r.backup
                                            ),
                                        );
                                        tf(
                                            if agy_ok {
                                                "settings.agy_telemetry_removed"
                                            } else {
                                                "settings.agy_telemetry_installed"
                                            },
                                            &[
                                                ("path", &r.path.display()),
                                                (
                                                    "backup",
                                                    &r.backup
                                                        .map(|b| b.display().to_string())
                                                        .unwrap_or_else(|| "-".into()),
                                                ),
                                            ],
                                        )
                                    }
                                    Err(e) => tf(
                                        "settings.hook_failed",
                                        &[("agent", &"Antigravity"), ("e", &e)],
                                    ),
                                },
                            );
                            cx.notify();
                        })),
                    ),
            );
        }
        let ep = crate::data_dir().join("policy-endpoint.json");
        let cfg = config::get();
        let manifests = ssh_term_proto::agent::bundled();
        let manifest_ids: std::collections::HashSet<String> =
            manifests.iter().map(|m| m.id.clone()).collect();
        let installed_list = ssh_term_proto::agent::installed_agent_clis();
        let installed_ids: std::collections::HashSet<&str> =
            installed_list.iter().map(|(id, _, _)| *id).collect();
        let pinned_set: std::collections::HashSet<String> = cfg
            .agents
            .pinned_clis
            .iter()
            .map(|s| s.to_ascii_lowercase())
            .collect();

        struct CliRow {
            id: String,
            label: String,
            cmd: String,
            installed: bool,
            custom: bool,
            has_detect: bool,
        }
        let mut rows: Vec<CliRow> = Vec::new();
        let mut seen_ids: std::collections::HashSet<String> = std::collections::HashSet::new();
        for &(id, label, cmd) in ssh_term_proto::agent::KNOWN_AGENT_CLIS {
            if seen_ids.insert(id.to_string()) {
                rows.push(CliRow {
                    id: id.to_string(),
                    label: label.to_string(),
                    cmd: cmd.to_string(),
                    installed: installed_ids.contains(id),
                    custom: false,
                    has_detect: manifest_ids.contains(id),
                });
            }
        }
        for ql in &cfg.agents.quick_launch {
            let cmd = ql.command.trim();
            if cmd.is_empty() {
                continue;
            }
            let first = cmd.split_whitespace().next().unwrap_or(cmd);
            let id = ssh_term_proto::agent::normalize_id(first);
            if seen_ids.insert(id.clone()) {
                rows.push(CliRow {
                    id,
                    label: if ql.name.trim().is_empty() {
                        first.to_string()
                    } else {
                        ql.name.trim().to_string()
                    },
                    cmd: cmd.to_string(),
                    installed: false,
                    custom: true,
                    has_detect: false,
                });
            }
        }
        for mf in &manifests {
            if seen_ids.insert(mf.id.clone()) {
                rows.push(CliRow {
                    id: mf.id.clone(),
                    label: ssh_term_proto::agent::display_name(&mf.id).to_string(),
                    cmd: mf.id.clone(),
                    installed: false,
                    custom: false,
                    has_detect: true,
                });
            }
        }
        // Installed CLIs first, then custom quick-launch entries, then not-installed CLIs.
        rows.sort_by_key(|r| {
            if r.installed {
                0
            } else if r.custom {
                1
            } else {
                2
            }
        });

        let mut detect_box = div()
            .mt_2()
            .flex()
            .flex_col()
            .rounded(px(ui::R_SUB))
            .border_1()
            .border_color(crate::theme::divider());
        for (mi, row) in rows.into_iter().enumerate() {
            let id = row.id;
            let label_for_install = row.label.clone();
            let enabled = cfg.agents.is_detect_enabled(&id);
            let is_pinned = pinned_set.contains(&id.to_ascii_lowercase());
            let id_pin = id.clone();
            let id_toggle = id.clone();
            let install_spec = ssh_term_proto::agent_install::spec_for(&id);
            let can_install = !row.installed && !row.custom && install_spec.is_some();
            let install_open =
                can_install && self.agent_install_open.as_deref() == Some(id.as_str());
            let id_inst_toggle = id.clone();
            let status_tag = if row.installed {
                ui::tag(t("ag.cli_installed"), c(th.success))
            } else if row.custom {
                ui::tag(t("ag.cli_custom"), c(th.accent))
            } else {
                ui::tag(t("ag.cli_not_found"), c(th.overlay1))
            };
            let mut item = div()
                .flex()
                .flex_col()
                .when(mi > 0, |d| {
                    d.border_t_1().border_color(crate::theme::divider())
                })
                .child(
                    div()
                        .flex()
                        .items_center()
                        .gap_3()
                        .px_3()
                        .py(px(7.))
                        .child(crate::file_icon::agent_color_icon(&id, 16.))
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .flex()
                                .items_center()
                                .gap_2()
                                .child(
                                    div()
                                        .text_size(px(ui::fs_body()))
                                        .text_color(c(th.text))
                                        .whitespace_nowrap()
                                        .overflow_hidden()
                                        .text_ellipsis()
                                        .child(row.label),
                                )
                                .child(
                                    div()
                                        .text_size(px(ui::fs_caption()))
                                        .font_family(ui::mono_family())
                                        .text_color(c(th.overlay1))
                                        .whitespace_nowrap()
                                        .overflow_hidden()
                                        .text_ellipsis()
                                        .child(row.cmd),
                                ),
                        )
                        .child(status_tag)
                        .when(can_install, |d| {
                            d.child(
                                ui::button_sm(
                                    ("ag-inst", mi),
                                    t("ag.cli_install"),
                                    if install_open { 4 } else { 0 },
                                )
                                .gap_1()
                                .tooltip(ui::tip(t("ag.cli_install_tip")))
                                .child(icon(
                                    IconName::Download,
                                    ui::IC_XS,
                                    if install_open {
                                        c(th.accent)
                                    } else {
                                        c(th.subtext)
                                    },
                                ))
                                .on_click(cx.listener(move |this, _, _, cx| {
                                    if this.agent_install_open.as_deref()
                                        == Some(id_inst_toggle.as_str())
                                    {
                                        this.agent_install_open = None;
                                    } else {
                                        this.refresh_agent_install_env();
                                        this.agent_install_open = Some(id_inst_toggle.clone());
                                    }
                                    cx.notify();
                                })),
                            )
                        })
                        .child(
                            div()
                                .id(("ag-pin", mi))
                                .h(px(24.))
                                .px(px(8.))
                                .rounded(px(ui::R_MD))
                                .flex()
                                .items_center()
                                .gap(px(4.))
                                .flex_shrink_0()
                                .whitespace_nowrap()
                                .cursor_pointer()
                                .bg(if is_pinned {
                                    crate::theme::selected_bg()
                                } else {
                                    gpui::transparent_black()
                                })
                                .border_1()
                                .border_color(if is_pinned {
                                    crate::theme::active_border()
                                } else {
                                    crate::theme::divider()
                                })
                                .text_size(px(ui::fs_caption()))
                                .text_color(if is_pinned {
                                    c(th.accent)
                                } else {
                                    c(th.subtext)
                                })
                                .when(is_pinned, |d| d.font_weight(gpui::FontWeight::MEDIUM))
                                .hover(move |s| {
                                    s.bg(if is_pinned {
                                        crate::theme::selected_bg()
                                    } else {
                                        crate::theme::hover_bg()
                                    })
                                    .text_color(if is_pinned {
                                        c(cur().accent)
                                    } else {
                                        c(cur().text)
                                    })
                                })
                                .tooltip(ui::tip(if is_pinned {
                                    t("ag.cli_unpin_tip")
                                } else {
                                    t("ag.cli_pin_tip")
                                }))
                                .child(icon(
                                    if is_pinned {
                                        IconName::StarFill
                                    } else {
                                        IconName::Star
                                    },
                                    12.,
                                    if is_pinned {
                                        c(th.accent)
                                    } else {
                                        c(th.overlay1)
                                    },
                                ))
                                .child(if is_pinned {
                                    t("ag.cli_pinned")
                                } else {
                                    t("ag.cli_pin")
                                })
                                .on_click(cx.listener(move |_, _, _, cx| {
                                    let id_c = id_pin.clone();
                                    let _ = config::update(|s| {
                                        if let Some(pos) = s
                                            .agents
                                            .pinned_clis
                                            .iter()
                                            .position(|x| x.eq_ignore_ascii_case(&id_c))
                                        {
                                            s.agents.pinned_clis.remove(pos);
                                        } else {
                                            s.agents.pinned_clis.push(id_c.clone());
                                        }
                                    });
                                    cx.notify();
                                })),
                        )
                        .when(row.has_detect, |d| {
                            d.child(
                                div()
                                    .id(("ag-det-wrap", mi))
                                    .tooltip(ui::tip(t("ag.detect_toggle_tip")))
                                    .child(
                                        gpui_component::switch::Switch::new(("ag-det", mi))
                                            .checked(enabled)
                                            .on_click(cx.listener(move |_, checked: &bool, _, cx| {
                                                let on = *checked;
                                                let id_c = id_toggle.clone();
                                                let _ = config::update(|s| {
                                                    s.agents.detect.insert(id_c.clone(), on);
                                                    match id_c.as_str() {
                                                        "claude" => s.agents.detect_claude = on,
                                                        "codex" => s.agents.detect_codex = on,
                                                        "grok" => s.agents.detect_grok = on,
                                                        _ => {}
                                                    }
                                                });
                                                cx.notify();
                                            })),
                                    ),
                            )
                        }),
                );

            if install_open {
                if let Some(spec) = install_spec {
                    let resolved =
                        ssh_term_proto::agent_install::resolve_methods(&id, &self.agent_install_env);
                    let sel_idx = self
                        .agent_install_method
                        .get(&id)
                        .copied()
                        .filter(|&idx| idx < resolved.len())
                        .unwrap_or(0);
                    let selected = resolved.get(sel_idx).cloned();
                    let os_label = self.agent_install_env.os.label();

                    let mut drawer = div()
                        .mx_3()
                        .mb(px(8.))
                        .p(px(10.))
                        .rounded(px(ui::R_MD))
                        .bg(crate::theme::sub_bg())
                        .border_1()
                        .border_color(crate::theme::divider())
                        .flex()
                        .flex_col()
                        .gap(px(8.));

                    let mut top_bar = div()
                        .flex()
                        .items_center()
                        .flex_wrap()
                        .gap(px(6.))
                        .child(ui::tag(
                            tf("ag.install_local_os", &[("os", &os_label)]),
                            c(th.accent),
                        ));
                    if let Some(ref sel) = selected {
                        if let Some(req_tool) = sel.method.requires {
                            if sel.prereq_met {
                                top_bar = top_bar.child(ui::tag(
                                    tf("ag.install_prereq_ok", &[("tool", &req_tool)]),
                                    c(th.success),
                                ));
                            } else {
                                top_bar = top_bar.child(ui::tag(
                                    tf("ag.install_prereq_missing", &[("tool", &req_tool)]),
                                    c(th.warning),
                                ));
                                if let Some(ref pre) = sel.prereq_install {
                                    if let Some(ref pre_cmd) = pre.command {
                                        let pre_cmd_c = pre_cmd.clone();
                                        let pre_name = pre.display_name.to_string();
                                        top_bar = top_bar.child(
                                            ui::button_sm(
                                                ("ag-inst-pre", mi),
                                                tf("ag.install_prereq_btn", &[("name", &pre_name)]),
                                                0,
                                            )
                                            .gap_1()
                                            .child(icon(IconName::Terminal, ui::IC_XS, c(th.warning)))
                                            .on_click(cx.listener(move |_, _, _, cx| {
                                                cx.emit(SettingsEvent::InstallAgentCli {
                                                    id: String::new(),
                                                    label: pre_name.clone(),
                                                    command: pre_cmd_c.clone(),
                                                });
                                            })),
                                        );
                                    } else {
                                        let pre_docs = pre.docs_url;
                                        let pre_name = pre.display_name.to_string();
                                        top_bar = top_bar.child(
                                            ui::button_sm(
                                                ("ag-inst-pre-doc", mi),
                                                tf("ag.install_prereq_btn", &[("name", &pre_name)]),
                                                0,
                                            )
                                            .gap_1()
                                            .child(icon(
                                                IconName::ExternalLink,
                                                ui::IC_XS,
                                                c(th.subtext),
                                            ))
                                            .on_click(move |_, _, cx| cx.open_url(pre_docs)),
                                        );
                                    }
                                }
                            }
                        }
                    }
                    top_bar = top_bar.child(div().flex_1()).child(
                        ui::icon_button(
                            ("ag-inst-close", mi),
                            IconName::X,
                            ui::IconBtn::Sm,
                            t("ui.close"),
                        )
                        .on_click(cx.listener(|this, _, _, cx| {
                            this.agent_install_open = None;
                            cx.notify();
                        })),
                    );
                    drawer = drawer.child(top_bar);

                    if resolved.len() > 1 {
                        let mut tabs_row = div().flex().items_center().flex_wrap().gap(px(4.));
                        for (m_idx, m) in resolved.iter().enumerate() {
                            let is_sel = m_idx == sel_idx;
                            let id_m = id.clone();
                            let base_lbl = t(m.method.kind.label_key());
                            let pill_lbl = if m_idx == 0 && m.prereq_met {
                                format!("{base_lbl} · {}", t("ag.install_recommended"))
                            } else {
                                base_lbl.to_string()
                            };
                            tabs_row = tabs_row.child(
                                ui::button_sm(
                                    ("ag-inst-m", mi * 16 + m_idx),
                                    pill_lbl,
                                    if is_sel { 4 } else { 0 },
                                )
                                .on_click(cx.listener(move |this, _, _, cx| {
                                    this.agent_install_method.insert(id_m.clone(), m_idx);
                                    cx.notify();
                                })),
                            );
                        }
                        drawer = drawer.child(tabs_row);
                    }

                    if let Some(ref sel) = selected {
                        let cmd_text = sel.shell_command.clone();
                        drawer = drawer
                            .child(
                                div()
                                    .w_full()
                                    .min_w_0()
                                    .px(px(10.))
                                    .py(px(7.))
                                    .rounded(px(ui::R_SM))
                                    .bg(crate::theme::card_bg())
                                    .border_1()
                                    .border_color(crate::theme::divider())
                                    .text_size(px(ui::fs_small()))
                                    .font_family(ui::mono_family())
                                    .text_color(c(th.text))
                                    .overflow_hidden()
                                    .child(cmd_text.clone()),
                            )
                            .child(
                                div()
                                    .text_size(px(ui::fs_caption()))
                                    .text_color(c(th.overlay1))
                                    .child(t("ag.install_terminal_hint")),
                            );

                        let id_run = id.clone();
                        let lbl_run = label_for_install.clone();
                        let cmd_run = cmd_text.clone();
                        let cmd_copy = cmd_text;
                        let docs_url = spec.docs_url;
                        drawer = drawer.child(
                            div()
                                .flex()
                                .items_center()
                                .flex_wrap()
                                .gap(px(6.))
                                .child(
                                    ui::button_sm(
                                        ("ag-inst-run", mi),
                                        t("ag.install_in_terminal"),
                                        1,
                                    )
                                    .gap_1()
                                    .child(icon(IconName::Terminal, ui::IC_XS, c(th.base)))
                                    .on_click(cx.listener(move |_, _, _, cx| {
                                        cx.emit(SettingsEvent::InstallAgentCli {
                                            id: id_run.clone(),
                                            label: lbl_run.clone(),
                                            command: cmd_run.clone(),
                                        });
                                    })),
                                )
                                .child(
                                    ui::button_sm(
                                        ("ag-inst-copy", mi),
                                        t("ag.install_copy_cmd"),
                                        0,
                                    )
                                    .gap_1()
                                    .child(icon(IconName::Copy, ui::IC_XS, c(th.subtext)))
                                    .on_click(cx.listener(move |this, _, _, cx| {
                                        cx.write_to_clipboard(gpui::ClipboardItem::new_string(
                                            cmd_copy.clone(),
                                        ));
                                        this.notice = Some(t("ag.install_copied_cmd").to_string());
                                        cx.notify();
                                    })),
                                )
                                .child(
                                    ui::button_sm(("ag-inst-doc", mi), t("ag.install_docs"), 0)
                                        .gap_1()
                                        .child(icon(
                                            IconName::ExternalLink,
                                            ui::IC_XS,
                                            c(th.subtext),
                                        ))
                                        .on_click(move |_, _, cx| cx.open_url(docs_url)),
                                ),
                        );
                    } else {
                        let docs_url = spec.docs_url;
                        drawer = drawer
                            .child(
                                div()
                                    .text_size(px(ui::fs_small()))
                                    .text_color(c(th.subtext))
                                    .child(tf("ag.install_no_os_method", &[("os", &os_label)])),
                            )
                            .child(
                                div().flex().items_center().gap(px(6.)).child(
                                    ui::button_sm(("ag-inst-doc", mi), t("ag.install_docs"), 0)
                                        .gap_1()
                                        .child(icon(
                                            IconName::ExternalLink,
                                            ui::IC_XS,
                                            c(th.subtext),
                                        ))
                                        .on_click(move |_, _, cx| cx.open_url(docs_url)),
                                ),
                            );
                    }

                    item = item.child(drawer);
                }
            }

            detect_box = detect_box.child(item);
        }
        div()
            .flex()
            .flex_col()
            .child(Self::section_header_row(
                t("ui.agent_hooks"),
                ui::button("ag-copy-skill", t("ag.copy_skill"), 0)
                    .gap_1()
                    .child(icon(IconName::Copy, ui::IC_XS, c(th.overlay1)))
                    .on_click(cx.listener(|this, _, _, cx| {
                        let skill = include_str!("../assets/skills/shellax/SKILL.md");
                        cx.write_to_clipboard(gpui::ClipboardItem::new_string(skill.to_string()));
                        this.notice = Some(t("ag.copied_skill").to_string());
                        cx.notify();
                    })),
            ))
            .child(list)
            .children(self.notice.clone().map(|n| {
                div()
                    .pt_2()
                    .text_size(px(ui::fs_small()))
                    .text_color(c(th.subtext))
                    .child(n)
            }))
            .child(
                div()
                    .pt_2()
                    .text_size(px(ui::fs_small()))
                    .text_color(c(th.overlay1))
                    .child(tf("settings.hooks_note", &[("ep", &ep.display())])),
            )
            .child(Self::section_header_row(
                t("ag.cli_manage_title"),
                ui::button("ag-rescan-clis", t("ag.rescan_clis"), 0)
                    .gap_1()
                    .child(icon(IconName::RefreshCw, ui::IC_XS, c(th.overlay1)))
                    .on_click(cx.listener(|this, _, _, cx| {
                        let found = ssh_term_proto::agent::refresh_installed_agent_clis();
                        this.refresh_agent_install_env();
                        this.notice = Some(tf(
                            "ag.rescan_done",
                            &[("n", &found.len().to_string())],
                        ));
                        cx.notify();
                    })),
            ))
            .child(
                div()
                    .text_size(px(ui::fs_small()))
                    .text_color(c(th.overlay1))
                    .child(t("ag.cli_manage_hint")),
            )
            .child(detect_box)
            .into_any_element()
    }

    fn keys_extra(&mut self, window: &mut Window, cx: &mut Context<Self>) -> AnyElement {
        let th = cur();
        let mut list = div()
            .flex()
            .flex_col()
            .rounded(px(ui::R_SUB))
            .border_1()
            .border_color(crate::theme::divider());
        let mut seen: HashMap<String, &'static str> = HashMap::new();
        for (i, a) in Action::ALL.iter().filter(|a| a.shown()).enumerate() {
            let info = a.info();
            let b = a.binding();
            let conflict = if b.is_empty() {
                None
            } else {
                seen.insert(actions::normalize(&b), info.label)
            };
            let key = format!("keys.{}", info.id);
            let initial = config::get().keys.get(info.id).cloned().unwrap_or_default();
            let e = self.input(
                &key,
                if info.key.is_empty() {
                    t("ui.unbound")
                } else {
                    info.key
                },
                initial,
                window,
                cx,
            );
            list = list.child(
                div()
                    .flex()
                    .items_center()
                    .gap_3()
                    .px_3()
                    .py(px(6.))
                    .when(i > 0, |d| {
                        d.border_t_1().border_color(crate::theme::divider())
                    })
                    .child(icon(info.icon, ui::IC_SM, c(th.overlay1)))
                    .child(
                        div()
                            .flex_1()
                            .flex()
                            .flex_col()
                            .child(
                                div()
                                    .text_size(px(ui::fs_body()))
                                    .text_color(c(th.text))
                                    .child(info.label),
                            )
                            .when_some(conflict, |d, other| {
                                d.child(
                                    div()
                                        .text_size(px(ui::fs_small()))
                                        .text_color(c(th.error))
                                        .child(tf("settings.key_conflict", &[("other", &other)])),
                                )
                            })
                            .when_some(self.errors.get(&key).cloned(), |d, e| {
                                d.child(
                                    div()
                                        .text_size(px(ui::fs_small()))
                                        .text_color(c(th.error))
                                        .child(e),
                                )
                            }),
                    )
                    .child(
                        div()
                            .w(px(150.))
                            .flex()
                            .justify_end()
                            .child(if b.is_empty() {
                                div()
                                    .text_size(px(ui::fs_small()))
                                    .text_color(c(th.overlay0))
                                    .child("—")
                                    .into_any_element()
                            } else {
                                ui::kbd(&b)
                            }),
                    )
                    .child(div().w(px(170.)).child(ui::text_field(&e, false))),
            );
        }
        div()
            .flex()
            .flex_col()
            .child(Self::section_title(t("ui.app_shortcuts_ctrl_shift_c")))
            .child(list)
            .into_any_element()
    }

    /// Compact summary card shown in General settings, directing to the dedicated `Cat::Sync` page.
    fn sync_card(&self, cx: &mut Context<Self>) -> AnyElement {
        let th = cur();
        div()
            .w_full()
            .p_4()
            .rounded(px(ui::R_LG))
            .bg(crate::theme::settings_group_bg())
            .border_1()
            .border_color(crate::theme::divider())
            .flex()
            .flex_wrap()
            .items_center()
            .justify_between()
            .gap_3()
            .child(
                div()
                    .flex_1()
                    .min_w(px(220.))
                    .flex()
                    .flex_col()
                    .gap_1()
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap_2()
                            .child(icon(IconName::RefreshCw, ui::IC_MD, c(th.accent)))
                            .child(
                                div()
                                    .text_size(px(ui::fs_body()))
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .text_color(c(th.text))
                                    .child(t("mig.general_card_title")),
                            ),
                    )
                    .child(
                        div()
                            .text_size(px(ui::fs_small()))
                            .text_color(c(th.subtext))
                            .whitespace_normal()
                            .child(t("mig.general_card_desc")),
                    ),
            )
            .child(
                ui::button("general-open-sync", t("mig.open_sync_page"), 1).on_click(
                    cx.listener(|this, _, window, cx| {
                        this.cat = Cat::Sync;
                        this.ensure_sync_loaded(window, cx);
                        cx.notify();
                    }),
                ),
            )
            .into_any_element()
    }

    // -----------------------------------------------------------------------
    // Cat::Sync — Encrypted Migration Bundles, E2EE Sync & Local Backups
    // -----------------------------------------------------------------------

    fn save_sync_secret_blocking(key: &str, val: &str) {
        let owned;
        let store = match ssh_term_proto::ssh::SECRETS.get() {
            Some(s) => s,
            None => {
                owned = crate::secret_store();
                &owned
            }
        };
        if val.trim().is_empty() {
            store.delete(key);
        } else {
            let _ = store.set(key, val);
        }
    }

    fn read_sync_secret_blocking(key: &str) -> String {
        let owned;
        let store = match ssh_term_proto::ssh::SECRETS.get() {
            Some(s) => s,
            None => {
                owned = crate::secret_store();
                &owned
            }
        };
        store.get(key).map(|(v, _)| v).unwrap_or_default()
    }

    fn sync_fields_tuple(s: &config::SyncSettings) -> (String, String, String, String, String) {
        let branch = if s.git_branch.trim().is_empty() {
            "main".to_string()
        } else {
            s.git_branch.clone()
        };
        (
            s.local_dir.clone(),
            s.webdav_url.clone(),
            s.webdav_user.clone(),
            s.git_repo_url.clone(),
            branch,
        )
    }

    fn ensure_sync_loaded(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !self.backups_loaded {
            self.refresh_local_backups(cx);
        }
        if !self.sync_secrets_loaded && !self.sync_secrets_loading {
            self.load_sync_secrets(window, cx);
        }
    }

    fn load_sync_secrets(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.sync_secrets_loading = true;
        let task = cx.background_executor().spawn(async move {
            let webdav_pw = Self::read_sync_secret_blocking(migration::SYNC_WEBDAV_PASSWORD_KEY);
            let master_pw = Self::read_sync_secret_blocking(migration::SYNC_PASSPHRASE_KEY);
            (webdav_pw, master_pw)
        });
        cx.spawn_in(window, async move |this, cx| {
            let (webdav_pw, master_pw) = task.await;
            let _ = this.update_in(cx, |s, window, cx| {
                if s.sync_webdav_pass.read(cx).value().is_empty() && !webdav_pw.is_empty() {
                    s.sync_webdav_pass
                        .update(cx, |i, cx| i.set_value(webdav_pw, window, cx));
                }
                if s.sync_passphrase.read(cx).value().is_empty() && !master_pw.is_empty() {
                    s.sync_passphrase
                        .update(cx, |i, cx| i.set_value(master_pw, window, cx));
                }
                s.sync_secrets_loading = false;
                s.sync_secrets_loaded = true;
                cx.notify();
            });
        })
        .detach();
    }

    fn refresh_local_backups(&mut self, cx: &mut Context<Self>) {
        self.backups_loaded = true;
        let task = cx
            .background_executor()
            .spawn(async move { migration::list_local_backups() });
        cx.spawn(async move |this, cx| {
            let list = task.await;
            let _ = this.update(cx, |s, cx| {
                s.local_backups = list;
                cx.notify();
            });
        })
        .detach();
    }

    fn persist_sync_fields(&mut self, cx: &mut Context<Self>) {
        let cur_cfg = config::get();
        let cur_s = &cur_cfg.sync;
        // If `config.toml` changed externally (e.g., via bundle import or sync pull)
        // before the next render refreshed our InputStates, never clobber it with stale inputs.
        if Self::sync_fields_tuple(cur_s) != self.last_synced_sync_fields {
            return;
        }
        let local_dir = self.sync_local_dir.read(cx).value().trim().to_string();
        let webdav_url = self.sync_webdav_url.read(cx).value().trim().to_string();
        let webdav_user = self.sync_webdav_user.read(cx).value().trim().to_string();
        let git_repo_url = self.sync_git_url.read(cx).value().trim().to_string();
        let git_branch_raw = self.sync_git_branch.read(cx).value().trim().to_string();
        let git_branch = if git_branch_raw.is_empty() {
            "main".to_string()
        } else {
            git_branch_raw
        };
        let next_fields = (
            local_dir.clone(),
            webdav_url.clone(),
            webdav_user.clone(),
            git_repo_url.clone(),
            git_branch.clone(),
        );
        if next_fields == self.last_synced_sync_fields {
            return;
        }
        let _ = config::update(|s| {
            s.sync.local_dir = local_dir;
            s.sync.webdav_url = webdav_url;
            s.sync.webdav_user = webdav_user;
            s.sync.git_repo_url = git_repo_url;
            s.sync.git_branch = git_branch;
        });
        self.last_synced_sync_fields = next_fields;
        cx.notify();
    }

    fn persist_sync_secret(&self, key: &'static str, val: String, cx: &mut Context<Self>) {
        if !self.sync_secrets_loaded && val.trim().is_empty() {
            return;
        }
        cx.background_executor()
            .spawn(async move {
                Self::save_sync_secret_blocking(key, &val);
            })
            .detach();
    }

    /// Snapshots current Sync UI inputs into `config.toml` and returns `(Settings, webdav_pw, sync_pass, secrets_loaded)`.
    fn snapshot_sync_inputs(&mut self, cx: &mut Context<Self>) -> (config::Settings, String, String, bool) {
        self.persist_sync_fields(cx);
        let settings = (*config::get()).clone();
        let webdav_pw = self.sync_webdav_pass.read(cx).value().to_string();
        let sync_pass = self.sync_passphrase.read(cx).value().to_string();
        (settings, webdav_pw, sync_pass, self.sync_secrets_loaded)
    }

    fn export_encrypted_bundle(&mut self, cx: &mut Context<Self>) {
        let opts = migration::ExportOptions {
            include_secrets: self.export_include_secrets,
            include_private_keys: self.export_include_private_keys,
            include_extensions: self.export_include_extensions,
            include_extras: self.export_include_extras,
            include_known_hosts: false,
        };
        let pass = self.export_pass.read(cx).value().to_string();
        if (opts.include_secrets || opts.include_private_keys) && pass.trim().is_empty() {
            self.import_note = Some((false, t("mig.export_pass_required").to_string()));
            cx.notify();
            return;
        }
        let dir = config::config_path()
            .parent()
            .map(|p| p.to_path_buf())
            .unwrap_or_else(|| ".".into());
        let rx = cx.prompt_for_new_path(&dir, Some("shellax-migration.shellax-bundle"));
        let settings = config::get();
        cx.spawn(async move |this, cx| {
            let Ok(Ok(Some(path))) = rx.await else { return };
            let _ = this.update(cx, |v, cx| {
                v.import_busy = true;
                v.import_note = None;
                cx.notify();
            });
            let bg = cx.background_executor().spawn(async move {
                let pass_opt = (!pass.trim().is_empty()).then_some(pass.as_str());
                let bundle = migration::collect_bundle(&settings, &opts, pass_opt)?;
                let json = bundle.to_pretty_json()?;
                std::fs::write(&path, json)?;
                Ok::<std::path::PathBuf, anyhow::Error>(path)
            });
            let res = bg.await;
            let _ = this.update(cx, |v, cx| {
                v.import_busy = false;
                match res {
                    Ok(p) => {
                        let msg = tf("mig.export_bundle_done", &[("path", &p.display())]);
                        v.import_note = Some((true, msg.clone()));
                        v.flash_notice(msg, cx);
                    }
                    Err(e) => {
                        let msg = tf("ui.export_failed", &[("e", &format!("{e:#}"))]);
                        v.import_note = Some((false, msg));
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn export_plain_toml_config(&mut self, cx: &mut Context<Self>) {
        let dir = config::config_path()
            .parent()
            .map(|p| p.to_path_buf())
            .unwrap_or_else(|| ".".into());
        let rx = cx.prompt_for_new_path(&dir, Some("shellax-config.toml"));
        let settings = config::get();
        cx.spawn(async move |this, cx| {
            let Ok(Ok(Some(path))) = rx.await else { return };
            let bg = cx.background_executor().spawn(async move {
                let text = settings.export_text()?;
                std::fs::write(&path, text)?;
                Ok::<std::path::PathBuf, anyhow::Error>(path)
            });
            let res = bg.await;
            let _ = this.update(cx, |v, cx| {
                match res {
                    Ok(p) => {
                        let msg = tf("ui.exported", &[("path", &p.display())]);
                        v.import_note = Some((true, msg.clone()));
                        v.flash_notice(msg, cx);
                    }
                    Err(e) => {
                        let msg = tf("ui.export_failed", &[("e", &format!("{e:#}"))]);
                        v.import_note = Some((false, msg));
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn import_bundle_file(&mut self, cx: &mut Context<Self>) {
        let rx = cx.prompt_for_paths(gpui::PathPromptOptions {
            files: true,
            directories: false,
            multiple: false,
            prompt: None,
        });
        cx.spawn(async move |this, cx| {
            let Ok(Ok(Some(paths))) = rx.await else { return };
            let Some(path) = paths.into_iter().next() else { return };
            let _ = this.update(cx, |v, cx| {
                v.load_import_path(path, None, cx);
            });
        })
        .detach();
    }

    fn load_import_path(
        &mut self,
        path: std::path::PathBuf,
        ok_banner: Option<String>,
        cx: &mut Context<Self>,
    ) {
        self.import_busy = true;
        self.import_note = None;
        self.import_skip_vault = false;
        self.import_active_pass = None;
        let policy = self.import_policy;
        let sel = config::ImportModuleSelection::all();
        self.import_sel = sel.clone();
        let current = config::get();
        cx.notify();
        let task = cx.background_executor().spawn(async move {
            let (bundle, is_legacy) = migration::parse_import_file(&path)?;
            let plan = migration::preview_bundle(
                &current,
                bundle.clone(),
                is_legacy,
                None,
                policy,
                sel,
            )?;
            Ok::<(ssh_term_proto::sync_vault::MigrationBundle, bool, migration::BundleImportPlan), anyhow::Error>((
                bundle, is_legacy, plan,
            ))
        });
        cx.spawn(async move |this, cx| {
            let res = task.await;
            let _ = this.update(cx, |v, cx| {
                v.import_busy = false;
                match res {
                    Ok((bundle, is_legacy, plan)) => {
                        v.import_bundle = Some((bundle, is_legacy));
                        v.import_bundle_plan = Some(plan);
                        if let Some(msg) = ok_banner {
                            v.import_note = Some((true, msg));
                        }
                    }
                    Err(e) => {
                        v.import_note = Some((
                            false,
                            tf("mig.import_parse_failed", &[("e", &format!("{e:#}"))]),
                        ));
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn unlock_import_bundle(&mut self, cx: &mut Context<Self>) {
        let Some((bundle, is_legacy)) = self.import_bundle.clone() else {
            return;
        };
        let pass = self.import_unlock_pass.read(cx).value().to_string();
        if pass.trim().is_empty() {
            self.import_note = Some((false, t("mig.export_pass_required").to_string()));
            cx.notify();
            return;
        }
        self.import_busy = true;
        self.import_note = None;
        let policy = self.import_policy;
        let sel = self.import_sel.clone();
        let current = config::get();
        cx.notify();
        let task = cx.background_executor().spawn(async move {
            let plan = migration::preview_bundle(
                &current,
                bundle,
                is_legacy,
                Some(pass.as_str()),
                policy,
                sel,
            )?;
            Ok::<(migration::BundleImportPlan, String), anyhow::Error>((plan, pass))
        });
        cx.spawn(async move |this, cx| {
            let res = task.await;
            let _ = this.update(cx, |v, cx| {
                v.import_busy = false;
                match res {
                    Ok((plan, pass)) => {
                        v.import_active_pass = Some(pass);
                        v.import_skip_vault = false;
                        v.import_bundle_plan = Some(plan);
                        v.import_note = None;
                    }
                    Err(e) => {
                        v.import_note = Some((
                            false,
                            tf("mig.import_unlock_failed", &[("e", &format!("{e:#}"))]),
                        ));
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn recompute_import_preview(&mut self, cx: &mut Context<Self>) {
        let Some((bundle, is_legacy)) = self.import_bundle.clone() else {
            return;
        };
        let policy = self.import_policy;
        let sel = self.import_sel.clone();
        let pass = if self.import_skip_vault {
            None
        } else {
            self.import_active_pass.clone()
        };
        let current = config::get();
        self.import_busy = true;
        cx.notify();
        let task = cx.background_executor().spawn(async move {
            migration::preview_bundle(
                &current,
                bundle,
                is_legacy,
                pass.as_deref(),
                policy,
                sel,
            )
        });
        cx.spawn(async move |this, cx| {
            let res = task.await;
            let _ = this.update(cx, |v, cx| {
                v.import_busy = false;
                match res {
                    Ok(plan) => {
                        v.import_bundle_plan = Some(plan);
                    }
                    Err(e) => {
                        v.import_note = Some((
                            false,
                            tf("mig.import_parse_failed", &[("e", &format!("{e:#}"))]),
                        ));
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn confirm_bundle_import(&mut self, cx: &mut Context<Self>) {
        let Some(mut plan) = self.import_bundle_plan.take() else {
            return;
        };
        plan.selection = self.import_sel.clone();
        plan.policy = self.import_policy;
        self.import_busy = true;
        self.import_note = None;
        cx.notify();
        let task = cx
            .background_executor()
            .spawn(async move { migration::apply_bundle(plan) });
        cx.spawn(async move |this, cx| {
            let res = task.await;
            let _ = this.update(cx, |v, cx| {
                v.import_busy = false;
                match res {
                    Ok(report) => {
                        v.import_bundle = None;
                        v.import_active_pass = None;
                        v.import_skip_vault = false;
                        v.inputs.clear();
                        v.sliders.clear();
                        if report.secrets_restored > 0 {
                            v.sync_secrets_loaded = false;
                        }
                        if !report.missing_extensions.is_empty() {
                            v.pending_restore_exts = report.missing_extensions.clone();
                        }
                        v.refresh_local_backups(cx);
                        v.refresh_cred_templates(cx);
                        cx.emit(SettingsEvent::Changed("import".into()));
                        let msg = tf(
                            "mig.import_applied",
                            &[
                                ("add", &report.hosts_added),
                                ("upd", &report.hosts_updated),
                                ("sec", &report.secrets_restored),
                                ("keys", &report.keys_restored),
                            ],
                        );
                        v.import_note = Some((true, msg.clone()));
                        v.flash_notice(msg, cx);
                    }
                    Err(e) => {
                        v.import_note = Some((
                            false,
                            tf("mig.import_apply_failed", &[("e", &format!("{e:#}"))]),
                        ));
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn restore_missing_extensions(&mut self, cx: &mut Context<Self>) {
        let ids = std::mem::take(&mut self.pending_restore_exts);
        self.cat = Cat::Extensions;
        if let Some(ext_ent) = self.ext.clone() {
            ext_ent.update(cx, |m, cx| {
                let installed = m.installed_list().to_vec();
                m.enqueue_pending_with_installed(ids, installed, cx);
            });
        }
        cx.notify();
    }

    fn choose_sync_local_dir(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let rx = cx.prompt_for_paths(gpui::PathPromptOptions {
            files: false,
            directories: true,
            multiple: false,
            prompt: None,
        });
        cx.spawn_in(window, async move |this, cx| {
            let Ok(Ok(Some(paths))) = rx.await else { return };
            let Some(path) = paths.into_iter().next() else { return };
            let s = path.display().to_string();
            let _ = this.update_in(cx, |v, window, cx| {
                v.sync_local_dir
                    .update(cx, |inp, cx| inp.set_value(s.clone(), window, cx));
                let _ = config::update(|cfg| cfg.sync.local_dir = s.clone());
                v.last_synced_sync_fields.0 = s;
                cx.notify();
            });
        })
        .detach();
    }

    fn run_sync_test(&mut self, cx: &mut Context<Self>) {
        let (settings, webdav_pw, sync_pass, secrets_loaded) = self.snapshot_sync_inputs(cx);
        self.sync_busy = true;
        self.sync_status = None;
        cx.notify();
        let task = cx.background_executor().spawn(async move {
            if secrets_loaded || !webdav_pw.trim().is_empty() {
                Self::save_sync_secret_blocking(migration::SYNC_WEBDAV_PASSWORD_KEY, &webdav_pw);
            }
            if secrets_loaded || !sync_pass.trim().is_empty() {
                Self::save_sync_secret_blocking(migration::SYNC_PASSPHRASE_KEY, &sync_pass);
            }
            migration::test_sync_connection(&settings)
        });
        cx.spawn(async move |this, cx| {
            let res = task.await;
            let _ = this.update(cx, |v, cx| {
                v.sync_busy = false;
                v.sync_status = Some(match res {
                    Ok(msg) => (true, tf("mig.sync_test_ok", &[("msg", &msg)])),
                    Err(e) => (false, tf("mig.sync_test_err", &[("e", &format!("{e:#}"))])),
                });
                cx.notify();
            });
        })
        .detach();
    }

    fn run_sync_push(&mut self, cx: &mut Context<Self>) {
        let (settings, webdav_pw, sync_pass, secrets_loaded) = self.snapshot_sync_inputs(cx);
        self.sync_busy = true;
        self.sync_status = None;
        cx.notify();
        let task = cx.background_executor().spawn(async move {
            if secrets_loaded || !webdav_pw.trim().is_empty() {
                Self::save_sync_secret_blocking(migration::SYNC_WEBDAV_PASSWORD_KEY, &webdav_pw);
            }
            if secrets_loaded || !sync_pass.trim().is_empty() {
                Self::save_sync_secret_blocking(migration::SYNC_PASSPHRASE_KEY, &sync_pass);
            }
            let pass_opt = (!sync_pass.trim().is_empty()).then_some(sync_pass.as_str());
            migration::sync_push(&settings, pass_opt)
        });
        cx.spawn(async move |this, cx| {
            let res = task.await;
            let _ = this.update(cx, |v, cx| {
                v.sync_busy = false;
                v.sync_status = Some(match res {
                    Ok(hash) => {
                        let short: String = hash.chars().take(12).collect();
                        (true, tf("mig.sync_push_ok", &[("hash", &short)]))
                    }
                    Err(e) => (false, tf("mig.sync_push_err", &[("e", &format!("{e:#}"))])),
                });
                cx.notify();
            });
        })
        .detach();
    }

    fn run_sync_pull_preview(&mut self, cx: &mut Context<Self>) {
        let (settings, webdav_pw, sync_pass, secrets_loaded) = self.snapshot_sync_inputs(cx);
        let policy = self.sync_policy;
        self.sync_busy = true;
        self.sync_status = None;
        cx.notify();
        let task = cx.background_executor().spawn(async move {
            if secrets_loaded || !webdav_pw.trim().is_empty() {
                Self::save_sync_secret_blocking(migration::SYNC_WEBDAV_PASSWORD_KEY, &webdav_pw);
            }
            if secrets_loaded || !sync_pass.trim().is_empty() {
                Self::save_sync_secret_blocking(migration::SYNC_PASSPHRASE_KEY, &sync_pass);
            }
            let pass_opt = (!sync_pass.trim().is_empty()).then_some(sync_pass.as_str());
            let plan = migration::sync_pull_preview(&settings, pass_opt, policy)?;
            let resolved_pass = if !sync_pass.trim().is_empty() {
                Some(sync_pass)
            } else {
                let stored = Self::read_sync_secret_blocking(migration::SYNC_PASSPHRASE_KEY);
                (!stored.trim().is_empty()).then_some(stored)
            };
            Ok::<(Option<migration::BundleImportPlan>, Option<String>), anyhow::Error>((
                plan,
                resolved_pass,
            ))
        });
        cx.spawn(async move |this, cx| {
            let res = task.await;
            let _ = this.update(cx, |v, cx| {
                v.sync_busy = false;
                match res {
                    Ok((Some(plan), resolved_pass)) => {
                        v.import_bundle = Some((plan.bundle.clone(), plan.preview.is_legacy_toml));
                        v.import_policy = plan.policy;
                        v.import_sel = plan.selection.clone();
                        v.import_skip_vault = false;
                        v.import_active_pass = if !plan.preview.vault_locked {
                            resolved_pass
                        } else {
                            None
                        };
                        v.import_bundle_plan = Some(plan);
                        v.import_note = Some((true, t("mig.sync_pull_loaded").to_string()));
                        v.sync_status = Some((true, t("mig.sync_pull_loaded").to_string()));
                    }
                    Ok((None, _)) => {
                        v.sync_status = Some((true, t("mig.sync_pull_empty").to_string()));
                    }
                    Err(e) => {
                        v.sync_status = Some((
                            false,
                            tf("mig.sync_pull_err", &[("e", &format!("{e:#}"))]),
                        ));
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn run_sync_now(&mut self, cx: &mut Context<Self>) {
        let (settings, webdav_pw, sync_pass, secrets_loaded) = self.snapshot_sync_inputs(cx);
        let policy = self.sync_policy;
        self.sync_busy = true;
        self.sync_status = None;
        cx.notify();
        let task = cx.background_executor().spawn(async move {
            if secrets_loaded || !webdav_pw.trim().is_empty() {
                Self::save_sync_secret_blocking(migration::SYNC_WEBDAV_PASSWORD_KEY, &webdav_pw);
            }
            if secrets_loaded || !sync_pass.trim().is_empty() {
                Self::save_sync_secret_blocking(migration::SYNC_PASSPHRASE_KEY, &sync_pass);
            }
            let pass_opt = (!sync_pass.trim().is_empty()).then_some(sync_pass.as_str());
            migration::sync_now(&settings, pass_opt, policy)
        });
        cx.spawn(async move |this, cx| {
            let res = task.await;
            let _ = this.update(cx, |v, cx| {
                v.sync_busy = false;
                match res {
                    Ok(report) => {
                        let mut parts: Vec<String> = Vec::new();
                        if report.pulled {
                            parts.push(tf(
                                "mig.sync_now_pulled",
                                &[
                                    ("add", &report.hosts_added),
                                    ("upd", &report.hosts_updated),
                                    ("sec", &report.secrets_restored),
                                ],
                            ));
                        }
                        if report.pushed {
                            parts.push(t("mig.sync_now_pushed").to_string());
                        }
                        let detail = if parts.is_empty() {
                            t("mig.sync_now_uptodate").to_string()
                        } else {
                            parts.join(" · ")
                        };
                        if !report.missing_extensions.is_empty() {
                            v.pending_restore_exts = report.missing_extensions.clone();
                        }
                        if report.pulled {
                            v.inputs.clear();
                            v.sliders.clear();
                            if report.secrets_restored > 0 {
                                v.sync_secrets_loaded = false;
                            }
                            v.refresh_local_backups(cx);
                            v.refresh_cred_templates(cx);
                            cx.emit(SettingsEvent::Changed("sync".into()));
                        }
                        let msg = tf("mig.sync_now_done", &[("detail", &detail)]);
                        v.sync_status = Some((true, msg.clone()));
                        v.flash_notice(msg, cx);
                    }
                    Err(e) => {
                        v.sync_status = Some((
                            false,
                            tf("mig.sync_now_err", &[("e", &format!("{e:#}"))]),
                        ));
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn create_backup_now(&mut self, cx: &mut Context<Self>) {
        if self.backup_busy {
            return;
        }
        self.backup_busy = true;
        let settings = config::get();
        let export_pw = self.export_pass.read(cx).value().to_string();
        let sync_pw = self.sync_passphrase.read(cx).value().to_string();
        let pass = if !export_pw.trim().is_empty() {
            Some(export_pw)
        } else if !sync_pw.trim().is_empty() {
            Some(sync_pw)
        } else {
            None
        };
        cx.notify();
        let task = cx.background_executor().spawn(async move {
            let path = migration::create_manual_backup(&settings, pass.as_deref())?;
            let list = migration::list_local_backups();
            Ok::<(std::path::PathBuf, Vec<ssh_term_proto::sync_vault::BackupEntry>), anyhow::Error>((
                path, list,
            ))
        });
        cx.spawn(async move |this, cx| {
            let res = task.await;
            let _ = this.update(cx, |v, cx| {
                v.backup_busy = false;
                match res {
                    Ok((p, list)) => {
                        v.local_backups = list;
                        let fname = p
                            .file_name()
                            .and_then(|n| n.to_str())
                            .unwrap_or("backup");
                        v.flash_notice(tf("mig.backup_created", &[("file", &fname)]), cx);
                    }
                    Err(e) => {
                        v.notice = Some(tf("mig.backup_failed", &[("e", &format!("{e:#}"))]));
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn policy_label(policy: config::ConflictPolicy) -> &'static str {
        match policy {
            config::ConflictPolicy::MergeKeepLocal => t("mig.policy_merge"),
            config::ConflictPolicy::OverwriteIncoming => t("mig.policy_overwrite"),
            config::ConflictPolicy::SkipExisting => t("mig.policy_skip"),
        }
    }

    fn policy_desc(policy: config::ConflictPolicy) -> &'static str {
        match policy {
            config::ConflictPolicy::MergeKeepLocal => t("mig.policy_merge_desc"),
            config::ConflictPolicy::OverwriteIncoming => t("mig.policy_overwrite_desc"),
            config::ConflictPolicy::SkipExisting => t("mig.policy_skip_desc"),
        }
    }

    fn backend_label(kind: &str) -> &'static str {
        match kind.trim().to_ascii_lowercase().as_str() {
            "local_dir" => t("mig.backend_local_dir"),
            "webdav" => t("mig.backend_webdav"),
            "git" => t("mig.backend_git"),
            _ => t("mig.backend_off"),
        }
    }

    fn render_policy_dropdown(
        &self,
        id_prefix: &'static str,
        current: config::ConflictPolicy,
        open: bool,
        anchor: Rc<Cell<Option<gpui::Bounds<gpui::Pixels>>>>,
        on_toggle: impl Fn(&mut Self, &mut Context<Self>) + 'static,
        on_close: impl Fn(&mut Self, &mut Context<Self>) + 'static,
        on_pick: impl Fn(&mut Self, config::ConflictPolicy, &mut Context<Self>) + 'static + Clone,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let th = cur();
        let rec = anchor.clone();
        let mut wrap = div().relative().w_full().child(
            div()
                .on_children_prepainted(move |bounds, _, _| {
                    if let Some(b) = bounds.first().copied() {
                        rec.set(Some(b));
                    }
                })
                .child(
                    ui::select_trigger(
                        SharedString::from(format!("{id_prefix}-trigger")),
                        Self::policy_label(current),
                        open,
                        false,
                    )
                    .on_click(cx.listener(move |this, _, _, cx| {
                        on_toggle(this, cx);
                    })),
                ),
        );
        if open {
            let b = anchor.get().unwrap_or_default();
            let menu_w = f32::from(b.size.width).max(260.);
            let opts = [
                config::ConflictPolicy::MergeKeepLocal,
                config::ConflictPolicy::OverwriteIncoming,
                config::ConflictPolicy::SkipExisting,
            ];
            let mut pop = ui::popover()
                .id(SharedString::from(format!("{id_prefix}-menu")))
                .occlude()
                .w(px(menu_w))
                .p(px(5.))
                .flex()
                .flex_col()
                .gap(px(2.))
                .on_mouse_down_out(cx.listener(move |this, _, _, cx| {
                    on_close(this, cx);
                }));
            for (idx, pol) in opts.into_iter().enumerate() {
                let active = pol == current;
                let pick = on_pick.clone();
                pop = pop.child(
                    div()
                        .id((SharedString::from(format!("{id_prefix}-opt")), idx))
                        .px(px(8.))
                        .py(px(6.))
                        .rounded(px(ui::R_SM))
                        .cursor_pointer()
                        .flex()
                        .items_start()
                        .gap(px(8.))
                        .when(active, |d| d.bg(crate::theme::selected_bg()))
                        .when(!active, |d| d.hover(|s| s.bg(crate::theme::hover_bg())))
                        .on_click(cx.listener(move |this, _, _, cx| {
                            pick(this, pol, cx);
                        }))
                        .child(
                            div()
                                .pt(px(2.))
                                .w(px(ui::IC_XS))
                                .flex_shrink_0()
                                .when(active, |d| {
                                    d.child(icon(IconName::Check, ui::IC_XS, c(th.accent)))
                                }),
                        )
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .flex()
                                .flex_col()
                                .gap(px(1.))
                                .child(
                                    div()
                                        .text_size(px(ui::fs_small()))
                                        .font_weight(if active {
                                            FontWeight::MEDIUM
                                        } else {
                                            FontWeight::NORMAL
                                        })
                                        .text_color(if active {
                                            c(th.accent)
                                        } else {
                                            c(th.text)
                                        })
                                        .child(Self::policy_label(pol)),
                                )
                                .child(
                                    div()
                                        .text_size(px(ui::fs_caption()))
                                        .text_color(c(th.overlay1))
                                        .whitespace_normal()
                                        .child(Self::policy_desc(pol)),
                                ),
                        ),
                );
            }
            wrap = wrap.child(
                gpui::deferred(
                    gpui::anchored()
                        .anchor(gpui::Anchor::TopLeft)
                        .position(gpui::point(b.left(), b.bottom() + px(4.)))
                        .snap_to_window_with_margin(px(ui::EDGE_MARGIN))
                        .child(pop),
                )
                .with_priority(4),
            );
        }
        wrap.into_any_element()
    }

    fn sync_extra(&mut self, window: &mut Window, cx: &mut Context<Self>) -> AnyElement {
        if !self.backups_loaded || (!self.sync_secrets_loaded && !self.sync_secrets_loading) {
            self.ensure_sync_loaded(window, cx);
        }
        let th = cur();
        let cfg = config::get();
        let sync_cfg = &cfg.sync;
        let cur_fields = Self::sync_fields_tuple(sync_cfg);
        if cur_fields != self.last_synced_sync_fields {
            let (ld, wu, wuser, gurl, gbr) = cur_fields.clone();
            self.last_synced_sync_fields = cur_fields;
            self.sync_local_dir
                .update(cx, |i, cx| i.set_value(ld, window, cx));
            self.sync_webdav_url
                .update(cx, |i, cx| i.set_value(wu, window, cx));
            self.sync_webdav_user
                .update(cx, |i, cx| i.set_value(wuser, window, cx));
            self.sync_git_url
                .update(cx, |i, cx| i.set_value(gurl, window, cx));
            self.sync_git_branch
                .update(cx, |i, cx| i.set_value(gbr, window, cx));
        }
        let card_base = || {
            div()
                .w_full()
                .p_4()
                .rounded(px(ui::R_LG))
                .bg(crate::theme::settings_group_bg())
                .border_1()
                .border_color(crate::theme::divider())
                .flex()
                .flex_col()
                .gap_3()
        };
        let form_label = |lbl: &'static str| {
            div()
                .w(px(124.))
                .flex_shrink_0()
                .text_size(px(ui::fs_small()))
                .text_color(c(th.subtext))
                .child(lbl)
        };

        let mut root = div().flex().flex_col().gap_4().mt_1();

        // ---- P0-3 Cross-Platform Missing Extension Restore Banner ----
        if !self.pending_restore_exts.is_empty() {
            let count = self.pending_restore_exts.len();
            let mut badges = div().flex().flex_wrap().gap(px(6.));
            for id in &self.pending_restore_exts {
                badges = badges.child(
                    div()
                        .px(px(8.))
                        .py(px(2.))
                        .rounded(px(ui::R_SM))
                        .bg(crate::theme::selected_bg())
                        .text_size(px(ui::fs_caption()))
                        .font_family(ui::mono_family())
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(c(th.accent))
                        .child(id.clone()),
                );
            }
            root = root.child(
                div()
                    .w_full()
                    .p_4()
                    .rounded(px(ui::R_LG))
                    .bg(crate::theme::selected_bg())
                    .border_1()
                    .border_color(c(th.accent).opacity(0.4))
                    .flex()
                    .flex_col()
                    .gap_2()
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap_2()
                            .child(icon(IconName::Puzzle, ui::IC_MD, c(th.accent)))
                            .child(
                                div()
                                    .text_size(px(ui::fs_body()))
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .text_color(c(th.text))
                                    .child(tf("mig.missing_ext_title", &[("n", &count)])),
                            ),
                    )
                    .child(
                        div()
                            .text_size(px(ui::fs_small()))
                            .text_color(c(th.subtext))
                            .whitespace_normal()
                            .child(t("mig.missing_ext_desc")),
                    )
                    .child(badges)
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap_2()
                            .pt_1()
                            .child(
                                ui::button(
                                    "mig-restore-exts",
                                    tf("mig.restore_ext_btn", &[("n", &count)]),
                                    1,
                                )
                                .on_click(cx.listener(|this, _, _, cx| {
                                    this.restore_missing_extensions(cx);
                                })),
                            )
                            .child(
                                ui::button("mig-restore-dismiss", t("mig.dismiss"), 0).on_click(
                                    cx.listener(|this, _, _, cx| {
                                        this.pending_restore_exts.clear();
                                        cx.notify();
                                    }),
                                ),
                            ),
                    ),
            );
        }

        // ===================================================================
        // Card 1: Encrypted Migration Bundle (.shellax-bundle) Export & Import
        // ===================================================================
        let export_toggle = |id: &'static str,
                             label: &'static str,
                             checked: bool,
                             on_click: Box<dyn Fn(&mut Self, &bool, &mut Context<Self>)>| {
            div()
                .flex()
                .items_center()
                .justify_between()
                .gap_3()
                .py(px(3.))
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .text_size(px(ui::fs_small()))
                        .text_color(c(th.text))
                        .whitespace_normal()
                        .child(label),
                )
                .child(
                    Switch::new(id)
                        .checked(checked)
                        .on_click(cx.listener(move |this, on: &bool, _, cx| {
                            on_click(this, on, cx);
                        })),
                )
        };

        let export_btns = div()
            .flex()
            .flex_wrap()
            .items_center()
            .gap_2()
            .child(if self.import_busy {
                ui::button_disabled("mig-export-bundle", t("mig.sync_working"), 1)
                    .into_any_element()
            } else {
                ui::button("mig-export-bundle", t("mig.export_bundle_btn"), 1)
                    .on_click(cx.listener(|this, _, _, cx| this.export_encrypted_bundle(cx)))
                    .into_any_element()
            })
            .child(
                ui::button("mig-export-toml", t("mig.export_toml_btn"), 0)
                    .on_click(cx.listener(|this, _, _, cx| this.export_plain_toml_config(cx))),
            );

        let mut card1 = card_base()
            .child(
                div()
                    .flex()
                    .flex_col()
                    .gap(px(2.))
                    .child(
                        div()
                            .text_size(px(ui::fs_body()))
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(c(th.text))
                            .child(t("mig.bundle_title")),
                    )
                    .child(
                        div()
                            .text_size(px(ui::fs_small()))
                            .text_color(c(th.subtext))
                            .whitespace_normal()
                            .child(t("mig.bundle_desc")),
                    ),
            )
            // Export subsection
            .child(
                div()
                    .pt_2()
                    .border_t_1()
                    .border_color(crate::theme::divider())
                    .flex()
                    .flex_col()
                    .gap_2()
                    .child(
                        div()
                            .text_size(px(ui::fs_small()))
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(c(th.subtext))
                            .child(t("mig.export_section")),
                    )
                    .child(export_toggle(
                        "mig-opt-secrets",
                        t("mig.opt_secrets"),
                        self.export_include_secrets,
                        Box::new(|this, on, cx| {
                            this.export_include_secrets = *on;
                            cx.notify();
                        }),
                    ))
                    .child(export_toggle(
                        "mig-opt-privkeys",
                        t("mig.opt_private_keys"),
                        self.export_include_private_keys,
                        Box::new(|this, on, cx| {
                            this.export_include_private_keys = *on;
                            cx.notify();
                        }),
                    ))
                    .child(export_toggle(
                        "mig-opt-exts",
                        t("mig.opt_extensions"),
                        self.export_include_extensions,
                        Box::new(|this, on, cx| {
                            this.export_include_extensions = *on;
                            cx.notify();
                        }),
                    ))
                    .child(export_toggle(
                        "mig-opt-extras",
                        t("mig.opt_extras"),
                        self.export_include_extras,
                        Box::new(|this, on, cx| {
                            this.export_include_extras = *on;
                            cx.notify();
                        }),
                    ))
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap_3()
                            .pt_1()
                            .child(form_label(t("mig.passphrase_label")))
                            .child(
                                div()
                                    .flex_1()
                                    .min_w_0()
                                    .child(ui::text_field(&self.export_pass, false).mask_toggle()),
                            ),
                    )
                    .child(div().pt_1().child(export_btns)),
            )
            // Import subsection
            .child(
                div()
                    .pt_2()
                    .border_t_1()
                    .border_color(crate::theme::divider())
                    .flex()
                    .flex_col()
                    .gap_2()
                    .child(
                        div()
                            .text_size(px(ui::fs_small()))
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(c(th.subtext))
                            .child(t("mig.import_section")),
                    )
                    .child(
                        div().flex().items_center().gap_2().child(if self.import_busy {
                            ui::button_disabled("mig-import-open", t("mig.sync_working"), 0)
                                .into_any_element()
                        } else {
                            ui::button("mig-import-open", t("mig.import_btn"), 0)
                                .on_click(cx.listener(|this, _, _, cx| this.import_bundle_file(cx)))
                                .into_any_element()
                        }),
                    ),
            );

        // Inline Vault Unlock Panel OR Structured Import Preview Panel
        if let Some(plan) = &self.import_bundle_plan {
            let preview = &plan.preview;
            if preview.vault_locked && !self.import_skip_vault {
                card1 = card1.child(
                    div()
                        .p_3()
                        .rounded(px(ui::R_MD))
                        .bg(crate::theme::sub_bg())
                        .border_1()
                        .border_color(c(th.warning).opacity(0.45))
                        .flex()
                        .flex_col()
                        .gap_2()
                        .child(
                            div()
                                .flex()
                                .items_center()
                                .gap_2()
                                .child(icon(IconName::KeyRound, ui::IC_SM, c(th.warning)))
                                .child(
                                    div()
                                        .text_size(px(ui::fs_body()))
                                        .font_weight(FontWeight::SEMIBOLD)
                                        .text_color(c(th.text))
                                        .child(t("mig.unlock_title")),
                                ),
                        )
                        .child(
                            div()
                                .text_size(px(ui::fs_small()))
                                .text_color(c(th.subtext))
                                .whitespace_normal()
                                .child(t("mig.unlock_desc")),
                        )
                        .child(
                            div()
                                .flex()
                                .flex_wrap()
                                .items_center()
                                .gap_2()
                                .child(
                                    div().flex_1().min_w(px(200.)).child(
                                        ui::text_field(&self.import_unlock_pass, false)
                                            .mask_toggle(),
                                    ),
                                )
                                .child(
                                    ui::button("mig-unlock-go", t("mig.unlock_btn"), 1).on_click(
                                        cx.listener(|this, _, _, cx| {
                                            this.unlock_import_bundle(cx);
                                        }),
                                    ),
                                )
                                .child(
                                    ui::button("mig-unlock-skip", t("mig.skip_secrets_btn"), 0)
                                        .on_click(cx.listener(|this, _, _, cx| {
                                            this.import_skip_vault = true;
                                            this.import_sel.secrets = false;
                                            this.import_sel.private_keys = false;
                                            cx.notify();
                                        })),
                                )
                                .child(
                                    ui::button("mig-unlock-cancel", t("ui.cancel"), 3).on_click(
                                        cx.listener(|this, _, _, cx| {
                                            this.import_bundle = None;
                                            this.import_bundle_plan = None;
                                            this.import_active_pass = None;
                                            this.import_skip_vault = false;
                                            cx.notify();
                                        }),
                                    ),
                                ),
                        ),
                );
            } else {
                let metric_row = |k: &'static str, v: String| {
                    div()
                        .flex()
                        .items_center()
                        .justify_between()
                        .gap_3()
                        .py(px(2.))
                        .child(
                            div()
                                .text_size(px(ui::fs_small()))
                                .text_color(c(th.subtext))
                                .child(k),
                        )
                        .child(
                            div()
                                .text_size(px(ui::fs_small()))
                                .font_weight(FontWeight::MEDIUM)
                                .text_color(c(th.text))
                                .child(v),
                        )
                };

                let hosts_val = match &preview.config_plan {
                    Some(cp) => format!(
                        "+{} / ~{} / ={}",
                        cp.added_hosts, cp.updated_hosts, cp.kept_hosts
                    ),
                    None => "—".into(),
                };
                let links_val = match &preview.config_plan {
                    Some(cp) => format!(
                        "+{} / ~{} / ={}",
                        cp.added_links, cp.updated_links, cp.kept_links
                    ),
                    None => "—".into(),
                };
                let extras_val = format!(
                    "{} / {} / {}",
                    if preview.snippets_present { "✓" } else { "—" },
                    if preview.forwards_present { "✓" } else { "—" },
                    if preview.context_menu_present { "✓" } else { "—" },
                );
                let assets_val = format!(
                    "{} / {} / {}",
                    preview.queries_count, preview.themes_count, preview.agents_count
                );
                let vault_val = if preview.vault_locked {
                    t("mig.metric_vault_locked").to_string()
                } else {
                    format!(
                        "{} / {}",
                        preview.secrets_count, preview.private_keys_count
                    )
                };
                let exts_val = if preview.missing_extensions.is_empty() {
                    tf("mig.metric_exts_all_ok", &[("total", &preview.total_extensions)])
                } else {
                    tf(
                        "mig.metric_exts_missing",
                        &[
                            ("total", &preview.total_extensions),
                            ("missing", &preview.missing_extensions.len()),
                        ],
                    )
                };
                let badge_lbl = if preview.is_legacy_toml {
                    t("mig.preview_legacy_badge")
                } else {
                    t("mig.preview_bundle_badge")
                };
                let source_meta = tf(
                    "mig.preview_source_meta",
                    &[
                        ("os", &preview.manifest.source_os),
                        ("ver", &preview.manifest.app_version),
                        (
                            "ts",
                            &preview
                                .manifest
                                .created_at
                                .chars()
                                .take(19)
                                .collect::<String>(),
                        ),
                    ],
                );

                // Module toggle chips (11 flags of ImportModuleSelection)
                let sel = self.import_sel.clone();
                let mod_items: [(&'static str, &'static str, bool); 11] = [
                    ("hosts", t("mig.mod_hosts"), sel.hosts),
                    ("links", t("mig.mod_links"), sel.links),
                    ("preferences", t("mig.mod_preferences"), sel.preferences),
                    ("credentials", t("mig.mod_credentials"), sel.credentials),
                    ("snippets", t("mig.mod_snippets"), sel.snippets),
                    ("forwards", t("mig.mod_forwards"), sel.forwards),
                    ("queries", t("mig.mod_queries"), sel.queries),
                    ("themes", t("mig.mod_themes"), sel.themes),
                    ("extensions", t("mig.mod_extensions"), sel.extensions),
                    ("secrets", t("mig.mod_secrets"), sel.secrets),
                    ("private_keys", t("mig.mod_private_keys"), sel.private_keys),
                ];
                let mut mod_chips = div().flex().flex_wrap().gap(px(6.));
                for (mi, (key, lbl, active)) in mod_items.into_iter().enumerate() {
                    let locked_secret_chip =
                        preview.vault_locked && (key == "secrets" || key == "private_keys");
                    mod_chips = mod_chips.child(
                        div()
                            .id(("mig-mod-chip", mi))
                            .px(px(9.))
                            .py(px(4.))
                            .rounded(px(ui::R_SM))
                            .border_1()
                            .border_color(if active && !locked_secret_chip {
                                c(th.accent).opacity(0.45)
                            } else {
                                crate::theme::divider()
                            })
                            .when(active && !locked_secret_chip, |d| {
                                d.bg(crate::theme::selected_bg())
                            })
                            .when(!active || locked_secret_chip, |d| {
                                d.bg(c(th.surface0))
                            })
                            .when(!locked_secret_chip, |d| {
                                d.cursor_pointer()
                                    .hover(|s| s.bg(crate::theme::hover_bg()))
                                    .on_click(cx.listener(move |this, _, _, cx| {
                                        match key {
                                            "hosts" => this.import_sel.hosts = !this.import_sel.hosts,
                                            "links" => this.import_sel.links = !this.import_sel.links,
                                            "preferences" => {
                                                this.import_sel.preferences =
                                                    !this.import_sel.preferences
                                            }
                                            "credentials" => {
                                                this.import_sel.credentials =
                                                    !this.import_sel.credentials
                                            }
                                            "snippets" => {
                                                this.import_sel.snippets = !this.import_sel.snippets
                                            }
                                            "forwards" => {
                                                this.import_sel.forwards = !this.import_sel.forwards
                                            }
                                            "queries" => {
                                                this.import_sel.queries = !this.import_sel.queries
                                            }
                                            "themes" => {
                                                this.import_sel.themes = !this.import_sel.themes
                                            }
                                            "extensions" => {
                                                this.import_sel.extensions =
                                                    !this.import_sel.extensions
                                            }
                                            "secrets" => {
                                                this.import_sel.secrets = !this.import_sel.secrets
                                            }
                                            "private_keys" => {
                                                this.import_sel.private_keys =
                                                    !this.import_sel.private_keys
                                            }
                                            _ => {}
                                        }
                                        if matches!(key, "hosts" | "links" | "preferences") {
                                            this.recompute_import_preview(cx);
                                        } else {
                                            cx.notify();
                                        }
                                    }))
                            })
                            .flex()
                            .items_center()
                            .gap(px(5.))
                            .when(active && !locked_secret_chip, |d| {
                                d.child(icon(IconName::Check, ui::IC_XS, c(th.accent)))
                            })
                            .child(
                                div()
                                    .text_size(px(ui::fs_caption()))
                                    .font_weight(if active && !locked_secret_chip {
                                        FontWeight::MEDIUM
                                    } else {
                                        FontWeight::NORMAL
                                    })
                                    .text_color(if locked_secret_chip {
                                        c(th.overlay0)
                                    } else if active {
                                        c(th.accent)
                                    } else {
                                        c(th.subtext)
                                    })
                                    .child(lbl),
                            ),
                    );
                }

                let policy_dropdown = self.render_policy_dropdown(
                    "mig-import-policy",
                    self.import_policy,
                    self.import_policy_dropdown,
                    self.import_policy_anchor.clone(),
                    |this, cx| {
                        this.import_policy_dropdown = !this.import_policy_dropdown;
                        this.sync_backend_dropdown = false;
                        this.sync_policy_dropdown = false;
                        cx.notify();
                    },
                    |this, cx| {
                        this.import_policy_dropdown = false;
                        cx.notify();
                    },
                    |this, pol, cx| {
                        this.import_policy_dropdown = false;
                        if this.import_policy != pol {
                            this.import_policy = pol;
                            this.recompute_import_preview(cx);
                        } else {
                            cx.notify();
                        }
                    },
                    cx,
                );

                let mut preview_box = div()
                    .p_3()
                    .rounded(px(ui::R_MD))
                    .bg(crate::theme::sub_bg())
                    .border_1()
                    .border_color(crate::theme::divider())
                    .flex()
                    .flex_col()
                    .gap_2()
                    .child(
                        div()
                            .flex()
                            .flex_wrap()
                            .items_center()
                            .justify_between()
                            .gap_2()
                            .child(
                                div()
                                    .flex()
                                    .items_center()
                                    .gap_2()
                                    .child(
                                        div()
                                            .text_size(px(ui::fs_body()))
                                            .font_weight(FontWeight::SEMIBOLD)
                                            .text_color(c(th.text))
                                            .child(t("mig.preview_title")),
                                    )
                                    .child(
                                        div()
                                            .px(px(6.))
                                            .py(px(1.))
                                            .rounded(px(ui::R_SM))
                                            .bg(crate::theme::selected_bg())
                                            .text_size(px(ui::fs_caption()))
                                            .font_weight(FontWeight::MEDIUM)
                                            .text_color(c(th.accent))
                                            .child(badge_lbl),
                                    ),
                            )
                            .child(
                                div()
                                    .text_size(px(ui::fs_caption()))
                                    .text_color(c(th.overlay1))
                                    .child(source_meta),
                            ),
                    )
                    .child(
                        div()
                            .flex()
                            .flex_col()
                            .gap(px(2.))
                            .py_1()
                            .border_t_1()
                            .border_b_1()
                            .border_color(crate::theme::divider())
                            .child(metric_row(t("mig.metric_hosts"), hosts_val))
                            .child(metric_row(t("mig.metric_links"), links_val))
                            .child(metric_row(
                                t("mig.metric_creds"),
                                preview.credentials_count.to_string(),
                            ))
                            .child(metric_row(t("mig.metric_extras"), extras_val))
                            .child(metric_row(t("mig.metric_assets"), assets_val))
                            .child(metric_row(t("mig.metric_vault"), vault_val))
                            .child(metric_row(t("mig.metric_exts"), exts_val)),
                    );

                if let Some(cp) = &preview.config_plan {
                    if !cp.setting_changes.is_empty() {
                        let shown: Vec<String> =
                            cp.setting_changes.iter().take(8).cloned().collect();
                        preview_box = preview_box.child(
                            div()
                                .p_2()
                                .rounded(px(ui::R_SM))
                                .bg(c(th.surface0))
                                .text_size(px(ui::fs_caption()))
                                .font_family(ui::mono_family())
                                .text_color(c(th.subtext))
                                .whitespace_normal()
                                .child(shown.join("\n")),
                        );
                    }
                }

                if !preview.missing_extensions.is_empty() {
                    let mut miss_row = div().flex().flex_wrap().items_center().gap(px(6.));
                    for id in &preview.missing_extensions {
                        miss_row = miss_row.child(
                            div()
                                .px(px(7.))
                                .py(px(2.))
                                .rounded(px(ui::R_SM))
                                .bg(crate::theme::selected_bg())
                                .text_size(px(ui::fs_caption()))
                                .font_family(ui::mono_family())
                                .font_weight(FontWeight::MEDIUM)
                                .text_color(c(th.accent))
                                .child(id.clone()),
                        );
                    }
                    preview_box = preview_box.child(miss_row);
                }

                preview_box = preview_box
                    .child(
                        div()
                            .flex()
                            .flex_col()
                            .gap(px(6.))
                            .pt_1()
                            .child(
                                div()
                                    .text_size(px(ui::fs_caption()))
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .text_color(c(th.subtext))
                                    .child(t("mig.modules_label")),
                            )
                            .child(mod_chips),
                    )
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap_3()
                            .pt_1()
                            .child(form_label(t("mig.policy_label")))
                            .child(div().flex_1().min_w_0().child(policy_dropdown)),
                    )
                    .child(
                        div()
                            .flex()
                            .flex_wrap()
                            .items_center()
                            .gap_2()
                            .pt_2()
                            .child(if self.import_busy {
                                ui::button_disabled(
                                    "mig-import-confirm",
                                    t("mig.sync_working"),
                                    1,
                                )
                                .into_any_element()
                            } else {
                                ui::button(
                                    "mig-import-confirm",
                                    t("mig.confirm_import_btn"),
                                    1,
                                )
                                .on_click(
                                    cx.listener(|this, _, _, cx| this.confirm_bundle_import(cx)),
                                )
                                .into_any_element()
                            })
                            .child(
                                ui::button("mig-import-cancel", t("ui.cancel"), 0).on_click(
                                    cx.listener(|this, _, _, cx| {
                                        this.import_bundle = None;
                                        this.import_bundle_plan = None;
                                        this.import_active_pass = None;
                                        this.import_skip_vault = false;
                                        this.import_policy_dropdown = false;
                                        cx.notify();
                                    }),
                                ),
                            ),
                    );

                card1 = card1.child(preview_box);
            }
        }

        if let Some((ok, msg)) = &self.import_note {
            card1 = card1.child(
                div()
                    .text_size(px(ui::fs_small()))
                    .text_color(if *ok { c(th.success) } else { c(th.error) })
                    .whitespace_normal()
                    .child(msg.clone()),
            );
        }

        root = root.child(card1);

        // ===================================================================
        // Card 2: Cross-Device E2EE Sync
        // ===================================================================
        let backend_kind = sync_cfg.kind.trim().to_ascii_lowercase();
        let backend_key = match backend_kind.as_str() {
            "local_dir" | "webdav" | "git" => backend_kind.as_str(),
            _ => "off",
        };
        let backend_open = self.sync_backend_dropdown;
        let backend_rec = self.sync_backend_anchor.clone();
        let mut backend_select = div().relative().w_full().child(
            div()
                .on_children_prepainted(move |bounds, _, _| {
                    if let Some(b) = bounds.first().copied() {
                        backend_rec.set(Some(b));
                    }
                })
                .child(
                    ui::select_trigger(
                        "mig-sync-backend-trigger",
                        Self::backend_label(backend_key),
                        backend_open,
                        backend_key == "off",
                    )
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.sync_backend_dropdown = !this.sync_backend_dropdown;
                        this.import_policy_dropdown = false;
                        this.sync_policy_dropdown = false;
                        cx.notify();
                    })),
                ),
        );
        if backend_open {
            let b = self.sync_backend_anchor.get().unwrap_or_default();
            let menu_w = f32::from(b.size.width).max(280.);
            let backend_opts = [
                ("off", t("mig.backend_off")),
                ("local_dir", t("mig.backend_local_dir")),
                ("webdav", t("mig.backend_webdav")),
                ("git", t("mig.backend_git")),
            ];
            let mut pop = ui::popover()
                .id("mig-sync-backend-menu")
                .occlude()
                .w(px(menu_w))
                .p(px(5.))
                .flex()
                .flex_col()
                .gap(px(2.))
                .on_mouse_down_out(cx.listener(|this, _, _, cx| {
                    this.sync_backend_dropdown = false;
                    cx.notify();
                }));
            for (idx, (val, lbl)) in backend_opts.into_iter().enumerate() {
                let active = val == backend_key;
                pop = pop.child(
                    div()
                        .id(("mig-sync-backend-opt", idx))
                        .px(px(8.))
                        .py(px(6.))
                        .rounded(px(ui::R_SM))
                        .cursor_pointer()
                        .flex()
                        .items_center()
                        .gap(px(8.))
                        .when(active, |d| d.bg(crate::theme::selected_bg()))
                        .when(!active, |d| d.hover(|s| s.bg(crate::theme::hover_bg())))
                        .on_click(cx.listener(move |this, _, _, cx| {
                            this.sync_backend_dropdown = false;
                            let next = val.to_string();
                            if config::get().sync.kind != next {
                                let _ = config::update(|s| s.sync.kind = next);
                            }
                            cx.notify();
                        }))
                        .child(
                            div()
                                .w(px(ui::IC_XS))
                                .flex_shrink_0()
                                .when(active, |d| {
                                    d.child(icon(IconName::Check, ui::IC_XS, c(th.accent)))
                                }),
                        )
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .text_size(px(ui::fs_small()))
                                .font_weight(if active {
                                    FontWeight::MEDIUM
                                } else {
                                    FontWeight::NORMAL
                                })
                                .text_color(if active { c(th.accent) } else { c(th.text) })
                                .child(lbl),
                        ),
                );
            }
            backend_select = backend_select.child(
                gpui::deferred(
                    gpui::anchored()
                        .anchor(gpui::Anchor::TopLeft)
                        .position(gpui::point(b.left(), b.bottom() + px(4.)))
                        .snap_to_window_with_margin(px(ui::EDGE_MARGIN))
                        .child(pop),
                )
                .with_priority(4),
            );
        }

        let mut card2 = card_base()
            .child(
                div()
                    .flex()
                    .flex_col()
                    .gap(px(2.))
                    .child(
                        div()
                            .text_size(px(ui::fs_body()))
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(c(th.text))
                            .child(t("mig.sync_title")),
                    )
                    .child(
                        div()
                            .text_size(px(ui::fs_small()))
                            .text_color(c(th.subtext))
                            .whitespace_normal()
                            .child(t("mig.sync_desc")),
                    ),
            )
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap_3()
                    .child(form_label(t("mig.backend_label")))
                    .child(div().flex_1().min_w_0().child(backend_select)),
            );

        // Dynamic backend fields
        match backend_key {
            "local_dir" => {
                card2 = card2.child(
                    div()
                        .flex()
                        .items_center()
                        .gap_3()
                        .child(form_label(t("mig.local_dir_label")))
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .child(ui::text_field(&self.sync_local_dir, false)),
                        )
                        .child(
                            ui::button("mig-sync-pick-dir", t("mig.choose_dir"), 0).on_click(
                                cx.listener(|this, _, window, cx| {
                                    this.choose_sync_local_dir(window, cx);
                                }),
                            ),
                        ),
                );
            }
            "webdav" => {
                card2 = card2
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap_3()
                            .child(form_label(t("mig.webdav_url_label")))
                            .child(
                                div()
                                    .flex_1()
                                    .min_w_0()
                                    .child(ui::text_field(&self.sync_webdav_url, false)),
                            ),
                    )
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap_3()
                            .child(form_label(t("mig.webdav_user_label")))
                            .child(
                                div()
                                    .flex_1()
                                    .min_w_0()
                                    .child(ui::text_field(&self.sync_webdav_user, false)),
                            ),
                    )
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap_3()
                            .child(form_label(t("mig.webdav_pass_label")))
                            .child(
                                div()
                                    .flex_1()
                                    .min_w_0()
                                    .child(ui::text_field(&self.sync_webdav_pass, false).mask_toggle()),
                            ),
                    );
            }
            "git" => {
                card2 = card2
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap_3()
                            .child(form_label(t("mig.git_url_label")))
                            .child(
                                div()
                                    .flex_1()
                                    .min_w_0()
                                    .child(ui::text_field(&self.sync_git_url, false)),
                            ),
                    )
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap_3()
                            .child(form_label(t("mig.git_branch_label")))
                            .child(
                                div()
                                    .w(px(180.))
                                    .child(ui::text_field(&self.sync_git_branch, false)),
                            ),
                    );
            }
            _ => {}
        }

        if backend_key != "off" {
            let sync_policy_dropdown = self.render_policy_dropdown(
                "mig-sync-policy",
                self.sync_policy,
                self.sync_policy_dropdown,
                self.sync_policy_anchor.clone(),
                |this, cx| {
                    this.sync_policy_dropdown = !this.sync_policy_dropdown;
                    this.sync_backend_dropdown = false;
                    this.import_policy_dropdown = false;
                    cx.notify();
                },
                |this, cx| {
                    this.sync_policy_dropdown = false;
                    cx.notify();
                },
                |this, pol, cx| {
                    this.sync_policy_dropdown = false;
                    this.sync_policy = pol;
                    cx.notify();
                },
                cx,
            );

            let sync_toggle_row = |id: &'static str,
                                   label: &'static str,
                                   checked: bool,
                                   on_click: Box<dyn Fn(&mut Self, &bool, &mut Context<Self>)>| {
                div()
                    .flex()
                    .items_center()
                    .justify_between()
                    .gap_3()
                    .py(px(2.))
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .text_size(px(ui::fs_small()))
                            .text_color(c(th.text))
                            .child(label),
                    )
                    .child(
                        Switch::new(id)
                            .checked(checked)
                            .on_click(cx.listener(move |this, on: &bool, _, cx| {
                                on_click(this, on, cx);
                            })),
                    )
            };

            let sync_btns = if self.sync_busy {
                div()
                    .flex()
                    .flex_wrap()
                    .items_center()
                    .gap_2()
                    .child(
                        ui::button_disabled("mig-sync-busy", t("mig.sync_working"), 1).child(
                            ui::spinning_icon(
                                "mig-sync-spin",
                                IconName::LoaderCircle,
                                ui::IC_XS,
                                crate::theme::on_accent(),
                            ),
                        ),
                    )
                    .child(ui::button_disabled("mig-sync-test-d", t("mig.btn_test_conn"), 0))
                    .child(ui::button_disabled("mig-sync-push-d", t("mig.btn_push"), 0))
                    .child(ui::button_disabled(
                        "mig-sync-pull-d",
                        t("mig.btn_pull_preview"),
                        0,
                    ))
            } else {
                div()
                    .flex()
                    .flex_wrap()
                    .items_center()
                    .gap_2()
                    .child(
                        ui::button("mig-sync-now", t("mig.btn_sync_now"), 1)
                            .on_click(cx.listener(|this, _, _, cx| this.run_sync_now(cx))),
                    )
                    .child(
                        ui::button("mig-sync-test", t("mig.btn_test_conn"), 0)
                            .on_click(cx.listener(|this, _, _, cx| this.run_sync_test(cx))),
                    )
                    .child(
                        ui::button("mig-sync-push", t("mig.btn_push"), 0)
                            .on_click(cx.listener(|this, _, _, cx| this.run_sync_push(cx))),
                    )
                    .child(
                        ui::button("mig-sync-pull", t("mig.btn_pull_preview"), 0)
                            .on_click(cx.listener(|this, _, _, cx| this.run_sync_pull_preview(cx))),
                    )
            };

            let last_sync_str = if sync_cfg.last_sync_at.trim().is_empty() {
                t("mig.never_synced").to_string()
            } else {
                let short: String = sync_cfg.last_sync_at.chars().take(19).collect();
                tf("mig.last_sync_at", &[("ts", &short.replace('T', " "))])
            };

            card2 = card2
                .child(
                    div()
                        .flex()
                        .items_center()
                        .gap_3()
                        .child(form_label(t("mig.sync_pass_label")))
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .child(ui::text_field(&self.sync_passphrase, false).mask_toggle()),
                        ),
                )
                .child(
                    div()
                        .flex()
                        .items_center()
                        .gap_3()
                        .child(form_label(t("mig.policy_label")))
                        .child(div().flex_1().min_w_0().child(sync_policy_dropdown)),
                )
                .child(
                    div()
                        .flex()
                        .flex_col()
                        .gap_1()
                        .pt_1()
                        .child(sync_toggle_row(
                            "mig-sync-inc-sec",
                            t("mig.opt_secrets"),
                            sync_cfg.include_secrets,
                            Box::new(|_this, on, cx| {
                                let v = *on;
                                let _ = config::update(|s| s.sync.include_secrets = v);
                                cx.notify();
                            }),
                        ))
                        .child(sync_toggle_row(
                            "mig-sync-inc-keys",
                            t("mig.opt_private_keys"),
                            sync_cfg.include_private_keys,
                            Box::new(|_this, on, cx| {
                                let v = *on;
                                let _ = config::update(|s| s.sync.include_private_keys = v);
                                cx.notify();
                            }),
                        ))
                        .child(sync_toggle_row(
                            "mig-sync-auto-start",
                            t("mig.sync_auto_start"),
                            sync_cfg.auto_sync_on_start,
                            Box::new(|_this, on, cx| {
                                let v = *on;
                                let _ = config::update(|s| s.sync.auto_sync_on_start = v);
                                cx.notify();
                            }),
                        )),
                )
                .child(div().pt_1().child(sync_btns))
                .child(
                    div()
                        .flex()
                        .flex_col()
                        .gap(px(2.))
                        .pt_1()
                        .border_t_1()
                        .border_color(crate::theme::divider())
                        .child(
                            div()
                                .text_size(px(ui::fs_caption()))
                                .text_color(c(th.overlay1))
                                .child(last_sync_str),
                        )
                        .children(self.sync_status.as_ref().map(|(ok, msg)| {
                            div()
                                .text_size(px(ui::fs_small()))
                                .text_color(if *ok { c(th.success) } else { c(th.error) })
                                .whitespace_normal()
                                .child(msg.clone())
                        })),
                );
        }

        root = root.child(card2);

        // ===================================================================
        // Card 3: Local Auto-Backups & One-Click Restore
        // ===================================================================
        let mut card3 = card_base().child(
            div()
                .flex()
                .flex_wrap()
                .items_center()
                .justify_between()
                .gap_3()
                .child(
                    div()
                        .flex_1()
                        .min_w(px(200.))
                        .flex()
                        .flex_col()
                        .gap(px(2.))
                        .child(
                            div()
                                .text_size(px(ui::fs_body()))
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(c(th.text))
                                .child(t("mig.backup_title")),
                        )
                        .child(
                            div()
                                .text_size(px(ui::fs_small()))
                                .text_color(c(th.subtext))
                                .whitespace_normal()
                                .child(t("mig.backup_desc")),
                        ),
                )
                .child(
                    div()
                        .flex()
                        .items_center()
                        .gap_2()
                        .child(if self.backup_busy {
                            ui::button_sm_disabled("mig-backup-now", t("mig.sync_working"), 1)
                                .into_any_element()
                        } else {
                            ui::button_sm("mig-backup-now", t("mig.backup_now_btn"), 1)
                                .on_click(cx.listener(|this, _, _, cx| this.create_backup_now(cx)))
                                .into_any_element()
                        })
                        .child(
                            ui::icon_button(
                                "mig-backup-refresh",
                                IconName::RefreshCw,
                                ui::IconBtn::Sm,
                                t("ui.refresh"),
                            )
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.refresh_local_backups(cx);
                            })),
                        ),
                ),
        );

        if self.local_backups.is_empty() {
            card3 = card3.child(
                div()
                    .py_2()
                    .text_size(px(ui::fs_small()))
                    .text_color(c(th.overlay1))
                    .child(t("mig.backup_empty")),
            );
        } else {
            let mut list = div()
                .flex()
                .flex_col()
                .border_t_1()
                .border_color(crate::theme::divider());
            for (bi, entry) in self.local_backups.iter().take(10).enumerate() {
                let p = entry.path.clone();
                let ts_short: String = entry.created_at.chars().take(19).collect();
                let meta = format!(
                    "{} · {}",
                    ts_short.replace('T', " "),
                    crate::ext_ui::human_size(entry.size_bytes)
                );
                list = list.child(
                    div()
                        .id(("mig-backup-row", bi))
                        .py(px(8.))
                        .when(bi > 0, |d| {
                            d.border_t_1().border_color(crate::theme::divider())
                        })
                        .flex()
                        .items_center()
                        .justify_between()
                        .gap_3()
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .flex()
                                .flex_col()
                                .gap(px(1.))
                                .child(
                                    div()
                                        .text_size(px(ui::fs_small()))
                                        .font_family(ui::mono_family())
                                        .text_color(c(th.text))
                                        .overflow_hidden()
                                        .text_ellipsis()
                                        .whitespace_nowrap()
                                        .child(entry.filename.clone()),
                                )
                                .child(
                                    div()
                                        .text_size(px(ui::fs_caption()))
                                        .text_color(c(th.overlay1))
                                        .child(meta),
                                ),
                        )
                        .child(
                            ui::button_sm(
                                ("mig-backup-preview", bi),
                                t("mig.backup_preview_btn"),
                                0,
                            )
                            .on_click(cx.listener(move |this, _, _, cx| {
                                this.load_import_path(
                                    p.clone(),
                                    Some(t("mig.backup_loaded").to_string()),
                                    cx,
                                );
                            })),
                        ),
                );
            }
            card3 = card3.child(list);
        }

        root = root.child(card3);
        root.into_any_element()
    }

    /// Modules & Extensions settings page:
    /// 0) Extension Data Source Switcher (GitHub [default] / Gitee / Custom + active URL)
    /// 1) Workspace Profile presets (Full / Dev / Ops / Base + Custom badge)
    /// 2) Sidebar Modules (Core always-on + Optional Switches)
    /// 3) Extension Packs (v2 catalog, download/progress, offline import, uninstall)
    fn extensions_extra(&mut self, window: &mut Window, cx: &mut Context<Self>) -> AnyElement {
        use crate::config::{AppProfile, ExtDataSource, CORE_MODULES};
        use crate::ext_ui::{entry_description, entry_display_name, human_size};
        use ssh_term_proto::ext::{self, CatalogEntry, ExtCategory, ExtKind, ExtSource};

        let th = cur();
        let cfg = config::get();
        let sb = &cfg.sidebar;
        let ext_source = cfg.general.ext_source;
        let resolved_catalog_url = cfg.general.effective_ext_catalog_url();
        if cfg.general.ext_url != self.last_synced_ext_url {
            self.last_synced_ext_url = cfg.general.ext_url.clone();
            let synced = cfg.general.ext_url.clone();
            self.ext_url_input
                .update(cx, |s, cx| s.set_value(synced, window, cx));
        }
        let url_input = self.ext_url_input.clone();
        let ext_ent = self.ext.clone();
        let (catalog, installed_list, loading, catalog_err) = match &ext_ent {
            Some(e) => {
                let m = e.read(cx);
                (
                    m.catalog().clone(),
                    m.installed_list().to_vec(),
                    m.loading(),
                    m.catalog_err().map(str::to_string),
                )
            }
            None => (ext::cached_catalog(), Vec::new(), false, None),
        };

        // ---- Top-of-page: Extension Data Source Dropdown Select ----
        let source_opts = [
            (ExtDataSource::Github, t("ext.source_github"), "github.com"),
            (ExtDataSource::Gitee, t("ext.source_gitee"), "gitee.com"),
            (ExtDataSource::Custom, t("ext.source_custom"), "URL"),
        ];
        let cur_source_label = source_opts
            .iter()
            .find(|(s, _, _)| *s == ext_source)
            .map(|(_, l, _)| *l)
            .unwrap_or_else(|| t("ext.source_github"));
        let src_open = self.ext_source_dropdown;
        let src_record = self.ext_source_anchor.clone();
        let src_trigger_btn = div()
            .id("set-ext-source-select")
            .min_w(px(196.))
            .h(px(ui::H_DEFAULT))
            .px(px(10.))
            .rounded(px(ui::R_MD))
            .cursor_pointer()
            .bg(c(th.surface0))
            .border_1()
            .border_color(if src_open {
                c(th.accent)
            } else {
                crate::theme::divider()
            })
            .hover(|s| s.bg(crate::theme::hover_bg()))
            .flex()
            .items_center()
            .justify_between()
            .gap(px(8.))
            .on_click(cx.listener(|this, ev: &gpui::ClickEvent, _, cx| {
                this.ext_source_at = Some(ev.position());
                this.ext_source_dropdown = !this.ext_source_dropdown;
                cx.notify();
            }))
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(6.))
                    .min_w_0()
                    .child(icon(IconName::Globe, ui::IC_XS, c(th.accent)))
                    .child(
                        div()
                            .text_size(px(ui::fs_small()))
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(c(th.text))
                            .whitespace_nowrap()
                            .child(cur_source_label),
                    ),
            )
            .child(icon(
                if src_open {
                    IconName::ChevronUp
                } else {
                    IconName::ChevronDown
                },
                ui::IC_XS,
                c(th.overlay1),
            ));
        let mut source_select = div().relative().child(
            div()
                .on_children_prepainted(move |bounds, _, _| {
                    if let Some(b) = bounds.first().copied() {
                        src_record.set(Some(b));
                    }
                })
                .child(src_trigger_btn),
        );
        if src_open {
            let b = self.ext_source_anchor.get().unwrap_or_else(|| {
                let p = self
                    .ext_source_at
                    .unwrap_or_else(|| gpui::point(px(240.), px(120.)));
                gpui::Bounds::new(p, gpui::size(px(196.), px(ui::H_DEFAULT)))
            });
            let mut pop = ui::popover()
                .id("set-ext-source-menu")
                .occlude()
                .w(px(228.))
                .p(px(5.))
                .flex()
                .flex_col()
                .gap(px(2.))
                .on_mouse_down_out(cx.listener(|this, _, _, cx| {
                    this.ext_source_dropdown = false;
                    cx.notify();
                }));
            for (idx, (src_val, lbl, hint)) in source_opts.iter().enumerate() {
                let active = *src_val == ext_source;
                let next = *src_val;
                let ext_for_src = ext_ent.clone();
                pop = pop.child(
                    div()
                        .id(("set-ext-src-opt", idx))
                        .px(px(8.))
                        .py(px(6.))
                        .rounded(px(ui::R_SM))
                        .cursor_pointer()
                        .flex()
                        .items_center()
                        .justify_between()
                        .gap(px(8.))
                        .when(active, |d| d.bg(crate::theme::selected_bg()))
                        .when(!active, |d| d.hover(|s| s.bg(crate::theme::hover_bg())))
                        .on_click(cx.listener(move |this, _, _, cx| {
                            this.ext_source_dropdown = false;
                            if config::get().general.ext_source == next {
                                cx.notify();
                                return;
                            }
                            if let Some(e) = config::update(|s| s.general.ext_source = next) {
                                cx.emit(SettingsEvent::Toast {
                                    key: None,
                                    kind: crate::ToastKind::Error,
                                    msg: e,
                                });
                                cx.notify();
                                return;
                            }
                            cx.emit(SettingsEvent::Changed("general.ext_source".into()));
                            cx.notify();
                            if let Some(e) = &ext_for_src {
                                e.update(cx, |m, cx| m.refresh_force(cx));
                            }
                        }))
                        .child(
                            div()
                                .flex()
                                .items_center()
                                .gap(px(6.))
                                .min_w_0()
                                .child(if active {
                                    icon(IconName::Check, ui::IC_XS, c(th.accent))
                                } else {
                                    icon(IconName::Globe, ui::IC_XS, c(th.overlay1))
                                })
                                .child(
                                    div()
                                        .text_size(px(ui::fs_small()))
                                        .font_weight(if active {
                                            FontWeight::MEDIUM
                                        } else {
                                            FontWeight::NORMAL
                                        })
                                        .text_color(if active {
                                            c(th.accent)
                                        } else {
                                            c(th.text)
                                        })
                                        .child(*lbl),
                                ),
                        )
                        .child(
                            div()
                                .text_size(px(ui::fs_caption()))
                                .font_family(ui::mono_family())
                                .text_color(c(th.overlay1))
                                .child(*hint),
                        ),
                );
            }
            source_select = source_select.child(
                gpui::deferred(
                    gpui::anchored()
                        .anchor(gpui::Anchor::TopRight)
                        .position(gpui::point(b.right(), b.bottom() + px(4.)))
                        .snap_to_window_with_margin(px(ui::EDGE_MARGIN))
                        .child(pop),
                )
                .with_priority(4),
            );
        }
        let top_refresh_btn = if loading {
            ui::button_sm_disabled("set-ext-top-refresh", t("ext.checking"), 0)
                .child(ui::spinning_icon(
                    "set-ext-refresh-spin",
                    IconName::LoaderCircle,
                    ui::IC_XS,
                    c(th.accent),
                ))
                .into_any_element()
        } else {
            ui::button_sm("set-ext-top-refresh", t("ext.refresh_catalog"), 0)
                .on_click({
                    let ext_ent = ext_ent.clone();
                    cx.listener(move |_, _, _w, cx| {
                        if let Some(e) = &ext_ent {
                            e.update(cx, |m, cx| m.refresh_force(cx));
                        }
                    })
                })
                .into_any_element()
        };
        let mut source_rows: Vec<AnyElement> = vec![
            div()
                .px(px(14.))
                .py(px(11.))
                .flex()
                .flex_col()
                .gap(px(8.))
                .child(
                    div()
                        .flex()
                        .items_center()
                        .justify_between()
                        .gap(px(12.))
                        .flex_wrap()
                        .child(
                            div()
                                .flex()
                                .flex_col()
                                .gap(px(2.))
                                .child(
                                    div()
                                        .text_size(px(ui::fs_body()))
                                        .font_weight(FontWeight::MEDIUM)
                                        .text_color(c(th.text))
                                        .child(t("ext.data_source")),
                                )
                                .child(
                                    div()
                                        .text_size(px(ui::fs_small()))
                                        .text_color(c(th.subtext))
                                        .child(t("ext.data_source_desc")),
                                ),
                        )
                        .child(source_select),
                )
                .child(
                    div()
                        .flex()
                        .items_center()
                        .gap(px(6.))
                        .px(px(10.))
                        .py(px(6.))
                        .rounded(px(ui::R_MD))
                        .bg(crate::theme::sub_bg())
                        .child(icon(IconName::Globe, ui::IC_XS, c(th.overlay1)))
                        .child(
                            div()
                                .text_size(px(ui::fs_caption()))
                                .text_color(c(th.subtext))
                                .flex_shrink_0()
                                .child(t("ext.active_catalog_url")),
                        )
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .text_size(px(ui::fs_caption()))
                                .font_family(ui::mono_family())
                                .text_color(c(th.text))
                                .overflow_hidden()
                                .text_ellipsis()
                                .whitespace_nowrap()
                                .child(resolved_catalog_url),
                        ),
                )
                .into_any_element(),
        ];
        if ext_source == ExtDataSource::Custom {
            source_rows.push(
                div()
                    .px(px(14.))
                    .py(px(10.))
                    .flex()
                    .items_center()
                    .gap(px(10.))
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .child(ui::text_field(&url_input, false)),
                    )
                    .child(
                        ui::button_sm("set-ext-url-apply", t("ext.apply_url"), 1).on_click(
                            cx.listener(|this, _, _w, cx| {
                                this.apply_ext_custom_url(cx);
                            }),
                        ),
                    )
                    .into_any_element(),
            );
        }

        // ---- Section 1: Workspace Profile ----
        let profile_badge: AnyElement = if sb.profile == AppProfile::Custom {
            ui::tag(t("profile.custom"), c(th.accent)).into_any_element()
        } else {
            div().into_any_element()
        };
        let profile_card = |p: AppProfile,
                            ic: IconName,
                            title: &'static str,
                            badge: Option<&'static str>,
                            desc: &'static str,
                            cx: &mut Context<Self>| {
            let th = cur();
            let selected = sb.profile == p;
            let id = SharedString::from(format!("set-profile-{}", p.as_str()));
            div()
                .id(id)
                .flex_1()
                .min_w_0()
                .p(px(12.))
                .rounded(px(ui::R_LG))
                .cursor_pointer()
                .flex()
                .flex_col()
                .gap(px(6.))
                .border_1()
                .border_color(if selected {
                    c(th.accent)
                } else {
                    crate::theme::glass_edge().unwrap_or_else(crate::theme::divider)
                })
                .bg(if selected {
                    crate::theme::selected_bg()
                } else {
                    crate::theme::settings_group_bg()
                })
                .when(!selected, |d| d.hover(|d| d.bg(crate::theme::hover_bg())))
                .on_click(cx.listener(move |_, _, _w, cx| {
                    let err = config::update(|s| s.sidebar.apply_profile(p));
                    if let Some(e) = err {
                        cx.emit(SettingsEvent::Toast {
                            key: None,
                            kind: crate::ToastKind::Error,
                            msg: e,
                        });
                    } else {
                        cx.emit(SettingsEvent::Changed("sidebar.profile".into()));
                    }
                    cx.notify();
                }))
                .child(
                    div()
                        .flex()
                        .items_center()
                        .gap(px(8.))
                        .child(
                            div()
                                .size(px(26.))
                                .flex_shrink_0()
                                .rounded(px(ui::R_MD))
                                .flex()
                                .items_center()
                                .justify_center()
                                .bg(if selected {
                                    crate::theme::accent_bg()
                                } else {
                                    crate::theme::sub_bg()
                                })
                                .child(icon(
                                    ic,
                                    ui::IC_SM,
                                    if selected {
                                        c(th.accent)
                                    } else {
                                        c(th.overlay1)
                                    },
                                )),
                        )
                        .child(
                            div()
                                .text_size(px(ui::fs_body()))
                                .font_weight(if selected {
                                    FontWeight::MEDIUM
                                } else {
                                    FontWeight::NORMAL
                                })
                                .text_color(c(th.text))
                                .child(title),
                        )
                        .when_some(badge, |d, b| d.child(ui::tag(b, c(th.accent))))
                        .child(div().flex_1())
                        .when(selected, |d| {
                            d.child(icon(IconName::Check, ui::IC_SM, c(th.accent)))
                        }),
                )
                .child(
                    div()
                        .text_size(px(ui::fs_small()))
                        .text_color(c(th.subtext))
                        .line_height(px(17.))
                        .child(desc),
                )
        };

        let profile_grid = div()
            .mt_2()
            .flex()
            .flex_col()
            .gap(px(10.))
            .child(
                div()
                    .flex()
                    .gap(px(10.))
                    .child(profile_card(
                        AppProfile::Full,
                        IconName::LayoutGrid,
                        t("profile.full"),
                        Some(t("profile.full_badge")),
                        t("profile.full_desc"),
                        cx,
                    ))
                    .child(profile_card(
                        AppProfile::Dev,
                        IconName::Code,
                        t("profile.dev"),
                        None,
                        t("profile.dev_desc"),
                        cx,
                    )),
            )
            .child(
                div()
                    .flex()
                    .gap(px(10.))
                    .child(profile_card(
                        AppProfile::Ops,
                        IconName::Server,
                        t("profile.ops"),
                        None,
                        t("profile.ops_desc"),
                        cx,
                    ))
                    .child(profile_card(
                        AppProfile::Base,
                        IconName::SquareTerminal,
                        t("profile.base"),
                        None,
                        t("profile.base_desc"),
                        cx,
                    )),
            );

        // ---- Section 2: Sidebar Modules ----
        let mut mod_specs: Vec<(&'static str, IconName, &'static str, &'static str)> = vec![
            (
                "hosts",
                IconName::Server,
                t("tool.hosts"),
                t("settings.mod_hosts_desc"),
            ),
            (
                "sftp",
                IconName::FolderSync,
                t("tool.sftp"),
                t("settings.mod_sftp_desc"),
            ),
            (
                "ports",
                IconName::ArrowLeftRight,
                t("tool.ports"),
                t("settings.mod_ports_desc"),
            ),
            (
                "tools",
                IconName::PencilRuler,
                t("tool.tools"),
                t("settings.mod_tools_desc"),
            ),
            (
                "agents",
                IconName::BrainCircuit,
                t("tool.agents"),
                t("settings.mod_agents_desc"),
            ),
            (
                "database",
                IconName::Database,
                t("tool.database"),
                t("settings.mod_database_desc"),
            ),
            (
                "redis",
                IconName::Layers,
                t("tool.redis"),
                t("settings.mod_redis_desc"),
            ),
            (
                "docker",
                IconName::Container,
                t("tool.docker"),
                t("settings.mod_docker_desc"),
            ),
        ];
        if cfg!(target_os = "macos") {
            mod_specs.push((
                "brew",
                IconName::Beer,
                t("tool.brew"),
                t("settings.mod_brew_desc"),
            ));
        }

        let mut mod_rows: Vec<AnyElement> = Vec::with_capacity(mod_specs.len());
        for (id, ic, label, desc) in mod_specs {
            let is_core = CORE_MODULES.contains(&id);
            let enabled = sb.is_module_enabled(id);
            let right: AnyElement = if is_core {
                ui::tag(t("settings.module_core"), c(th.overlay1)).into_any_element()
            } else {
                Switch::new(SharedString::from(format!("mod-sw-{id}")))
                    .checked(enabled)
                    .on_click(cx.listener(move |_, checked: &bool, _w, cx| {
                        let on = *checked;
                        let err = config::update(|s| s.sidebar.set_module_enabled(id, on));
                        if let Some(e) = err {
                            cx.emit(SettingsEvent::Toast {
                                key: None,
                                kind: crate::ToastKind::Error,
                                msg: e,
                            });
                        } else {
                            cx.emit(SettingsEvent::Changed("sidebar.disabled_modules".into()));
                        }
                        cx.notify();
                    }))
                    .into_any_element()
            };
            mod_rows.push(
                div()
                    .px(px(14.))
                    .py(px(10.))
                    .flex()
                    .items_center()
                    .gap(px(12.))
                    .child(
                        div()
                            .size(px(26.))
                            .flex_shrink_0()
                            .rounded(px(ui::R_MD))
                            .bg(if enabled {
                                crate::theme::selected_bg()
                            } else {
                                crate::theme::sub_bg()
                            })
                            .flex()
                            .items_center()
                            .justify_center()
                            .child(icon(
                                ic,
                                ui::IC_SM,
                                if enabled { c(th.accent) } else { c(th.overlay1) },
                            )),
                    )
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .flex()
                            .flex_col()
                            .gap(px(2.))
                            .child(
                                div()
                                    .text_size(px(ui::fs_body()))
                                    .font_weight(FontWeight::MEDIUM)
                                    .text_color(c(th.text))
                                    .child(label),
                            )
                            .child(
                                div()
                                    .text_size(px(ui::fs_small()))
                                    .text_color(c(th.subtext))
                                    .child(desc),
                            ),
                    )
                    .child(div().flex_shrink_0().child(right))
                    .into_any_element(),
            );
        }

        // ---- Section 3: Extension Packs (v2 catalog + download/import/uninstall) ----
        let target = ext::current_target_triple();

        let mut entries: Vec<CatalogEntry> = catalog.extensions.clone();
        for ins in &installed_list {
            if !entries.iter().any(|e| e.id == ins.id) {
                entries.push(CatalogEntry {
                    id: ins.id.clone(),
                    name: ins.id.clone(),
                    kind: ins.kind,
                    category: ins.category,
                    version: ins.version.clone(),
                    protocol_api: ins.protocol_api,
                    size: ins.size,
                    ..Default::default()
                });
            }
        }

        let summary_row = div()
            .px(px(14.))
            .py(px(10.))
            .flex()
            .flex_col()
            .gap(px(4.))
            .child(
                div()
                    .text_size(px(ui::fs_small()))
                    .text_color(c(th.subtext))
                    .child(tf(
                        "ext.summary",
                        &[
                            ("n", &installed_list.len()),
                            ("dir", &ext::extensions_dir().display()),
                        ],
                    )),
            )
            .child(
                div()
                    .text_size(px(ui::fs_small()))
                    .text_color(c(th.overlay1))
                    .child(t("ext.offline_hint")),
            )
            .when_some(catalog_err, |d, err| {
                d.child(
                    div()
                        .text_size(px(ui::fs_small()))
                        .text_color(c(th.error))
                        .child(tf("ext.index_failed", &[("e", &err)])),
                )
            })
            .into_any_element();

        let mut ext_rows: Vec<AnyElement> = Vec::with_capacity(entries.len());
        for entry in entries {
            let id = entry.id.clone();
            let ins = installed_list.iter().find(|i| i.id == id);
            let downloadable = entry.is_downloadable(target);
            let prog = ext_ent.as_ref().and_then(|e| e.read(cx).progress(&id));
            let prog_bytes = ext_ent.as_ref().and_then(|e| e.read(cx).progress_bytes(&id));
            let importing = ext_ent.as_ref().is_some_and(|e| e.read(cx).importing(&id));
            let uninstalling = ext_ent
                .as_ref()
                .is_some_and(|e| e.read(cx).uninstalling(&id));
            let job_err = ext_ent
                .as_ref()
                .and_then(|e| e.read(cx).job_error(&id).map(str::to_string));

            let has_update = ins.is_some_and(|i| {
                downloadable && ssh_term_proto::update::is_newer(&entry.version, &i.version)
            });
            let (cat_lbl, cat_col) = match entry.category {
                ExtCategory::Ops => (t("ext.cat_ops"), c(th.accent)),
                ExtCategory::DevOps => (t("ext.cat_devops"), c(th.info)),
                ExtCategory::Data => (t("ext.cat_data"), c(th.warning)),
                ExtCategory::Toolbox => (t("ext.cat_toolbox"), c(th.subtext)),
            };
            let kind_lbl = match entry.kind {
                ExtKind::Sidecar => t("ext.kind_sidecar"),
                ExtKind::Wasm => t("ext.kind_wasm"),
            };
            let size_bytes = ins
                .map(|i| i.size)
                .filter(|&s| s > 0)
                .unwrap_or_else(|| entry.effective_size(target));
            let ver_label = ins
                .map(|i| i.version.as_str())
                .filter(|v| !v.is_empty())
                .unwrap_or(entry.version.as_str());

            let status_text = if importing {
                t("ext.importing").to_string()
            } else if uninstalling {
                t("ext.uninstalling").to_string()
            } else if let Some(p) = prog {
                let pct = (p * 100.0).round() as u32;
                match prog_bytes {
                    Some((d, tot)) if tot > 0 => format!(
                        "{} · {} / {} ({pct}%)",
                        t("ext.downloading"),
                        human_size(d),
                        human_size(tot)
                    ),
                    _ => t("ext.preparing").to_string(),
                }
            } else if let Some(i) = ins {
                if i.source == ExtSource::Bundled {
                    if i.version.is_empty() {
                        t("ext.source_bundled").to_string()
                    } else {
                        format!("{} · v{}", t("ext.source_bundled"), i.version)
                    }
                } else if has_update {
                    tf("ext.update_to", &[("v", &i.version), ("n", &entry.version)])
                } else {
                    tf("ext.installed_v", &[("v", &i.version)])
                }
            } else if downloadable {
                let mut s = tf("ext.available_v", &[("v", &entry.version)]);
                if size_bytes > 0 {
                    s.push_str(&format!(" · {}", human_size(size_bytes)));
                }
                s
            } else {
                format!("{} · {}", t("ext.not_installed"), t("ext.local_import_only"))
            };

            let status_col = if importing || uninstalling || prog.is_some() {
                c(th.accent)
            } else if ins.is_some() {
                c(th.success)
            } else {
                c(th.overlay1)
            };

            let mut actions = div().flex().items_center().gap(px(6.)).flex_shrink_0();
            if prog.is_some() {
                let id_c = id.clone();
                let ext_c = ext_ent.clone();
                actions = actions.child(
                    ui::button_sm(
                        SharedString::from(format!("set-ext-cancel-{id}")),
                        t("ui.cancel"),
                        0,
                    )
                    .on_click(cx.listener(move |_, _, _w, cx| {
                        if let Some(e) = &ext_c {
                            e.update(cx, |m, cx| {
                                m.cancel(&id_c);
                                cx.notify();
                            });
                        }
                    })),
                );
            } else if importing {
                actions = actions.child(ui::tag(t("ext.importing"), c(th.accent)));
            } else if uninstalling {
                actions = actions.child(ui::tag(t("ext.uninstalling"), c(th.accent)));
            } else {
                match ins {
                    None => {
                        if downloadable {
                            let e_cl = entry.clone();
                            let ext_dl = ext_ent.clone();
                            actions = actions.child(
                                ui::button_sm(
                                    SharedString::from(format!("set-ext-dl-{id}")),
                                    t("ext.download_install"),
                                    1,
                                )
                                .on_click(cx.listener(move |_, _, _w, cx| {
                                    if let Some(e) = &ext_dl {
                                        e.update(cx, |m, cx| m.install_entry(e_cl.clone(), cx));
                                    }
                                })),
                            );
                        }
                        let id_imp = id.clone();
                        let kind = entry.kind;
                        let ext_imp = ext_ent.clone();
                        actions = actions.child(
                            ui::button_sm(
                                SharedString::from(format!("set-ext-imp-{id}")),
                                t("ext.import_local"),
                                0,
                            )
                            .on_click(cx.listener(move |_, _, _w, cx| {
                                if let Some(e) = &ext_imp {
                                    e.update(cx, |m, cx| m.import_local(id_imp.clone(), kind, cx));
                                }
                            })),
                        );
                    }
                    Some(i) => {
                        if has_update {
                            let e_cl = entry.clone();
                            let ext_up = ext_ent.clone();
                            actions = actions.child(
                                ui::button_sm(
                                    SharedString::from(format!("set-ext-upd-{id}")),
                                    t("ext.update"),
                                    1,
                                )
                                .on_click(cx.listener(move |_, _, _w, cx| {
                                    if let Some(e) = &ext_up {
                                        e.update(cx, |m, cx| m.install_entry(e_cl.clone(), cx));
                                    }
                                })),
                            );
                        }
                        if i.source == ExtSource::Bundled {
                            actions =
                                actions.child(ui::tag(t("ext.source_bundled"), c(th.accent)));
                        } else {
                            let id_rm = id.clone();
                            let ext_rm = ext_ent.clone();
                            actions = actions.child(
                                ui::button_sm(
                                    SharedString::from(format!("set-ext-rm-{id}")),
                                    t("ext.uninstall"),
                                    3,
                                )
                                .on_click(cx.listener(move |_, _, _w, cx| {
                                    if let Some(e) = &ext_rm {
                                        e.update(cx, |m, cx| m.uninstall(&id_rm, cx));
                                    }
                                })),
                            );
                        }
                    }
                }
            }

            let tools_line: String = ext::KNOWN
                .iter()
                .find(|k| k.0 == id)
                .map(|k| {
                    k.2.iter()
                        .map(|x| t(&format!("tools.{x}")).to_string())
                        .collect::<Vec<_>>()
                        .join(" · ")
                })
                .unwrap_or_default();
            let desc = entry_description(&entry);
            let is_legacy = ins.is_some_and(|i| i.source == ExtSource::Legacy);

            ext_rows.push(
                div()
                    .px(px(14.))
                    .py(px(11.))
                    .flex()
                    .flex_col()
                    .gap(px(6.))
                    .child(
                        div()
                            .flex()
                            .items_start()
                            .gap(px(12.))
                            .child(
                                div()
                                    .mt(px(2.))
                                    .size(px(28.))
                                    .flex_shrink_0()
                                    .rounded(px(ui::R_MD))
                                    .bg(if ins.is_some() {
                                        crate::theme::selected_bg()
                                    } else {
                                        crate::theme::sub_bg()
                                    })
                                    .flex()
                                    .items_center()
                                    .justify_center()
                                    .child(icon(
                                        match (entry.kind, ins.is_some()) {
                                            (ExtKind::Sidecar, _) => IconName::Cpu,
                                            (ExtKind::Wasm, true) => IconName::Package,
                                            (ExtKind::Wasm, false) => IconName::CloudDownload,
                                        },
                                        ui::IC_SM,
                                        if ins.is_some() {
                                            c(th.accent)
                                        } else {
                                            c(th.overlay1)
                                        },
                                    )),
                            )
                            .child(
                                div()
                                    .flex_1()
                                    .min_w_0()
                                    .flex()
                                    .flex_col()
                                    .gap(px(3.))
                                    .child(
                                        div()
                                            .flex()
                                            .items_center()
                                            .flex_wrap()
                                            .gap(px(6.))
                                            .child(
                                                div()
                                                    .text_size(px(ui::fs_body()))
                                                    .font_weight(FontWeight::MEDIUM)
                                                    .text_color(c(th.text))
                                                    .child(entry_display_name(&entry)),
                                            )
                                            .child(ui::tag(cat_lbl, cat_col))
                                            .child(ui::tag(kind_lbl, c(th.overlay1)))
                                            .when(is_legacy, |d| {
                                                d.child(ui::tag(
                                                    t("ext.source_legacy"),
                                                    c(th.warning),
                                                ))
                                            })
                                            .when(!ver_label.is_empty(), |d| {
                                                d.child(
                                                    div()
                                                        .text_size(px(ui::fs_caption()))
                                                        .text_color(c(th.overlay1))
                                                        .child(format!("v{ver_label}")),
                                                )
                                            })
                                            .when(size_bytes > 0, |d| {
                                                d.child(
                                                    div()
                                                        .text_size(px(ui::fs_caption()))
                                                        .text_color(c(th.overlay1))
                                                        .child(human_size(size_bytes)),
                                                )
                                            }),
                                    )
                                    .when(!desc.is_empty(), |d| {
                                        d.child(
                                            div()
                                                .text_size(px(ui::fs_small()))
                                                .text_color(c(th.subtext))
                                                .child(desc),
                                        )
                                    })
                                    .when(!tools_line.is_empty(), |d| {
                                        d.child(
                                            div()
                                                .text_size(px(ui::fs_caption()))
                                                .text_color(c(th.overlay1))
                                                .child(tools_line),
                                        )
                                    })
                                    .child(
                                        div()
                                            .text_size(px(ui::fs_caption()))
                                            .text_color(status_col)
                                            .child(status_text),
                                    ),
                            )
                            .child(actions),
                    )
                    .when_some(prog, |d, p| {
                        d.child(
                            div()
                                .h(px(4.))
                                .w_full()
                                .rounded_full()
                                .bg(crate::theme::hover_bg())
                                .child(
                                    div()
                                        .h_full()
                                        .rounded_full()
                                        .bg(c(th.accent))
                                        .w(gpui::relative(p.max(0.02))),
                                ),
                        )
                    })
                    .when_some(job_err, |d, err| {
                        d.child(
                            div()
                                .text_size(px(ui::fs_small()))
                                .text_color(c(th.error))
                                .child(err),
                        )
                    })
                    .into_any_element(),
            );
        }

        div()
            .flex()
            .flex_col()
            .child(Self::section_header_row(
                t("ext.data_source"),
                top_refresh_btn,
            ))
            .child(Self::group_card(source_rows))
            .child(Self::section_header_row(
                t("settings.profile_section"),
                profile_badge,
            ))
            .child(
                div()
                    .px(px(12.))
                    .text_size(px(ui::fs_small()))
                    .text_color(c(th.subtext))
                    .child(t("settings.profile_section_desc")),
            )
            .child(profile_grid)
            .child(Self::section_title(t("settings.modules_section")))
            .child(
                div()
                    .px(px(12.))
                    .text_size(px(ui::fs_small()))
                    .text_color(c(th.subtext))
                    .child(t("settings.modules_section_desc")),
            )
            .child(Self::group_card(mod_rows))
            .child(Self::section_title(t("settings.ext_section")))
            .child(Self::group_card(vec![summary_row]))
            .child(Self::group_card(ext_rows))
            .into_any_element()
    }

    fn general_extra(&self, cx: &mut Context<Self>) -> AnyElement {
        use ssh_term_proto::updater::Phase;
        use std::sync::atomic::Ordering;
        let th = cur();
        let g = config::get().general.clone();
        let card = || {
            div()
                .w_full()
                .p_4()
                .rounded(px(ui::R_LG))
                .bg(crate::theme::settings_group_bg())
                .border_1()
                .border_color(crate::theme::divider())
                .flex()
                .flex_col()
                .gap_2()
        };
        let muted = |s: String| {
            div()
                .text_size(px(ui::fs_small()))
                .text_color(c(th.overlay1))
                .child(s)
        };
        let channel = if g.update_channel == "beta" {
            t("update.channel_beta")
        } else {
            t("update.channel_stable")
        };
        let checked = crate::update_ui::last_checked()
            .map(crate::update_ui::when)
            .map_or_else(
                || t("update.never_checked").to_string(),
                |w| tf("update.last_checked", &[("t", &w)]),
            );
        let source = if g.custom_update_url().is_some() {
            g.update_source()
        } else {
            "GitHub Releases".into()
        };
        let phase = crate::update_ui::phase();
        let found = self
            .update_found
            .clone()
            .or_else(|| crate::update_ui::offered())
            .or_else(|| match &phase {
                Phase::Downloading { .. } | Phase::Failed { .. } => crate::update_ui::last(),
                _ => None,
            });
        let check_now = ui::button("check-update", t("ui.check_now"), 0).on_click(cx.listener(
            |this, _, _w, cx| {
                this.notice = Some(t("settings.update_checking").into());
                this.update_found = None;
                let g = config::get().general.clone();
                cx.spawn(async move |this, cx| {
                    let r = cx
                        .background_executor()
                        .spawn(async move { g.check_update() })
                        .await;
                    crate::update_ui::mark_checked();
                    let _ = this.update(cx, |v, cx| {
                        match r {
                            Ok(Some(m)) => {
                                v.notice = None;
                                v.update_found = Some(m);
                            }
                            Ok(None) => {
                                v.notice = Some(tf(
                                    "settings.update_latest",
                                    &[("v", &ssh_term_proto::update::CURRENT)],
                                ))
                            }
                            Err(e) => {
                                v.notice = Some(tf(
                                    "settings.update_failed",
                                    &[("e", &crate::update_ui::friendly(&format!("{e:#}")))],
                                ))
                            }
                        }
                        cx.notify();
                    });
                })
                .detach();
                cx.notify();
            },
        ));
        // 发现新版本时，结果就写在这张卡片上，不再另起一块放到页面底部。
        let version_card = if let Some(m) = found.clone() {
            let notes_url = format!(
                "https://github.com/{}/releases/tag/v{}",
                ssh_term_proto::update::REPO,
                m.version.trim_start_matches('v')
            );
            let browser_url = if m.url.is_empty() {
                notes_url.clone()
            } else {
                m.url.clone()
            };
            let mut body = card().child(
                div()
                    .flex()
                    .items_center()
                    .gap_2()
                    .child(ui::icon(ui::IconName::Download, ui::IC_MD, c(th.accent)))
                    .child(
                        div()
                            .text_size(px(ui::fs_body()))
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(c(th.text))
                            .child(tf("main.update_available", &[("v", &m.version)])),
                    )
                    .child(div().flex_1())
                    .child(
                        div()
                            .id("upd-notes")
                            .text_size(px(ui::fs_body()))
                            .text_color(c(th.accent))
                            .cursor_pointer()
                            .hover(|s| s.underline())
                            .child(t("update.view_notes"))
                            .on_click(move |_, _w, cx| cx.open_url(&notes_url)),
                    ),
            );
            let ready = crate::update_ui::ready_for(&m.version);
            let mut action = div().flex().items_center().gap_3();
            match (&phase, ready) {
                (_, Some(rec)) => {
                    action = action.child(
                        ui::button("dl-install", t("update.quit_and_update"), 1).on_click(
                            cx.listener(move |_, _, _w, cx| {
                                cx.emit(SettingsEvent::ApplyUpdate(rec.clone()))
                            }),
                        ),
                    );
                }
                (Phase::Downloading { version, progress }, _) if *version == m.version => {
                    let (done, total) = (
                        progress.done.load(Ordering::Relaxed),
                        progress.total.load(Ordering::Relaxed),
                    );
                    let frac = if total > 0 {
                        done as f32 / total as f32
                    } else {
                        0.
                    };
                    let pct = if total > 0 {
                        format!("{}%", done * 100 / total)
                    } else {
                        "…".into()
                    };
                    let size = if total > 0 {
                        format!(
                            "{} / {}",
                            crate::update_ui::human(done),
                            crate::update_ui::human(total)
                        )
                    } else {
                        crate::update_ui::human(done)
                    };
                    let spd = crate::update_ui::speed(done)
                        .map(|b| format!(" · {}/s", crate::update_ui::human(b)))
                        .unwrap_or_default();
                    body = body.child(
                        div()
                            .flex()
                            .items_center()
                            .gap_2()
                            .child(
                                div()
                                    .flex_1()
                                    .h(px(6.))
                                    .rounded_full()
                                    .bg(c(th.surface1))
                                    .child(
                                        div()
                                            .h_full()
                                            .rounded_full()
                                            .bg(c(th.accent))
                                            .w(gpui::relative(frac.clamp(0., 1.))),
                                    ),
                            )
                            .child(
                                div()
                                    .text_size(px(ui::fs_small()))
                                    .text_color(c(th.subtext))
                                    .child(format!("{pct} · {size}{spd}")),
                            ),
                    );
                    action = action.child(
                        ui::button("dl-cancel", t("ui.cancel"), 0)
                            .on_click(|_, _, _| crate::update_ui::cancel()),
                    );
                }
                (Phase::Failed { version, error }, _) if *version == m.version => {
                    let open = self.update_err_open;
                    body = body.child(
                        div()
                            .flex()
                            .items_start()
                            .gap_2()
                            .child(ui::icon(
                                ui::IconName::TriangleAlert,
                                ui::IC_SM,
                                c(th.error),
                            ))
                            .child(
                                div()
                                    .flex_1()
                                    .min_w_0()
                                    .text_size(px(ui::fs_body()))
                                    .text_color(c(th.error))
                                    .whitespace_normal()
                                    .child(crate::update_ui::friendly(error)),
                            )
                            .child(
                                div()
                                    .id("upd-err-toggle")
                                    .text_size(px(ui::fs_small()))
                                    .text_color(c(th.subtext))
                                    .cursor_pointer()
                                    .hover(|s| s.underline())
                                    .child(if open {
                                        t("update.hide_details")
                                    } else {
                                        t("update.details")
                                    })
                                    .on_click(cx.listener(|this, _, _w, cx| {
                                        this.update_err_open = !this.update_err_open;
                                        cx.notify();
                                    })),
                            ),
                    );
                    if open {
                        let full = error.clone();
                        body = body
                            .child(
                                div()
                                    .id("upd-err-full")
                                    .w_full()
                                    .max_h(px(160.))
                                    .overflow_y_scroll()
                                    .p_2()
                                    .rounded(px(ui::R_MD))
                                    .bg(c(th.base))
                                    .border_1()
                                    .border_color(crate::theme::divider())
                                    .text_size(px(ui::fs_small()))
                                    .font_family(ui::mono_family())
                                    .text_color(c(th.subtext))
                                    .whitespace_normal()
                                    .child(full.clone()),
                            )
                            .child(
                                div().flex().child(
                                    div()
                                        .id("upd-err-copy")
                                        .text_size(px(ui::fs_body()))
                                        .text_color(c(th.accent))
                                        .cursor_pointer()
                                        .hover(|s| s.underline())
                                        .child(t("update.copy_details"))
                                        .on_click(move |_, _w, cx| {
                                            cx.write_to_clipboard(gpui::ClipboardItem::new_string(
                                                full.clone(),
                                            ))
                                        }),
                                ),
                            );
                    }
                    let mm = m.clone();
                    action = action.child(ui::button("dl-retry", t("update.retry"), 1).on_click(
                        cx.listener(move |this, _, _w, cx| {
                            this.update_err_open = false;
                            crate::update_ui::start(mm.clone(), true);
                            cx.notify();
                        }),
                    ));
                }
                _ if ssh_term_proto::updater::downloadable(&m) => {
                    let mm = m.clone();
                    action =
                        action.child(ui::button("dl-update", t("update.download"), 1).on_click(
                            cx.listener(move |_, _, _w, cx| {
                                crate::update_ui::start(mm.clone(), true);
                                cx.notify();
                            }),
                        ));
                }
                _ => {}
            }
            action = action.child(
                div()
                    .id("upd-browser")
                    .text_size(px(ui::fs_small()))
                    .text_color(c(th.subtext))
                    .cursor_pointer()
                    .hover(|s| s.underline().text_color(c(th.accent)))
                    .child(t("update.open_in_browser"))
                    .on_click(move |_, _w, cx| cx.open_url(&browser_url)),
            );
            body.child(muted(tf(
                "update.current",
                &[("v", &ssh_term_proto::update::CURRENT)],
            )))
            .child(muted(checked))
            .child(muted(tf("update.source", &[("s", &source)])))
            .children(self.notice.clone().map(|n| {
                div()
                    .text_size(px(ui::fs_small()))
                    .text_color(c(th.subtext))
                    .whitespace_normal()
                    .child(n)
            }))
            .child(action)
        } else {
            card()
                .child(
                    div()
                        .flex()
                        .items_center()
                        .gap_2()
                        .child(
                            div()
                                .text_size(px(ui::fs_body()))
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(c(th.text))
                                .child(tf(
                                    "update.current",
                                    &[("v", &ssh_term_proto::update::CURRENT)],
                                )),
                        )
                        .child(
                            div()
                                .px_2()
                                .py(px(1.))
                                .rounded_full()
                                .bg(c(th.surface0))
                                .text_size(px(ui::fs_small()))
                                .text_color(c(th.subtext))
                                .child(channel),
                        )
                        .child(div().flex_1())
                        .child(check_now),
                )
                .child(muted(checked))
                .child(muted(tf("update.source", &[("s", &source)])))
                .children(self.notice.clone().map(|n| {
                    div()
                        .text_size(px(ui::fs_small()))
                        .text_color(c(th.subtext))
                        .whitespace_normal()
                        .child(n)
                }))
        };

        // 已下载的安装包
        let history = match &phase {
            Phase::Ready(rec) => {
                let (r1, r2) = (rec.clone(), rec.file.clone());
                Some(
                    div()
                        .flex()
                        .flex_col()
                        .gap_1()
                        .child(
                            div()
                                .pt_2()
                                .text_size(px(ui::fs_small()))
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(c(th.subtext))
                                .child(t("update.downloaded_title")),
                        )
                        .child(
                            div()
                                .w_full()
                                .px_3()
                                .py_2()
                                .rounded(px(ui::R_MD))
                                .bg(crate::theme::sub_bg())
                                .border_1()
                                .border_color(crate::theme::divider())
                                .flex()
                                .items_center()
                                .gap_3()
                                .child(
                                    div()
                                        .text_size(px(ui::fs_body()))
                                        .font_weight(FontWeight::MEDIUM)
                                        .text_color(c(th.text))
                                        .child(format!("v{}", rec.version.trim_start_matches('v'))),
                                )
                                .child(
                                    div()
                                        .text_size(px(ui::fs_small()))
                                        .text_color(c(th.overlay1))
                                        .child(crate::update_ui::human(rec.size)),
                                )
                                .child(
                                    div()
                                        .text_size(px(ui::fs_small()))
                                        .text_color(c(th.overlay1))
                                        .child(crate::update_ui::when(rec.downloaded_at)),
                                )
                                .child(div().flex_1())
                                .child(
                                    ui::button("dl-reveal", t("update.show_in_folder"), 3)
                                        .on_click(move |_, _, _| {
                                            let _ = ssh_term_proto::updater::reveal(&r2);
                                        }),
                                )
                                .child(
                                    ui::button("dl-install-h", t("update.install_now"), 0)
                                        .on_click(cx.listener(move |_, _, _w, cx| {
                                            cx.emit(SettingsEvent::ApplyUpdate(r1.clone()))
                                        })),
                                ),
                        ),
                )
            }
            _ => None,
        };

        let github_card = Self::github_about_card("general-github");

        let mut col = div()
            .mt_4()
            .flex()
            .flex_col()
            .child(self.sync_card(cx));
        if let Some(win_card) = self.windows_shell_card(cx) {
            col = col
                .child(Self::section_title(t("win.shell_section")))
                .child(div().mt_1().child(win_card));
        }
        col = col
            .child(Self::section_title(t("ui.updates")))
            .child(div().mt_1().child(version_card))
            .child(div().mt_3().child(github_card));
        if let Some(h) = history {
            col = col.child(div().mt_3().child(h));
        }
        col.into_any_element()
    }

    fn windows_shell_card(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        if !cfg!(windows) {
            return None;
        }
        let th = cur();
        let cli_on = self.win_shell.cli_enabled();
        let cli_outdated = self.win_shell.cli_needs_update();
        let ctx_on = self.win_shell.ctx_menu_enabled();
        let ctx_outdated = self.win_shell.ctx_menu_needs_update();

        let render_row = |border_top: bool,
                          title: &'static str,
                          desc: &'static str,
                          outdated: bool,
                          upd_btn: Option<AnyElement>,
                          switch_el: AnyElement| {
            div()
                .w_full()
                .px_4()
                .py_3()
                .when(border_top, |d| {
                    d.border_t_1().border_color(crate::theme::divider())
                })
                .flex()
                .items_center()
                .gap_3()
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .flex()
                        .flex_col()
                        .gap(px(3.))
                        .child(
                            div()
                                .flex()
                                .items_center()
                                .flex_wrap()
                                .gap_2()
                                .child(
                                    div()
                                        .text_size(px(ui::fs_body()))
                                        .font_weight(FontWeight::MEDIUM)
                                        .text_color(c(th.text))
                                        .child(title),
                                )
                                .when(outdated, |d| {
                                    d.child(ui::tag(t("win.shell_path_outdated"), c(th.warning)))
                                }),
                        )
                        .child(
                            div()
                                .text_size(px(ui::fs_small()))
                                .text_color(c(th.subtext))
                                .whitespace_normal()
                                .child(desc),
                        ),
                )
                .children(upd_btn)
                .child(switch_el)
        };

        let cli_upd = cli_outdated.then(|| {
            ui::button_sm("win-shell-cli-upd", t("win.shell_update_path"), 0)
                .on_click(cx.listener(|this, _, _, cx| {
                    match ssh_term_proto::platform::set_win_cli_integration(true) {
                        Ok(()) => {
                            this.win_shell =
                                ssh_term_proto::platform::query_win_shell_integration();
                            cx.emit(SettingsEvent::Toast {
                                key: None,
                                kind: crate::ToastKind::Success,
                                msg: t("win.shell_cli_on").to_string(),
                            });
                        }
                        Err(e) => {
                            cx.emit(SettingsEvent::Toast {
                                key: None,
                                kind: crate::ToastKind::Error,
                                msg: tf("win.shell_err", &[("e", &format!("{e:#}"))]),
                            });
                        }
                    }
                    cx.notify();
                }))
                .into_any_element()
        });
        let cli_switch = gpui_component::switch::Switch::new("win-shell-cli")
            .checked(cli_on)
            .on_click(cx.listener(|this, checked: &bool, _, cx| {
                let on = *checked;
                match ssh_term_proto::platform::set_win_cli_integration(on) {
                    Ok(()) => {
                        this.win_shell = ssh_term_proto::platform::query_win_shell_integration();
                        cx.emit(SettingsEvent::Toast {
                            key: None,
                            kind: crate::ToastKind::Success,
                            msg: t(if on {
                                "win.shell_cli_on"
                            } else {
                                "win.shell_cli_off"
                            })
                            .to_string(),
                        });
                    }
                    Err(e) => {
                        cx.emit(SettingsEvent::Toast {
                            key: None,
                            kind: crate::ToastKind::Error,
                            msg: tf("win.shell_err", &[("e", &format!("{e:#}"))]),
                        });
                    }
                }
                cx.notify();
            }))
            .into_any_element();

        let ctx_upd = ctx_outdated.then(|| {
            ui::button_sm("win-shell-ctx-upd", t("win.shell_update_path"), 0)
                .on_click(cx.listener(|this, _, _, cx| {
                    match ssh_term_proto::platform::set_win_ctx_menu_integration(true) {
                        Ok(()) => {
                            this.win_shell =
                                ssh_term_proto::platform::query_win_shell_integration();
                            cx.emit(SettingsEvent::Toast {
                                key: None,
                                kind: crate::ToastKind::Success,
                                msg: t("win.shell_ctx_on").to_string(),
                            });
                        }
                        Err(e) => {
                            cx.emit(SettingsEvent::Toast {
                                key: None,
                                kind: crate::ToastKind::Error,
                                msg: tf("win.shell_err", &[("e", &format!("{e:#}"))]),
                            });
                        }
                    }
                    cx.notify();
                }))
                .into_any_element()
        });
        let ctx_switch = gpui_component::switch::Switch::new("win-shell-ctx")
            .checked(ctx_on)
            .on_click(cx.listener(|this, checked: &bool, _, cx| {
                let on = *checked;
                match ssh_term_proto::platform::set_win_ctx_menu_integration(on) {
                    Ok(()) => {
                        this.win_shell = ssh_term_proto::platform::query_win_shell_integration();
                        cx.emit(SettingsEvent::Toast {
                            key: None,
                            kind: crate::ToastKind::Success,
                            msg: t(if on {
                                "win.shell_ctx_on"
                            } else {
                                "win.shell_ctx_off"
                            })
                            .to_string(),
                        });
                    }
                    Err(e) => {
                        cx.emit(SettingsEvent::Toast {
                            key: None,
                            kind: crate::ToastKind::Error,
                            msg: tf("win.shell_err", &[("e", &format!("{e:#}"))]),
                        });
                    }
                }
                cx.notify();
            }))
            .into_any_element();

        Some(
            div()
                .w_full()
                .rounded(px(ui::R_LG))
                .bg(crate::theme::settings_group_bg())
                .border_1()
                .border_color(crate::theme::divider())
                .flex()
                .flex_col()
                .child(render_row(
                    false,
                    t("win.shell_cli_title"),
                    t("win.shell_cli_desc"),
                    cli_outdated,
                    cli_upd,
                    cli_switch,
                ))
                .child(render_row(
                    true,
                    t("win.shell_ctx_title"),
                    t("win.shell_ctx_desc"),
                    ctx_outdated,
                    ctx_upd,
                    ctx_switch,
                ))
                .into_any_element(),
        )
    }

    fn github_about_card(id_prefix: &'static str) -> AnyElement {
        let th = cur();
        let repo_display = format!("github.com/{}", ssh_term_proto::update::REPO);
        let repo_url = format!("https://{repo_display}");
        let repo_url_star = repo_url.clone();
        let issues_url = format!("{repo_url}/issues");
        let warn = c(th.warning);
        div()
            .w_full()
            .p_4()
            .rounded(px(ui::R_LG))
            .bg(crate::theme::settings_group_bg())
            .border_1()
            .border_color(crate::theme::divider())
            .flex()
            .flex_wrap()
            .items_center()
            .justify_between()
            .gap_3()
            .child(
                div()
                    .min_w_0()
                    .flex_1()
                    .flex()
                    .items_center()
                    .gap_3()
                    .child(
                        div()
                            .size(px(28.))
                            .flex_shrink_0()
                            .flex()
                            .items_center()
                            .justify_center()
                            .child(crate::file_icon::brand_icon(28.)),
                    )
                    .child(
                        div()
                            .min_w_0()
                            .flex()
                            .flex_col()
                            .gap_1()
                            .child(
                                div()
                                    .flex()
                                    .flex_wrap()
                                    .items_center()
                                    .gap_2()
                                    .child(
                                        div()
                                            .text_size(px(ui::fs_body()))
                                            .font_weight(FontWeight::SEMIBOLD)
                                            .text_color(c(th.text))
                                            .child(t("settings.github_title")),
                                    )
                                    .child(
                                        div()
                                            .px(px(6.))
                                            .py(px(1.))
                                            .rounded(px(ui::R_SM))
                                            .bg(crate::theme::elevated_surface())
                                            .border_1()
                                            .border_color(crate::theme::divider())
                                            .font_family(ui::mono_family())
                                            .text_size(px(ui::fs_caption()))
                                            .text_color(c(th.overlay1))
                                            .child("AGPL-3.0"),
                                    )
                                    .child(
                                        div()
                                            .id((id_prefix, 1usize))
                                            .flex()
                                            .items_center()
                                            .gap_1()
                                            .font_family(ui::mono_family())
                                            .text_size(px(ui::fs_small()))
                                            .text_color(c(th.accent))
                                            .cursor_pointer()
                                            .hover(|s| s.underline())
                                            .child(repo_display)
                                            .child(icon(
                                                IconName::ExternalLink,
                                                ui::IC_XS,
                                                c(th.accent),
                                            ))
                                            .on_click(move |_, _w, cx| cx.open_url(&repo_url)),
                                    ),
                            )
                            .child(
                                div()
                                    .text_size(px(ui::fs_small()))
                                    .text_color(c(th.subtext))
                                    .whitespace_normal()
                                    .child(t("settings.github_star")),
                            ),
                    ),
            )
            .child(
                div()
                    .flex_shrink_0()
                    .flex()
                    .items_center()
                    .gap_2()
                    .child(
                        div()
                            .id((id_prefix, 2usize))
                            .h(px(ui::H_DEFAULT))
                            .px(px(ui::SP_3))
                            .rounded(px(ui::R_MD))
                            .bg(crate::theme::elevated_surface())
                            .border_1()
                            .border_color(crate::theme::control_border())
                            .flex()
                            .items_center()
                            .gap_1()
                            .text_size(px(ui::fs_body()))
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(c(th.text))
                            .cursor_pointer()
                            .hover(|s| s.bg(crate::theme::hover_bg()))
                            .active(|s| s.bg(crate::theme::selected_bg()))
                            .child(icon(IconName::MessageSquare, ui::IC_SM, c(th.subtext)))
                            .child(t("settings.github_feedback"))
                            .on_click(move |_, _w, cx| cx.open_url(&issues_url)),
                    )
                    .child(
                        div()
                            .id((id_prefix, 3usize))
                            .h(px(ui::H_DEFAULT))
                            .px(px(ui::SP_3))
                            .rounded(px(ui::R_MD))
                            .bg(warn.opacity(0.14))
                            .border_1()
                            .border_color(warn.opacity(0.38))
                            .flex()
                            .items_center()
                            .gap_1()
                            .text_size(px(ui::fs_body()))
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(warn)
                            .cursor_pointer()
                            .hover(move |s| {
                                s.bg(warn.opacity(0.22)).border_color(warn.opacity(0.55))
                            })
                            .active(move |s| s.bg(warn.opacity(0.28)))
                            .child(icon(IconName::StarFill, ui::IC_SM, warn))
                            .child(t("settings.github_star_cta"))
                            .on_click(move |_, _w, cx| cx.open_url(&repo_url_star)),
                    ),
            )
            .into_any_element()
    }

    fn scheme_preview(&self) -> AnyElement {
        let sc = crate::theme::scheme();
        let mut dots = div().flex().flex_wrap().items_center().gap(px(3.));
        for (i, col) in sc.ansi.iter().enumerate() {
            dots = dots.child(
                div()
                    .id(("scheme-dot", i))
                    .size(px(12.))
                    .rounded_full()
                    .bg(c(*col)),
            );
        }
        div()
            .mb_1()
            .px_3()
            .py(px(10.))
            .rounded(px(ui::R_MD))
            .bg(c(sc.bg))
            .border_1()
            .border_color(crate::theme::divider())
            .flex()
            .flex_wrap()
            .items_center()
            .justify_between()
            .gap_3()
            .overflow_hidden()
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap_2()
                    .min_w_0()
                    .child(
                        div()
                            .text_size(px(ui::fs_body()))
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(c(sc.fg))
                            .whitespace_nowrap()
                            .child(t("ui.scheme_preview")),
                    )
                    .child(
                        div()
                            .min_w_0()
                            .overflow_hidden()
                            .text_ellipsis()
                            .whitespace_nowrap()
                            .text_size(px(ui::fs_body()))
                            .text_color(c(sc.fg).opacity(0.82))
                            .child(crate::theme::display_name(&sc.name)),
                    ),
            )
            .child(dots)
            .into_any_element()
    }

    fn terminal_extra(&self, cx: &mut Context<Self>) -> AnyElement {
        use ssh_term_proto::prompt::{external_tool_commands, PromptCapability, PromptStyle};
        let th = cur();
        let sc = crate::theme::scheme();
        let s = config::get();
        let style = PromptStyle::parse(&s.terminal.prompt_style);
        let det = &self.prompt_detection;

        let status = if det.capability == PromptCapability::Unsupported {
            t("prompt.status.unsupported").to_string()
        } else if let Some(d) = &det.detected {
            let base = tf(
                "prompt.status.detected",
                &[("name", &d.name), ("path", &d.source_file.display())],
            );
            if style != PromptStyle::System && !s.terminal.prompt_override {
                format!("{base} · {}", t("prompt.status.yielded"))
            } else {
                base
            }
        } else {
            t("prompt.status.none").to_string()
        };

        let preview_card = div()
            .w_full()
            .p_4()
            .rounded(px(ui::R_LG))
            .bg(crate::theme::settings_group_bg())
            .border_1()
            .border_color(crate::theme::divider())
            .flex()
            .flex_col()
            .gap_2()
            .child(
                div()
                    .flex()
                    .items_center()
                    .justify_between()
                    .gap_2()
                    .child(
                        div()
                            .text_size(px(ui::fs_body()))
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(c(th.text))
                            .child(t("prompt.preview")),
                    )
                    .child(
                        div()
                            .text_size(px(ui::fs_small()))
                            .text_color(c(th.overlay1))
                            .child(ui::prompt_style_desc(style)),
                    ),
            )
            .child(
                div()
                    .px_3()
                    .py(px(10.))
                    .rounded(px(ui::R_MD))
                    .bg(c(sc.bg))
                    .border_1()
                    .border_color(crate::theme::divider())
                    .child(ui::prompt_preview_lines(
                        style,
                        det.shell,
                        &s.font.family,
                        s.font.size,
                    )),
            )
            .child(
                div()
                    .text_size(px(ui::fs_small()))
                    .text_color(c(th.subtext))
                    .whitespace_normal()
                    .child(status),
            );

        let mut ext_rows = div()
            .mt_1()
            .rounded(px(ui::R_MD))
            .border_1()
            .border_color(crate::theme::divider())
            .bg(crate::theme::sub_bg())
            .flex()
            .flex_col()
            .overflow_hidden();
        let cmds = external_tool_commands();
        for (i, (name, cmd)) in cmds.iter().enumerate() {
            let cmd_s = (*cmd).to_string();
            ext_rows = ext_rows.child(
                div()
                    .px_3()
                    .py(px(8.))
                    .when(i > 0, |d| d.border_t_1().border_color(crate::theme::divider()))
                    .flex()
                    .items_center()
                    .justify_between()
                    .gap_3()
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .flex()
                            .flex_col()
                            .gap(px(2.))
                            .child(
                                div()
                                    .text_size(px(ui::fs_body()))
                                    .font_weight(FontWeight::MEDIUM)
                                    .text_color(c(th.text))
                                    .child(*name),
                            )
                            .child(
                                div()
                                    .font_family(ui::mono_family())
                                    .text_size(px(ui::fs_small()))
                                    .text_color(c(th.subtext))
                                    .overflow_hidden()
                                    .text_ellipsis()
                                    .whitespace_nowrap()
                                    .child(*cmd),
                            ),
                    )
                    .child(
                        ui::button_sm(("prompt-ext-copy", i), t("prompt.external.copy"), 0)
                            .on_click(cx.listener(move |_, _, _, cx| {
                                cx.write_to_clipboard(gpui::ClipboardItem::new_string(
                                    cmd_s.clone(),
                                ));
                                cx.emit(SettingsEvent::Toast {
                                    key: None,
                                    kind: crate::ToastKind::Success,
                                    msg: tf("prompt.external.copied", &[("cmd", &cmd_s)]),
                                });
                            })),
                    ),
            );
        }

        let ext_card = div()
            .w_full()
            .p_4()
            .rounded(px(ui::R_LG))
            .bg(crate::theme::settings_group_bg())
            .border_1()
            .border_color(crate::theme::divider())
            .flex()
            .flex_col()
            .gap_1()
            .child(
                div()
                    .text_size(px(ui::fs_body()))
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(c(th.text))
                    .child(t("prompt.external.title")),
            )
            .child(
                div()
                    .text_size(px(ui::fs_small()))
                    .text_color(c(th.subtext))
                    .whitespace_normal()
                    .child(t("prompt.external.desc")),
            )
            .child(ext_rows);

        div()
            .mt_3()
            .flex()
            .flex_col()
            .gap_3()
            .child(preview_card)
            .child(ext_card)
            .into_any_element()
    }

    fn appearance_extra(&self, cx: &mut Context<Self>) -> AnyElement {
        let th = cur();
        div()
            .flex()
            .flex_col()
            .child(Self::section_title(t("ui.theme_import")))
            .child(
                div()
                    .text_size(px(ui::fs_small()))
                    .text_color(c(th.subtext))
                    .pb_2()
                    .child(t("ui.theme_import_desc")),
            )
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap_2()
                    .child(
                        div()
                            .flex_1()
                            .child(ui::text_field(&self.theme_import, false)),
                    )
                    .child(
                        ui::button("theme-import", t("ui.import"), 0).on_click(cx.listener(
                            move |this, _, window, cx| {
                                let src = ssh_term_proto::hosts::expand_tilde(
                                    this.theme_import.read(cx).value().trim(),
                                );
                                let (msg, fade) = match crate::theme::import_file(&src) {
                                    Ok(crate::theme::Imported::Theme { dest, name, dark }) => {
                                        let _ = crate::audit_log().append(
                                            "theme.import",
                                            "user",
                                            &format!("{} -> {}", src.display(), dest.display()),
                                        );
                                        if !this.theme_names.iter().any(|n| n.0 == name) {
                                            this.theme_names.push((name.clone(), dark));
                                        }
                                        cx.emit(SettingsEvent::ThemesChanged);
                                        (
                                            tf(
                                                "settings.theme_imported",
                                                &[("name", &name), ("path", &dest.display())],
                                            ),
                                            true,
                                        )
                                    }
                                    Ok(crate::theme::Imported::Scheme { dest, name, dark }) => {
                                        let _ = crate::audit_log().append(
                                            "scheme.import",
                                            "user",
                                            &format!("{} -> {}", src.display(), dest.display()),
                                        );
                                        if let Some(n) = this
                                            .scheme_names
                                            .iter_mut()
                                            .find(|n| n.0.eq_ignore_ascii_case(&name))
                                        {
                                            n.1 = dark;
                                        } else {
                                            this.scheme_names.push((name.clone(), dark));
                                        }
                                        cx.emit(SettingsEvent::ThemesChanged);
                                        (
                                            tf(
                                                "settings.scheme_imported",
                                                &[("name", &name), ("path", &dest.display())],
                                            ),
                                            true,
                                        )
                                    }
                                    Err(e) => (
                                        tf(
                                            "settings.theme_import_failed",
                                            &[("e", &format!("{e:#}"))],
                                        ),
                                        false,
                                    ),
                                };
                                if fade {
                                    this.flash_notice(msg, cx);
                                } else {
                                    this.notice_seq = this.notice_seq.wrapping_add(1);
                                    this.notice = Some(msg);
                                }
                                this.theme_import
                                    .update(cx, |i, cx| i.set_value("", window, cx));
                                cx.notify();
                            },
                        )),
                    ),
            )
            .children(self.notice.clone().map(|n| {
                div()
                    .pt_2()
                    .text_size(px(ui::fs_small()))
                    .text_color(c(th.subtext))
                    .child(n)
            }))
            .into_any_element()
    }

    fn audit_extra(&self, cx: &mut Context<Self>) -> AnyElement {
        let th = cur();
        let path = config::get().audit_path();
        let n = ssh_term_proto::audit::read_all(&path).len();
        div()
            .flex()
            .flex_col()
            .child(Self::section_title(t("ui.log")))
            .child(
                div()
                    .text_size(px(ui::fs_small()))
                    .text_color(c(th.subtext))
                    .child(tf(
                        "settings.audit_count",
                        &[("path", &path.display()), ("n", &n)],
                    )),
            )
            .child(
                div().pt_2().flex().gap_2().child(
                    ui::button("open-audit", t("ui.open_audit_log_viewer"), 1)
                        .on_click(cx.listener(|_, _, _w, cx| cx.emit(SettingsEvent::OpenAudit))),
                ),
            )
            .into_any_element()
    }

    fn suggest_extra(&self, cx: &mut Context<Self>) -> AnyElement {
        let th = cur();
        div()
            .flex()
            .flex_col()
            .child(Self::section_title(t("ui.history_data")))
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap_3()
                    .child(
                        ui::button("clear-hist", t("ui.clear_command_history"), 2).on_click(
                            cx.listener(|this, _, _w, cx| {
                                let dir = crate::data_dir().join("history");
                                let n = std::fs::read_dir(&dir)
                                    .map(|d| {
                                        d.filter_map(Result::ok)
                                            .filter(|e| std::fs::write(e.path(), "").is_ok())
                                            .count()
                                    })
                                    .unwrap_or(0);
                                this.flash_notice(tf("settings.cleared_files", &[("n", &n)]), cx);
                                cx.emit(SettingsEvent::Changed("suggest.clear_history".into()));
                            }),
                        ),
                    )
                    .child(
                        div()
                            .text_size(px(ui::fs_small()))
                            .text_color(c(th.overlay1))
                            .child(
                                self.notice
                                    .clone()
                                    .unwrap_or_else(|| t("ui.clears_history_saved_by_this").into()),
                            ),
                    ),
            )
            .into_any_element()
    }

    /// Settings → Context menu: edit context_menu.toml in place (validated on save, hot-reloaded).
    fn ctxmenu_extra(&mut self, window: &mut Window, cx: &mut Context<Self>) -> AnyElement {
        use ssh_term_proto::ctxmenu;
        let th = cur();
        let path = ctxmenu::custom_path();
        let ed = match &self.cm_editor {
            Some(e) => e.clone(),
            None => {
                let text = std::fs::read_to_string(&path)
                    .unwrap_or_else(|_| ctxmenu::CUSTOM_EXAMPLE.to_string());
                let e = cx.new(|cx| {
                    gpui_component::input::EditorState::new(window, cx)
                        .line_number(true)
                        .default_value(text)
                });
                self.cm_editor = Some(e.clone());
                e
            }
        };
        let (_, errs) = ctxmenu::load_custom();
        let mut col = div()
            .pt_3()
            .flex()
            .flex_col()
            .gap_2()
            .text_size(px(ui::fs_body()))
            .text_color(c(th.text))
            .child(
                div()
                    .text_color(c(th.overlay1))
                    .child(tf("cm.settings_file", &[("path", &path.display())])),
            )
            .child(
                div()
                    .text_size(px(ui::fs_small()))
                    .text_color(c(th.overlay1))
                    .child(t("cm.settings_help")),
            )
            .child(
                div()
                    .h(px(360.))
                    .border_1()
                    .border_color(crate::theme::divider())
                    .rounded(px(ui::R_SUB))
                    .overflow_hidden()
                    .child(gpui_component::input::Editor::new(&ed).h_full()),
            )
            .child(
                div()
                    .flex()
                    .gap_2()
                    .child(
                        ui::button("cm-save", t("cm.settings_save"), 1)
                            .on_click(cx.listener(|v, _, _w, cx| v.ctxmenu_save(cx))),
                    )
                    .child(
                        ui::button("cm-example", t("cm.settings_example"), 0).on_click(
                            cx.listener(|v, _, w, cx| {
                                if let Some(e) = v.cm_editor.clone() {
                                    e.update(cx, |s, cx| {
                                        let cur = s.value().to_string();
                                        s.set_value(
                                            format!(
                                                "{}{}{}",
                                                cur.trim_end(),
                                                if cur.trim().is_empty() { "" } else { "\n\n" },
                                                ssh_term_proto::ctxmenu::CUSTOM_EXAMPLE
                                            ),
                                            w,
                                            cx,
                                        )
                                    });
                                }
                                cx.notify();
                            }),
                        ),
                    )
                    .child(
                        ui::button("cm-clear-tools", t("cm.settings_clear_tools"), 3).on_click(
                            cx.listener(|v, _, _w, cx| {
                                ssh_term_proto::ctxmenu::clear_tool_cache();
                                v.cm_note = Some((true, t("cm.settings_tools_cleared").into()));
                                cx.notify();
                            }),
                        ),
                    ),
            );
        if let Some((ok, msg)) = &self.cm_note {
            col = col.child(
                div()
                    .text_color(if *ok { c(th.success) } else { c(th.error) })
                    .child(msg.clone()),
            );
        }
        for e in errs.iter() {
            col = col.child(div().text_color(c(th.error)).child(format!("• {e}")));
        }
        col.into_any_element()
    }
    fn ctxmenu_save(&mut self, cx: &mut Context<Self>) {
        use ssh_term_proto::ctxmenu;
        let Some(ed) = self.cm_editor.clone() else {
            return;
        };
        let text = ed.read(cx).value().to_string();
        let (items, errs) = ctxmenu::parse_custom(&text);
        if let Err(e) = toml::from_str::<toml::Table>(&text) {
            self.cm_note = Some((false, tf("cm.err_toml", &[("e", &e.message().trim())])));
            cx.notify();
            return;
        }
        let path = ctxmenu::custom_path();
        if let Some(d) = path.parent() {
            let _ = std::fs::create_dir_all(d);
        }
        match std::fs::write(&path, &text) {
            Ok(()) => {
                let _ = crate::audit_log().append(
                    "settings.change",
                    "user",
                    &format!(
                        "context_menu.toml items={} errors={}",
                        items.len(),
                        errs.len()
                    ),
                );
                self.cm_note = Some((
                    errs.is_empty(),
                    tf("cm.settings_saved", &[("n", &items.len())]),
                ));
            }
            Err(e) => self.cm_note = Some((false, format!("{}: {e}", path.display()))),
        }
        cx.notify();
    }
    fn about_extra(&self) -> AnyElement {
        let th = cur();
        let notices = include_str!("../THIRD_PARTY_NOTICES.md");
        let mut list = div()
            .flex()
            .flex_col()
            .gap_1()
            .p_3()
            .rounded(px(ui::R_SUB))
            .bg(crate::theme::settings_group_bg())
            .border_1()
            .border_color(crate::theme::divider());
        for line in notices.lines() {
            if line.starts_with("|---") || line.starts_with("| Our file") || line.trim().is_empty()
            {
                continue;
            }
            let cleaned = line.trim_end().replace("**", "").replace('`', "");
            let cleaned = if cleaned.starts_with('|') {
                cleaned
                    .trim_matches('|')
                    .split(" | ")
                    .map(str::trim)
                    .collect::<Vec<_>>()
                    .join("  ·  ")
            } else {
                cleaned
            };
            let l = cleaned.as_str();
            let el = if let Some(h) = l.strip_prefix("### ") {
                div()
                    .pt_1()
                    .text_size(px(ui::fs_body()))
                    .font_weight(FontWeight::MEDIUM)
                    .text_color(c(th.text))
                    .child(h.to_string())
            } else if let Some(h) = l.strip_prefix("## ") {
                div()
                    .pt_2()
                    .text_size(px(ui::fs_body()))
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(c(th.text))
                    .child(h.to_string())
            } else if let Some(h) = l.strip_prefix("# ") {
                div()
                    .text_size(px(ui::fs_body()))
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(c(th.text))
                    .child(h.to_string())
            } else {
                div()
                    .text_size(px(ui::fs_small()))
                    .text_color(c(th.subtext))
                    .child(l.to_string())
            };
            list = list.child(el);
        }
        let dm_src = "https://github.com/daxiangme/dm-rust";
        let dm_crate = "https://crates.io/crates/dm-rust";
        div()
            .flex()
            .flex_col()
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap_3()
                    .py_3()
                    .child(
                        div()
                            .size(px(40.))
                            .flex()
                            .items_center()
                            .justify_center()
                            .child(crate::file_icon::brand_icon(40.)),
                    )
                    .child(
                        div()
                            .flex()
                            .flex_col()
                            .child(
                                div()
                                    .text_size(px(ui::fs_title()))
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .text_color(c(th.text))
                                    .child("shellax"),
                            )
                            .child(
                                div()
                                    .text_size(px(ui::fs_small()))
                                    .text_color(c(th.overlay1))
                                    .child(tf(
                                        "settings.version",
                                        &[("v", &env!("CARGO_PKG_VERSION"))],
                                    )),
                            ),
                    ),
            )
            .child(div().pb_2().child(Self::github_about_card("about-github")))
            .child(Self::section_title(t("settings.about_drivers")))
            .child(
                div()
                    .text_size(px(ui::fs_small()))
                    .text_color(c(th.subtext))
                    .flex()
                    .flex_col()
                    .gap_1()
                    .pb_2()
                    .child(t("settings.about_dm_rust"))
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap_3()
                            .child(
                                div()
                                    .id("about-dm-gh")
                                    .text_color(c(th.accent))
                                    .cursor_pointer()
                                    .hover(|s| s.underline())
                                    .child("github.com/daxiangme/dm-rust")
                                    .on_click(move |_, _w, cx| cx.open_url(dm_src)),
                            )
                            .child(
                                div()
                                    .id("about-dm-crates")
                                    .text_color(c(th.accent))
                                    .cursor_pointer()
                                    .hover(|s| s.underline())
                                    .child("crates.io/crates/dm-rust")
                                    .on_click(move |_, _w, cx| cx.open_url(dm_crate)),
                            ),
                    )
                    .child(t("settings.about_dm_creds")),
            )
            .child(Self::section_title(t("ui.quick_start")))
            .child(
                div()
                    .text_size(px(ui::fs_small()))
                    .text_color(c(th.subtext))
                    .flex()
                    .flex_col()
                    .gap_1()
                    .child(t("ui.ctrl_shift_p_opens_the"))
                    .child(t("ui.tab_accepts_grey_suggestions_shift"))
                    .child(t("ui.ctrl_shift_c_v_copy")),
            )
            .child(Self::section_title(t(
                "ui.third_party_licenses_third_party",
            )))
            .child(list)
            .into_any_element()
    }
}

fn validate(path: &str, errors: &mut HashMap<String, String>) {
    let s = config::get();
    let msg = match path {
        "font.size" if !(8.0..=32.0).contains(&s.font.size) => Some(t("ui.font_size_must_be_8")),
        "font.line_height" if !(1.0..=2.0).contains(&s.font.line_height) => {
            Some(t("ui.line_height_must_be_1"))
        }
        "terminal.scrollback" if s.terminal.scrollback > 1_000_000 => {
            Some(t("ui.at_most_1_000_000"))
        }
        "suggest.filter_patterns" => {
            let bad: Vec<_> = s
                .suggest
                .filter_patterns
                .iter()
                .filter(|p| regex::Regex::new(p).is_err())
                .cloned()
                .collect();
            if !bad.is_empty() {
                errors.insert(
                    path.into(),
                    tf("settings.bad_regex", &[("list", &bad.join(", "))]),
                );
            }
            None
        }
        _ => None,
    };
    if let Some(m) = msg {
        errors.insert(path.into(), m.into());
    }
}

/// (file name, key type, SHA-256 fingerprint) for ~/.ssh/id_* with a matching .pub.
pub fn scan_keys() -> Vec<(String, String, String)> {
    let dir = std::path::PathBuf::from(std::env::var("HOME").unwrap_or_default()).join(".ssh");
    let mut out = vec![];
    let Ok(rd) = std::fs::read_dir(&dir) else {
        return out;
    };
    let mut names: Vec<String> = rd
        .filter_map(Result::ok)
        .map(|e| e.file_name().to_string_lossy().to_string())
        .collect();
    names.sort();
    for n in names {
        if n.ends_with(".pub")
            || n.starts_with("known_hosts")
            || n == "config"
            || n == "authorized_keys"
        {
            continue;
        }
        let Ok(pubs) = std::fs::read_to_string(dir.join(format!("{n}.pub"))) else {
            continue;
        };
        let kind = pubs
            .split_whitespace()
            .next()
            .unwrap_or("?")
            .trim_start_matches("ssh-")
            .to_string();
        let fp = russh::keys::PublicKey::from_openssh(pubs.trim())
            .map(|k| k.fingerprint(russh::keys::HashAlg::Sha256).to_string())
            .unwrap_or_else(|_| t("ui.cannot_parse_public_key").into());
        out.push((format!("~/.ssh/{n}"), kind, fp));
    }
    out
}

impl Render for SettingsView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let lang = ssh_term_proto::i18n::current() as u8;
        if self.lang_seen != lang {
            self.lang_seen = lang;
            let phs = [
                t("ui.rule_id_e_g_allow"),
                t("ui.principal_ai_claude"),
                t("ui.command_glob_e_g_make"),
                t("ui.reason_optional"),
            ];
            for (e, ph) in self.new_rule.clone().iter().zip(phs) {
                e.update(cx, |s, cx| s.set_placeholder(ph, window, cx));
            }
            self.search.update(cx, |s, cx| {
                s.set_placeholder(t("ui.search_settings"), window, cx)
            });
            self.tester.update(cx, |s, cx| {
                s.set_placeholder(t("ui.type_a_command_to_test"), window, cx)
            });
            self.ai_key.update(cx, |s, cx| {
                s.set_placeholder(t("ai.key_placeholder"), window, cx)
            });
            self.ai_model_search.update(cx, |s, cx| {
                s.set_placeholder(t("models.search"), window, cx)
            });
            self.cred_name
                .update(cx, |s, cx| s.set_placeholder(t("cred.ph_name"), window, cx));
            self.cred_user
                .update(cx, |s, cx| s.set_placeholder(t("cred.ph_user"), window, cx));
            self.cred_domain.update(cx, |s, cx| {
                s.set_placeholder(t("cred.ph_domain"), window, cx)
            });
            self.cred_secret.update(cx, |s, cx| {
                s.set_placeholder(t("cred.ph_secret"), window, cx)
            });
            self.cred_note
                .update(cx, |s, cx| s.set_placeholder(t("cred.ph_note"), window, cx));
            self.key_pass.update(cx, |s, cx| {
                s.set_placeholder(t("ui.key_passphrase_optional"), window, cx)
            });
            self.key_import.update(cx, |s, cx| {
                s.set_placeholder(t("ui.key_import_path"), window, cx)
            });
            self.theme_import.update(cx, |s, cx| {
                s.set_placeholder(t("ui.theme_import_path"), window, cx)
            });
            self.font_search.update(cx, |s, cx| {
                s.set_placeholder(t("ui.search_fonts"), window, cx)
            });
            self.proxy_host
                .update(cx, |s, cx| s.set_placeholder(t("proxy.addr"), window, cx));
            self.proxy_user
                .update(cx, |s, cx| s.set_placeholder(t("proxy.user"), window, cx));
            self.proxy_pass
                .update(cx, |s, cx| s.set_placeholder(t("proxy.pass"), window, cx));
            self.export_pass.update(cx, |s, cx| {
                s.set_placeholder(t("mig.export_pass_ph"), window, cx)
            });
            self.import_unlock_pass.update(cx, |s, cx| {
                s.set_placeholder(t("mig.unlock_pass_ph"), window, cx)
            });
            self.sync_local_dir.update(cx, |s, cx| {
                s.set_placeholder(t("mig.local_dir_ph"), window, cx)
            });
            self.sync_webdav_user.update(cx, |s, cx| {
                s.set_placeholder(t("mig.webdav_user_ph"), window, cx)
            });
            self.sync_webdav_pass.update(cx, |s, cx| {
                s.set_placeholder(t("mig.webdav_pass_ph"), window, cx)
            });
            self.sync_passphrase.update(cx, |s, cx| {
                s.set_placeholder(t("mig.sync_pass_ph"), window, cx)
            });
        }
        let th = cur();
        // The settings view is a tab page, so it fills the tab body instead of a fixed-size card.
        // `compact` keeps the category rail from squeezing the form in a narrow window.
        let compact = f32::from(window.viewport_size().width) < 980.0;
        let query = self.search.read(cx).value().to_string().to_lowercase();
        let mut rows = self.rows();
        // light / dark theme pickers only matter when following the system appearance
        if !config::get().general.check_updates {
            rows.retain(|r| !matches!(r.ctl, Ctl::Toggle("general.auto_download")));
        }
        if config::get().appearance.theme != "system" {
            rows.retain(|r| {
                !matches!(
                    r.ctl,
                    Ctl::Choice("appearance.light_theme", _)
                        | Ctl::Choice("appearance.dark_theme", _)
                )
            });
        }

        rows.retain(|r| r.cat.is_visible());
        if !self.cat.is_visible() {
            self.cat = Cat::Extensions;
        }

        // ---- left: search + categories
        let mut nav = div()
            .id("settings-nav")
            .w(px(if compact { 168. } else { 224. }))
            .flex_shrink_0()
            .h_full()
            .overflow_y_scroll()
            .flex()
            .flex_col()
            .gap(px(1.))
            .p(px(10.))
            .bg(crate::theme::settings_nav_bg())
            .rounded_bl(px(crate::card_layout::CARD_RADIUS - 1.))
            .border_r_1()
            .border_color(crate::theme::divider())
            .child(div().pb_2().child(ui::search_field(&self.search, false)));
        for (i, cat) in Cat::ALL.iter().copied().enumerate() {
            if !cat.is_visible() {
                continue;
            }
            let active = query.is_empty() && cat == self.cat;
            nav = nav.child(
                div()
                    .id(("cat", i))
                    .relative()
                    .h(px(30.))
                    .px(px(9.))
                    .rounded(px(ui::R_MD))
                    .flex()
                    .items_center()
                    .gap(px(8.))
                    .cursor_pointer()
                    .when(active, |d| {
                        d.bg(crate::theme::selected_bg())
                            .font_weight(FontWeight::MEDIUM)
                    })
                    .when(!active, |d| d.hover(|d| d.bg(crate::theme::hover_bg())))
                    .on_click(cx.listener(move |this, _, window, cx| {
                        this.cat = cat;
                        this.search.update(cx, |s, cx| s.set_value("", window, cx));
                        if cat == Cat::Proxy {
                            this.start_proxy_detect(false, cx);
                        }
                        if cat == Cat::Sync {
                            this.ensure_sync_loaded(window, cx);
                        }
                        cx.notify();
                    }))
                    .child(icon(
                        cat.icon(),
                        ui::IC_MD,
                        if active { c(th.accent) } else { c(th.overlay1) },
                    ))
                    .child(
                        div()
                            .text_size(px(ui::fs_body()))
                            .text_color(c(th.text))
                            .child(cat.name()),
                    ),
            );
        }

        // ---- right: form
        let mut body = div().flex().flex_col();
        if query.is_empty() {
            body = body
                .child(
                    div()
                        .text_size(px(ui::fs_page()))
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(c(th.text))
                        .child(self.cat.name()),
                )
                .child(
                    div()
                        .pt_1()
                        .pb_2()
                        .text_size(px(ui::fs_small()))
                        .text_color(c(th.subtext))
                        .child(self.cat.desc()),
                );
            let cur_cat = self.cat;
            if cur_cat == Cat::Appearance {
                body = body.child(self.scheme_preview());
            }
            if cur_cat == Cat::Proxy {
                body = body.child(self.proxy_extra(window, cx));
            } else {
                let els: Vec<AnyElement> = rows
                    .iter()
                    .enumerate()
                    .filter(|(_, r)| r.cat == cur_cat)
                    .map(|(i, row)| self.row_el(row, i, window, cx))
                    .collect();
                if !els.is_empty() {
                    body = body.child(Self::group_card(els));
                }
                let extra = match self.cat {
                    Cat::Permissions => Some(self.permissions_extra(window, cx)),
                    Cat::Tags => Some(self.tags_extra(window, cx)),
                    Cat::Credentials => Some(self.credentials_extra(cx)),
                    Cat::Agents => Some(self.agents_extra(cx)),
                    Cat::Keys => Some(self.keys_extra(window, cx)),
                    Cat::Audit => Some(self.audit_extra(cx)),
                    Cat::Suggest => Some(self.suggest_extra(cx)),
                    Cat::About => Some(self.about_extra()),
                    Cat::ContextMenu => Some(self.ctxmenu_extra(window, cx)),
                    Cat::Extensions => Some(self.extensions_extra(window, cx)),
                    Cat::Appearance => Some(self.appearance_extra(cx)),
                    Cat::Terminal => Some(self.terminal_extra(cx)),
                    Cat::General => Some(self.general_extra(cx)),
                    Cat::Sync => Some(self.sync_extra(window, cx)),
                    Cat::Ai => Some(self.ai_extra(window, cx)),
                    _ => None,
                };
                if let Some(e) = extra {
                    body = body.child(e);
                }
            }
        } else {
            let hits: Vec<(usize, &Row)> = rows
                .iter()
                .enumerate()
                .filter(|(_, r)| {
                    format!(
                        "{} {} {} {}",
                        r.label,
                        r.desc,
                        r.cat.name(),
                        match &r.ctl {
                            Ctl::Toggle(p)
                            | Ctl::Choice(p, _)
                            | Ctl::Text(p, _)
                            | Ctl::Slider(p, _)
                            | Ctl::Font(p) => *p,
                            _ => "",
                        }
                    )
                    .to_lowercase()
                    .contains(&query)
                })
                .collect();
            let cat_keywords = |cat: Cat| -> &'static str {
                match cat {
                    Cat::General => {
                        "general language startup update path explorer context menu shellax 常规 通用 语言 更新 环境变量 地址栏 右键菜单"
                    }
                    Cat::Sync => {
                        "sync migration backup export import bundle webdav git icloud onedrive syncthing e2ee restore 同步 换机 备份 导出 导入 迁移 加密 坚果云 网盘 恢复"
                    }
                    Cat::Extensions => {
                        "extensions plugins modules profile win-ops docker wasm catalog source 扩展 插件 模块 角色 镜像源"
                    }
                    Cat::Credentials => {
                        "credentials templates password private key ssh-agent ed25519 keygen 凭据 模板 密码 私钥 密钥"
                    }
                    Cat::Proxy => "proxy socks5 http https tunnel bypass 代理 隧道",
                    Cat::Ai => "ai llm provider api key model openai claude gemini deepseek 模型 接口",
                    Cat::Permissions => "permissions policy rules approval allow deny risk 权限 规则 审批 风控",
                    Cat::Tags => "tags production color label 标签 生产环境 颜色",
                    Cat::Keys => "shortcuts keybindings hotkeys keyboard 快捷键 键位",
                    Cat::Audit => "audit log history export 审计 日志",
                    Cat::Suggest => "suggest autocomplete completion 补全 建议",
                    Cat::ContextMenu => "context menu right click 右键菜单",
                    Cat::Agents => "agents claude codex cli install 代理 智能体 安装",
                    Cat::About => "about version license update 关于 版本 更新",
                    _ => "",
                }
            };
            let cat_hits: Vec<Cat> = Cat::ALL
                .iter()
                .copied()
                .filter(|cat| {
                    cat.is_visible()
                        && !hits.iter().any(|(_, r)| r.cat == *cat)
                        && format!("{} {} {}", cat.name(), cat.desc(), cat_keywords(*cat))
                            .to_lowercase()
                            .contains(&query)
                })
                .collect();
            let total_hits = hits.len() + cat_hits.len();
            body = body.child(
                div()
                    .text_size(px(ui::fs_page()))
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(c(th.text))
                    .child(tf("settings.search_results", &[("n", &total_hits)])),
            );
            if !cat_hits.is_empty() {
                body = body.child(Self::section_title(t("settings.search_sections")));
                let cat_cards: Vec<AnyElement> = cat_hits
                    .into_iter()
                    .enumerate()
                    .map(|(ci, cat)| {
                        div()
                            .id(("set-search-cat", ci))
                            .px(px(14.))
                            .py(px(10.))
                            .flex()
                            .items_center()
                            .gap_3()
                            .cursor_pointer()
                            .hover(|s| s.bg(crate::theme::hover_bg()))
                            .on_click(cx.listener(move |this, _, window, cx| {
                                this.cat = cat;
                                this.search.update(cx, |s, cx| s.set_value("", window, cx));
                                if cat == Cat::Proxy {
                                    this.start_proxy_detect(false, cx);
                                }
                                if cat == Cat::Credentials {
                                    this.refresh_cred_templates(cx);
                                    this.refresh_scanned_keys(cx);
                                }
                                if cat == Cat::Sync {
                                    this.ensure_sync_loaded(window, cx);
                                }
                                cx.notify();
                            }))
                            .child(icon(cat.icon(), ui::IC_MD, c(th.accent)))
                            .child(
                                div()
                                    .flex_1()
                                    .min_w_0()
                                    .flex()
                                    .flex_col()
                                    .gap(px(2.))
                                    .child(
                                        div()
                                            .text_size(px(ui::fs_body()))
                                            .font_weight(FontWeight::MEDIUM)
                                            .text_color(c(th.text))
                                            .child(cat.name()),
                                    )
                                    .child(
                                        div()
                                            .text_size(px(ui::fs_small()))
                                            .text_color(c(th.subtext))
                                            .overflow_hidden()
                                            .text_ellipsis()
                                            .whitespace_nowrap()
                                            .child(cat.desc()),
                                    ),
                            )
                            .child(icon(IconName::ChevronRight, ui::IC_SM, c(th.overlay1)))
                            .into_any_element()
                    })
                    .collect();
                body = body.child(Self::group_card(cat_cards));
            }
            let mut last = None;
            let mut group: Vec<AnyElement> = vec![];
            for (i, row) in hits {
                if last != Some(row.cat) {
                    if !group.is_empty() {
                        body = body.child(Self::group_card(std::mem::take(&mut group)));
                    }
                    body = body.child(Self::section_title(row.cat.name()));
                    last = Some(row.cat);
                }
                group.push(self.row_el(row, i, window, cx));
            }
            if !group.is_empty() {
                body = body.child(Self::group_card(group));
            }
            if total_hits == 0 {
                body = body.child(
                    div().pt_6().child(ui::empty_state(
                        IconName::Search,
                        t("settings.search_empty"),
                        Some(t("settings.search_empty_desc").into()),
                        vec![],
                        true,
                    )),
                );
            }
        }

        let me_close = cx.entity().downgrade();
        let header = ui::dialog_header(
            Some(IconName::Settings),
            c(cur().accent),
            t("ui.settings"),
            (!compact).then(|| t("ui.changes_are_saved_to_config").into()),
            Some(ui::dialog_close("settings-close", move |_w, cx| {
                let _ = me_close.update(cx, |_, cx| cx.emit(SettingsEvent::Close));
            })),
        );
        // 背景统一由外层圆角 `content_card` 绘制，避免 GPUI 矩形 overflow 裁切导致无圆角子节点在四角露底。
        div()
            .size_full()
            .min_w_0()
            .flex()
            .flex_col()
            .child(header)
            .child(
                div()
                    .flex_1()
                    .min_h_0()
                    .flex()
                    .flex_row()
                    .child(nav)
                    .child(
                        div()
                            .id("settings-scroll")
                            .flex_1()
                            .min_w_0()
                            .h_full()
                            .overflow_y_scroll()
                            .px(px(ui::SP_6))
                            .py_5()
                            .flex()
                            .flex_col()
                            .items_center()
                            .child(body.w_full().max_w(px(760.))),
                    ),
            )
    }
}

#[derive(Default, Clone)]
pub struct ModelState {
    pub loading: bool,
    pub list: Vec<ModelInfo>,
    pub fetched_at: Option<i64>,
    pub error: Option<String>,
    pub from_cache: bool,
}

pub fn location_label(l: &Location) -> String {
    match l {
        Location::Keychain => t("ai.loc_keychain").to_string(),
        Location::File(p) => tf("ai.loc_file", &[("path", &p.display())]),
    }
}

// ---------------------------------------------------------------- AI providers
impl SettingsView {
    fn start_proxy_detect(&mut self, force: bool, cx: &mut Context<Self>) {
        if self.proxy_detecting || (self.proxy_started && !force) {
            return;
        }
        self.proxy_started = true;
        self.proxy_detecting = true;
        let (tx, rx) = flume::bounded(1);
        std::thread::spawn(move || {
            let _ = tx.send(ssh_term_proto::proxy::detect());
        });
        cx.spawn(async move |this, cx| {
            let found = rx.recv_async().await.unwrap_or_default();
            let _ = this.update(cx, |this, cx| {
                this.proxy_detecting = false;
                this.proxy_candidates = found.candidates;
                this.proxy_bypass_suggest = found.bypass;
                cx.notify();
            });
        })
        .detach();
        cx.notify();
    }

    fn apply_proxy_candidate(
        &mut self,
        c: &ssh_term_proto::proxy::Candidate,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.proxy_http = matches!(c.kind, ssh_term_proto::proxy::Kind::Http);
        self.proxy_auth = c.user.is_some();
        let host = c.host.clone();
        let port = c.port.to_string();
        let (user, pass) = c.user.clone().unwrap_or_default();
        self.proxy_host
            .update(cx, |s, cx| s.set_value(host, window, cx));
        self.proxy_port
            .update(cx, |s, cx| s.set_value(port, window, cx));
        self.proxy_user
            .update(cx, |s, cx| s.set_value(user, window, cx));
        self.proxy_pass
            .update(cx, |s, cx| s.set_value(pass, window, cx));
        self.save_proxy_form(cx);
    }

    fn save_proxy_form(&mut self, cx: &mut Context<Self>) {
        let host = self.proxy_host.read(cx).value().trim().to_string();
        let port_s = self.proxy_port.read(cx).value().trim().to_string();
        if host.is_empty() {
            cx.emit(SettingsEvent::Toast {
                key: None,
                kind: crate::ToastKind::Error,
                msg: t("proxy.bad_host").into(),
            });
            return;
        }
        let port: u16 = match port_s.parse::<u16>() {
            Ok(p) if p > 0 => p,
            _ => {
                cx.emit(SettingsEvent::Toast {
                    key: None,
                    kind: crate::ToastKind::Error,
                    msg: t("proxy.bad_port").into(),
                });
                return;
            }
        };
        let user = if self.proxy_auth {
            let u = self.proxy_user.read(cx).value().trim().to_string();
            let pw = self.proxy_pass.read(cx).value().to_string();
            (!u.is_empty()).then(|| (u, pw))
        } else {
            None
        };
        let kind = if self.proxy_http {
            ssh_term_proto::proxy::Kind::Http
        } else {
            ssh_term_proto::proxy::Kind::Socks5
        };
        let url = ssh_term_proto::proxy::format_url(&ssh_term_proto::proxy::Proxy {
            kind,
            host: host.clone(),
            port,
            user,
        });
        let Ok(back) = ssh_term_proto::proxy::parse(&url) else {
            cx.emit(SettingsEvent::Toast {
                key: None,
                kind: crate::ToastKind::Error,
                msg: t("proxy.bad_url").into(),
            });
            return;
        };
        if back.host != host || back.port != port {
            cx.emit(SettingsEvent::Toast {
                key: None,
                kind: crate::ToastKind::Error,
                msg: t("proxy.bad_url").into(),
            });
            return;
        }
        let err = config::update(|s| s.ssh.proxy = url);
        self.proxy_note = None;
        match err {
            Some(e) => cx.emit(SettingsEvent::Toast {
                key: None,
                kind: crate::ToastKind::Error,
                msg: e,
            }),
            None => cx.emit(SettingsEvent::Toast {
                key: None,
                kind: crate::ToastKind::Success,
                msg: t("proxy.saved").into(),
            }),
        }
        cx.emit(SettingsEvent::Changed("ssh.proxy".into()));
        cx.notify();
    }

    fn clear_proxy(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.proxy_http = false;
        self.proxy_auth = false;
        self.proxy_host
            .update(cx, |s, cx| s.set_value("127.0.0.1", window, cx));
        self.proxy_port
            .update(cx, |s, cx| s.set_value("", window, cx));
        self.proxy_user
            .update(cx, |s, cx| s.set_value("", window, cx));
        self.proxy_pass
            .update(cx, |s, cx| s.set_value("", window, cx));
        let err = config::update(|s| s.ssh.proxy.clear());
        self.proxy_note = None;
        match err {
            Some(e) => cx.emit(SettingsEvent::Toast {
                key: None,
                kind: crate::ToastKind::Error,
                msg: e,
            }),
            None => cx.emit(SettingsEvent::Toast {
                key: None,
                kind: crate::ToastKind::Info,
                msg: t("proxy.cleared").into(),
            }),
        }
        cx.emit(SettingsEvent::Changed("ssh.proxy".into()));
        cx.notify();
    }

    fn proxy_extra(&mut self, window: &mut Window, cx: &mut Context<Self>) -> AnyElement {
        use ssh_term_proto::proxy::{candidate_label, Candidate, DetectSource};
        let th = cur();
        let card = |body: gpui::Div| {
            body.rounded(px(ui::R_LG))
                .p(px(12.))
                .flex()
                .flex_col()
                .gap(px(8.))
                .bg(crate::theme::settings_group_bg())
                .border_1()
                .border_color(crate::theme::divider())
        };
        let lab = |text: &str| {
            div()
                .w(px(72.))
                .flex_shrink_0()
                .text_size(px(ui::fs_body()))
                .text_color(c(cur().subtext))
                .child(text.to_string())
        };
        let saved = config::get().ssh.proxy.clone();
        let current = match ssh_term_proto::proxy::parse(saved.trim()) {
            Ok(p) => tf(
                "proxy.current",
                &[(
                    "url",
                    &candidate_label(&Candidate {
                        kind: p.kind,
                        host: p.host,
                        port: p.port,
                        user: p.user,
                        source: DetectSource::System,
                    }),
                )],
            ),
            Err(_) => t("proxy.current_none").into(),
        };
        let para = |s: &str| {
            div()
                .text_size(px(ui::fs_small()))
                .text_color(c(th.subtext))
                .whitespace_normal()
                .child(s.to_string())
        };
        let guide = card(div())
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap_2()
                    .child(icon(IconName::Info, ui::IC_SM, c(th.accent)))
                    .child(
                        div()
                            .text_size(px(ui::fs_body()))
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(c(th.text))
                            .child(t("proxy.howto_title")),
                    ),
            )
            .child(para(t("proxy.howto_1")))
            .child(para(t("proxy.howto_2")))
            .child(para(t("proxy.howto_3")));
        let mut detect = card(div()).child(
            div()
                .flex()
                .items_center()
                .gap_2()
                .child(
                    div()
                        .flex_1()
                        .text_size(px(ui::fs_body()))
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(c(th.text))
                        .child(t("proxy.detected")),
                )
                .child(
                    ui::button("proxy-redetect", t("proxy.redetect"), 0)
                        .on_click(cx.listener(|this, _, _, cx| this.start_proxy_detect(true, cx))),
                ),
        );
        if self.proxy_detecting {
            detect = detect.child(
                div()
                    .flex()
                    .items_center()
                    .gap_2()
                    .text_size(px(ui::fs_small()))
                    .text_color(c(th.subtext))
                    .child(ui::spinning_icon(
                        "proxy-detect-spin",
                        IconName::LoaderCircle,
                        ui::IC_SM,
                        c(th.accent),
                    ))
                    .child(t("proxy.detecting")),
            );
        } else if self.proxy_candidates.is_empty() {
            detect = detect.child(
                div()
                    .text_size(px(ui::fs_small()))
                    .text_color(c(th.subtext))
                    .whitespace_normal()
                    .child(t("proxy.none")),
            );
        } else {
            for (i, cnd) in self.proxy_candidates.clone().into_iter().enumerate() {
                let src = match cnd.source {
                    DetectSource::System => t("proxy.source_system"),
                    DetectSource::Env => t("proxy.source_env"),
                    DetectSource::Listen => t("proxy.source_listen"),
                };
                let label = candidate_label(&cnd);
                let chosen = cnd.clone();
                detect = detect.child(
                    div()
                        .flex()
                        .items_center()
                        .gap_2()
                        .child(ui::tag(src, c(th.info)))
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .text_size(px(ui::fs_body()))
                                .text_color(c(th.text))
                                .overflow_hidden()
                                .text_ellipsis()
                                .whitespace_nowrap()
                                .child(label),
                        )
                        .child(
                            ui::button(
                                SharedString::from(format!("proxy-use-{i}")),
                                t("proxy.use"),
                                1,
                            )
                            .on_click(cx.listener(
                                move |this, _, w, cx| this.apply_proxy_candidate(&chosen, w, cx),
                            )),
                        ),
                );
            }
        }
        if !self.proxy_bypass_suggest.is_empty() && config::get().ssh.no_proxy.trim().is_empty() {
            let hint = self.proxy_bypass_suggest.clone();
            detect = detect.child(
                div()
                    .flex()
                    .items_center()
                    .gap_2()
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .text_size(px(ui::fs_small()))
                            .text_color(c(th.overlay1))
                            .whitespace_normal()
                            .child(tf("proxy.bypass_suggest", &[("list", &hint)])),
                    )
                    .child(
                        ui::button("proxy-bypass", t("proxy.use_bypass"), 0).on_click(cx.listener(
                            move |this, _, w, cx| {
                                let list = this.proxy_bypass_suggest.clone();
                                if let Some(e) = this.inputs.get("ssh.no_proxy").cloned() {
                                    e.update(cx, |s, cx| s.set_value(list, w, cx));
                                } else {
                                    let _ = config::update(|s| s.ssh.no_proxy = list);
                                    cx.emit(SettingsEvent::Changed("ssh.no_proxy".into()));
                                }
                                cx.notify();
                            },
                        )),
                    ),
            );
        }
        let kinds = vec![
            ("socks5".to_string(), t("proxy.socks5").to_string()),
            ("http".to_string(), t("proxy.http").to_string()),
        ];
        let me = cx.entity().downgrade();
        let mut form = card(div())
            .child(
                div()
                    .text_size(px(ui::fs_body()))
                    .text_color(c(th.text))
                    .child(current),
            )
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap_3()
                    .child(lab(t("proxy.kind")))
                    .child(div().flex_1().child(ui::segmented(
                        "proxy-kind",
                        &kinds,
                        if self.proxy_http { "http" } else { "socks5" },
                        move |v, _, cx| {
                            let _ = me.update(cx, |this, cx| {
                                this.proxy_http = v == "http";
                                cx.notify();
                            });
                        },
                    ))),
            )
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap_3()
                    .child(lab(t("proxy.addr")))
                    .child(
                        div()
                            .flex_1()
                            .child(ui::text_field(&self.proxy_host, false)),
                    )
                    .child(lab(t("proxy.port")))
                    .child(
                        div()
                            .w(px(88.))
                            .child(ui::text_field(&self.proxy_port, false)),
                    ),
            )
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap_3()
                    .child(lab(t("proxy.auth")))
                    .child(Switch::new("proxy-auth").checked(self.proxy_auth).on_click(
                        cx.listener(|this, on: &bool, _, cx| {
                            this.proxy_auth = *on;
                            cx.notify();
                        }),
                    )),
            );
        if self.proxy_auth {
            form = form.child(
                div()
                    .flex()
                    .items_center()
                    .gap_3()
                    .child(lab(t("proxy.user")))
                    .child(
                        div()
                            .flex_1()
                            .child(ui::text_field(&self.proxy_user, false)),
                    )
                    .child(
                        div()
                            .flex_1()
                            .child(ui::text_field(&self.proxy_pass, false).mask_toggle()),
                    ),
            );
        }
        let no_proxy = self.input(
            "ssh.no_proxy",
            "10.*, 192.168.*, localhost",
            config::get().ssh.no_proxy.clone(),
            window,
            cx,
        );
        form = form.child(
            div()
                .flex()
                .items_start()
                .gap_3()
                .child(lab(t("proxy.no_proxy")))
                .child(
                    div()
                        .flex_1()
                        .flex()
                        .flex_col()
                        .gap(px(2.))
                        .child(ui::text_field(&no_proxy, false))
                        .child(
                            div()
                                .text_size(px(ui::fs_small()))
                                .text_color(c(th.overlay1))
                                .whitespace_normal()
                                .child(t("proxy.no_proxy_desc")),
                        ),
                ),
        );
        form = form.child(
            div()
                .text_size(px(ui::fs_small()))
                .text_color(c(th.overlay1))
                .whitespace_normal()
                .child(t("proxy.ai_note")),
        );
        form = form.child(
            div()
                .flex()
                .items_center()
                .gap_2()
                .child(
                    ui::button("proxy-save", t("proxy.save"), 1)
                        .on_click(cx.listener(|this, _, _, cx| this.save_proxy_form(cx))),
                )
                .child(
                    ui::button("proxy-clear", t("proxy.clear"), 0)
                        .on_click(cx.listener(|this, _, w, cx| this.clear_proxy(w, cx))),
                ),
        );
        if let Some((ok, msg)) = &self.proxy_note {
            let col = if *ok { c(th.success) } else { c(th.error) };
            form = form.child(
                div()
                    .text_size(px(ui::fs_body()))
                    .text_color(col)
                    .whitespace_normal()
                    .child(msg.clone()),
            );
        }
        div()
            .flex()
            .flex_col()
            .gap_3()
            .mt_1()
            .child(guide)
            .child(detect)
            .child(form)
            .into_any_element()
    }

    fn refresh_keys(&mut self) {
        let st = crate::secret_store();
        self.ai_keys = config::get()
            .ai
            .providers
            .iter()
            .map(|p| {
                (
                    p.id.clone(),
                    st.get(&p.secret_name())
                        .map(|(k, l)| (secrets::mask(&k), l)),
                )
            })
            .collect();
    }
    fn update_provider(&mut self, id: &str, f: impl FnOnce(&mut Provider), cx: &mut Context<Self>) {
        let id = id.to_string();
        let err = config::update(|s| {
            if let Some(p) = s.ai.providers.iter_mut().find(|p| p.id == id) {
                f(p);
            }
        });
        self.notice = err;
        cx.emit(SettingsEvent::Changed("ai.providers".into()));
        cx.notify();
    }
    fn provider_input(
        &mut self,
        id: &str,
        field: &'static str,
        ph: &str,
        val: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Entity<InputState> {
        let key = format!("aip.{id}.{field}");
        if let Some(e) = self.inputs.get(&key) {
            return e.clone();
        }
        let ph = ph.to_string();
        let e = cx.new(|cx| {
            InputState::new(window, cx)
                .placeholder(ph)
                .default_value(val)
        });
        let (pid, k2) = (id.to_string(), key.clone());
        self._subs.push(
            cx.subscribe_in(&e, window, move |this, st, ev: &InputEvent, _w, cx| {
                if !matches!(ev, InputEvent::Change) {
                    return;
                }
                let v = st.read(cx).value().trim().to_string();
                let mut bad = false;
                let vv = v.clone();
                this.update_provider(
                    &pid,
                    |p| match field {
                        "name" => p.name = vv,
                        "base_url" => p.base_url = vv,
                        "model" => p.model = vv,
                        "timeout_secs" => match vv.parse() {
                            Ok(n) if n > 0 => p.timeout_secs = n,
                            _ => bad = true,
                        },
                        "max_tokens" => match vv.parse() {
                            Ok(n) if n > 0 => p.max_tokens = n,
                            _ => bad = true,
                        },
                        _ => {}
                    },
                    cx,
                );
                if bad {
                    this.errors.insert(k2.clone(), t("ai.bad_number").into());
                } else {
                    this.errors.remove(&k2);
                }
                if field == "base_url" {
                    this.schedule_models(&pid, cx);
                }
            }),
        );
        self.inputs.insert(key, e.clone());
        e
    }

    fn ai_extra(&mut self, window: &mut Window, cx: &mut Context<Self>) -> AnyElement {
        let th = cur();
        let s = config::get();
        let default_id = s.ai.default_provider().map(|p| p.id.clone());
        let mut out = div().mt_4().flex().flex_col().gap_3();

        // Storage backend banner
        let probe = crate::secret_store();
        let backend = self
            .ai_keys
            .values()
            .flatten()
            .next()
            .map(|(_, l)| location_label(l))
            .unwrap_or_else(|| tf("ai.loc_pending", &[("path", &probe.file_path().display())]));
        out = out.child(
            div()
                .flex()
                .items_center()
                .gap_2()
                .p_2()
                .rounded(px(ui::R_MD))
                .bg(crate::theme::sub_bg())
                .text_size(px(ui::fs_small()))
                .text_color(c(th.subtext))
                .child(icon(IconName::KeyRound, ui::IC_SM, c(th.accent)))
                .child(tf("ai.key_storage", &[("where", &backend)])),
        );

        // Provider list header
        let add_menu = self.preset_menu("add", window, cx);
        out = out.child(Self::section_header_row(t("ai.providers"), add_menu));

        // Provider list
        let mut list = div()
            .flex()
            .flex_col()
            .rounded(px(ui::R_SUB))
            .border_1()
            .border_color(crate::theme::divider())
            .bg(crate::theme::settings_group_bg())
            .overflow_hidden();
        if s.ai.providers.is_empty() {
            list = list.child(
                div()
                    .p_4()
                    .text_center()
                    .text_size(px(ui::fs_small()))
                    .text_color(c(th.overlay1))
                    .child(t("ai.no_providers")),
            );
        }
        for (i, p) in s.ai.providers.iter().enumerate() {
            let sel = self.ai_sel.as_deref() == Some(p.id.as_str());
            let is_def = default_id.as_deref() == Some(p.id.as_str());
            let key = self.ai_keys.get(&p.id).cloned().flatten();
            let pid = p.id.clone();
            let pid2 = p.id.clone();
            let pid3 = p.id.clone();
            list = list.child(
                div()
                    .id(("aip", i))
                    .flex()
                    .items_center()
                    .gap_3()
                    .px_3()
                    .py(px(9.))
                    .cursor_pointer()
                    .when(i > 0, |d| {
                        d.border_t_1().border_color(crate::theme::divider())
                    })
                    .when(sel, |d| d.bg(crate::theme::selected_bg()))
                    .hover(|d| d.bg(crate::theme::hover_bg()))
                    .on_click(cx.listener(move |this, _, _w, cx| {
                        this.ai_sel = Some(pid.clone());
                        this.ai_key_reset(cx);
                        this.ai_dropdown = None;
                        this.load_models(&pid, false, cx);
                        cx.notify();
                    }))
                    .child(icon(
                        if p.kind == Kind::Anthropic {
                            IconName::Bot
                        } else {
                            IconName::Sparkles
                        },
                        ui::IC_MD,
                        if sel { c(th.accent) } else { c(th.overlay1) },
                    ))
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .flex()
                            .flex_col()
                            .child(
                                div()
                                    .flex()
                                    .items_center()
                                    .gap_2()
                                    .text_size(px(ui::fs_body()))
                                    .font_weight(FontWeight::MEDIUM)
                                    .text_color(c(th.text))
                                    .child(if p.name.is_empty() {
                                        p.id.clone()
                                    } else {
                                        p.name.clone()
                                    })
                                    .child(ui::tag(
                                        if p.kind == Kind::Anthropic {
                                            "Anthropic"
                                        } else {
                                            t("ai.kind_openai")
                                        },
                                        c(th.overlay1),
                                    ))
                                    .when(is_def, |d| {
                                        d.child(ui::tag(t("ai.default"), c(th.accent)))
                                    }),
                            )
                            .child(
                                div()
                                    .text_size(px(ui::fs_small()))
                                    .text_color(c(th.overlay1))
                                    .child(format!("{} · {}", p.model, p.base_url)),
                            ),
                    )
                    .child(
                        div()
                            .text_size(px(ui::fs_small()))
                            .font_family(SharedString::from(s.font.family.clone()))
                            .text_color(if key.is_some() {
                                c(th.success)
                            } else {
                                c(th.warning)
                            })
                            .child(
                                key.as_ref()
                                    .map(|k| k.0.clone())
                                    .unwrap_or_else(|| t("ai.no_key").into()),
                            ),
                    )
                    .when(!is_def, |d| {
                        d.child(
                            ui::button(
                                SharedString::from(format!("aip-def-{i}")),
                                t("ai.make_default"),
                                0,
                            )
                            .on_click(cx.listener(
                                move |this, _, _w, cx| {
                                    this.notice =
                                        config::update(|s| s.ai.default_provider = pid2.clone());
                                    cx.emit(SettingsEvent::Changed("ai.default_provider".into()));
                                    cx.notify();
                                },
                            )),
                        )
                    })
                    .child(
                        div()
                            .id(("aip-del", i))
                            .size(px(24.))
                            .rounded(px(ui::R_MD))
                            .flex()
                            .items_center()
                            .justify_center()
                            .cursor_pointer()
                            .hover(|d| d.bg(c(cur().error).opacity(0.15)))
                            .on_click(cx.listener(move |this, _, _w, cx| {
                                let name = config::get()
                                    .ai
                                    .providers
                                    .iter()
                                    .find(|p| p.id == pid3)
                                    .map(|p| p.secret_name());
                                if let Some(n) = name {
                                    crate::secret_store().delete(&n);
                                }
                                models::ModelCache::new(&crate::data_dir()).remove(&pid3);
                                this.notice = config::update(|s| {
                                    s.ai.providers.retain(|p| p.id != pid3);
                                    if s.ai.default_provider == pid3 {
                                        s.ai.default_provider =
                                            s.ai.providers
                                                .first()
                                                .map(|p| p.id.clone())
                                                .unwrap_or_default();
                                    }
                                });
                                if this.ai_sel.as_deref() == Some(pid3.as_str()) {
                                    this.ai_sel =
                                        config::get().ai.providers.first().map(|p| p.id.clone());
                                }
                                this.refresh_keys();
                                cx.emit(SettingsEvent::Changed("ai.providers".into()));
                                cx.notify();
                            }))
                            .child(icon(IconName::Trash, ui::IC_SM, c(th.error))),
                    ),
            );
        }
        out = out.child(list);

        // Editor for the selected provider
        let Some(p) = self
            .ai_sel
            .as_ref()
            .and_then(|id| s.ai.providers.iter().find(|p| &p.id == id))
            .cloned()
        else {
            return out.into_any_element();
        };

        let apply_menu = self.preset_menu("apply", window, cx);
        out = out.child(Self::section_header_row(t("ai.edit_provider"), apply_menu));

        let mut editor_card = div()
            .flex()
            .flex_col()
            .rounded(px(ui::R_SUB))
            .border_1()
            .border_color(crate::theme::divider())
            .bg(crate::theme::settings_group_bg())
            .overflow_hidden();

        // 1. Name
        let name_input = self.provider_input(&p.id, "name", "OpenAI", p.name.clone(), window, cx);
        editor_card = editor_card.child(
            div()
                .px_4()
                .py(px(10.))
                .flex()
                .items_center()
                .justify_between()
                .gap_4()
                .border_b_1()
                .border_color(crate::theme::divider())
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .flex()
                        .flex_col()
                        .gap(px(2.))
                        .child(
                            div()
                                .text_size(px(ui::fs_body()))
                                .font_weight(FontWeight::MEDIUM)
                                .text_color(c(th.text))
                                .child(t("ui.name")),
                        )
                        .child(
                            div()
                                .text_size(px(ui::fs_small()))
                                .text_color(c(th.overlay1))
                                .child(t("ai.name_desc")),
                        ),
                )
                .child(
                    div()
                        .w(px(280.))
                        .flex_shrink_0()
                        .child(ui::text_field(&name_input, false)),
                ),
        );

        // 2. Base URL
        let url_input = self.provider_input(
            &p.id,
            "base_url",
            "https://api.openai.com/v1",
            p.base_url.clone(),
            window,
            cx,
        );
        editor_card = editor_card.child(
            div()
                .px_4()
                .py(px(10.))
                .flex()
                .items_center()
                .justify_between()
                .gap_4()
                .border_b_1()
                .border_color(crate::theme::divider())
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .flex()
                        .flex_col()
                        .gap(px(2.))
                        .child(
                            div()
                                .text_size(px(ui::fs_body()))
                                .font_weight(FontWeight::MEDIUM)
                                .text_color(c(th.text))
                                .child(t("ui.base_url")),
                        )
                        .child(
                            div()
                                .text_size(px(ui::fs_small()))
                                .text_color(c(th.overlay1))
                                .child(t("ai.base_url_desc")),
                        ),
                )
                .child(
                    div()
                        .w(px(320.))
                        .flex_shrink_0()
                        .child(ui::text_field(&url_input, false)),
                ),
        );

        // 3. API Key & Test Connection
        let key = self.ai_keys.get(&p.id).cloned().flatten();
        let (sid, sid2, sid3) = (p.id.clone(), p.id.clone(), p.id.clone());
        let testing = self.ai_testing.as_deref() == Some(p.id.as_str());
        let res = self.ai_test.get(&p.id).cloned();

        let mut key_right = div().flex().items_center().gap_2();
        key_right = key_right.child(div().w(px(200.)).child(ui::text_field(&self.ai_key, false)));
        key_right = key_right.child(ui::button("aip-key-save", t("ui.save"), 1).on_click(
            cx.listener(move |this, _, window, cx| {
                let v = this.ai_key.read(cx).value().trim().to_string();
                if v.is_empty() {
                    return;
                }
                let name = config::get()
                    .ai
                    .providers
                    .iter()
                    .find(|p| p.id == sid)
                    .map(|p| p.secret_name());
                if let Some(n) = name {
                    self_ai_secret_toast(&n, &v, cx);
                    this.ai_note = None;
                }
                this.ai_key.update(cx, |s, cx| s.set_value("", window, cx));
                this.refresh_keys();
                this.load_models(&sid, true, cx);
                cx.notify();
            }),
        ));
        key_right = key_right.child(
            ui::button(
                "aip-test",
                if testing {
                    t("ai.testing")
                } else {
                    t("ai.test")
                },
                0,
            )
            .on_click(cx.listener(move |this, _, _w, cx| {
                if this.ai_testing.is_some() {
                    return;
                }
                let Some(p) = config::get()
                    .ai
                    .providers
                    .iter()
                    .find(|p| p.id == sid3)
                    .cloned()
                else {
                    return;
                };
                let key = crate::secret_store()
                    .get(&p.secret_name())
                    .map(|x| x.0)
                    .unwrap_or_default();
                this.ai_testing = Some(p.id.clone());
                cx.emit(SettingsEvent::Toast {
                    key: Some("conn-test"),
                    kind: crate::ToastKind::Loading,
                    msg: t("ai.testing").into(),
                });
                cx.notify();
                let task = cx.background_executor().spawn(async move {
                    ssh_term_proto::ai::test_connection(&p, &key)
                        .map(|r| (r.latency, r.model))
                        .map_err(|e| format!("{e:#}"))
                });
                let id = sid3.clone();
                cx.spawn(async move |this, cx| {
                    let r = task.await;
                    let _ = this.update(cx, |this, cx| {
                        this.ai_testing = None;
                        this.ai_test.remove(&id);
                        match r {
                            Ok((lat, model)) => cx.emit(SettingsEvent::Toast {
                                key: Some("conn-test"),
                                kind: crate::ToastKind::Success,
                                msg: tf("ai.test_ok", &[("ms", &lat.as_millis()), ("model", &model)]),
                            }),
                            Err(e) => cx.emit(SettingsEvent::Toast {
                                key: Some("conn-test"),
                                kind: crate::ToastKind::Error,
                                msg: tf("ai.test_fail", &[("e", &e)]),
                            }),
                        }
                        cx.notify();
                    });
                })
                .detach();
            })),
        );
        if key.is_some() {
            key_right = key_right.child(ui::button("aip-key-del", t("ui.delete"), 2).on_click(
                cx.listener(move |this, _, _w, cx| {
                    let name = config::get()
                        .ai
                        .providers
                        .iter()
                        .find(|p| p.id == sid2)
                        .map(|p| p.secret_name());
                    if let Some(n) = name {
                        crate::secret_store().delete(&n);
                    }
                    this.ai_note = None;
                    cx.emit(SettingsEvent::Toast {
                        key: None,
                        kind: crate::ToastKind::Info,
                        msg: t("ai.key_deleted").into(),
                    });
                    this.refresh_keys();
                    cx.notify();
                }),
            ));
        }

        let key_desc = match &key {
            Some((m, l)) => tf(
                "ai.key_saved",
                &[("mask", m), ("where", &location_label(l))],
            ),
            None => t("ai.key_none").to_string(),
        };

        editor_card = editor_card.child(
            div()
                .px_4()
                .py(px(10.))
                .flex()
                .flex_col()
                .gap(px(6.))
                .border_b_1()
                .border_color(crate::theme::divider())
                .child(
                    div()
                        .flex()
                        .flex_wrap()
                        .items_center()
                        .justify_between()
                        .gap_3()
                        .child(
                            div()
                                .flex_1()
                                .min_w(px(160.))
                                .flex()
                                .flex_col()
                                .gap(px(2.))
                                .child(
                                    div()
                                        .text_size(px(ui::fs_body()))
                                        .font_weight(FontWeight::MEDIUM)
                                        .text_color(c(th.text))
                                        .child("API Key"),
                                )
                                .child(
                                    div()
                                        .text_size(px(ui::fs_small()))
                                        .text_color(c(th.overlay1))
                                        .child(key_desc),
                                ),
                        )
                        .child(key_right),
                )
                .when_some(res, |d, (ok, msg)| {
                    d.child(
                        div()
                            .text_size(px(ui::fs_body()))
                            .text_color(if ok { c(th.success) } else { c(th.error) })
                            .child(msg),
                    )
                })
                .when_some(self.ai_note.clone(), |d, (ok, n)| {
                    d.child(
                        div()
                            .text_size(px(ui::fs_small()))
                            .text_color(if ok { c(th.subtext) } else { c(th.warning) })
                            .child(n),
                    )
                }),
        );

        // 4. Model picker
        editor_card = editor_card.child(
            div()
                .px_4()
                .py(px(8.))
                .border_b_1()
                .border_color(crate::theme::divider())
                .child(self.model_picker(&p, "model", window, cx)),
        );

        // 5. Collapsible Advanced Settings
        let adv_open = self.ai_advanced;
        let adv_header = div()
            .id("ai-adv-toggle")
            .px_4()
            .py(px(10.))
            .cursor_pointer()
            .flex()
            .items_center()
            .justify_between()
            .hover(|d| d.bg(crate::theme::hover_bg()))
            .on_click(cx.listener(|this, _, _, cx| {
                this.ai_advanced = !this.ai_advanced;
                cx.notify();
            }))
            .child(
                // Title and hint share one shrinking column, so a narrow pane ellipsizes the hint
                // instead of pushing 展开 / 收起 off the card.
                div()
                    .flex_1()
                    .min_w_0()
                    .flex()
                    .items_center()
                    .gap_2()
                    .child(icon(
                        if adv_open {
                            IconName::ChevronDown
                        } else {
                            IconName::ChevronRight
                        },
                        ui::IC_SM,
                        c(th.overlay1),
                    ))
                    .child(
                        div()
                            .flex_shrink_0()
                            .text_size(px(ui::fs_body()))
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(c(th.text))
                            .child(t("ai.advanced_settings")),
                    )
                    .child(
                        div()
                            .min_w_0()
                            .overflow_hidden()
                            .whitespace_nowrap()
                            .text_ellipsis()
                            .text_size(px(ui::fs_small()))
                            .text_color(c(th.overlay1))
                            .child(t("ai.advanced_settings_desc")),
                    ),
            )
            .child(
                div()
                    .flex_shrink_0()
                    .text_size(px(ui::fs_body()))
                    .text_color(c(th.accent))
                    .child(if adv_open {
                        t("ai.collapse")
                    } else {
                        t("ai.expand")
                    }),
            );
        editor_card = editor_card.child(adv_header);

        if adv_open {
            let pid = p.id.clone();
            let me = cx.entity().downgrade();
            let kind_opts = opts(&[("openai", t("ai.kind_openai")), ("anthropic", "Anthropic")]);

            // Protocol kind
            editor_card = editor_card.child(
                div()
                    .px_4()
                    .py(px(10.))
                    .flex()
                    .items_center()
                    .justify_between()
                    .gap_4()
                    .border_t_1()
                    .border_color(crate::theme::divider())
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .flex()
                            .flex_col()
                            .gap(px(2.))
                            .child(
                                div()
                                    .text_size(px(ui::fs_body()))
                                    .font_weight(FontWeight::MEDIUM)
                                    .text_color(c(th.text))
                                    .child(t("ai.kind")),
                            )
                            .child(
                                div()
                                    .text_size(px(ui::fs_small()))
                                    .text_color(c(th.overlay1))
                                    .child(t("ai.kind.d")),
                            ),
                    )
                    // Right-hand column like every settings row: the control keeps its own width, so
                    // the segmented control's `w_full` cannot starve the label of its column.
                    .child(
                        div()
                            .flex_shrink_0()
                            .flex()
                            .items_center()
                            .justify_end()
                            .child(ui::segmented(
                                "aip-kind",
                                &kind_opts,
                                p.kind.id(),
                                move |v, _w, cx| {
                                    let pid = pid.clone();
                                    let _ = me.update(cx, |this, cx| {
                                        this.update_provider(
                                            &pid,
                                            |p| {
                                                let k = Kind::from_id(&v);
                                                if k != p.kind
                                                    && k == Kind::Anthropic
                                                    && p.base_url.contains("openai.com")
                                                {
                                                    p.base_url = "https://api.anthropic.com".into();
                                                    p.model = "claude-sonnet-4-5".into();
                                                }
                                                p.kind = k;
                                            },
                                            cx,
                                        )
                                    });
                                },
                            )),
                    ),
            );

            // Fast / Command Model
            editor_card = editor_card.child(
                div()
                    .px_4()
                    .py(px(8.))
                    .border_t_1()
                    .border_color(crate::theme::divider())
                    .child(self.model_picker(&p, "fast_model", window, cx)),
            );

            // Timeout
            let timeout_in = self.provider_input(
                &p.id,
                "timeout_secs",
                "30",
                p.timeout_secs.to_string(),
                window,
                cx,
            );
            editor_card = editor_card.child(
                div()
                    .px_4()
                    .py(px(10.))
                    .flex()
                    .items_center()
                    .justify_between()
                    .gap_4()
                    .border_t_1()
                    .border_color(crate::theme::divider())
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .flex()
                            .flex_col()
                            .gap(px(2.))
                            .child(
                                div()
                                    .text_size(px(ui::fs_body()))
                                    .font_weight(FontWeight::MEDIUM)
                                    .text_color(c(th.text))
                                    .child(t("ai.timeout")),
                            )
                            .child(
                                div()
                                    .text_size(px(ui::fs_small()))
                                    .text_color(c(th.overlay1))
                                    .child(t("ai.timeout.d")),
                            ),
                    )
                    .child(
                        div()
                            .w(px(200.))
                            .flex_shrink_0()
                            .child(ui::text_field(&timeout_in, false)),
                    ),
            );

            // Temperature
            let temp_ctl = self.slider_control(
                &format!("aip.{}.temperature", p.id),
                SliderKind::AiTemperature,
                p.temperature,
                240.,
                54.,
                window,
                cx,
            );
            editor_card = editor_card.child(
                div()
                    .px_4()
                    .py(px(10.))
                    .flex()
                    .items_center()
                    .justify_between()
                    .gap_4()
                    .border_t_1()
                    .border_color(crate::theme::divider())
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .flex()
                            .flex_col()
                            .gap(px(2.))
                            .child(
                                div()
                                    .text_size(px(ui::fs_body()))
                                    .font_weight(FontWeight::MEDIUM)
                                    .text_color(c(th.text))
                                    .child(t("ai.temperature")),
                            )
                            .child(
                                div()
                                    .text_size(px(ui::fs_small()))
                                    .text_color(c(th.overlay1))
                                    .child(t("ai.temperature.d")),
                            ),
                    )
                    .child(temp_ctl),
            );

            // Max Tokens
            let tokens_in = self.provider_input(
                &p.id,
                "max_tokens",
                "512",
                p.max_tokens.to_string(),
                window,
                cx,
            );
            editor_card = editor_card.child(
                div()
                    .px_4()
                    .py(px(10.))
                    .flex()
                    .items_center()
                    .justify_between()
                    .gap_4()
                    .border_t_1()
                    .border_color(crate::theme::divider())
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .flex()
                            .flex_col()
                            .gap(px(2.))
                            .child(
                                div()
                                    .text_size(px(ui::fs_body()))
                                    .font_weight(FontWeight::MEDIUM)
                                    .text_color(c(th.text))
                                    .child(t("ai.max_tokens")),
                            )
                            .child(
                                div()
                                    .text_size(px(ui::fs_small()))
                                    .text_color(c(th.overlay1))
                                    .child(t("ai.max_tokens.d")),
                            ),
                    )
                    .child(
                        div()
                            .w(px(200.))
                            .flex_shrink_0()
                            .child(ui::text_field(&tokens_in, false)),
                    ),
            );
        }

        out = out.child(editor_card);
        out.into_any_element()
    }

    fn ai_key_reset(&mut self, _cx: &mut Context<Self>) {
        self.ai_note = None;
    }
}

fn self_ai_secret_toast(name: &str, val: &str, cx: &mut Context<SettingsView>) {
    match crate::secret_store().set(name, val) {
        Ok((Location::Keychain, _)) => cx.emit(SettingsEvent::Toast {
            key: None,
            kind: crate::ToastKind::Success,
            msg: t("ai.saved_keychain").into(),
        }),
        Ok((l, why)) => cx.emit(SettingsEvent::Toast {
            key: None,
            kind: crate::ToastKind::Warn,
            msg: tf(
                "ai.saved_fallback",
                &[
                    ("where", &location_label(&l)),
                    (
                        "why",
                        &why.unwrap_or_default()
                            .split(": ")
                            .last()
                            .unwrap_or("")
                            .chars()
                            .take(80)
                            .collect::<String>(),
                    ),
                ],
            ),
        }),
        Err(e) => cx.emit(SettingsEvent::Toast {
            key: None,
            kind: crate::ToastKind::Error,
            msg: format!("{e:#}"),
        }),
    }
}

impl SettingsView {

    fn preset_menu(
        &mut self,
        mode: &'static str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> gpui::Div {
        let th = cur();
        let open = if mode == "add" {
            self.ai_add_dropdown
        } else {
            self.ai_template_dropdown
        };
        let cur_preset = self.ai_sel.as_ref().and_then(|id| {
            config::get()
                .ai
                .providers
                .iter()
                .find(|p| &p.id == id)
                .map(|p| p.preset.clone())
        });
        let cur_name = cur_preset
            .as_deref()
            .and_then(|id| models::PRESETS.iter().find(|p| p.id == id))
            .map(|p| p.name)
            .unwrap_or(t("models.preset_custom"));

        let btn = if mode == "add" {
            ui::button("ai-add-btn", t("ai.add_provider"), 1)
                .gap_1()
                .on_click(cx.listener(|this, ev: &gpui::ClickEvent, _, cx| {
                    this.ai_menu_at = Some(ev.position());
                    this.ai_add_dropdown = !this.ai_add_dropdown;
                    this.ai_template_dropdown = false;
                    cx.notify();
                }))
                .child(icon(
                    if open {
                        IconName::ChevronUp
                    } else {
                        IconName::ChevronDown
                    },
                    ui::IC_XS,
                    crate::theme::on_accent(),
                ))
        } else {
            div()
                .id("ai-tpl-btn")
                .px_3()
                .h(px(ui::H_DEFAULT))
                .rounded(px(ui::R_MD))
                .cursor_pointer()
                .bg(c(th.surface0))
                .border_1()
                .border_color(crate::theme::divider())
                .text_color(c(th.text))
                .text_size(px(ui::fs_body()))
                .font_weight(FontWeight::MEDIUM)
                .flex()
                .items_center()
                .gap_2()
                .hover(|d| d.bg(crate::theme::hover_bg()))
                .on_click(cx.listener(|this, ev: &gpui::ClickEvent, _, cx| {
                    this.ai_menu_at = Some(ev.position());
                    this.ai_template_dropdown = !this.ai_template_dropdown;
                    this.ai_add_dropdown = false;
                    cx.notify();
                }))
                .child(
                    div()
                        .text_color(c(th.overlay1))
                        .text_size(px(ui::fs_small()))
                        .child(t("models.template")),
                )
                .child(div().child(cur_name))
                .child(icon(
                    if open {
                        IconName::ChevronUp
                    } else {
                        IconName::ChevronDown
                    },
                    ui::IC_XS,
                    c(th.overlay1),
                ))
        };
        let anchor_slot = if mode == "add" {
            self.ai_add_anchor.clone()
        } else {
            self.ai_tpl_anchor.clone()
        };
        let record = anchor_slot.clone();
        let mut trigger = div().relative().child(
            div()
                .on_children_prepainted(move |bounds, _, _| {
                    if let Some(b) = bounds.first().copied() {
                        record.set(Some(b));
                    }
                })
                .child(btn),
        );

        if open {
            let trigger_bounds = anchor_slot.get().unwrap_or_else(|| {
                let p = self
                    .ai_menu_at
                    .unwrap_or_else(|| gpui::point(px(80.), px(80.)));
                gpui::Bounds::new(p, gpui::size(px(1.), px(28.)))
            });
            let (anchor, pos, max_h) = place_preset_menu(trigger_bounds, window.viewport_size());
            let mut popover = ui::popover()
                .id(SharedString::from(format!("pop-preset-{mode}")))
                .occlude()
                .w(px(PRESET_MENU_W))
                .max_h(px(max_h))
                .overflow_y_scroll()
                .p(px(6.))
                .flex()
                .flex_col()
                .gap(px(2.))
                .on_mouse_down_out(cx.listener(move |this, _, _, cx| {
                    if mode == "add" {
                        this.ai_add_dropdown = false;
                    } else {
                        this.ai_template_dropdown = false;
                    }
                    cx.notify();
                }));

            for (i, pr) in models::PRESETS.iter().enumerate() {
                let active = mode == "apply" && cur_preset.as_deref() == Some(pr.id);
                let label = if pr.id == "custom" {
                    t("models.preset_custom")
                } else {
                    pr.name
                };
                let is_anthropic = pr.kind == Kind::Anthropic;
                popover = popover.child(
                    div()
                        .id(SharedString::from(format!("pr-opt-{mode}-{i}")))
                        .flex_shrink_0()
                        .px_2()
                        .py(px(6.))
                        .rounded(px(ui::R_MD))
                        .cursor_pointer()
                        .flex()
                        .items_center()
                        .justify_between()
                        .when(active, |d| d.bg(crate::theme::selected_bg()))
                        .hover(|d| d.bg(crate::theme::hover_bg()))
                        .on_click(cx.listener(move |this, _, window, cx| {
                            let pr = &models::PRESETS[i];
                            if mode == "add" {
                                this.ai_add_dropdown = false;
                                let id =
                                    format!("p{}", chrono::Local::now().format("%m%d%H%M%S%3f"));
                                let p = Provider {
                                    id: id.clone(),
                                    name: if pr.id == "custom" {
                                        t("models.preset_custom").to_string()
                                    } else {
                                        pr.name.to_string()
                                    },
                                    kind: pr.kind,
                                    base_url: pr.base_url.into(),
                                    model: pr.model.into(),
                                    fast_model: pr.fast_model.into(),
                                    preset: pr.id.into(),
                                    ..Default::default()
                                };
                                this.notice = config::update(|s| {
                                    if s.ai.default_provider.is_empty() {
                                        s.ai.default_provider = id.clone();
                                    }
                                    s.ai.providers.push(p);
                                });
                                this.ai_sel = Some(id.clone());
                                this.refresh_keys();
                                this.ai_key_reset(cx);
                                if !pr.needs_key {
                                    this.load_models(&id, true, cx);
                                }
                            } else if let Some(id) = this.ai_sel.clone() {
                                this.ai_template_dropdown = false;
                                this.update_provider(
                                    &id,
                                    |p| {
                                        p.preset = pr.id.into();
                                        p.kind = pr.kind;
                                        if !pr.base_url.is_empty() {
                                            p.base_url = pr.base_url.into();
                                        }
                                        if !pr.model.is_empty() {
                                            p.model = pr.model.into();
                                        }
                                        p.fast_model = pr.fast_model.into();
                                    },
                                    cx,
                                );
                                this.inputs
                                    .retain(|k, _| !k.starts_with(&format!("aip.{id}.")));
                                this.sliders
                                    .retain(|k, _| !k.starts_with(&format!("aip.{id}.")));
                                let _ = window;
                                this.load_models(&id, true, cx);
                            }
                            cx.emit(SettingsEvent::Changed("ai.providers".into()));
                            cx.notify();
                        }))
                        .child(
                            div()
                                .flex()
                                .items_center()
                                .gap_2()
                                .min_w_0()
                                .child(icon(
                                    if is_anthropic {
                                        IconName::Bot
                                    } else {
                                        IconName::Sparkles
                                    },
                                    ui::IC_SM,
                                    if active { c(th.accent) } else { c(th.overlay1) },
                                ))
                                .child(
                                    div()
                                        .min_w_0()
                                        .text_size(px(ui::fs_body()))
                                        .whitespace_nowrap()
                                        .overflow_hidden()
                                        .text_ellipsis()
                                        .text_color(if active { c(th.accent) } else { c(th.text) })
                                        .child(label),
                                ),
                        )
                        .when(active, |d| {
                            d.child(icon(IconName::Check, ui::IC_XS, c(th.accent)))
                        }),
                );
            }
            trigger = trigger.child(
                gpui::deferred(
                    gpui::anchored()
                        .anchor(anchor)
                        .position(pos)
                        .snap_to_window_with_margin(px(crate::ui::EDGE_MARGIN))
                        .child(popover),
                )
                .with_priority(3),
            );
        }

        trigger
    }

    /// Show cached models at once; fetch when forced, missing or stale.
    fn load_models(&mut self, id: &str, force: bool, cx: &mut Context<Self>) {
        let cfg = config::get();
        let Some(p) = cfg.ai.providers.iter().find(|p| p.id == id).cloned() else {
            return;
        };
        let base = models::api_base(p.kind, &p.base_url);
        let now = chrono::Utc::now().timestamp();
        let ttl = (cfg.ai.models_cache_hours.max(1) * 3600) as i64;
        let cache = models::ModelCache::new(&crate::data_dir());
        let cached = cache.get(id, &base);
        let st = self.ai_models.entry(id.to_string()).or_default();
        if let Some(e) = &cached {
            st.list = e.models.clone();
            st.fetched_at = Some(e.fetched_at);
            st.from_cache = true;
            st.error = None;
        } else if force {
            st.list.clear();
            st.fetched_at = None;
        }
        let stale = cached
            .as_ref()
            .map(|e| !models::is_fresh(e, now, ttl))
            .unwrap_or(true);
        let key = crate::secret_store()
            .get(&p.secret_name())
            .map(|x| x.0)
            .unwrap_or_default();
        let can = !key.is_empty()
            || !models::preset(&p.preset)
                .map(|x| x.needs_key)
                .unwrap_or(true)
            || p.base_url.contains("127.0.0.1")
            || p.base_url.contains("localhost");
        if !(force || (stale && can)) || p.base_url.trim().is_empty() {
            cx.notify();
            return;
        }
        st.loading = true;
        st.error = None;
        cx.notify();
        let dir = crate::data_dir();
        let task = cx.background_executor().spawn(async move {
            let mut list = models::list_models(&p, &key).map_err(|e| format!("{e:#}"))?;
            if let Some(meta) = models::models_dev(&dir, now, 86400) {
                models::enrich(&mut list, &p.preset, &meta);
            }
            Ok::<_, String>(list)
        });
        let id = id.to_string();
        cx.spawn(async move |this, cx| {
            let r = task.await;
            let _ = this.update(cx, |this, cx| {
                let st = this.ai_models.entry(id.clone()).or_default();
                st.loading = false;
                match r {
                    Ok(list) => {
                        let _ = models::ModelCache::new(&crate::data_dir()).put(
                            &id,
                            &base,
                            list.clone(),
                            now,
                        );
                        st.list = list;
                        st.fetched_at = Some(now);
                        st.from_cache = false;
                        st.error = None;
                    }
                    Err(e) => st.error = Some(e),
                }
                cx.notify();
            });
        })
        .detach();
    }
    /// Debounced refetch after the base URL was edited.
    fn schedule_models(&mut self, id: &str, cx: &mut Context<Self>) {
        self.ai_url_gen += 1;
        let gen = self.ai_url_gen;
        let id = id.to_string();
        cx.spawn(async move |this, cx| {
            cx.background_executor()
                .timer(std::time::Duration::from_millis(900))
                .await;
            let _ = this.update(cx, |this, cx| {
                if this.ai_url_gen == gen {
                    this.load_models(&id, true, cx)
                }
            });
        })
        .detach();
    }

    fn model_picker(
        &mut self,
        p: &Provider,
        field: &'static str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> gpui::Div {
        let th = cur();
        let val = if field == "model" {
            p.model.clone()
        } else {
            p.fast_model.clone()
        };
        let e = self.provider_input(
            &p.id,
            field,
            if field == "model" {
                "gpt-4.1"
            } else {
                t("models.fast_ph")
            },
            val.clone(),
            window,
            cx,
        );
        let st = self.ai_models.get(&p.id).cloned().unwrap_or_default();
        let chat_only = config::get().ai.chat_models_only;
        let shown = models::filter_chat(&st.list, chat_only);
        let open = self.ai_dropdown == Some(field);
        let pid = p.id.clone();
        let status: (gpui::Hsla, String) = if st.loading {
            (c(th.accent), t("models.loading").into())
        } else if let Some(err) = &st.error {
            (c(th.error), tf("models.error", &[("e", err)]))
        } else if let Some(ts) = st.fetched_at {
            let when = chrono::DateTime::from_timestamp(ts, 0)
                .map(|d| {
                    d.with_timezone(&chrono::Local)
                        .format("%m-%d %H:%M")
                        .to_string()
                })
                .unwrap_or_default();
            (
                c(th.overlay1),
                tf(
                    if st.from_cache {
                        "models.count_cached"
                    } else {
                        "models.count"
                    },
                    &[
                        ("n", &shown.len()),
                        ("total", &st.list.len()),
                        ("when", &when),
                    ],
                ),
            )
        } else {
            (c(th.overlay1), t("models.none_yet").into())
        };
        let label = if field == "model" {
            t("ui.model")
        } else {
            t("models.fast")
        };
        let desc = if field == "model" {
            t("models.model.d")
        } else {
            t("models.fast.d")
        };
        let mut col = div()
            .py(px(4.))
            .flex()
            .flex_col()
            .gap_2()
            .child(
                div()
                    .flex()
                    .flex_wrap()
                    .items_center()
                    .gap_3()
                    .child(
                        div()
                            .flex_1()
                            .min_w(px(140.))
                            .flex()
                            .flex_col()
                            .text_size(px(ui::fs_body()))
                            .text_color(c(th.text))
                            .child(label)
                            .child(
                                div()
                                    .text_size(px(ui::fs_small()))
                                    .text_color(c(th.overlay1))
                                    .child(desc),
                            ),
                    )
                    .child(
                        div()
                            .w(px(240.))
                            .flex_shrink_0()
                            .child(ui::text_field(&e, false)),
                    )
                    .child(
                        ui::button(
                            SharedString::from(format!("mdl-open-{field}")),
                            if open {
                                t("models.close_list")
                            } else {
                                t("models.pick")
                            },
                            0,
                        )
                        .on_click(cx.listener(
                            move |this, _, window, cx| {
                                this.ai_dropdown = if this.ai_dropdown == Some(field) {
                                    None
                                } else {
                                    Some(field)
                                };
                                this.ai_model_search.update(cx, |s, cx| {
                                    s.set_value("", window, cx);
                                    s.focus(window, cx);
                                });
                                cx.notify();
                            },
                        )),
                    )
                    .when(field == "model", |d| {
                        d.child(
                            ui::button(
                                "mdl-refresh",
                                if st.loading {
                                    t("models.loading_short")
                                } else {
                                    t("models.refresh")
                                },
                                1,
                            )
                            .on_click(
                                cx.listener(move |this, _, _w, cx| {
                                    this.load_models(&pid, true, cx)
                                }),
                            ),
                        )
                    }),
            )
            .when(field == "model", |d| {
                d.child(
                    div()
                        .flex()
                        .items_center()
                        .gap_2()
                        .text_size(px(ui::fs_body()))
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .text_color(status.0)
                                .child(status.1),
                        )
                        .child(
                            div()
                                .text_color(c(th.overlay1))
                                .child(t("models.chat_only")),
                        )
                        .child(
                            Switch::new("mdl-chat-only")
                                .small()
                                .checked(chat_only)
                                .on_click(cx.listener(|this, v: &bool, _w, cx| {
                                    this.set("ai.chat_models_only", toml::Value::Boolean(*v), cx)
                                })),
                        ),
                )
            });
        if open {
            let q = self.ai_model_search.read(cx).value().to_string();
            let hits = models::search(&shown, &q);
            let mut list = div()
                .id(SharedString::from(format!("mdl-list-{field}")))
                .max_h(px(260.))
                .overflow_y_scroll()
                .flex()
                .flex_col();
            if hits.is_empty() {
                list = list.child(
                    div()
                        .p_2()
                        .text_size(px(ui::fs_small()))
                        .text_color(c(th.overlay1))
                        .child(if st.list.is_empty() {
                            t("models.empty_manual")
                        } else {
                            t("models.no_match")
                        }),
                );
            }
            for (i, m) in hits.iter().take(300).enumerate() {
                let id = m.id.clone();
                let pid = p.id.clone();
                let sel = m.id == val;
                let mut meta = vec![];
                if let Some(c) = m.context {
                    meta.push(if c >= 1000 {
                        format!("{}K ctx", c / 1000)
                    } else {
                        format!("{c} ctx")
                    });
                }
                if let (Some(a), Some(b)) = (m.price_in, m.price_out) {
                    meta.push(format!("${a:.2} / ${b:.2} per 1M"));
                }
                if m.usage != models::Use::Chat {
                    meta.push(format!("{:?}", m.usage).to_lowercase());
                }
                list = list.child(
                    div()
                        .id(("mdl", i))
                        .flex_shrink_0()
                        .px_2()
                        .py(px(5.))
                        .flex()
                        .items_center()
                        .gap_2()
                        .cursor_pointer()
                        .rounded(px(ui::R_MD))
                        .when(sel, |d| d.bg(crate::theme::selected_bg()))
                        .hover(|d| d.bg(crate::theme::hover_bg()))
                        .on_click(cx.listener(move |this, _, window, cx| {
                            let v = id.clone();
                            this.update_provider(
                                &pid,
                                |p| {
                                    if field == "model" {
                                        p.model = v.clone()
                                    } else {
                                        p.fast_model = v.clone()
                                    }
                                },
                                cx,
                            );
                            if let Some(inp) =
                                this.inputs.get(&format!("aip.{pid}.{field}")).cloned()
                            {
                                inp.update(cx, |s, cx| s.set_value(id.clone(), window, cx));
                            }
                            this.ai_dropdown = None;
                            cx.notify();
                        }))
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .flex()
                                .flex_col()
                                .child(
                                    div()
                                        .text_size(px(ui::fs_body()))
                                        .text_color(c(th.text))
                                        .child(m.id.clone()),
                                )
                                .when(!m.name.is_empty(), |d| {
                                    d.child(
                                        div()
                                            .text_size(px(ui::fs_small()))
                                            .text_color(c(th.overlay1))
                                            .child(m.name.clone()),
                                    )
                                }),
                        )
                        .child(
                            div()
                                .text_size(px(ui::fs_small()))
                                .text_color(c(th.overlay0))
                                .child(meta.join(" · ")),
                        ),
                );
            }
            col = col.child(
                div()
                    .mt_1()
                    .p_2()
                    .rounded(px(ui::R_SUB))
                    .border_1()
                    .border_color(crate::theme::divider())
                    .bg(crate::theme::sub_bg())
                    .flex()
                    .flex_col()
                    .gap_1()
                    .child(ui::search_field(&self.ai_model_search, false))
                    .child(
                        div()
                            .text_size(px(ui::fs_small()))
                            .text_color(c(th.overlay0))
                            .child(tf("models.list_hint", &[("n", &hits.len())])),
                    )
                    .child(list),
            );
        }
        col
    }
}

/// Width of the provider preset menu. Long enough for "通义千问 DashScope" and the custom label.
const PRESET_MENU_W: f32 = 280.;
/// Preferred height: all ten presets, without scrolling, when the window has the room.
const PRESET_MENU_WANT: f32 = 380.;

/// Anchor the preset menu to `trigger` so the whole list stays inside `viewport`.
/// Opens downward when that side can hold the list (or has more room); otherwise upward.
/// The returned height is the scrollport cap — shorter than the list, the menu scrolls.
fn place_preset_menu(
    trigger: gpui::Bounds<gpui::Pixels>,
    viewport: gpui::Size<gpui::Pixels>,
) -> (gpui::Anchor, gpui::Point<gpui::Pixels>, f32) {
    const MARGIN: f32 = 8.;
    const GAP: f32 = 4.;
    let vh = f32::from(viewport.height);
    let vw = f32::from(viewport.width);
    let top = f32::from(trigger.top());
    let bottom = f32::from(trigger.bottom());
    let right = f32::from(trigger.right());
    let below = (vh - bottom - GAP - MARGIN).max(0.);
    let above = (top - GAP - MARGIN).max(0.);
    let open_down = below + 0.5 >= PRESET_MENU_WANT || below >= above;
    let max_h = (if open_down { below } else { above })
        .min(PRESET_MENU_WANT)
        .max(1.);
    let anchor = if open_down {
        gpui::Anchor::TopRight
    } else {
        gpui::Anchor::BottomRight
    };
    let mut x = right;
    if x > vw - MARGIN {
        x = (vw - MARGIN).max(MARGIN);
    }
    if x - PRESET_MENU_W < MARGIN {
        x = (MARGIN + PRESET_MENU_W).min((vw - MARGIN).max(MARGIN));
    }
    let y = if open_down { bottom + GAP } else { top - GAP };
    (anchor, gpui::point(gpui::px(x), gpui::px(y)), max_h)
}

#[cfg(test)]
mod preset_menu_tests {
    use super::*;
    use gpui::{px, size, Bounds, Point};

    fn box_at(x: f32, y: f32, w: f32, h: f32) -> Bounds<gpui::Pixels> {
        Bounds::new(Point::new(px(x), px(y)), size(px(w), px(h)))
    }

    #[test]
    fn opens_down_when_the_list_fits_below() {
        let (anchor, pos, max_h) =
            place_preset_menu(box_at(800., 100., 140., 32.), size(px(1200.), px(800.)));
        assert_eq!(anchor, gpui::Anchor::TopRight);
        assert!((max_h - PRESET_MENU_WANT).abs() < 0.1, "{max_h}");
        assert!(
            (f32::from(pos.y) - 136.).abs() < 0.1,
            "{}",
            f32::from(pos.y)
        );
        assert!(
            (f32::from(pos.x) - 940.).abs() < 0.1,
            "{}",
            f32::from(pos.x)
        );
    }

    #[test]
    fn flips_up_when_the_window_would_clip_the_bottom() {
        // Button sits 40px above the bottom of an 800px window.
        let (anchor, pos, max_h) =
            place_preset_menu(box_at(800., 728., 140., 32.), size(px(1200.), px(800.)));
        assert_eq!(anchor, gpui::Anchor::BottomRight);
        assert!((max_h - PRESET_MENU_WANT).abs() < 0.1, "{max_h}");
        assert!(
            (f32::from(pos.y) - 724.).abs() < 0.1,
            "{}",
            f32::from(pos.y)
        );
    }

    #[test]
    fn shrinks_and_scrolls_when_neither_side_holds_the_full_list() {
        // 400px window, button in the middle: above is the larger side and still under WANT.
        let (anchor, _, max_h) =
            place_preset_menu(box_at(200., 200., 120., 32.), size(px(600.), px(400.)));
        assert_eq!(anchor, gpui::Anchor::BottomRight);
        assert!((max_h - 188.).abs() < 0.1, "{max_h}");
    }

    #[test]
    fn keeps_the_menu_inside_the_left_edge() {
        let (_, pos, _) = place_preset_menu(box_at(10., 100., 40., 32.), size(px(600.), px(800.)));
        assert!(
            (f32::from(pos.x) - (8. + PRESET_MENU_W)).abs() < 0.1,
            "{}",
            f32::from(pos.x)
        );
    }
}

#[cfg(test)]
mod slider_tests {
    use super::SliderKind;

    #[test]
    fn normalizes_clamps_and_formats_ranged_settings() {
        assert!((SliderKind::FontSize.normalize(13.4) - 13.5).abs() < 1e-5);
        assert_eq!(SliderKind::FontSize.format(14.0), "14 pt");
        assert_eq!(SliderKind::FontSize.format(13.5), "13.5 pt");

        assert!((SliderKind::LineHeight.normalize(1.42) - 1.40).abs() < 1e-5);
        assert_eq!(SliderKind::LineHeight.format(1.4), "1.40");

        assert!((SliderKind::UiFontSize.normalize(25.0) - 20.0).abs() < 1e-5);
        assert_eq!(SliderKind::UiFontSize.format(13.0), "13 pt");

        assert!((SliderKind::TermPadding.normalize(-2.0) - 0.0).abs() < 1e-5);
        assert_eq!(SliderKind::TermPadding.format(8.0), "8 px");

        assert_eq!(
            SliderKind::Scrollback.to_toml(SliderKind::Scrollback.normalize(10123.0)),
            toml::Value::Integer(10000)
        );
        assert_eq!(
            SliderKind::ApprovalTimeout.to_toml(SliderKind::ApprovalTimeout.normalize(122.0)),
            toml::Value::Integer(120)
        );
        assert!((SliderKind::AiTemperature.normalize(0.73) - 0.75).abs() < 1e-5);
        assert_eq!(SliderKind::AiTemperature.format(0.20), "0.20");
    }
}
