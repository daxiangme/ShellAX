//! New / edit host dialog (PRD 5.24). Saves into config.toml [[hosts]]; the password and key
//! passphrases go to the secret store (keychain / secrets.enc), never into config.toml.
//! Credentials: username + an ordered list of auth methods (password by default; private key,
//! certificate, ssh-agent can be added). "Test connection" runs the unsaved form step by step.
use std::cell::Cell;
use std::rc::Rc;

use gpui::{
    div, prelude::*, px, Bounds, Context, Entity, EventEmitter, FontWeight, Pixels, SharedString,
    Window,
};
use gpui_component::input::InputState;
use gpui_component::switch::Switch;
use ssh_term_proto::credentials::{self, CredentialKind, CredentialTemplate};
use ssh_term_proto::ext::{self, WinOpsClient};
use ssh_term_proto::hosts::{HostEntry, HostOs};
use ssh_term_proto::i18n::{t, tf};
use ssh_term_proto::{rdp_launch, ssh};

use crate::config;
use crate::theme::{c, cur};
use crate::ui::{self, icon, IconName};

pub enum HostEvent {
    Saved(String),
    Deleted(String),
    Close,
    OpenProxySettings,
    OpenCredentialSettings,
    OpenExtensionsSettings,
    Toast {
        key: Option<&'static str>,
        kind: crate::ToastKind,
        msg: String,
        steps: Vec<crate::ToastStep>,
    },
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum ConnectKind {
    Ssh,
    Rdp,
    WinRm,
}

impl ConnectKind {
    fn from_entry(e: &HostEntry) -> Self {
        match e.effective_default_connect() {
            "rdp" => Self::Rdp,
            "winrm" => Self::WinRm,
            _ => Self::Ssh,
        }
    }
    fn as_default_connect(self) -> Option<String> {
        match self {
            Self::Ssh => None,
            Self::Rdp => Some("rdp".into()),
            Self::WinRm => Some("winrm".into()),
        }
    }
}

#[derive(Clone, Copy, PartialEq, Debug)]
enum Method {
    Password,
    Key,
    Cert,
    Agent,
}
impl Method {
    fn id(self) -> &'static str {
        match self {
            Method::Password => "password",
            Method::Key => "key",
            Method::Cert => "cert",
            Method::Agent => "agent",
        }
    }
    fn parse(s: &str) -> Option<Self> {
        match s {
            "password" | "kbd" => Some(Method::Password),
            "key" => Some(Method::Key),
            "cert" => Some(Method::Cert),
            "agent" => Some(Method::Agent),
            _ => None,
        }
    }
    fn label(self) -> &'static str {
        match self {
            Method::Password => t("ui.password"),
            Method::Key => t("ui.private_key"),
            Method::Cert => t("host.cert"),
            Method::Agent => "ssh-agent",
        }
    }
}

/// Per-step state of "Test connection".
#[derive(Clone, Default)]
struct TestRow {
    ok: Option<bool>,
    ms: u128,
    detail: String,
    started: bool,
}

pub struct HostDialog {
    editing: Option<String>,
    connect_kind: ConnectKind,
    winops_installed: bool,
    advanced_open: bool,
    fields: Vec<(&'static str, &'static str, Entity<InputState>)>,
    password: Entity<InputState>,
    key_path: Entity<InputState>,
    passphrase: Entity<InputState>,
    cert_path: Entity<InputState>,
    rdp_port: Entity<InputState>,
    winrm_port_input: Entity<InputState>,
    winrm_tls_on: bool,
    os: HostOs,
    shell: String,
    encoding: String,
    credential_id: Option<String>,
    cred_templates: Vec<CredentialTemplate>,
    scanned_keys: Vec<(String, String, String)>,
    cred_menu: bool,
    cred_anchor: Rc<Cell<Option<Bounds<Pixels>>>>,
    methods: Vec<Method>,
    use_proxy: bool,
    add_menu: bool,
    add_anchor: Rc<Cell<Option<Bounds<Pixels>>>>,
    /// Open the list of keys already in ~/.ssh.
    key_menu: bool,
    key_anchor: Rc<Cell<Option<Bounds<Pixels>>>>,
    confirm_delete: bool,
    tags: Vec<String>,
    /// 暂存的自定义图标 / 颜色（保存时写入，None = 默认）。
    icon: Option<String>,
    icon_color: Option<String>,
    prompts: ssh::Prompts,
    rt: tokio::runtime::Handle,
    test: Option<Vec<TestRow>>,
    test_step_names: Vec<&'static str>,
    test_label: String,
    test_task: Option<tokio::task::JoinHandle<()>>,
}

impl EventEmitter<HostEvent> for HostDialog {}

/// Secret-store name of a host's password (same key the SSH layer reads).
fn password_name(e: &HostEntry) -> String {
    let s = config::get();
    ssh_term_proto::hosts::resolve(e, &s.known_hosts_path(), &s.all_hosts(), &s.ssh_opts())
        .password_secret()
}

impl HostDialog {
    /// `group`: preset group for a new connection ("New connection here").
    pub fn new(
        existing: Option<HostEntry>,
        group: Option<String>,
        prompts: ssh::Prompts,
        rt: tokio::runtime::Handle,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let mut e = existing.clone().unwrap_or_default();
        if existing.is_none() {
            e.group = group;
        }
        let mk =
            |ph: &str, v: String, masked: bool, window: &mut Window, cx: &mut Context<Self>| {
                let ph = ph.to_string();
                cx.new(|cx| {
                    InputState::new(window, cx)
                        .masked(masked)
                        .placeholder(ph)
                        .default_value(v)
                })
            };
        let fields = vec![
            (
                t("ui.name"),
                "name",
                mk(t("ui.e_g_prod_web_1"), e.name.clone(), false, window, cx),
            ),
            (
                t("ui.address"),
                "host",
                mk(t("ui.hostname_or_ip"), e.host.clone(), false, window, cx),
            ),
            (
                t("ui.port"),
                "port",
                mk(
                    "22",
                    e.port.map(|p| p.to_string()).unwrap_or_default(),
                    false,
                    window,
                    cx,
                ),
            ),
            (
                t("ui.group"),
                "group",
                mk(
                    t("ui.e_g_prod_test"),
                    e.group.clone().unwrap_or_default(),
                    false,
                    window,
                    cx,
                ),
            ),
            (
                t("ui.jump_host"),
                "jump",
                mk(
                    t("ui.jump_placeholder"),
                    e.jump.clone().unwrap_or_default(),
                    false,
                    window,
                    cx,
                ),
            ),
            (
                t("host.username"),
                "user",
                mk(
                    t("ui.empty_uses_the_default_user"),
                    e.user.clone().unwrap_or_default(),
                    false,
                    window,
                    cx,
                ),
            ),
        ];
        fields[0].2.update(cx, |s, cx| s.focus(window, cx));
        let store = ssh::SECRETS.get();
        let saved_pw = (existing.is_some())
            .then(|| store.and_then(|s| s.get(&password_name(&e))).map(|x| x.0))
            .flatten()
            .unwrap_or_default();
        let key = e.identity_file.clone().unwrap_or_default();
        let saved_pp = (!key.is_empty())
            .then(|| {
                store
                    .and_then(|s| {
                        s.get(&ssh::passphrase_secret(
                            &ssh_term_proto::hosts::expand_tilde(&key),
                        ))
                    })
                    .map(|x| x.0)
            })
            .flatten()
            .unwrap_or_default();
        let password = mk(t("ui.password"), saved_pw, true, window, cx);
        let key_path = mk("~/.ssh/id_ed25519", key.clone(), false, window, cx);
        let passphrase = mk(t("host.passphrase_optional"), saved_pp, true, window, cx);
        let cert_path = mk(
            "~/.ssh/id_ed25519-cert.pub",
            e.cert.clone().unwrap_or_default(),
            false,
            window,
            cx,
        );
        let rdp_port = mk(
            "3389",
            e.rdp_port.map(|p| p.to_string()).unwrap_or_default(),
            false,
            window,
            cx,
        );
        let winrm_tls_on = e.winrm_tls.unwrap_or(false);
        let winrm_port_input = mk(
            if winrm_tls_on { "5986" } else { "5985" },
            e.winrm_port.map(|p| p.to_string()).unwrap_or_default(),
            false,
            window,
            cx,
        );
        let connect_kind = ConnectKind::from_entry(&e);
        let os = e.effective_os();
        let shell = match e.shell.as_deref().map(str::to_ascii_lowercase).as_deref() {
            Some("posix") => "posix",
            Some("powershell") => "powershell",
            Some("cmd") => "cmd",
            _ => "auto",
        }
        .to_string();
        let encoding = match e
            .encoding
            .as_deref()
            .map(str::to_ascii_lowercase)
            .as_deref()
        {
            Some("gbk") | Some("gb18030") | Some("cp936") => "gbk",
            _ => "utf8",
        }
        .to_string();
        let credential_id = e.credential_id.clone();
        // auth order: explicit list, or a sensible list for the legacy single values
        let auth = e.auth.clone().unwrap_or_default();
        let mut methods: Vec<Method> = match auth.as_str() {
            "" | "auto" | "auto-noagent" => {
                if key.is_empty() {
                    vec![Method::Password]
                } else {
                    vec![Method::Key, Method::Password]
                }
            }
            a => a
                .split(',')
                .filter_map(|m| Method::parse(m.trim()))
                .collect(),
        };
        methods.dedup();
        if methods.is_empty() {
            methods.push(Method::Password);
        }
        let winops_installed = ext::resolve_winops_binary().is_some();
        let me = Self {
            editing: existing.map(|h| h.name),
            connect_kind,
            winops_installed,
            advanced_open: false,
            fields,
            password,
            key_path,
            passphrase,
            cert_path,
            rdp_port,
            winrm_port_input,
            winrm_tls_on,
            os,
            shell,
            encoding,
            credential_id,
            cred_templates: Vec::new(),
            scanned_keys: Vec::new(),
            cred_menu: false,
            cred_anchor: Rc::new(Cell::new(None)),
            methods,
            use_proxy: e.use_proxy,
            add_menu: false,
            add_anchor: Rc::new(Cell::new(None)),
            key_menu: false,
            key_anchor: Rc::new(Cell::new(None)),
            confirm_delete: false,
            tags: e.tags.clone(),
            icon: e.icon.clone(),
            icon_color: e.icon_color.clone(),
            prompts,
            rt,
            test: None,
            test_step_names: Vec::new(),
            test_label: String::new(),
            test_task: None,
        };
        let load_bg = cx
            .background_executor()
            .spawn(async move { (credentials::load_templates(), crate::settings_view::scan_keys()) });
        cx.spawn(async move |this, cx| {
            let (list, keys) = load_bg.await;
            let _ = this.update(cx, |dlg, cx| {
                dlg.cred_templates = list;
                dlg.scanned_keys = keys;
                cx.notify();
            });
        })
        .detach();
        me
    }

