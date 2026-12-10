//! Centered single-canvas UI for `Tool::Remote` ("远程"):
//! - When unconfigured: 3-step self-hosted Docker server guide + `shellax://` one-line import + manual form.
//! - When configured: relay status + RTT card, local host security card (fixed password + TOFU + lock),
//!   and searchable online/offline device list to enter a full remote ShellAX workbench.
use gpui::{div, prelude::*, px, AnyElement, Context, Entity, FontWeight, Window};
use gpui_component::input::InputState;
use shellax_host::guard::ActiveGuest;
use shellax_p2p::auth::{HostPasswordHash, TofuPrompt};
use shellax_p2p::discovery::ServerConnectionState;
use shellax_p2p_proto::signaling::{AccessModeHint, HostOsKind, PeerSummary};
use shellax_p2p_proto::uri::ServerUri;
use crate::config;
use ssh_term_proto::i18n::{t, tf};

use crate::remote_ctx::{
    delete_secret, load_secret, save_secret, RemotePasswordDialogState, SECRET_HOST_PW_HASH,
    SECRET_SERVER_KEY,
};
use crate::theme::{c, cur, hover_bg, selected_bg};
use crate::ui::{self, icon, IconName};
use crate::Root;

const DOCKER_RUN_SNIPPET: &str = r#"docker run -d --name shellax-server --restart unless-stopped \
  -p 443:8443/tcp -p 3478:3478/udp -v shellax-data:/data \
  -e SHELLAX_PUBLIC_HOST=<YOUR_VPS_IP> \
  ghcr.io/daxiangme/shellax-server:latest"#;

const DOCKER_COMPOSE_SNIPPET: &str = r#"services:
  shellax-server:
    image: ghcr.io/daxiangme/shellax-server:latest
    restart: unless-stopped
    ports: ["443:8443/tcp", "3478:3478/udp"]
    environment:
      SHELLAX_PUBLIC_HOST: "<YOUR_VPS_IP>"
    volumes: ["shellax-data:/data"]
volumes:
  shellax-data:"#;

const DOCKER_LOGS_SNIPPET: &str = "docker logs shellax-server";

pub struct RemoteHubState {
    pub server_state: ServerConnectionState,
    pub peers: Vec<PeerSummary>,
    pub active_guests: Vec<ActiveGuest>,
    pub pending_tofu: Vec<TofuPrompt>,
    pub pw_dialog: Option<RemotePasswordDialogState>,
    pub connecting_peer_id: Option<String>,
    pub last_error: Option<String>,
    pub context_menu_open: bool,
    pub context_menu_anchor: std::rc::Rc<std::cell::Cell<Option<gpui::Bounds<gpui::Pixels>>>>,
    pub context_menu_closed_at: Option<std::time::Instant>,
    pub collapsed_groups: std::collections::HashSet<String>,

    pub deploy_tab_compose: bool,
    pub deploy_guide_expanded: bool,
    pub copied_seq: u64,
    pub copied_kind: &'static str,
    pub manual_expanded: bool,
    pub edit_server_open: bool,
    pub security_modal_open: bool,

    pub uri_input: Entity<InputState>,
    pub server_url_input: Entity<InputState>,
    pub udp_port_input: Entity<InputState>,
    pub server_key_input: Entity<InputState>,
    pub cert_pin_input: Entity<InputState>,
    pub proxy_url_input: Entity<InputState>,
    pub search_input: Entity<InputState>,
    pub alias_input: Entity<InputState>,
    pub host_pw_input: Entity<InputState>,
    pub allowed_dirs_input: Entity<InputState>,
}

impl RemoteHubState {
    pub fn new(window: &mut Window, cx: &mut gpui::App) -> Self {
        let cfg = config::get().remote.clone();
        let uri_input = cx.new(|cx| {
            InputState::new(window, cx)
                .placeholder("shellax://v1/<host>:443?k=...&fp=...&mode=pin")
        });
        let server_url_input = cx.new(|cx| {
            let mut st = InputState::new(window, cx).placeholder("https://1.2.3.4:443");
            if !cfg.server_url.is_empty() {
                st.set_value(&cfg.server_url, window, cx);
            }
            st
        });
        let udp_port_input = cx.new(|cx| {
            let mut st = InputState::new(window, cx).placeholder("3478");
            st.set_value(cfg.udp_port.to_string(), window, cx);
            st
        });
        let server_key_input = cx.new(|cx| {
            let mut st = InputState::new(window, cx)
                .placeholder(t("remote.server_key_placeholder"))
                .masked(true);
            if let Some(k) = load_secret(SECRET_SERVER_KEY) {
                st.set_value(k, window, cx);
            }
            st
        });
        let cert_pin_input = cx.new(|cx| {
            let mut st = InputState::new(window, cx).placeholder(t("remote.cert_pin_placeholder"));
            if let Some(p) = &cfg.cert_pin_sha256 {
                st.set_value(p, window, cx);
            }
            st
        });
        let proxy_url_input = cx.new(|cx| {
            let mut st = InputState::new(window, cx).placeholder(t("remote.proxy_url_placeholder"));
            if !cfg.proxy_url.is_empty() {
                st.set_value(&cfg.proxy_url, window, cx);
            }
            st
        });
        let search_input =
            cx.new(|cx| InputState::new(window, cx).placeholder(t("remote.search_devices")));
        let alias_input = cx.new(|cx| {
            let mut st = InputState::new(window, cx).placeholder(t("remote.alias_placeholder"));
            st.set_value(&cfg.device_alias, window, cx);
            st
        });
        let host_pw_input = cx.new(|cx| {
            InputState::new(window, cx)
                .placeholder(t("remote.new_host_pw_placeholder"))
                .masked(true)
        });
        let allowed_dirs_input = cx.new(|cx| {
            let mut st =
                InputState::new(window, cx).placeholder(t("remote.allowed_dirs_placeholder"));
            if !cfg.allowed_dirs.is_empty() {
                st.set_value(cfg.allowed_dirs.join(", "), window, cx);
            }
            st
        });

        Self {
            server_state: ServerConnectionState::Disconnected,
            peers: Vec::new(),
            active_guests: Vec::new(),
            pending_tofu: Vec::new(),
            pw_dialog: None,
            connecting_peer_id: None,
            last_error: None,
            context_menu_open: false,
            context_menu_anchor: std::rc::Rc::new(std::cell::Cell::new(None)),
            context_menu_closed_at: None,
            collapsed_groups: std::collections::HashSet::new(),
            deploy_tab_compose: false,
            deploy_guide_expanded: false,
            copied_seq: 0,
            copied_kind: "",
            manual_expanded: false,
            edit_server_open: false,
            security_modal_open: false,
            uri_input,
            server_url_input,
            udp_port_input,
            server_key_input,
            cert_pin_input,
            proxy_url_input,
            search_input,
            alias_input,
            host_pw_input,
            allowed_dirs_input,
        }
    }
}