    /// Closes any open dropdown menu (or inline delete confirmation) on Escape before dismissing the dialog.
    pub fn dismiss_open_menu(&mut self, cx: &mut Context<Self>) -> bool {
        if self.cred_menu || self.key_menu || self.add_menu || self.confirm_delete {
            self.cred_menu = false;
            self.key_menu = false;
            self.add_menu = false;
            self.confirm_delete = false;
            cx.notify();
            true
        } else {
            false
        }
    }

    fn val(&self, key: &str, cx: &Context<Self>) -> String {
        self.fields
            .iter()
            .find(|f| f.1 == key)
            .map(|f| f.2.read(cx).value().trim().to_string())
            .unwrap_or_default()
    }
    fn v(e: &Entity<InputState>, cx: &Context<Self>) -> String {
        e.read(cx).value().to_string()
    }

    /// HostEntry from the current form (not saved).
    fn entry(&mut self, cx: &mut Context<Self>) -> Option<HostEntry> {
        let name = self.val("name", cx);
        let host = self.val("host", cx);
        if name.is_empty() || host.is_empty() {
            cx.emit(HostEvent::Toast {
                key: None,
                kind: crate::ToastKind::Error,
                msg: t("ui.name_and_address_are_required").into(),
                steps: Vec::new(),
            });
            return None;
        }
        let port = self.val("port", cx);
        let port = if port.is_empty() {
            None
        } else {
            match port.parse::<u16>() {
                Ok(p) if p > 0 => Some(p),
                _ => {
                    cx.emit(HostEvent::Toast {
                        key: None,
                        kind: crate::ToastKind::Error,
                        msg: t("ui.port_must_be_1_65535").into(),
                        steps: Vec::new(),
                    });
                    return None;
                }
            }
        };
        let opt = |s: String| {
            let s = s.trim().to_string();
            (!s.is_empty()).then_some(s)
        };
        let uses = |m: Method| self.methods.contains(&m);
        let key = if uses(Method::Key) || uses(Method::Cert) {
            opt(Self::v(&self.key_path, cx))
        } else {
            None
        };
        let cert = if uses(Method::Cert) {
            opt(Self::v(&self.cert_path, cx))
        } else {
            None
        };
        let rdp_port_raw = Self::v(&self.rdp_port, cx);
        let rdp_port_trimmed = rdp_port_raw.trim();
        let mut rdp_port = if rdp_port_trimmed.is_empty() {
            None
        } else {
            match rdp_port_trimmed.parse::<u16>() {
                Ok(p) if p > 0 => Some(p),
                _ => {
                    cx.emit(HostEvent::Toast {
                        key: None,
                        kind: crate::ToastKind::Error,
                        msg: t("ui.port_must_be_1_65535").into(),
                        steps: Vec::new(),
                    });
                    return None;
                }
            }
        };
        let winrm_port_raw = Self::v(&self.winrm_port_input, cx);
        let winrm_port_trimmed = winrm_port_raw.trim();
        let mut winrm_port = if winrm_port_trimmed.is_empty() {
            None
        } else {
            match winrm_port_trimmed.parse::<u16>() {
                Ok(p) if p > 0 => Some(p),
                _ => {
                    cx.emit(HostEvent::Toast {
                        key: None,
                        kind: crate::ToastKind::Error,
                        msg: t("ui.port_must_be_1_65535").into(),
                        steps: Vec::new(),
                    });
                    return None;
                }
            }
        };
        let mut os = self.os;
        match self.connect_kind {
            ConnectKind::Rdp => {
                os = HostOs::Windows;
                if rdp_port.is_none() {
                    rdp_port = Some(rdp_launch::DEFAULT_RDP_PORT);
                }
            }
            ConnectKind::WinRm => {
                os = HostOs::Windows;
                if winrm_port.is_none() {
                    winrm_port = Some(if self.winrm_tls_on { 5986 } else { 5985 });
                }
            }
            ConnectKind::Ssh => {}
        }
        let winrm_tls = (self.winrm_tls_on
            && (winrm_port.is_some() || self.connect_kind == ConnectKind::WinRm))
            .then_some(true);
        let auth = if self.connect_kind == ConnectKind::Ssh {
            self.methods
                .iter()
                .map(|m| m.id())
                .collect::<Vec<_>>()
                .join(",")
        } else {
            "password".to_string()
        };
        Some(HostEntry {
            icon: self.icon.clone(),
            icon_color: self.icon_color.clone(),
            name,
            host,
            port,
            user: opt(self.val("user", cx)),
            identity_file: key,
            cert,
            group: opt(self.val("group", cx))
                .map(|g| ssh_term_proto::outline::normalize(&g))
                .filter(|g| !g.is_empty()),
            auth: Some(auth),
            production: false,
            tags: self.tags.clone(),
            jump: opt(self.val("jump", cx)),
            use_proxy: self.use_proxy,
            os: (os != HostOs::Auto).then_some(os),
            shell: (self.shell != "auto").then(|| self.shell.clone()),
            encoding: (self.encoding != "utf8").then(|| self.encoding.clone()),
            rdp_port,
            winrm_port,
            winrm_tls,
            credential_id: self.credential_id.clone(),
            default_connect: self.connect_kind.as_default_connect(),
            source: "config",
        })
    }

    fn save(&mut self, cx: &mut Context<Self>) {
        let Some(entry) = self.entry(cx) else { return };
        let name = entry.name.clone();
        let editing = self.editing.clone();
        let s = config::get();
        if editing.as_deref() != Some(name.as_str()) && s.hosts.iter().any(|h| h.name == name) {
            cx.emit(HostEvent::Toast {
                key: None,
                kind: crate::ToastKind::Error,
                msg: tf("host.exists", &[("name", &name)]),
                steps: Vec::new(),
            });
            return;
        }
        // secrets first (keychain / secrets.enc), then config.toml without them
        if let Some(store) = ssh::SECRETS.get() {
            let pw_name = password_name(&entry);
            let pw = Self::v(&self.password, cx);
            let uses_pw =
                self.connect_kind != ConnectKind::Ssh || self.methods.contains(&Method::Password);
            if uses_pw && !pw.is_empty() {
                if let Err(e) = store.set(&pw_name, &pw) {
                    cx.emit(HostEvent::Toast {
                        key: None,
                        kind: crate::ToastKind::Error,
                        msg: format!("{e:#}"),
                        steps: Vec::new(),
                    });
                    return;
                }
            } else if pw.is_empty() {
                store.delete(&pw_name);
            }
            if let Some(k) = &entry.identity_file {
                let pp = Self::v(&self.passphrase, cx);
                let pn = ssh::passphrase_secret(&ssh_term_proto::hosts::expand_tilde(k));
                if !pp.is_empty() {
                    let _ = store.set(&pn, &pp);
                } else {
                    store.delete(&pn);
                }
            }
        }
        if let Some(e) = config::update(|s| {
            match editing.and_then(|old| s.hosts.iter().position(|h| h.name == old)) {
                Some(i) => s.hosts[i] = entry,
                None => s.hosts.push(entry),
            }
            ssh_term_proto::hosttree::ensure_groups(&s.hosts, &mut s.groups);
        }) {
            cx.emit(HostEvent::Toast {
                key: None,
                kind: crate::ToastKind::Error,
                msg: e,
                steps: Vec::new(),
            });
            return;
        }
        cx.emit(HostEvent::Saved(name));
    }

    fn emit_test_toast(&self, done: bool, cx: &mut Context<Self>) {
        let Some(rows) = &self.test else { return };
        let steps: Vec<crate::ToastStep> = rows
            .iter()
            .enumerate()
            .map(|(i, r)| crate::ToastStep {
                started: r.started,
                ok: r.ok,
                label: self
                    .test_step_names
                    .get(i)
                    .copied()
                    .unwrap_or("")
                    .to_string(),
                detail: r.detail.clone(),
                ms: r.ok.map(|_| r.ms),
            })
            .collect();
        let any_fail = rows.iter().any(|r| r.ok == Some(false));
        let all_ok = !rows.is_empty() && rows.iter().all(|r| r.ok == Some(true));
        let kind = if any_fail {
            crate::ToastKind::Error
        } else if done && all_ok {
            crate::ToastKind::Success
        } else if done {
            crate::ToastKind::Warn
        } else {
            crate::ToastKind::Loading
        };
        let msg = format!("{} · {}", t("host.test"), self.test_label);
        cx.emit(HostEvent::Toast {
            key: Some("conn-test"),
            kind,
            msg,
            steps,
        });
    }

    /// Protocol-aware connection test for the unsaved form:
    /// - SSH: DNS → TCP → SSH handshake → auth
    /// - Windows RDP: DNS → TCP (via jump tunnel if set) → RDP X.224 handshake
    /// - Windows WinRM: WinOps extension → WinRM auth & OS/PowerShell probe
    fn run_test(&mut self, cx: &mut Context<Self>) {
        if let Some(h) = self.test_task.take() {
            h.abort();
        }
        let Some(entry) = self.entry(cx) else { return };
        match self.connect_kind {
            ConnectKind::Ssh => self.run_ssh_test(entry, cx),
            ConnectKind::Rdp => self.run_rdp_test(entry, cx),
            ConnectKind::WinRm => self.run_winrm_test(entry, cx),
        }
    }

    fn run_ssh_test(&mut self, entry: HostEntry, cx: &mut Context<Self>) {
        let s = config::get();
        let mut tg = ssh_term_proto::hosts::resolve(
            &entry,
            &s.known_hosts_path(),
            &s.all_hosts(),
            &s.ssh_opts(),
        );
        if let Some(msg) = tg.proxy_block_message() {
            cx.emit(HostEvent::Toast {
                key: Some("conn-test"),
                kind: crate::ToastKind::Error,
                msg,
                steps: Vec::new(),
            });
            return;
        }
        tg.auth = entry.auth.clone().unwrap_or_default();
        if entry
            .credential_id
            .as_deref()
            .is_some_and(|id| !id.trim().is_empty())
        {
            credentials::apply_credentials_to_target(
                &entry,
                &mut tg,
                &self.cred_templates,
                ssh::SECRETS.get(),
            );
        }
        let pw = Self::v(&self.password, cx);
        if self.methods.contains(&Method::Password) && !pw.is_empty() {
            tg.password_override = Some(pw);
        }
        let pp = Self::v(&self.passphrase, cx);
        if !pp.is_empty() {
            tg.passphrase_override = Some(pp);
        }
        self.test_label = tg.label();
        self.test_step_names = vec![
            t("host.test_dns"),
            t("host.test_tcp"),
            t("host.test_ssh"),
            t("host.test_auth"),
        ];
        let mut init_rows = vec![TestRow::default(); 4];
        init_rows[0].started = true;
        self.test = Some(init_rows);
        self.emit_test_toast(false, cx);
        let (tx, rx) = flume::unbounded::<ssh::TestStep>();
        let prompts = self.prompts.clone();
        self.test_task = Some(self.rt.spawn(async move {
            ssh::test_connection(&tg, &prompts, 10, tx).await;
        }));
        self.pump_test_steps(rx, 4, cx);
    }

    fn run_rdp_test(&mut self, entry: HostEntry, cx: &mut Context<Self>) {
        let rdp_port = entry.effective_rdp_port();
        self.test_label = format!("RDP {}:{}", entry.host, rdp_port);
        self.test_step_names = vec![
            t("host.test_dns"),
            t("host.test_tcp"),
            t("host.test_rdp_proto"),
        ];
        let mut init_rows = vec![TestRow::default(); 3];
        init_rows[0].started = true;
        self.test = Some(init_rows);
        self.emit_test_toast(false, cx);

        let (tx, rx) = flume::unbounded::<rdp_launch::RdpProbeStep>();
        let jump_name = entry.jump.clone().filter(|j| !j.trim().is_empty());
        let s = config::get();
        let jump_target = jump_name.as_deref().and_then(|jname| {
            let all = s.all_hosts();
            all.iter().find(|h| h.name == jname).map(|jh| {
                ssh_term_proto::hosts::resolve(jh, &s.known_hosts_path(), &all, &s.ssh_opts())
            })
        });
        let prompts = self.prompts.clone();
        let rdp_target = rdp_launch::RdpTarget::from_host(&entry);

        self.test_task = Some(self.rt.spawn(async move {
            if let Some(jtg) = jump_target {
                let t0 = std::time::Instant::now();
                let conn = match ssh::connect(&jtg, &prompts).await {
                    Ok(c) => c,
                    Err(e) => {
                        let _ = tx.send(rdp_launch::RdpProbeStep {
                            idx: 0,
                            ok: Some(false),
                            ms: t0.elapsed().as_millis(),
                            detail: format!("jump SSH failed: {e}"),
                        });
                        return;
                    }
                };
                match rdp_launch::start_tunnel(conn, &rdp_target).await {
                    Ok((running, tun)) => {
                        let host = tun.effective_host().to_string();
                        let port = tun.effective_port();
                        rdp_launch::test_rdp_connection(&host, port, 10, tx).await;
                        running.stop().await;
                    }
                    Err(e) => {
                        let _ = tx.send(rdp_launch::RdpProbeStep {
                            idx: 1,
                            ok: Some(false),
                            ms: t0.elapsed().as_millis(),
                            detail: format!("tunnel failed: {e}"),
                        });
                    }
                }
            } else {
                rdp_launch::test_rdp_connection(&entry.host, rdp_port, 10, tx).await;
            }
        }));

        let (tx2, rx2) = flume::unbounded::<ssh::TestStep>();
        self.rt.spawn(async move {
            while let Ok(st) = rx.recv_async().await {
                let _ = tx2.send(ssh::TestStep {
                    idx: st.idx,
                    ok: st.ok,
                    ms: st.ms,
                    detail: st.detail,
                });
            }
        });
        self.pump_test_steps(rx2, 3, cx);
    }