impl Root {
    pub(crate) fn import_shellax_uri(
        &mut self,
        raw: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let trimmed = raw.trim();
        if trimmed.is_empty() {
            return;
        }
        match ServerUri::parse(trimmed) {
            Ok(uri) => {
                save_secret(SECRET_SERVER_KEY, &uri.server_key);
                let pin_b64 = uri.cert_pin_sha256.map(|fp| {
                    use base64::Engine as _;
                    base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(fp)
                });
                let origin = uri.https_origin();
                let udp_port = uri.udp_port;
                let tls_mode = uri.tls_mode.as_str().to_string();

                let mut updated = config::get().remote.clone();
                updated.enabled = true;
                updated.server_url = origin.clone();
                updated.udp_port = udp_port;
                updated.cert_pin_sha256 = pin_b64.clone();
                updated.tls_mode = tls_mode;
                let next_cfg = updated.clone();
                self.report(config::update(|s| s.remote = updated), cx);

                self.remote_state.server_url_input.update(cx, |s, cx| {
                    s.set_value(origin, window, cx);
                });
                self.remote_state.udp_port_input.update(cx, |s, cx| {
                    s.set_value(udp_port.to_string(), window, cx);
                });
                self.remote_state.server_key_input.update(cx, |s, cx| {
                    s.set_value(uri.server_key.clone(), window, cx);
                });
                self.remote_state.cert_pin_input.update(cx, |s, cx| {
                    s.set_value(pin_b64.unwrap_or_default(), window, cx);
                });
                self.remote_state.edit_server_open = false;
                self.remote_state.last_error = None;
                self.log(
                    "remote.config_import",
                    format!("server={} udp={}", next_cfg.server_url, next_cfg.udp_port),
                );
                if let Some(rt) = &self.remote_rt {
                    rt.sync_from_config(&next_cfg);
                }
                self.toast(t("remote.config_saved_connecting").into(), cx);
            }
            Err(e) => {
                self.remote_state.last_error = Some(format!("{e:#}"));
            }
        }
        cx.notify();
    }

    fn save_manual_server_config(&mut self, cx: &mut Context<Self>) {
        let server_url = self
            .remote_state
            .server_url_input
            .read(cx)
            .value()
            .trim()
            .to_string();
        let udp_port = self
            .remote_state
            .udp_port_input
            .read(cx)
            .value()
            .trim()
            .parse::<u16>()
            .unwrap_or(3478);
        let server_key = self
            .remote_state
            .server_key_input
            .read(cx)
            .value()
            .trim()
            .to_string();
        let pin = self
            .remote_state
            .cert_pin_input
            .read(cx)
            .value()
            .trim()
            .to_string();

        if server_url.is_empty() || server_key.len() < 32 {
            self.remote_state.last_error = Some(t("remote.err_manual_invalid").into());
            cx.notify();
            return;
        }
        save_secret(SECRET_SERVER_KEY, &server_key);
        let mut updated = config::get().remote.clone();
        updated.enabled = true;
        updated.server_url = if server_url.starts_with("http") {
            server_url
        } else {
            format!("https://{server_url}")
        };
        updated.udp_port = udp_port;
        updated.cert_pin_sha256 = (!pin.is_empty()).then_some(pin);
        updated.tls_mode = if updated.cert_pin_sha256.is_some() {
            "pin".into()
        } else {
            "ca".into()
        };
        let next_cfg = updated.clone();
        self.report(config::update(|s| s.remote = updated), cx);
        self.remote_state.edit_server_open = false;
        self.remote_state.last_error = None;
        self.log(
            "remote.config_save",
            format!("server={} udp={} tls={}", next_cfg.server_url, next_cfg.udp_port, next_cfg.tls_mode),
        );
        if let Some(rt) = &self.remote_rt {
            rt.sync_from_config(&next_cfg);
        }
        self.toast(t("remote.config_saved_connecting").into(), cx);
        cx.notify();
    }

    fn flash_copied(&mut self, kind: &'static str, cx: &mut Context<Self>) {
        self.remote_state.copied_seq = self.remote_state.copied_seq.wrapping_add(1);
        self.remote_state.copied_kind = kind;
        let seq = self.remote_state.copied_seq;
        ui::flash_after(
            cx,
            seq,
            |r| r.remote_state.copied_seq,
            |r| r.remote_state.copied_kind = "",
        );
        cx.notify();
    }

    /// Centered single-canvas workspace for `Tool::Remote` (no left/right sidebar split).
    pub(crate) fn render_remote_hub(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let th = cur();
        let cfg = config::get().remote.clone();
        let configured = cfg.enabled && !cfg.server_url.trim().is_empty();

        let inner = if !configured || self.remote_state.edit_server_open {
            self.render_remote_onboarding(&cfg, configured, window, cx)
        } else {
            self.render_remote_dashboard(&cfg, window, cx)
        };

        let security_modal = if self.remote_state.security_modal_open {
            Some(self.render_remote_security_modal(&cfg, window, cx))
        } else {
            None
        };

        div()
            .relative()
            .flex_1()
            .min_h_0()
            .size_full()
            .child(
                div()
                    .id("remote-hub-scroll")
                    .size_full()
                    .overflow_y_scroll()
                    .child(
                        div()
                            .w_full()
                            .max_w(px(780.))
                            .mx_auto()
                            .px(px(ui::SP_6))
                            .py(px(ui::SP_5))
                            .flex()
                            .flex_col()
                            .gap(px(ui::SP_4))
                            .when_some(self.remote_state.last_error.clone(), |d, err| {
                                d.child(ui::notice(ui::Notice::Error, err))
                            })
                            .child(inner),
                    ),
            )
            .children(security_modal)
            .text_color(c(th.text))
            .into_any_element()
    }

    fn render_remote_onboarding(
        &mut self,
        cfg: &config::RemoteConfig,
        editing: bool,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let th = cur();
        let compose = self.remote_state.deploy_tab_compose;
        let snippet = if compose {
            DOCKER_COMPOSE_SNIPPET
        } else {
            DOCKER_RUN_SNIPPET
        };
        let copied_docker = self.remote_state.copied_kind == "docker";
        let copied_logs = self.remote_state.copied_kind == "logs";
        let manual_open = self.remote_state.manual_expanded || editing;
        let deploy_open = self.remote_state.deploy_guide_expanded;
        let me = cx.entity().downgrade();
        let me_deploy = me.clone();

        let card_box = |id: &'static str| {
            div()
                .id(id)
                .w_full()
                .rounded(px(ui::R_XL))
                .bg(crate::theme::settings_group_bg())
                .border_1()
                .border_color(crate::theme::divider())
                .p(px(ui::SP_4))
                .flex()
                .flex_col()
                .gap(px(ui::SP_3))
        };