    fn run_winrm_test(&mut self, entry: HostEntry, cx: &mut Context<Self>) {
        let port = entry.effective_winrm_port();
        let scheme = if entry.winrm_tls.unwrap_or(false) {
            "https"
        } else {
            "http"
        };
        self.test_label = format!("WinRM {scheme}://{}:{port}", entry.host);
        self.test_step_names = vec![t("host.test_winops_ext"), t("host.test_winrm_auth")];
        let mut init_rows = vec![TestRow::default(); 2];
        init_rows[0].started = true;
        self.test = Some(init_rows);
        self.emit_test_toast(false, cx);

        let mut winrm_target = credentials::resolve_winrm_target(
            &entry,
            &self.cred_templates,
            ssh::SECRETS.get(),
        );
        let pw = Self::v(&self.password, cx);
        if !pw.is_empty() {
            winrm_target.password = pw;
        }
        winrm_target.timeout_secs = Some(10);

        let (tx, rx) = flume::unbounded::<ssh::TestStep>();
        self.test_task = Some(self.rt.spawn(async move {
            let t0 = std::time::Instant::now();
            if ext::resolve_winops_binary().is_none() {
                let _ = tx.send(ssh::TestStep {
                    idx: 0,
                    ok: Some(false),
                    ms: t0.elapsed().as_millis(),
                    detail: t("host.winops_missing").into(),
                });
                return;
            }
            let res = tokio::task::spawn_blocking(move || -> Result<(u128, ext::WinRmTestResult), (u8, String)> {
                let client = WinOpsClient::spawn().map_err(|e| (0u8, e))?;
                let spawn_ms = t0.elapsed().as_millis();
                let r = client.winrm_test(&winrm_target);
                let _ = client.shutdown();
                let info = r.map_err(|e| (1u8, e))?;
                Ok((spawn_ms, info))
            })
            .await;

            match res {
                Ok(Ok((spawn_ms, info))) => {
                    let _ = tx.send(ssh::TestStep {
                        idx: 0,
                        ok: Some(true),
                        ms: spawn_ms,
                        detail: "win-ops ready".into(),
                    });
                    let mut parts = Vec::new();
                    if !info.hostname.is_empty() {
                        parts.push(info.hostname);
                    }
                    if !info.os_caption.is_empty() {
                        parts.push(info.os_caption);
                    }
                    if !info.ps_version.is_empty() {
                        parts.push(format!("PS {}", info.ps_version));
                    }
                    let detail = if parts.is_empty() {
                        "OK".into()
                    } else {
                        parts.join(" · ")
                    };
                    let _ = tx.send(ssh::TestStep {
                        idx: 1,
                        ok: Some(true),
                        ms: info.latency_ms as u128,
                        detail,
                    });
                }
                Ok(Err((step_idx, msg))) => {
                    if step_idx == 1 {
                        let _ = tx.send(ssh::TestStep {
                            idx: 0,
                            ok: Some(true),
                            ms: t0.elapsed().as_millis(),
                            detail: "win-ops ready".into(),
                        });
                    }
                    let _ = tx.send(ssh::TestStep {
                        idx: step_idx,
                        ok: Some(false),
                        ms: t0.elapsed().as_millis(),
                        detail: msg,
                    });
                }
                Err(e) => {
                    let _ = tx.send(ssh::TestStep {
                        idx: 0,
                        ok: Some(false),
                        ms: t0.elapsed().as_millis(),
                        detail: e.to_string(),
                    });
                }
            }
        }));
        self.pump_test_steps(rx, 2, cx);
    }

    fn pump_test_steps(
        &mut self,
        rx: flume::Receiver<ssh::TestStep>,
        total: usize,
        cx: &mut Context<Self>,
    ) {
        cx.spawn(async move |this, cx| {
            while let Ok(st) = rx.recv_async().await {
                if this
                    .update(cx, |this, cx| {
                        if let Some(rows) = this.test.as_mut() {
                            let idx = st.idx as usize;
                            if idx < rows.len() {
                                rows[idx] = TestRow {
                                    ok: st.ok,
                                    ms: st.ms,
                                    detail: st.detail,
                                    started: true,
                                };
                                if st.ok == Some(true)
                                    && idx + 1 < total
                                    && idx + 1 < rows.len()
                                    && !rows[idx + 1].started
                                {
                                    rows[idx + 1].started = true;
                                }
                            }
                        }
                        this.emit_test_toast(false, cx);
                        cx.notify();
                    })
                    .is_err()
                {
                    break;
                }
            }
            let _ = this.update(cx, |this, cx| {
                this.test_task = None;
                this.emit_test_toast(true, cx);
                cx.notify();
            });
        })
        .detach();
        cx.notify();
    }
    fn cancel_test(&mut self, cx: &mut Context<Self>) {
        if let Some(h) = self.test_task.take() {
            h.abort();
        }
        if let Some(rows) = self.test.as_mut() {
            for r in rows.iter_mut().filter(|r| r.started && r.ok.is_none()) {
                r.ok = Some(false);
                r.detail = t("host.test_cancelled").into();
            }
        }
        self.emit_test_toast(true, cx);
        cx.notify();
    }
}

impl Drop for HostDialog {
    fn drop(&mut self) {
        if let Some(h) = self.test_task.take() {
            h.abort();
        }
    }
}

fn same_key(a: &str, b: &str) -> bool {
    let norm = |s: &str| {
        ssh_term_proto::hosts::expand_tilde(s.trim())
            .display()
            .to_string()
            .replace('\\', "/")
            .to_lowercase()
    };
    !a.trim().is_empty() && norm(a) == norm(b)
}

impl Render for HostDialog {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let th = cur();
        let label = |text: &str| {
            div()
                .w(px(76.))
                .flex_shrink_0()
                .text_size(px(ui::fs_body()))
                .text_color(c(th.subtext))
                .child(text.to_string())
        };
        let col_label = |text: &str| {
            div()
                .text_size(px(ui::fs_caption()))
                .text_color(c(th.subtext))
                .child(text.to_string())
        };
        let field_entity = |k: &str| -> Entity<InputState> {
            self.fields
                .iter()
                .find(|f| f.1 == k)
                .map(|f| f.2.clone())
                .unwrap()
        };
        let name_field = field_entity("name");
        let host_field = field_entity("host");
        let port_field = field_entity("port");
        let group_field = field_entity("group");
        let jump_field = field_entity("jump");
        let user_field = field_entity("user");