        let step_badge = |num: &'static str| {
            div()
                .size(px(22.))
                .rounded_full()
                .bg(selected_bg())
                .border_1()
                .border_color(c(th.accent).opacity(0.28))
                .flex()
                .items_center()
                .justify_center()
                .text_size(px(ui::fs_caption()))
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(c(th.accent))
                .child(num)
        };

        let highlight_pill = |ic: IconName, label: String| {
            div()
                .px(px(10.))
                .py(px(5.))
                .rounded(px(ui::R_MD))
                .bg(crate::theme::sub_bg())
                .border_1()
                .border_color(crate::theme::divider())
                .flex()
                .items_center()
                .gap(px(6.))
                .text_size(px(ui::fs_small()))
                .text_color(c(th.subtext))
                .child(icon(ic, ui::IC_XS, c(th.accent)))
                .child(label)
        };

        let copy_btn = |id: &'static str,
                        copied: bool,
                        kind: &'static str,
                        payload: &'static str,
                        cx: &mut Context<Self>| {
            div()
                .id(id)
                .h(px(24.))
                .px(px(8.))
                .rounded(px(ui::R_SM))
                .cursor_pointer()
                .flex()
                .items_center()
                .gap(px(5.))
                .text_size(px(ui::fs_caption()))
                .text_color(if copied { c(th.success) } else { c(th.subtext) })
                .hover(|s| s.bg(hover_bg()).text_color(c(cur().text)))
                .on_click(cx.listener(move |this, _, _, cx| {
                    cx.write_to_clipboard(gpui::ClipboardItem::new_string(payload.to_string()));
                    this.flash_copied(kind, cx);
                }))
                .child(icon(
                    if copied {
                        IconName::Check
                    } else {
                        IconName::Copy
                    },
                    ui::IC_XS,
                    if copied {
                        c(th.success)
                    } else {
                        c(th.subtext)
                    },
                ))
                .child(if copied {
                    t("remote.copied")
                } else {
                    t("remote.copy_short")
                })
        };

        let deploy_tabs = vec![
            ("run".to_string(), "docker run".to_string()),
            ("compose".to_string(), "Docker Compose".to_string()),
        ];

        let docker_body = |cx: &mut Context<Self>| {
            div()
                .flex()
                .flex_col()
                .gap(px(ui::SP_3))
                .child(
                    div()
                        .w_full()
                        .rounded(px(ui::R_SUB))
                        .bg(crate::theme::input_bg())
                        .border_1()
                        .border_color(crate::theme::control_border())
                        .overflow_hidden()
                        .child(
                            div()
                                .h(px(32.))
                                .px(px(ui::SP_3))
                                .bg(crate::theme::sub_bg())
                                .border_b_1()
                                .border_color(crate::theme::divider())
                                .flex()
                                .items_center()
                                .justify_between()
                                .child(
                                    div()
                                        .flex()
                                        .items_center()
                                        .gap(px(6.))
                                        .child(icon(
                                            if compose {
                                                IconName::Container
                                            } else {
                                                IconName::Terminal
                                            },
                                            ui::IC_XS,
                                            c(th.overlay1),
                                        ))
                                        .child(
                                            div()
                                                .font_family(ui::mono_family())
                                                .text_size(px(ui::fs_caption()))
                                                .text_color(c(th.subtext))
                                                .child(if compose {
                                                    "docker-compose.yml"
                                                } else {
                                                    "docker run"
                                                }),
                                        ),
                                )
                                .child(copy_btn(
                                    "remote-copy-docker",
                                    copied_docker,
                                    "docker",
                                    snippet,
                                    cx,
                                )),
                        )
                        .child(
                            div()
                                .px(px(ui::SP_3))
                                .py(px(10.))
                                .font_family(ui::mono_family())
                                .text_size(px(ui::fs_mono()))
                                .line_height(px(ui::lh(ui::fs_mono()) + 2.))
                                .text_color(c(th.text))
                                .child(snippet),
                        ),
                )
                .child(
                    div()
                        .w_full()
                        .px(px(ui::SP_3))
                        .py(px(7.))
                        .rounded(px(ui::R_MD))
                        .bg(crate::theme::sub_bg())
                        .border_1()
                        .border_color(crate::theme::divider())
                        .flex()
                        .items_center()
                        .justify_between()
                        .gap(px(ui::SP_2))
                        .child(
                            div()
                                .flex()
                                .items_center()
                                .gap(px(ui::SP_2))
                                .child(ui::small(t("remote.step1_logs_label")))
                                .child(
                                    div()
                                        .font_family(ui::mono_family())
                                        .text_size(px(ui::fs_mono()))
                                        .text_color(c(th.text))
                                        .child(DOCKER_LOGS_SNIPPET),
                                ),
                        )
                        .child(copy_btn(
                            "remote-copy-logs",
                            copied_logs,
                            "logs",
                            DOCKER_LOGS_SNIPPET,
                            cx,
                        )),
                )
                .child(
                    div()
                        .flex()
                        .items_center()
                        .gap(px(6.))
                        .child(icon(IconName::Lock, ui::IC_XS, c(th.overlay1)))
                        .child(ui::small(t("remote.step1_security_note"))),
                )
        };

        let header = div()
            .flex()
            .flex_col()
            .gap(px(ui::SP_3))
            .child(
                div()
                    .flex()
                    .items_center()
                    .justify_between()
                    .gap(px(ui::SP_3))
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap(px(ui::SP_3))
                            .child(
                                div()
                                    .size(px(if editing { 36. } else { 44. }))
                                    .rounded(px(if editing { ui::R_LG } else { ui::R_XL }))
                                    .bg(selected_bg())
                                    .border_1()
                                    .border_color(c(th.accent).opacity(0.24))
                                    .flex()
                                    .items_center()
                                    .justify_center()
                                    .child(icon(
                                        if editing {
                                            IconName::Server
                                        } else {
                                            IconName::Globe
                                        },
                                        if editing { ui::IC_MD } else { ui::IC_LG },
                                        c(th.accent),
                                    )),
                            )
                            .child(
                                div()
                                    .flex()
                                    .flex_col()
                                    .gap(px(3.))
                                    .child(
                                        div()
                                            .text_size(px(if editing {
                                                ui::fs_title()
                                            } else {
                                                ui::fs_title() + 2.
                                            }))
                                            .font_weight(FontWeight::SEMIBOLD)
                                            .text_color(c(th.text))
                                            .child(if editing {
                                                t("remote.edit_server_title")
                                            } else {
                                                t("remote.onboarding_title")
                                            }),
                                    )
                                    .child(
                                        div()
                                            .text_size(px(ui::fs_small()))
                                            .text_color(c(th.subtext))
                                            .child(if editing {
                                                t("remote.edit_server_subtitle")
                                            } else {
                                                t("remote.onboarding_subtitle")
                                            }),
                                    ),
                            ),
                    )
                    .when(editing, |d| {
                        d.child(
                            ui::button("remote-edit-back", t("ui.cancel"), 0).on_click(
                                cx.listener(|this, _, _, cx| {
                                    this.remote_state.edit_server_open = false;
                                    cx.notify();
                                }),
                            ),
                        )
                    }),
            )
            .when(!editing, |d| {
                d.child(
                    div()
                        .flex()
                        .flex_wrap()
                        .items_center()
                        .gap(px(ui::SP_2))
                        .child(highlight_pill(
                            IconName::Zap,
                            t("remote.pill_p2p").to_string(),
                        ))
                        .child(highlight_pill(
                            IconName::ShieldCheck,
                            t("remote.pill_e2e").to_string(),
                        ))
                        .child(highlight_pill(
                            IconName::Bot,
                            t("remote.pill_agent").to_string(),
                        )),
                )
            });

        let disable_btn = cfg.enabled && !cfg.server_url.is_empty();
        let config_card = card_box("remote-step-2")
            .when(!editing, |d| {
                d.child(
                    div()
                        .flex()
                        .items_center()
                        .gap(px(ui::SP_2))
                        .child(step_badge("2"))
                        .child(
                            div()
                                .text_size(px(ui::fs_body()))
                                .font_weight(FontWeight::SEMIBOLD)
                                .child(t("remote.step2_title")),
                        ),
                )
                .child(ui::small(t("remote.step2_desc")))
            })
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(ui::SP_2))
                    .child(div().flex_1().child(ui::text_field(
                        &self.remote_state.uri_input,
                        !editing,
                    )))
                    .child(
                        ui::button(
                            "remote-uri-connect",
                            if editing {
                                t("remote.reimport_connect")
                            } else {
                                t("remote.parse_connect")
                            },
                            1,
                        )
                        .on_click(cx.listener(|this, _, w, cx| {
                            let raw = this.remote_state.uri_input.read(cx).value().to_string();
                            this.import_shellax_uri(&raw, w, cx);
                        })),
                    ),
            )
            .when(!editing, |d| {
                d.child(
                    div()
                        .id("remote-manual-toggle")
                        .flex()
                        .items_center()
                        .gap(px(6.))
                        .cursor_pointer()
                        .text_size(px(ui::fs_small()))
                        .text_color(c(th.accent))
                        .on_click(cx.listener(|this, _, _, cx| {
                            this.remote_state.manual_expanded =
                                !this.remote_state.manual_expanded;
                            cx.notify();
                        }))
                        .child(icon(
                            if manual_open {
                                IconName::ChevronUp
                            } else {
                                IconName::ChevronDown
                            },
                            ui::IC_XS,
                            c(th.accent),
                        ))
                        .child(t("remote.manual_config_toggle")),
                )
            })
            .when(manual_open, |d| {
                d.child(
                    div()
                        .flex()
                        .flex_col()
                        .gap(px(ui::SP_2))
                        .pt(px(ui::SP_3))
                        .border_t_1()
                        .border_color(crate::theme::divider())
                        .child(
                            div()
                                .flex()
                                .gap(px(ui::SP_2))
                                .child(
                                    div()
                                        .flex_1()
                                        .flex()
                                        .flex_col()
                                        .gap(px(4.))
                                        .child(ui::small(t("remote.field_server_url")))
                                        .child(ui::text_field(
                                            &self.remote_state.server_url_input,
                                            false,
                                        )),
                                )
                                .child(
                                    div()
                                        .w(px(120.))
                                        .flex()
                                        .flex_col()
                                        .gap(px(4.))
                                        .child(ui::small(t("remote.field_udp_port")))
                                        .child(ui::text_field(
                                            &self.remote_state.udp_port_input,
                                            false,
                                        )),
                                ),
                        )
                        .child(
                            div()
                                .flex()
                                .flex_col()
                                .gap(px(4.))
                                .child(ui::small(t("remote.field_server_key")))
                                .child(ui::text_field(
                                    &self.remote_state.server_key_input,
                                    false,
                                )),
                        )
                        .child(
                            div()
                                .flex()
                                .flex_col()
                                .gap(px(4.))
                                .child(ui::small(t("remote.field_cert_pin")))
                                .child(ui::text_field(
                                    &self.remote_state.cert_pin_input,
                                    false,
                                )),
                        )
                        .child(
                            div()
                                .flex()
                                .items_center()
                                .justify_between()
                                .pt(px(ui::SP_1))
                                .child(if disable_btn {
                                    ui::button(
                                        "remote-disconnect-server",
                                        t("remote.disable_service"),
                                        2,
                                    )
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        let mut next = config::get().remote.clone();
                                        next.enabled = false;
                                        let next_c = next.clone();
                                        this.report(config::update(|s| s.remote = next), cx);
                                        this.remote_state.edit_server_open = false;
                                        if let Some(rt) = &this.remote_rt {
                                            rt.sync_from_config(&next_c);
                                        }
                                        cx.notify();
                                    }))
                                    .into_any_element()
                                } else {
                                    div().into_any_element()
                                })
                                .child(
                                    ui::button(
                                        "remote-save-manual",
                                        t("remote.save_and_connect"),
                                        1,
                                    )
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        this.save_manual_server_config(cx);
                                    })),
                                ),
                        ),
                )
            });

        if editing {
            let deploy_collapse = card_box("remote-deploy-collapse")
                .child(
                    div()
                        .id("remote-deploy-toggle")
                        .flex()
                        .items_center()
                        .justify_between()
                        .gap(px(ui::SP_2))
                        .cursor_pointer()
                        .on_click(cx.listener(|this, _, _, cx| {
                            this.remote_state.deploy_guide_expanded =
                                !this.remote_state.deploy_guide_expanded;
                            cx.notify();
                        }))
                        .child(
                            div()
                                .flex()
                                .items_center()
                                .gap(px(ui::SP_2))
                                .child(icon(IconName::Container, ui::IC_SM, c(th.subtext)))
                                .child(
                                    div()
                                        .text_size(px(ui::fs_small()))
                                        .text_color(c(th.subtext))
                                        .child(t("remote.deploy_guide_toggle")),
                                ),
                        )
                        .child(icon(
                            if deploy_open {
                                IconName::ChevronUp
                            } else {
                                IconName::ChevronDown
                            },
                            ui::IC_XS,
                            c(th.subtext),
                        )),
                )
                .when(deploy_open, |d| {
                    d.child(
                        div()
                            .flex()
                            .flex_col()
                            .gap(px(ui::SP_3))
                            .pt(px(ui::SP_3))
                            .border_t_1()
                            .border_color(crate::theme::divider())
                            .child(
                                div()
                                    .flex()
                                    .items_center()
                                    .justify_between()
                                    .gap(px(ui::SP_2))
                                    .child(ui::small(t("remote.step1_desc")))
                                    .child(ui::segmented(
                                        "remote-deploy-tab-edit",
                                        &deploy_tabs,
                                        if compose { "compose" } else { "run" },
                                        move |val, _, cx| {
                                            let _ = me_deploy.update(cx, |this, cx| {
                                                this.remote_state.deploy_tab_compose =
                                                    val == "compose";
                                                cx.notify();
                                            });
                                        },
                                    )),
                            )
                            .child(docker_body(cx)),
                    )
                });

            return div()
                .flex()
                .flex_col()
                .gap(px(ui::SP_4))
                .child(header)
                .child(config_card)
                .child(deploy_collapse)
                .into_any_element();
        }

        let step1_card = card_box("remote-step-1")
            .child(
                div()
                    .flex()
                    .items_center()
                    .justify_between()
                    .gap(px(ui::SP_2))
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap(px(ui::SP_2))
                            .child(step_badge("1"))
                            .child(
                                div()
                                    .text_size(px(ui::fs_body()))
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .child(t("remote.step1_title")),
                            ),
                    )
                    .child(ui::segmented(
                        "remote-deploy-tab",
                        &deploy_tabs,
                        if compose { "compose" } else { "run" },
                        move |val, _, cx| {
                            let _ = me.update(cx, |this, cx| {
                                this.remote_state.deploy_tab_compose = val == "compose";
                                cx.notify();
                            });
                        },
                    )),
            )
            .child(ui::small(t("remote.step1_desc")))
            .child(docker_body(cx));

        div()
            .flex()
            .flex_col()
            .gap(px(ui::SP_4))
            .child(header)
            .child(step1_card)
            .child(config_card)
            .into_any_element()
    }

    fn render_remote_dashboard(
        &mut self,
        cfg: &config::RemoteConfig,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let th = cur();
        let (st_label, st_color, rtt_text, short_id) = match &self.remote_state.server_state {
            ServerConnectionState::Connected {
                short_id, rtt_ms, ..
            } => (
                t("remote.status_online").to_string(),
                c(th.success),
                rtt_ms
                    .map(|ms| format!("{ms} ms"))
                    .unwrap_or_else(|| "--".into()),
                short_id.to_string(),
            ),
            ServerConnectionState::Connecting => (
                t("remote.status_connecting").to_string(),
                c(th.warning),
                "--".into(),
                self.remote_rt
                    .as_ref()
                    .map(|r| r.local_short_id.to_string())
                    .unwrap_or_default(),
            ),
            ServerConnectionState::Disconnected => (
                t("remote.status_offline").to_string(),
                c(th.overlay1),
                "--".into(),
                self.remote_rt
                    .as_ref()
                    .map(|r| r.local_short_id.to_string())
                    .unwrap_or_default(),
            ),
            ServerConnectionState::Error(_) => (
                t("remote.status_error").to_string(),
                c(th.error),
                "--".into(),
                self.remote_rt
                    .as_ref()
                    .map(|r| r.local_short_id.to_string())
                    .unwrap_or_default(),
            ),
        };
        let err_detail = match &self.remote_state.server_state {
            ServerConnectionState::Error(e) => Some(e.clone()),
            _ => None,
        };
        let copied_id = self.remote_state.copied_kind == "short_id";
        let access_label = match cfg.access_mode.as_str() {
            "password_only" => t("remote.mode_password_only"),
            "tofu_only" => t("remote.mode_tofu_only"),
            _ => t("remote.mode_both"),
        };
        let net_label = if cfg.network_mode == "relay_only" {
            t("remote.net_relay_only")
        } else {
            t("remote.net_auto")
        };
        let proxy_suffix = match cfg.proxy_mode.as_str() {
            "system" => format!(" · {}", t("remote.proxy_system")),
            "manual" => format!(" · {}", t("remote.proxy_manual")),
            _ => String::new(),
        };
        let guests = self.remote_state.active_guests.len();
        let host_on = cfg.host_enabled && !cfg.host_locked;

        let local_peer_id = self.remote_rt.as_ref().map(|r| r.local_peer_id);
        let q = self
            .remote_state
            .search_input
            .read(cx)
            .value()
            .trim()
            .to_ascii_lowercase();
        let filtered_peers: Vec<PeerSummary> = self
            .remote_state
            .peers
            .iter()
            .filter(|p| Some(p.peer_id) != local_peer_id)
            .filter(|p| {
                q.is_empty()
                    || p.alias.to_ascii_lowercase().contains(&q)
                    || p.short_id.to_string().to_ascii_lowercase().contains(&q)
            })
            .cloned()
            .collect();

        let summary_card = |id: &'static str| {
            div()
                .id(id)
                .flex_1()
                .min_w_0()
                .rounded(px(ui::R_LG))
                .bg(crate::theme::sub_bg())
                .border_1()
                .border_color(crate::theme::divider())
                .p(px(ui::SP_4))
                .flex()
                .flex_col()
                .gap(px(ui::SP_3))
        };

        div()
            .flex()
            .flex_col()
            .gap(px(ui::SP_4))
            // Top summary row: Server Card + Local Host Card
            .child(
                div()
                    .w_full()
                    .flex()
                    .flex_wrap()
                    .gap(px(ui::SP_3))
                    .child(
                        summary_card("remote-server-card")
                            .child(
                                div()
                                    .flex()
                                    .items_center()
                                    .justify_between()
                                    .gap(px(ui::SP_2))
                                    .child(
                                        div()
                                            .flex()
                                            .items_center()
                                            .gap(px(ui::SP_2))
                                            .child(icon(IconName::Server, ui::IC_MD, c(th.accent)))
                                            .child(
                                                div()
                                                    .text_size(px(ui::fs_body()))
                                                    .font_weight(FontWeight::SEMIBOLD)
                                                    .child(t("remote.server_card_title")),
                                            ),
                                    )
                                    .child(ui::tag(st_label, st_color)),
                            )
                            .child(
                                div()
                                    .flex()
                                    .flex_col()
                                    .gap(px(4.))
                                    .child(
                                        div()
                                            .font_family(ui::mono_family())
                                            .text_size(px(ui::fs_mono()))
                                            .text_color(c(th.text))
                                            .child(cfg.server_url.clone()),
                                    )
                                    .child(
                                        div()
                                            .flex()
                                            .items_center()
                                            .gap(px(ui::SP_3))
                                            .text_size(px(ui::fs_small()))
                                            .text_color(c(th.subtext))
                                            .child(tf("remote.latency_ms", &[("ms", &rtt_text)]))
                                            .child(format!("· {net_label}{proxy_suffix}")),
                                    )
                                    .when_some(err_detail, |d, e| {
                                        d.child(ui::notice(ui::Notice::Warn, e))
                                    }),
                            )
                            .child(
                                div()
                                    .flex()
                                    .items_center()
                                    .gap(px(ui::SP_2))
                                    .child(
                                        ui::button_sm(
                                            "remote-ping-btn",
                                            t("remote.refresh_ping"),
                                            0,
                                        )
                                        .on_click(cx.listener(|this, _, _, cx| {
                                            if let Some(rt) = &this.remote_rt {
                                                rt.trigger_ping();
                                                rt.sync_from_config(&config::get().remote);
                                            }
                                            cx.notify();
                                        })),
                                    )
                                    .child(
                                        ui::button_sm(
                                            "remote-edit-server-btn",
                                            t("remote.edit_server"),
                                            0,
                                        )
                                        .on_click(cx.listener(|this, _, w, cx| {
                                            let cur_cfg = config::get().remote.clone();
                                            this.remote_state.server_url_input.update(cx, |s, cx| {
                                                s.set_value(&cur_cfg.server_url, w, cx);
                                            });
                                            this.remote_state.udp_port_input.update(cx, |s, cx| {
                                                s.set_value(cur_cfg.udp_port.to_string(), w, cx);
                                            });
                                            this.remote_state.cert_pin_input.update(cx, |s, cx| {
                                                s.set_value(
                                                    cur_cfg.cert_pin_sha256.as_deref().unwrap_or(""),
                                                    w,
                                                    cx,
                                                );
                                            });
                                            if let Some(k) = load_secret(SECRET_SERVER_KEY) {
                                                this.remote_state.server_key_input.update(
                                                    cx,
                                                    |s, cx| {
                                                        s.set_value(k, w, cx);
                                                    },
                                                );
                                            }
                                            this.remote_state.deploy_guide_expanded = false;
                                            this.remote_state.edit_server_open = true;
                                            cx.notify();
                                        })),
                                    ),
                            ),
                    )
                    .child(
                        summary_card("remote-host-card")
                            .child(
                                div()
                                    .flex()
                                    .items_center()
                                    .justify_between()
                                    .gap(px(ui::SP_2))
                                    .child(
                                        div()
                                            .flex()
                                            .items_center()
                                            .gap(px(ui::SP_2))
                                            .child(icon(IconName::Monitor, ui::IC_MD, c(th.accent)))
                                            .child(
                                                div()
                                                    .text_size(px(ui::fs_body()))
                                                    .font_weight(FontWeight::SEMIBOLD)
                                                    .child(cfg.device_alias.clone()),
                                            ),
                                    )
                                    .child(ui::tag(
                                        if cfg.host_locked {
                                            t("remote.host_locked")
                                        } else if host_on {
                                            t("remote.host_on")
                                        } else {
                                            t("remote.host_off")
                                        },
                                        if cfg.host_locked {
                                            c(th.error)
                                        } else if host_on {
                                            c(th.success)
                                        } else {
                                            c(th.overlay1)
                                        },
                                    )),
                            )
                            .child(
                                div()
                                    .flex()
                                    .flex_col()
                                    .gap(px(4.))
                                    .child(
                                        div()
                                            .flex()
                                            .items_center()
                                            .gap(px(ui::SP_2))
                                            .child(
                                                div()
                                                    .font_family(ui::mono_family())
                                                    .text_size(px(ui::fs_mono()))
                                                    .text_color(c(th.text))
                                                    .child(short_id.clone()),
                                            )
                                            .child(
                                                ui::button_sm(
                                                    "remote-copy-id",
                                                    if copied_id {
                                                        t("remote.copied")
                                                    } else {
                                                        t("menu.copy")
                                                    },
                                                    0,
                                                )
                                                .on_click(cx.listener(move |this, _, _, cx| {
                                                    cx.write_to_clipboard(
                                                        gpui::ClipboardItem::new_string(
                                                            short_id.clone(),
                                                        ),
                                                    );
                                                    this.flash_copied("short_id", cx);
                                                })),
                                            ),
                                    )
                                    .child(ui::small(format!(
                                        "{access_label} · {}",
                                        if guests > 0 {
                                            tf("remote.active_guests", &[("n", &guests)])
                                        } else {
                                            t("remote.no_active_guests").to_string()
                                        }
                                    ))),
                            )
                            .child(
                                div()
                                    .flex()
                                    .flex_wrap()
                                    .items_center()
                                    .gap(px(ui::SP_2))
                                    .child(
                                        ui::button_sm(
                                            "remote-toggle-host",
                                            if host_on {
                                                t("remote.disable_host")
                                            } else {
                                                t("remote.enable_host")
                                            },
                                            if host_on { 0 } else { 1 },
                                        )
                                        .on_click(cx.listener(|this, _, _, cx| {
                                            this.toggle_remote_host_from_tray(cx);
                                        })),
                                    )
                                    .child(
                                        ui::button_sm(
                                            "remote-security-btn",
                                            t("remote.security_settings"),
                                            0,
                                        )
                                        .on_click(cx.listener(|this, _, w, cx| {
                                            let cur_cfg = config::get().remote.clone();
                                            this.remote_state.alias_input.update(cx, |s, cx| {
                                                s.set_value(&cur_cfg.device_alias, w, cx);
                                            });
                                            this.remote_state.proxy_url_input.update(cx, |s, cx| {
                                                s.set_value(&cur_cfg.proxy_url, w, cx);
                                            });
                                            this.remote_state.allowed_dirs_input.update(
                                                cx,
                                                |s, cx| {
                                                    s.set_value(
                                                        cur_cfg.allowed_dirs.join(", "),
                                                        w,
                                                        cx,
                                                    );
                                                },
                                            );
                                            this.remote_state.security_modal_open = true;
                                            cx.notify();
                                        })),
                                    )
                                    .when(host_on || guests > 0 || cfg.host_locked, |d| {
                                        d.child(
                                            ui::button_sm(
                                                "remote-lock-btn",
                                                if cfg.host_locked {
                                                    t("remote.unlock_host")
                                                } else {
                                                    t("remote.lock_all")
                                                },
                                                if cfg.host_locked { 0 } else { 2 },
                                            )
                                            .on_click(cx.listener(|this, _, _, cx| {
                                                let locked = config::get().remote.host_locked;
                                                if locked {
                                                    let mut next = config::get().remote.clone();
                                                    next.host_locked = false;
                                                    let nc = next.clone();
                                                    this.report(
                                                        config::update(|s| s.remote = next),
                                                        cx,
                                                    );
                                                    if let Some(rt) = &this.remote_rt {
                                                        rt.apply_host_policy(&nc);
                                                    }
                                                } else {
                                                    this.lock_remote_host_from_tray(cx);
                                                }
                                                cx.notify();
                                            })),
                                        )
                                    }),
                            ),
                    ),
            )
            // Device List Header
            .child(
                div()
                    .flex()
                    .items_center()
                    .justify_between()
                    .gap(px(ui::SP_3))
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap(px(ui::SP_2))
                            .child(
                                div()
                                    .text_size(px(ui::fs_title()))
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .child(t("remote.devices_title")),
                            )
                            .child(ui::tag(filtered_peers.len().to_string(), c(th.overlay1))),
                    )
                    .child(
                        div()
                            .w(px(240.))
                            .child(ui::search_field(&self.remote_state.search_input, false)),
                    ),
            )
            // Device Cards (NO 2px vertical edge bars — rounded cards + selected_bg() when active)
            .child(if filtered_peers.is_empty() {
                ui::empty_state(
                    IconName::Monitor,
                    t("remote.no_devices_title").to_string(),
                    Some(t("remote.no_devices_hint").into()),
                    vec![],
                    true,
                )
                .into_any_element()
            } else {
                div()
                    .flex()
                    .flex_col()
                    .gap(px(ui::SP_2))
                    .children(filtered_peers.into_iter().enumerate().map(|(i, peer)| {
                        self.render_peer_card(i, peer, cx)
                    }))
                    .into_any_element()
            })
            .into_any_element()
    }

    fn render_peer_card(
        &mut self,
        idx: usize,
        peer: PeerSummary,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let th = cur();
        let hex_id = peer.peer_id.to_hex();
        let is_current = self.active_context.peer_id() == Some(hex_id.as_str());
        let is_connecting = self.remote_state.connecting_peer_id.as_deref() == Some(hex_id.as_str());
        let os_label = match peer.os {
            HostOsKind::Macos => "macOS",
            HostOsKind::Windows => "Windows",
            HostOsKind::Linux => "Linux",
            HostOsKind::Unknown => "Unknown",
        };
        let auth_hint = match peer.access_mode {
            AccessModeHint::PasswordOnly => t("remote.mode_password_only"),
            AccessModeHint::TofuOnly => t("remote.mode_tofu_only"),
            AccessModeHint::PasswordAndTofu => t("remote.mode_both"),
        };
        let peer_c = peer.clone();

        div()
            .id(("remote-peer-card", idx))
            .w_full()
            .rounded(px(ui::R_SUB))
            .bg(if is_current {
                selected_bg()
            } else {
                crate::theme::sub_bg()
            })
            .border_1()
            .border_color(if is_current {
                c(th.accent).opacity(0.45)
            } else {
                crate::theme::divider()
            })
            .hover(|s| {
                if is_current {
                    s
                } else {
                    s.bg(hover_bg())
                }
            })
            .px(px(ui::SP_4))
            .py(px(ui::SP_3))
            .flex()
            .items_center()
            .justify_between()
            .gap(px(ui::SP_3))
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(ui::SP_3))
                    .min_w_0()
                    .flex_1()
                    .child(
                        div()
                            .size(px(36.))
                            .rounded(px(ui::R_MD))
                            .bg(c(th.base))
                            .flex()
                            .items_center()
                            .justify_center()
                            .child(icon(
                                if peer.os == HostOsKind::Macos {
                                    IconName::Monitor
                                } else {
                                    IconName::Server
                                },
                                ui::IC_MD,
                                c(if peer.host_enabled { th.accent } else { th.overlay1 }),
                            )),
                    )
                    .child(
                        div()
                            .min_w_0()
                            .flex_1()
                            .flex()
                            .flex_col()
                            .gap(px(4.))
                            .child(
                                div()
                                    .flex()
                                    .items_center()
                                    .gap(px(ui::SP_2))
                                    .child(
                                        div()
                                            .text_size(px(ui::fs_body()))
                                            .font_weight(FontWeight::SEMIBOLD)
                                            .text_color(c(th.text))
                                            .child(peer.alias.clone()),
                                    )
                                    .child(ui::tag(os_label, c(th.overlay1)))
                                    .child(
                                        div()
                                            .font_family(ui::mono_family())
                                            .text_size(px(ui::fs_caption()))
                                            .text_color(c(th.subtext))
                                            .child(peer.short_id.to_string()),
                                    )
                                    .when(!peer.host_enabled, |d| {
                                        d.child(ui::tag(t("remote.host_off"), c(th.overlay1)))
                                    }),
                            )
                            .child(
                                div()
                                    .flex()
                                    .flex_wrap()
                                    .items_center()
                                    .gap(px(6.))
                                    .child(ui::small(auth_hint))
                                    .when(peer.agent_summary.running > 0, |d| {
                                        d.child(ui::tag(
                                            tf(
                                                "remote.agents_running",
                                                &[("n", &peer.agent_summary.running)],
                                            ),
                                            c(th.success),
                                        ))
                                    })
                                    .when(peer.agent_summary.waiting > 0, |d| {
                                        d.child(ui::tag(
                                            tf(
                                                "remote.agents_waiting",
                                                &[("n", &peer.agent_summary.waiting)],
                                            ),
                                            c(th.warning),
                                        ))
                                    })
                                    .children(
                                        peer.agent_summary
                                            .clis
                                            .iter()
                                            .take(4)
                                            .map(|cli| ui::tag(cli.clone(), c(th.accent))),
                                    ),
                            ),
                    ),
            )
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(ui::SP_2))
                    .flex_shrink_0()
                    .child(if is_current {
                        ui::button(("remote-enter", idx), t("remote.entered_active"), 4)
                            .on_click(cx.listener(|this, _, w, cx| {
                                this.select_tool(crate::activity::Tool::Hosts, w, cx);
                            }))
                            .into_any_element()
                    } else if !peer.host_enabled {
                        ui::button_disabled(("remote-enter", idx), t("remote.unavailable"), 0)
                            .into_any_element()
                    } else if is_connecting {
                        ui::button_disabled(("remote-enter", idx), t("remote.connecting"), 0)
                            .into_any_element()
                    } else {
                        ui::button(("remote-enter", idx), t("remote.enter_device"), 1)
                            .on_click(cx.listener(move |this, _, _, cx| {
                                this.begin_enter_peer(peer_c.clone(), cx);
                            }))
                            .into_any_element()
                    }),
            )
            .into_any_element()
    }

    fn render_remote_security_modal(
        &mut self,
        cfg: &config::RemoteConfig,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let th = cur();
        let mode = cfg.access_mode.clone();
        let net_mode = if cfg.network_mode == "relay_only" {
            "relay_only"
        } else {
            "auto"
        };
        let proxy_mode = match cfg.proxy_mode.as_str() {
            "system" => "system",
            "manual" => "manual",
            _ => "direct",
        };
        let has_pw = cfg.default_password_set;
        let trusted = self.trusted_peers_snapshot();

        let access_opts = vec![
            ("password_and_tofu".to_string(), t("remote.mode_both").to_string()),
            ("password_only".to_string(), t("remote.mode_password_only").to_string()),
            ("tofu_only".to_string(), t("remote.mode_tofu_only").to_string()),
        ];
        let route_opts = vec![
            ("auto".to_string(), t("remote.net_auto_short").to_string()),
            ("relay_only".to_string(), t("remote.net_relay_short").to_string()),
        ];
        let proxy_opts = vec![
            ("direct".to_string(), t("remote.proxy_direct").to_string()),
            ("system".to_string(), t("remote.proxy_system").to_string()),
            ("manual".to_string(), t("remote.proxy_manual").to_string()),
        ];

        let me_access = cx.entity().downgrade();
        let me_route = cx.entity().downgrade();
        let me_proxy = cx.entity().downgrade();

        let card = ui::card(520.)
            .child(ui::dialog_header(
                Some(IconName::Shield),
                c(th.accent),
                t("remote.security_title"),
                None,
                Some(ui::dialog_close("remote-sec-close", {
                    let ent = cx.entity();
                    move |_, cx| {
                        let _ = ent.update(cx, |this, cx| {
                            this.remote_state.security_modal_open = false;
                            cx.notify();
                        });
                    }
                })),
            ))
            .child(
                ui::dialog_body("remote-sec-body")
                    .child(
                        div()
                            .flex()
                            .flex_col()
                            .gap(px(4.))
                            .child(ui::small(t("remote.field_alias")))
                            .child(ui::text_field(&self.remote_state.alias_input, false)),
                    )
                    .child(
                        div()
                            .flex()
                            .flex_col()
                            .gap(px(6.))
                            .child(ui::small(t("remote.field_access_mode")))
                            .child(ui::segmented(
                                "sec-access-mode",
                                &access_opts,
                                &mode,
                                move |val, _, cx| {
                                    let _ = me_access.update(cx, |this, cx| {
                                        let mut c_cfg = config::get().remote.clone();
                                        c_cfg.access_mode = val;
                                        let nc = c_cfg.clone();
                                        this.report(config::update(|s| s.remote = c_cfg), cx);
                                        if let Some(rt) = &this.remote_rt {
                                            rt.apply_host_policy(&nc);
                                        }
                                        cx.notify();
                                    });
                                },
                            )),
                    )
                    .child(
                        div()
                            .flex()
                            .flex_col()
                            .gap(px(4.))
                            .child(ui::small(if has_pw {
                                t("remote.host_pw_set_hint")
                            } else {
                                t("remote.host_pw_unset_hint")
                            }))
                            .child(
                                div()
                                    .flex()
                                    .gap(px(ui::SP_2))
                                    .child(div().flex_1().child(ui::text_field(
                                        &self.remote_state.host_pw_input,
                                        false,
                                    )))
                                    .when(has_pw, |d| {
                                        d.child(
                                            ui::button_sm(
                                                "sec-clear-pw",
                                                t("remote.clear_password"),
                                                2,
                                            )
                                            .on_click(cx.listener(|this, _, _, cx| {
                                                delete_secret(SECRET_HOST_PW_HASH);
                                                let mut c_cfg = config::get().remote.clone();
                                                c_cfg.default_password_set = false;
                                                let nc = c_cfg.clone();
                                                this.report(config::update(|s| s.remote = c_cfg), cx);
                                                if let Some(rt) = &this.remote_rt {
                                                    rt.apply_host_policy(&nc);
                                                }
                                                cx.notify();
                                            })),
                                        )
                                    }),
                            ),
                    )
                    .child(
                        div()
                            .flex()
                            .flex_col()
                            .gap(px(6.))
                            .child(ui::small(t("remote.field_route_mode")))
                            .child(ui::segmented(
                                "sec-route-mode",
                                &route_opts,
                                net_mode,
                                move |val, _, cx| {
                                    let _ = me_route.update(cx, |this, cx| {
                                        let mut c_cfg = config::get().remote.clone();
                                        c_cfg.network_mode = val;
                                        let nc = c_cfg.clone();
                                        this.report(config::update(|s| s.remote = c_cfg), cx);
                                        if let Some(rt) = &this.remote_rt {
                                            rt.sync_from_config(&nc);
                                        }
                                        cx.notify();
                                    });
                                },
                            )),
                    )
                    .child(
                        div()
                            .flex()
                            .flex_col()
                            .gap(px(6.))
                            .child(ui::small(t("remote.field_proxy_mode")))
                            .child(ui::segmented(
                                "sec-proxy-mode",
                                &proxy_opts,
                                proxy_mode,
                                move |val, _, cx| {
                                    let _ = me_proxy.update(cx, |this, cx| {
                                        let mut c_cfg = config::get().remote.clone();
                                        c_cfg.proxy_mode = val.clone();
                                        let typed_url = this
                                            .remote_state
                                            .proxy_url_input
                                            .read(cx)
                                            .value()
                                            .trim()
                                            .to_string();
                                        if val == "manual" && !typed_url.is_empty() {
                                            c_cfg.proxy_url = typed_url;
                                        }
                                        let should_sync = val != "manual" || !c_cfg.proxy_url.is_empty();
                                        let nc = c_cfg.clone();
                                        this.report(config::update(|s| s.remote = c_cfg), cx);
                                        if should_sync {
                                            if let Some(rt) = &this.remote_rt {
                                                rt.sync_from_config(&nc);
                                            }
                                        }
                                        cx.notify();
                                    });
                                },
                            ))
                            .when(proxy_mode == "system", |d| {
                                let detected = shellax_p2p::network::detect_system_proxy();
                                let msg = match detected {
                                    Some(u) => tf("remote.proxy_system_detected", &[("url", &u)]),
                                    None => t("remote.proxy_system_none").to_string(),
                                };
                                d.child(ui::small(msg))
                                    .child(ui::small(t("remote.proxy_hint")))
                            })
                            .when(proxy_mode == "manual", |d| {
                                d.child(ui::text_field(&self.remote_state.proxy_url_input, false))
                                    .child(ui::small(t("remote.proxy_hint")))
                            }),
                    )
                    .child(
                        div()
                            .flex()
                            .flex_col()
                            .gap(px(4.))
                            .child(ui::small(t("remote.field_allowed_dirs")))
                            .child(ui::text_field(&self.remote_state.allowed_dirs_input, false)),
                    )
                    .when(!trusted.is_empty(), |d| {
                        d.child(
                            div()
                                .flex()
                                .flex_col()
                                .gap(px(4.))
                                .child(ui::small(t("remote.trusted_peers")))
                                .children(trusted.into_iter().enumerate().map(|(i, rec)| {
                                    let pid = rec.peer_id;
                                    ui::list_row(("trusted-peer", i), 0, false)
                                        .child(ui::row_title(rec.alias).flex_1())
                                        .child(ui::row_meta(pid.short_id().to_string()))
                                        .child(
                                            ui::button_sm(
                                                ("revoke-peer", i),
                                                t("remote.revoke"),
                                                2,
                                            )
                                            .on_click(cx.listener(move |this, _, _, cx| {
                                                if let Some(rt) = &this.remote_rt {
                                                    let _ = rt.gate.revoke_trusted_peer(&pid);
                                                }
                                                cx.notify();
                                            })),
                                        )
                                })),
                        )
                    }),
            )
            .child(ui::dialog_footer(
                None,
                vec![
                    ui::button("remote-sec-cancel", t("ui.cancel"), 0)
                        .on_click(cx.listener(|this, _, _, cx| {
                            this.remote_state.security_modal_open = false;
                            cx.notify();
                        }))
                        .into_any_element(),
                    ui::button("remote-sec-save", t("ui.save"), 1)
                        .on_click(cx.listener(|this, _, w, cx| {
                            let new_alias = this
                                .remote_state
                                .alias_input
                                .read(cx)
                                .value()
                                .trim()
                                .to_string();
                            let new_pw = this
                                .remote_state
                                .host_pw_input
                                .read(cx)
                                .value()
                                .to_string();
                            let new_proxy_url = this
                                .remote_state
                                .proxy_url_input
                                .read(cx)
                                .value()
                                .trim()
                                .to_string();
                            let dirs_raw = this
                                .remote_state
                                .allowed_dirs_input
                                .read(cx)
                                .value()
                                .to_string();
                            let dirs: Vec<String> = dirs_raw
                                .split(',')
                                .map(str::trim)
                                .filter(|s| !s.is_empty())
                                .map(String::from)
                                .collect();

                            let mut c_cfg = config::get().remote.clone();
                            if !new_alias.is_empty() {
                                c_cfg.device_alias = new_alias;
                            }
                            let proxy_changed = new_proxy_url != c_cfg.proxy_url;
                            c_cfg.proxy_url = new_proxy_url;
                            c_cfg.allowed_dirs = dirs;
                            if !new_pw.is_empty() {
                                match HostPasswordHash::create(&new_pw) {
                                    Ok(h) => {
                                        if let Ok(j) = serde_json::to_string(&h) {
                                            save_secret(SECRET_HOST_PW_HASH, &j);
                                            c_cfg.default_password_set = true;
                                        }
                                        this.remote_state.host_pw_input.update(cx, |s, cx| {
                                            s.set_value("", w, cx);
                                        });
                                    }
                                    Err(e) => {
                                        this.toast(format!("{e:#}"), cx);
                                        return;
                                    }
                                }
                            }
                            let nc = c_cfg.clone();
                            this.report(config::update(|s| s.remote = c_cfg), cx);
                            if let Some(rt) = &this.remote_rt {
                                if proxy_changed {
                                    rt.sync_from_config(&nc);
                                } else {
                                    rt.apply_host_policy(&nc);
                                }
                            }
                            this.remote_state.security_modal_open = false;
                            this.toast(t("remote.security_saved").into(), cx);
                            cx.notify();
                        }))
                        .into_any_element(),
                ],
            ));

        ui::modal(card).into_any_element()
    }
}