        // Compact segmented pill helper (selected state uses selected_bg + accent, no edge bar)
        let pill = |id: SharedString, text: &'static str, active: bool| {
            div()
                .id(id)
                .h(px(ui::H_COMPACT))
                .px_2()
                .rounded(px(ui::R_MD))
                .border_1()
                .border_color(if active {
                    c(th.accent).opacity(0.45)
                } else {
                    crate::theme::divider()
                })
                .flex()
                .items_center()
                .justify_center()
                .cursor_pointer()
                .text_size(px(ui::fs_small()))
                .text_color(if active { c(th.accent) } else { c(th.subtext) })
                .when(active, |d| {
                    d.bg(crate::theme::selected_bg())
                        .font_weight(FontWeight::MEDIUM)
                })
                .when(!active, |d| d.hover(|d| d.bg(crate::theme::hover_bg())))
                .child(text)
        };

        let mut form = div()
            .p_5()
            .flex()
            .flex_col()
            .gap_3()
            .flex_1()
            .min_h_0()
            .id("host-form")
            .overflow_y_scroll();

        // 1. Top 3-mode connection selector (SSH | Windows RDP | Windows WinRM)
        let mode_cards: [(ConnectKind, IconName, &'static str, &'static str); 3] = [
            (
                ConnectKind::Ssh,
                IconName::Terminal,
                t("host.mode_ssh"),
                t("host.mode_ssh_desc"),
            ),
            (
                ConnectKind::Rdp,
                IconName::Monitor,
                t("host.mode_rdp"),
                t("host.mode_rdp_desc"),
            ),
            (
                ConnectKind::WinRm,
                IconName::Cpu,
                t("host.mode_winrm"),
                t("host.mode_winrm_desc"),
            ),
        ];
        let mut mode_row = div().flex().items_stretch().gap_2();
        for (kind, ic, title_txt, desc_txt) in mode_cards {
            let active = self.connect_kind == kind;
            let id = match kind {
                ConnectKind::Ssh => "host-mode-ssh",
                ConnectKind::Rdp => "host-mode-rdp",
                ConnectKind::WinRm => "host-mode-winrm",
            };
            mode_row = mode_row.child(
                div()
                    .id(id)
                    .flex_1()
                    .min_w_0()
                    .px_3()
                    .py_2()
                    .rounded(px(ui::R_SUB))
                    .border_1()
                    .border_color(if active {
                        c(th.accent).opacity(0.55)
                    } else {
                        crate::theme::divider()
                    })
                    .bg(if active {
                        crate::theme::selected_bg()
                    } else {
                        crate::theme::sub_bg()
                    })
                    .cursor_pointer()
                    .when(!active, |d| d.hover(|d| d.bg(crate::theme::hover_bg())))
                    .flex()
                    .flex_col()
                    .gap(px(2.))
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.connect_kind = kind;
                        match kind {
                            ConnectKind::Rdp | ConnectKind::WinRm => {
                                this.os = HostOs::Windows;
                            }
                            ConnectKind::Ssh => {
                                if this.editing.is_none() && this.os == HostOs::Windows {
                                    this.os = HostOs::Auto;
                                }
                            }
                        }
                        this.cred_menu = false;
                        this.add_menu = false;
                        this.key_menu = false;
                        cx.notify();
                    }))
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap(px(6.))
                            .child(icon(
                                ic,
                                ui::IC_SM,
                                if active { c(th.accent) } else { c(th.subtext) },
                            ))
                            .child(
                                div()
                                    .flex_1()
                                    .min_w_0()
                                    .text_size(px(ui::fs_body()))
                                    .font_weight(if active {
                                        FontWeight::MEDIUM
                                    } else {
                                        FontWeight::NORMAL
                                    })
                                    .text_color(if active { c(th.accent) } else { c(th.text) })
                                    .overflow_hidden()
                                    .text_ellipsis()
                                    .whitespace_nowrap()
                                    .child(title_txt),
                            ),
                    )
                    .child(
                        div()
                            .text_size(px(ui::fs_caption()))
                            .text_color(c(th.overlay1))
                            .overflow_hidden()
                            .text_ellipsis()
                            .whitespace_nowrap()
                            .child(desc_txt),
                    ),
            );
        }
        form = form.child(mode_row);

        if !self.winops_installed
            && matches!(self.connect_kind, ConnectKind::Rdp | ConnectKind::WinRm)
        {
            let notice_text = match self.connect_kind {
                ConnectKind::Rdp => t("host.winops_notice_rdp"),
                ConnectKind::WinRm => t("host.winops_notice_winrm"),
                ConnectKind::Ssh => "",
            };
            form = form.child(
                div()
                    .px_3()
                    .py_2()
                    .rounded(px(ui::R_SUB))
                    .bg(c(th.warning).opacity(0.10))
                    .border_1()
                    .border_color(c(th.warning).opacity(0.30))
                    .flex()
                    .items_center()
                    .gap_2()
                    .child(
                        div()
                            .flex_shrink_0()
                            .child(icon(IconName::TriangleAlert, ui::IC_SM, c(th.warning))),
                    )
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .text_size(px(ui::fs_small()))
                            .text_color(c(th.text))
                            .whitespace_normal()
                            .child(notice_text),
                    )
                    .child(
                        div().flex_shrink_0().child(
                            ui::button_sm("host-install-winops", t("host.install_winops"), 1)
                                .on_click(cx.listener(|_, _, _, cx| {
                                    cx.emit(HostEvent::OpenExtensionsSettings);
                                })),
                        ),
                    ),
            );
        }

        // 2. Core fields: Name + Group; Address + primary protocol Port (+ HTTPS toggle for WinRM)
        form = form.child(
            div()
                .flex()
                .items_end()
                .gap_3()
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .flex()
                        .flex_col()
                        .gap_1()
                        .child(col_label(t("ui.name")))
                        .child(ui::text_field(&name_field, false)),
                )
                .child(
                    div()
                        .w(px(196.))
                        .flex_shrink_0()
                        .flex()
                        .flex_col()
                        .gap_1()
                        .child(col_label(t("ui.group")))
                        .child(ui::text_field(&group_field, false)),
                ),
        );

        let primary_port_block = match self.connect_kind {
            ConnectKind::Ssh => div()
                .w(px(108.))
                .flex_shrink_0()
                .flex()
                .flex_col()
                .gap_1()
                .child(col_label(t("ui.port")))
                .child(ui::text_field(&port_field, false)),
            ConnectKind::Rdp => div()
                .w(px(116.))
                .flex_shrink_0()
                .flex()
                .flex_col()
                .gap_1()
                .child(col_label(t("host.rdp_port")))
                .child(ui::text_field(&self.rdp_port, false)),
            ConnectKind::WinRm => div()
                .flex_shrink_0()
                .flex()
                .items_end()
                .gap_2()
                .child(
                    div()
                        .w(px(108.))
                        .flex()
                        .flex_col()
                        .gap_1()
                        .child(col_label(t("host.winrm_port")))
                        .child(ui::text_field(&self.winrm_port_input, false)),
                )
                .child(
                    div()
                        .h(px(32.))
                        .px_2()
                        .rounded(px(ui::R_MD))
                        .border_1()
                        .border_color(crate::theme::divider())
                        .bg(crate::theme::sub_bg())
                        .flex()
                        .items_center()
                        .gap(px(6.))
                        .child(
                            div()
                                .text_size(px(ui::fs_small()))
                                .text_color(c(th.subtext))
                                .child("HTTPS"),
                        )
                        .child(
                            Switch::new("host-winrm-tls-main")
                                .checked(self.winrm_tls_on)
                                .on_click(cx.listener(|this, on: &bool, w, cx| {
                                    this.winrm_tls_on = *on;
                                    let cur_val =
                                        this.winrm_port_input.read(cx).value().trim().to_string();
                                    if cur_val.is_empty()
                                        || cur_val == "5985"
                                        || cur_val == "5986"
                                    {
                                        let next = if *on { "5986" } else { "5985" };
                                        this.winrm_port_input.update(cx, |s, cx| {
                                            s.set_value(next.to_string(), w, cx)
                                        });
                                    }
                                    cx.notify();
                                })),
                        ),
                ),
        };
        form = form.child(
            div()
                .flex()
                .items_end()
                .gap_3()
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .flex()
                        .flex_col()
                        .gap_1()
                        .child(col_label(t("ui.address")))
                        .child(ui::text_field(&host_field, false)),
                )
                .child(primary_port_block),
        );

        // 3. Credentials card
        let selected_tpl = self
            .credential_id
            .as_deref()
            .and_then(|id| self.cred_templates.iter().find(|t| t.id == id));
        let tpl_btn_label = match selected_tpl {
            Some(tpl) => {
                let u = tpl.effective_username();
                if u.is_empty() {
                    tpl.name.clone()
                } else {
                    format!("{} ({u})", tpl.name)
                }
            }
            None => match &self.credential_id {
                Some(id) if !id.trim().is_empty() => format!("{} ({id})", t("cred.missing_tpl")),
                _ => t("cred.none").to_string(),
            },
        };
        let cred_record = self.cred_anchor.clone();
        let mut tpl_trigger = div().relative().flex_1().min_w_0().child(
            div()
                .w_full()
                .on_children_prepainted(move |bounds, _, _| {
                    if let Some(b) = bounds.first().copied() {
                        cred_record.set(Some(b));
                    }
                })
                .child(
                    ui::select_trigger(
                        "host-cred-tpl-btn",
                        tpl_btn_label,
                        self.cred_menu,
                        selected_tpl.is_none(),
                    )
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.cred_menu = !this.cred_menu;
                        this.add_menu = false;
                        this.key_menu = false;
                        cx.notify();
                    })),
                ),
        );
        if self.cred_menu {
            let b = self.cred_anchor.get().unwrap_or_default();
            let menu_w = f32::from(b.size.width).max(240.);
            let mut menu = ui::popover()
                .occlude()
                .w(px(menu_w))
                .max_h(px(220.))
                .id("host-cred-tpl-menu")
                .overflow_y_scroll()
                .p_1()
                .flex()
                .flex_col()
                .on_mouse_down_out(cx.listener(|this, _, _, cx| {
                    this.cred_menu = false;
                    cx.notify();
                }));
            let none_sel = self.credential_id.is_none();
            menu = menu.child(
                ui::menu_item(
                    "host-cred-tpl-none",
                    if none_sel { Some(IconName::Check) } else { None },
                    t("cred.none"),
                    true,
                    false,
                )
                .on_click(cx.listener(|this, _, _, cx| {
                    this.credential_id = None;
                    this.cred_menu = false;
                    cx.notify();
                })),
            );
            for (ti, tpl) in self.cred_templates.iter().enumerate() {
                let is_sel = self.credential_id.as_deref() == Some(tpl.id.as_str());
                let tid = tpl.id.clone();
                let kind_lbl = match tpl.kind {
                    CredentialKind::Password => t("ui.password"),
                    CredentialKind::PrivateKey => t("ui.private_key"),
                };
                let user_disp = tpl.effective_username();
                let item_lbl = if user_disp.is_empty() {
                    format!("{} · {kind_lbl}", tpl.name)
                } else {
                    format!("{} · {user_disp} ({kind_lbl})", tpl.name)
                };
                menu = menu.child(
                    ui::menu_item(
                        ("host-cred-tpl-item", ti),
                        Some(if is_sel {
                            IconName::Check
                        } else if tpl.kind == CredentialKind::PrivateKey {
                            IconName::Key
                        } else {
                            IconName::KeyRound
                        }),
                        item_lbl,
                        true,
                        false,
                    )
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.credential_id = Some(tid.clone());
                        this.cred_menu = false;
                        cx.notify();
                    })),
                );
            }
            tpl_trigger = tpl_trigger.child(
                gpui::deferred(
                    gpui::anchored()
                        .anchor(gpui::Anchor::TopLeft)
                        .position(gpui::point(b.left(), b.bottom() + px(4.)))
                        .snap_to_window_with_margin(px(ui::EDGE_MARGIN))
                        .child(menu),
                )
                .with_priority(4),
            );
        }

        let tpl_hint = if let Some(tpl) = selected_tpl {
            let kind_lbl = match tpl.kind {
                CredentialKind::Password => t("ui.password"),
                CredentialKind::PrivateKey => t("ui.private_key"),
            };
            let user_disp = tpl.effective_username();
            Some(tf(
                "cred.selected_hint",
                &[
                    (
                        "user",
                        &if user_disp.is_empty() {
                            "—".to_string()
                        } else {
                            user_disp
                        },
                    ),
                    ("kind", &kind_lbl),
                ],
            ))
        } else if self.cred_templates.is_empty() {
            Some(t("cred.empty_hint").to_string())
        } else {
            None
        };

        let mut cred = div()
            .flex()
            .flex_col()
            .gap_2()
            .p_3()
            .rounded(px(ui::R_SUB))
            .bg(crate::theme::sub_bg())
            .border_1()
            .border_color(crate::theme::divider())
            .child(
                div()
                    .text_size(px(ui::fs_body()))
                    .font_weight(FontWeight::MEDIUM)
                    .text_color(c(th.text))
                    .child(t("host.credentials")),
            )
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap_3()
                    .child(label(t("cred.template")))
                    .child(tpl_trigger),
            )
            .when_some(tpl_hint, |d, hint| {
                let empty_tpls = selected_tpl.is_none() && self.cred_templates.is_empty();
                d.child(
                    div()
                        .pl(px(88.))
                        .flex()
                        .items_center()
                        .flex_wrap()
                        .gap_2()
                        .child(
                            div()
                                .text_size(px(ui::fs_caption()))
                                .text_color(c(th.overlay1))
                                .whitespace_normal()
                                .child(hint),
                        )
                        .when(empty_tpls, |d| {
                            d.child(
                                ui::button_sm("host-go-creds", t("cred.manage_in_settings"), 4)
                                    .on_click(cx.listener(|_, _, _, cx| {
                                        cx.emit(HostEvent::OpenCredentialSettings);
                                    })),
                            )
                        }),
                )
            })
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap_3()
                    .child(label(t("host.username")))
                    .child(div().flex_1().child(ui::text_field(&user_field, false))),
            );

        if self.connect_kind == ConnectKind::Ssh {
            let n = self.methods.len();
            for (i, m) in self.methods.clone().into_iter().enumerate() {
                let small = |id: String, ic: IconName| {
                    div()
                        .id(SharedString::from(id))
                        .size(px(22.))
                        .rounded(px(ui::R_MD))
                        .flex()
                        .items_center()
                        .justify_center()
                        .cursor_pointer()
                        .hover(|d| d.bg(crate::theme::hover_bg()))
                        .child(icon(ic, ui::IC_XS, c(th.overlay1)))
                };
                let head = div()
                    .flex()
                    .items_center()
                    .gap_2()
                    .child(
                        div()
                            .w(px(18.))
                            .text_size(px(ui::fs_small()))
                            .text_color(c(th.overlay0))
                            .child(format!("{}.", i + 1)),
                    )
                    .child(
                        div()
                            .flex_1()
                            .text_size(px(ui::fs_small()))
                            .text_color(c(th.subtext))
                            .child(m.label()),
                    )
                    .when(i > 0, |d| {
                        d.child(small(format!("am-up-{i}"), IconName::ChevronUp).on_click(
                            cx.listener(move |this, _, _w, cx| {
                                this.methods.swap(i, i - 1);
                                cx.notify();
                            }),
                        ))
                    })
                    .when(i + 1 < n, |d| {
                        d.child(small(format!("am-dn-{i}"), IconName::ChevronDown).on_click(
                            cx.listener(move |this, _, _w, cx| {
                                this.methods.swap(i, i + 1);
                                cx.notify();
                            }),
                        ))
                    })
                    .when(n > 1, |d| {
                        d.child(
                            small(format!("am-rm-{i}"), IconName::X).on_click(cx.listener(
                                move |this, _, _w, cx| {
                                    this.methods.remove(i);
                                    cx.notify();
                                },
                            )),
                        )
                    });
                let mut block = div()
                    .flex()
                    .flex_col()
                    .gap(px(6.))
                    .pt_2()
                    .border_t_1()
                    .border_color(crate::theme::divider())
                    .child(head);
                match m {
                    Method::Password => {
                        block = block.child(ui::text_field(&self.password, false).mask_toggle())
                    }
                    Method::Key | Method::Cert => {
                        if m == Method::Key || !self.methods.contains(&Method::Key) {
                            let kp = self.key_path.clone();
                            let current = self.key_path.read(cx).value().trim().to_string();
                            let keys = &self.scanned_keys;
                            let key_record = self.key_anchor.clone();
                            let mut pick = div().relative().flex_shrink_0().child(
                                div()
                                    .on_children_prepainted(move |bounds, _, _| {
                                        if let Some(b) = bounds.first().copied() {
                                            key_record.set(Some(b));
                                        }
                                    })
                                    .child(
                                        ui::button(
                                            SharedString::from(format!("am-pick-{i}")),
                                            t("host.pick_key"),
                                            0,
                                        )
                                        .on_click(cx.listener(
                                            |this, _, _w, cx| {
                                                this.key_menu = !this.key_menu;
                                                this.cred_menu = false;
                                                this.add_menu = false;
                                                cx.notify();
                                            },
                                        )),
                                    ),
                            );
                            if self.key_menu {
                                let b = self.key_anchor.get().unwrap_or_default();
                                let mut menu = ui::popover()
                                    .id("key-pick")
                                    .occlude()
                                    .w(px(420.))
                                    .max_h(px(260.))
                                    .overflow_y_scroll()
                                    .p(px(5.))
                                    .flex()
                                    .flex_col()
                                    .on_mouse_down_out(cx.listener(|this, _, _, cx| {
                                        this.key_menu = false;
                                        cx.notify();
                                    }));
                                if keys.is_empty() {
                                    menu = menu.child(
                                        div()
                                            .px_2()
                                            .py_2()
                                            .text_size(px(ui::fs_small()))
                                            .text_color(c(th.subtext))
                                            .child(t("host.no_keys")),
                                    );
                                }
                                for (k, (path, kind, fp)) in keys.iter().enumerate() {
                                    let chosen = path.clone();
                                    let on = same_key(&current, path);
                                    menu = menu.child(
                                        div()
                                            .id(("keypick", k))
                                            .px_2()
                                            .py_1()
                                            .rounded(px(ui::R_MD))
                                            .flex()
                                            .items_center()
                                            .gap_2()
                                            .cursor_pointer()
                                            .when(on, |d| d.bg(crate::theme::selected_bg()))
                                            .hover(|d| d.bg(crate::theme::menu_sel_bg()))
                                            .on_click(cx.listener(move |this, _, w, cx| {
                                                this.key_menu = false;
                                                let path = chosen.clone();
                                                this.key_path
                                                    .update(cx, |s, cx| s.set_value(path, w, cx));
                                                cx.notify();
                                            }))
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
                                                            .child(path.clone()),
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
                                            .child(ui::tag(kind.clone(), c(th.info)))
                                            .when(on, |d| {
                                                d.child(icon(IconName::Check, ui::IC_XS, c(th.accent)))
                                            }),
                                    );
                                }
                                pick = pick.child(
                                    gpui::deferred(
                                        gpui::anchored()
                                            .anchor(gpui::Anchor::TopRight)
                                            .position(gpui::point(b.right(), b.bottom() + px(4.)))
                                            .snap_to_window_with_margin(px(ui::EDGE_MARGIN))
                                            .child(menu),
                                    )
                                    .with_priority(4),
                                );
                            }
                            block = block
                                .child(
                                    div()
                                        .flex()
                                        .gap_2()
                                        .child(
                                            div()
                                                .flex_1()
                                                .child(ui::text_field(&self.key_path, false)),
                                        )
                                        .child(pick)
                                        .child(
                                            ui::button(
                                                SharedString::from(format!("am-browse-{i}")),
                                                t("host.browse"),
                                                0,
                                            )
                                            .on_click(
                                                cx.listener(move |_this, _, w, cx| {
                                                    let rx = cx.prompt_for_paths(
                                                        gpui::PathPromptOptions {
                                                            files: true,
                                                            directories: false,
                                                            multiple: false,
                                                            prompt: None,
                                                        },
                                                    );
                                                    let kp = kp.clone();
                                                    cx.spawn_in(w, async move |_this, cx| {
                                                        if let Ok(Ok(Some(p))) = rx.await {
                                                            if let Some(f) = p.first() {
                                                                let f = f.display().to_string();
                                                                let _ = cx.update(|w, cx| {
                                                                    kp.update(cx, |s, cx| {
                                                                        s.set_value(f, w, cx)
                                                                    })
                                                                });
                                                            }
                                                        }
                                                    })
                                                    .detach();
                                                }),
                                            ),
                                        ),
                                )
                                .child(ui::text_field(&self.passphrase, false).mask_toggle());
                        }
                        if m == Method::Cert {
                            block = block.child(ui::text_field(&self.cert_path, false));
                        }
                    }
                    Method::Agent => {
                        block = block.child(
                            div()
                                .text_size(px(ui::fs_small()))
                                .text_color(c(th.overlay1))
                                .child(t("host.agent_hint")),
                        )
                    }
                }
                cred = cred.child(block);
            }
            // "Add auth method" menu
            let missing: Vec<Method> = [Method::Password, Method::Key, Method::Cert, Method::Agent]
                .into_iter()
                .filter(|m| !self.methods.contains(m))
                .collect();
            if !missing.is_empty() {
                let add_record = self.add_anchor.clone();
                let mut add = div().relative().child(
                    div()
                        .on_children_prepainted(move |bounds, _, _| {
                            if let Some(b) = bounds.first().copied() {
                                add_record.set(Some(b));
                            }
                        })
                        .child(
                            ui::button("am-add", format!("+ {}", t("host.add_method")), 3).on_click(
                                cx.listener(|this, _, _w, cx| {
                                    this.add_menu = !this.add_menu;
                                    this.cred_menu = false;
                                    this.key_menu = false;
                                    cx.notify();
                                }),
                            ),
                        ),
                );
                if self.add_menu {
                    let b = self.add_anchor.get().unwrap_or_default();
                    let mut menu = ui::popover()
                        .id("am-menu")
                        .occlude()
                        .min_w(px(200.))
                        .p(px(5.))
                        .flex()
                        .flex_col()
                        .on_mouse_down_out(cx.listener(|this, _, _, cx| {
                            this.add_menu = false;
                            cx.notify();
                        }));
                    for (k, m) in missing.into_iter().enumerate() {
                        let ic = match m {
                            Method::Password => IconName::KeyRound,
                            Method::Key => IconName::Key,
                            Method::Cert => IconName::FileBadge,
                            Method::Agent => IconName::Bot,
                        };
                        menu = menu.child(
                            ui::menu_item(("am-mi", k), Some(ic), m.label(), true, false).on_click(
                                cx.listener(move |this, _, _w, cx| {
                                    this.methods.push(m);
                                    this.add_menu = false;
                                    cx.notify();
                                }),
                            ),
                        );
                    }
                    add = add.child(
                        gpui::deferred(
                            gpui::anchored()
                                .anchor(gpui::Anchor::TopLeft)
                                .position(gpui::point(b.left(), b.bottom() + px(4.)))
                                .snap_to_window_with_margin(px(ui::EDGE_MARGIN))
                                .child(menu),
                        )
                        .with_priority(4),
                    );
                }
                cred = cred.child(add);
            }
        } else {
            // Windows RDP / WinRM: direct password input + concise Windows account hint
            cred = cred
                .child(
                    div()
                        .pl(px(88.))
                        .text_size(px(ui::fs_caption()))
                        .text_color(c(th.overlay1))
                        .whitespace_normal()
                        .child(t("host.win_user_hint")),
                )
                .child(
                    div()
                        .flex()
                        .items_center()
                        .gap_3()
                        .child(label(t("ui.password")))
                        .child(
                            div()
                                .flex_1()
                                .child(ui::text_field(&self.password, false).mask_toggle()),
                        ),
                );
        }
        form = form.child(cred);

        // 4. Collapsible Advanced & Multi-Protocol Options
        let proxy_missing =
            self.use_proxy && ssh_term_proto::proxy::parse(config::get().ssh.proxy.trim()).is_err();
        let mut summary_bits: Vec<String> = Vec::new();
        if !self.val("jump", cx).trim().is_empty() {
            summary_bits.push(t("ui.jump_host").to_string());
        }
        if self.use_proxy {
            summary_bits.push(t("host.use_proxy").to_string());
        }
        if !self.tags.is_empty() {
            summary_bits.push(format!("{} {}", self.tags.len(), t("tag.tags")));
        }
        let adv_summary = if summary_bits.is_empty() {
            None
        } else {
            Some(summary_bits.join(" · "))
        };
        let mut adv_section = div()
            .rounded(px(ui::R_SUB))
            .border_1()
            .border_color(crate::theme::divider())
            .bg(crate::theme::sub_bg())
            .flex()
            .flex_col()
            .child(
                div()
                    .id("host-advanced-toggle")
                    .px_3()
                    .py_2()
                    .flex()
                    .items_center()
                    .gap_2()
                    .cursor_pointer()
                    .rounded(px(ui::R_SUB))
                    .hover(|d| d.bg(crate::theme::hover_bg()))
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.advanced_open = !this.advanced_open;
                        cx.notify();
                    }))
                    .child(icon(
                        if self.advanced_open {
                            IconName::ChevronDown
                        } else {
                            IconName::ChevronRight
                        },
                        ui::IC_SM,
                        c(th.subtext),
                    ))
                    .child(
                        div()
                            .flex_1()
                            .text_size(px(ui::fs_body()))
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(c(th.text))
                            .child(t("host.advanced_opts")),
                    )
                    .when_some(adv_summary, |d, s| {
                        d.child(
                            div()
                                .text_size(px(ui::fs_caption()))
                                .text_color(c(th.overlay1))
                                .child(s),
                        )
                    }),
            );

        if self.advanced_open {
            let mut adv_body = div()
                .px_3()
                .pb_3()
                .pt_2()
                .border_t_1()
                .border_color(crate::theme::divider())
                .flex()
                .flex_col()
                .gap_3();

            // Jump host
            adv_body = adv_body.child(
                div()
                    .flex()
                    .items_center()
                    .gap_3()
                    .child(label(t("ui.jump_host")))
                    .child(div().flex_1().min_w_0().child(ui::text_field(&jump_field, false))),
            );

            // Outbound proxy
            adv_body = adv_body.child(
                div()
                    .flex()
                    .items_start()
                    .gap_3()
                    .child(label(t("host.use_proxy")))
                    .child(
                        Switch::new("host-use-proxy")
                            .checked(self.use_proxy)
                            .on_click(cx.listener(|this, on: &bool, _, cx| {
                                this.use_proxy = *on;
                                cx.notify();
                            })),
                    )
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .pt(px(2.))
                            .text_size(px(ui::fs_small()))
                            .text_color(c(th.overlay1))
                            .whitespace_normal()
                            .child(t("host.use_proxy_desc")),
                    ),
            );
            if proxy_missing {
                adv_body = adv_body.child(
                    div()
                        .p_3()
                        .rounded(px(ui::R_MD))
                        .bg(c(th.warning).opacity(0.14))
                        .flex()
                        .flex_col()
                        .gap_2()
                        .child(
                            div()
                                .text_size(px(ui::fs_body()))
                                .text_color(c(th.text))
                                .whitespace_normal()
                                .child(t("host.proxy_missing")),
                        )
                        .child(div().flex().child(
                            ui::button("host-proxy-settings", t("host.proxy_settings"), 1).on_click(
                                cx.listener(|_, _, _, cx| cx.emit(HostEvent::OpenProxySettings)),
                            ),
                        )),
                );
            }

            // Companion protocol ports (the two protocols not shown in the main Address row)
            let mut companion_row = div().flex().items_center().gap_2().flex_wrap();
            if self.connect_kind != ConnectKind::Ssh {
                companion_row = companion_row
                    .child(
                        div()
                            .text_size(px(ui::fs_small()))
                            .text_color(c(th.subtext))
                            .child("SSH"),
                    )
                    .child(div().w(px(76.)).child(ui::text_field(&port_field, false)));
            }
            if self.connect_kind != ConnectKind::Rdp {
                companion_row = companion_row
                    .child(
                        div()
                            .text_size(px(ui::fs_small()))
                            .text_color(c(th.subtext))
                            .child("RDP"),
                    )
                    .child(div().w(px(76.)).child(ui::text_field(&self.rdp_port, false)));
            }
            if self.connect_kind != ConnectKind::WinRm {
                companion_row = companion_row
                    .child(
                        div()
                            .text_size(px(ui::fs_small()))
                            .text_color(c(th.subtext))
                            .child("WinRM"),
                    )
                    .child(
                        div()
                            .w(px(76.))
                            .child(ui::text_field(&self.winrm_port_input, false)),
                    )
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap_1()
                            .child(
                                div()
                                    .text_size(px(ui::fs_caption()))
                                    .text_color(c(th.subtext))
                                    .child("HTTPS"),
                            )
                            .child(
                                Switch::new("host-winrm-tls-adv")
                                    .checked(self.winrm_tls_on)
                                    .on_click(cx.listener(|this, on: &bool, w, cx| {
                                        this.winrm_tls_on = *on;
                                        let cur_val = this
                                            .winrm_port_input
                                            .read(cx)
                                            .value()
                                            .trim()
                                            .to_string();
                                        if cur_val.is_empty()
                                            || cur_val == "5985"
                                            || cur_val == "5986"
                                        {
                                            let next = if *on { "5986" } else { "5985" };
                                            this.winrm_port_input.update(cx, |s, cx| {
                                                s.set_value(next.to_string(), w, cx)
                                            });
                                        }
                                        cx.notify();
                                    })),
                            ),
                    );
            }
            adv_body = adv_body.child(
                div()
                    .flex()
                    .items_center()
                    .gap_3()
                    .child(label(t("host.companion_protocols")))
                    .child(div().flex_1().min_w_0().child(companion_row)),
            );

            // Target OS selector
            let os_choices: [(HostOs, &'static str); 4] = [
                (HostOs::Auto, t("host.auto")),
                (HostOs::Linux, "Linux"),
                (HostOs::Windows, "Windows"),
                (HostOs::Macos, "macOS"),
            ];
            let mut os_row = div().flex().items_center().gap_1().flex_wrap();
            for (choice, text) in os_choices {
                let active = self.os == choice;
                os_row = os_row.child(
                    pill(
                        SharedString::from(format!("host-os-{}", choice.as_str())),
                        text,
                        active,
                    )
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.os = choice;
                        cx.notify();
                    })),
                );
            }
            adv_body = adv_body.child(
                div()
                    .flex()
                    .items_center()
                    .gap_3()
                    .child(label(t("host.system")))
                    .child(os_row),
            );

            // Shell selector
            let shell_choices: [(&'static str, &'static str); 4] = [
                ("auto", t("host.auto")),
                ("posix", "POSIX"),
                ("powershell", "PowerShell"),
                ("cmd", "CMD"),
            ];
            let mut shell_row = div().flex().items_center().gap_1().flex_wrap();
            for (id, text) in shell_choices {
                let active = self.shell == id;
                shell_row = shell_row.child(
                    pill(SharedString::from(format!("host-sh-{id}")), text, active).on_click(
                        cx.listener(move |this, _, _, cx| {
                            this.shell = id.to_string();
                            cx.notify();
                        }),
                    ),
                );
            }
            adv_body = adv_body.child(
                div()
                    .flex()
                    .items_center()
                    .gap_3()
                    .child(label(t("host.shell")))
                    .child(shell_row),
            );

            // Encoding
            let enc_choices: [(&'static str, &'static str); 2] =
                [("utf8", "UTF-8"), ("gbk", "GBK")];
            let mut enc_row = div().flex().items_center().gap_1();
            for (id, text) in enc_choices {
                let active = self.encoding == id;
                enc_row = enc_row.child(
                    pill(SharedString::from(format!("host-enc-{id}")), text, active).on_click(
                        cx.listener(move |this, _, _, cx| {
                            this.encoding = id.to_string();
                            cx.notify();
                        }),
                    ),
                );
            }
            adv_body = adv_body.child(
                div()
                    .flex()
                    .items_center()
                    .gap_3()
                    .child(label(t("host.encoding")))
                    .child(enc_row),
            );

            // Color tags
            let tags_cfg = config::get().tags.clone();
            let me = cx.entity().downgrade();
            adv_body = adv_body.child(
                div()
                    .flex()
                    .items_start()
                    .gap_3()
                    .child(label(t("tag.tags")))
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .flex()
                            .flex_col()
                            .gap(px(6.))
                            .child(crate::ui::tag_chips(
                                "host-tags",
                                &self.tags,
                                &tags_cfg.all(),
                                move |color, _w, cx| {
                                    let _ = me.update(cx, |this, cx| {
                                        ssh_term_proto::hosttree::toggle(&mut this.tags, &color);
                                        cx.notify();
                                    });
                                },
                            ))
                            .child(
                                div()
                                    .w_full()
                                    .whitespace_normal()
                                    .text_size(px(ui::fs_small()))
                                    .text_color(c(th.overlay1))
                                    .child(tf(
                                        "tag.prod_hint",
                                        &[("name", &tags_cfg.name(&tags_cfg.production))],
                                    )),
                            ),
                    ),
            );

            // Icon picker
            {
                use ssh_term_proto::iconset;
                let (me1, me2, me3) = (
                    cx.entity().downgrade(),
                    cx.entity().downgrade(),
                    cx.entity().downgrade(),
                );
                let reset =
                    ui::button("host-icon-reset", t("icon.reset"), 0).on_click(move |_, _, cx| {
                        let _ = me3.update(cx, |this, cx| {
                            this.icon = None;
                            this.icon_color = None;
                            cx.notify();
                        });
                    });
                let picker = ui::icon_picker(
                    ui::IconKind::Host,
                    self.icon.as_deref(),
                    self.icon_color.as_deref(),
                    Some(self.val("name", cx)),
                    Some(reset.into_any_element()),
                    move |id, _w, cx| {
                        let _ = me1.update(cx, |this, cx| {
                            this.icon_color = iconset::store(&id, "", iconset::is_color);
                            cx.notify();
                        });
                    },
                    move |id, _w, cx| {
                        let _ = me2.update(cx, |this, cx| {
                            this.icon = iconset::store(
                                &id,
                                iconset::HOST_ICONS[0],
                                iconset::is_host_icon,
                            );
                            cx.notify();
                        });
                    },
                );
                adv_body = adv_body.child(
                    div()
                        .flex()
                        .items_start()
                        .gap_3()
                        .child(label(t("icon.field")))
                        .child(div().flex_1().min_w_0().child(picker)),
                );
            }

            adv_section = adv_section.child(adv_body);
        }
        form = form.child(adv_section);

        // Surface proxy-missing warning even while Advanced is collapsed
        if proxy_missing && !self.advanced_open {
            form = form.child(
                div()
                    .p_3()
                    .rounded(px(ui::R_MD))
                    .bg(c(th.warning).opacity(0.14))
                    .flex()
                    .items_center()
                    .justify_between()
                    .gap_2()
                    .child(
                        div()
                            .flex_1()
                            .text_size(px(ui::fs_small()))
                            .text_color(c(th.text))
                            .whitespace_normal()
                            .child(t("host.proxy_missing")),
                    )
                    .child(
                        ui::button_sm("host-proxy-settings-collapsed", t("host.proxy_settings"), 1)
                            .on_click(
                                cx.listener(|_, _, _, cx| cx.emit(HostEvent::OpenProxySettings)),
                            ),
                    ),
            );
        }

        let title = if self.editing.is_some() {
            t("ui.edit_host")
        } else {
            t("ui.new_host")
        };
        let header_icon = match self.connect_kind {
            ConnectKind::Ssh => IconName::Terminal,
            ConnectKind::Rdp => IconName::Monitor,
            ConnectKind::WinRm => IconName::Cpu,
        };
        let testing = self.test_task.is_some();
        let test_btn = if testing {
            ui::button("host-test", t("host.test_cancel"), 0)
                .on_click(cx.listener(|this, _, _w, cx| this.cancel_test(cx)))
        } else {
            ui::button("host-test", t("host.test"), 0)
                .on_click(cx.listener(|this, _, _w, cx| this.run_test(cx)))
        };
        let danger_slot: Option<gpui::AnyElement> = self.editing.clone().map(|name| {
            if self.confirm_delete {
                div()
                    .flex()
                    .items_center()
                    .gap_2()
                    .child(
                        ui::button("host-del-confirm", t("ui.confirm_delete"), 2).on_click(
                            cx.listener(move |this, _, _w, cx| {
                                this.confirm_delete = false;
                                let n = name.clone();
                                let _ = config::update(|s| s.hosts.retain(|h| h.name != n));
                                cx.emit(HostEvent::Deleted(name.clone()));
                            }),
                        ),
                    )
                    .child(ui::button("host-del-cancel", t("ui.cancel"), 3).on_click(
                        cx.listener(|this, _, _w, cx| {
                            this.confirm_delete = false;
                            cx.notify();
                        }),
                    ))
                    .into_any_element()
            } else {
                ui::button("host-del", t("ui.delete"), 2)
                    .on_click(cx.listener(|this, _, _w, cx| {
                        this.confirm_delete = true;
                        cx.notify();
                    }))
                    .into_any_element()
            }
        });
        let btns: Vec<gpui::AnyElement> = vec![
            test_btn.into_any_element(),
            ui::button("host-cancel", t("ui.cancel"), 0)
                .on_click(cx.listener(|_, _, _w, cx| cx.emit(HostEvent::Close)))
                .into_any_element(),
            ui::button("host-save", t("ui.save"), 1)
                .on_click(cx.listener(|this, _, _w, cx| this.save(cx)))
                .into_any_element(),
        ];
        let footer = ui::dialog_footer(danger_slot, btns);
        let me_close = cx.entity().downgrade();
        ui::modal(
            ui::card(620.)
                .child(ui::dialog_header(
                    Some(header_icon),
                    c(cur().accent),
                    title,
                    None,
                    Some(ui::dialog_close("host-dlg-close", move |_w, cx| {
                        let _ = me_close.update(cx, |_, cx| cx.emit(HostEvent::Close));
                    })),
                ))
                .child(form)
                .child(footer),
        )
    }
}
