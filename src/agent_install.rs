//! OS-aware installation catalog and environment detection for external coding-agent CLIs.

use std::path::PathBuf;

use crate::agent::{agent_cli_search_dirs, has_cli_in_dirs, normalize_id};
use crate::prompt::{detect_default_shell, ShellKind};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum HostOs {
    MacOs,
    Linux,
    Windows,
}

impl HostOs {
    pub fn current() -> Self {
        if cfg!(target_os = "macos") {
            Self::MacOs
        } else if cfg!(windows) {
            Self::Windows
        } else {
            Self::Linux
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::MacOs => "macOS",
            Self::Linux => "Linux",
            Self::Windows => "Windows",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum WinShellKind {
    PowerShell,
    Cmd,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct OsMask(pub u8);

impl OsMask {
    pub const MACOS: Self = Self(1 << 0);
    pub const LINUX: Self = Self(1 << 1);
    pub const WINDOWS: Self = Self(1 << 2);
    pub const UNIX: Self = Self(Self::MACOS.0 | Self::LINUX.0);
    pub const ALL: Self = Self(Self::MACOS.0 | Self::LINUX.0 | Self::WINDOWS.0);

    pub const fn contains(self, os: HostOs) -> bool {
        let bit = match os {
            HostOs::MacOs => Self::MACOS.0,
            HostOs::Linux => Self::LINUX.0,
            HostOs::Windows => Self::WINDOWS.0,
        };
        (self.0 & bit) != 0
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MethodKind {
    Script,
    Homebrew,
    Npm,
    Winget,
    Uv,
    Pip,
}

impl MethodKind {
    pub fn label_key(self) -> &'static str {
        match self {
            Self::Script => "ag.install_method_script",
            Self::Homebrew => "ag.install_method_brew",
            Self::Npm => "ag.install_method_npm",
            Self::Winget => "ag.install_method_winget",
            Self::Uv => "ag.install_method_uv",
            Self::Pip => "ag.install_method_pip",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct InstallMethod {
    pub id: &'static str,
    pub kind: MethodKind,
    pub os: OsMask,
    pub requires: Option<&'static str>,
    pub powershell_syntax: bool,
    pub command: &'static str,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct AgentInstallSpec {
    pub agent_id: &'static str,
    pub docs_url: &'static str,
    pub methods: &'static [InstallMethod],
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PrereqInstall {
    pub tool: &'static str,
    pub display_name: &'static str,
    pub command: Option<String>,
    pub docs_url: &'static str,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ResolvedMethod {
    pub method: InstallMethod,
    pub shell_command: String,
    pub prereq_met: bool,
    pub prereq_install: Option<PrereqInstall>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct InstallEnv {
    pub os: HostOs,
    pub win_shell: WinShellKind,
    pub has_curl: bool,
    pub has_brew: bool,
    pub has_npm: bool,
    pub has_winget: bool,
    pub has_uv: bool,
    pub has_python: bool,
    pub has_powershell: bool,
}

impl InstallEnv {
    /// Detect the local OS, Windows shell flavor, and available installer toolchains.
    pub fn detect(configured_shell: &str) -> Self {
        let os = HostOs::current();
        let mut dirs = agent_cli_search_dirs();
        if os != HostOs::Windows {
            for sys_dir in ["/usr/bin", "/bin"] {
                let p = PathBuf::from(sys_dir);
                if !dirs.contains(&p) {
                    dirs.push(p);
                }
            }
        }
        let win_shell = if os == HostOs::Windows
            && detect_default_shell(configured_shell).shell == ShellKind::Cmd
        {
            WinShellKind::Cmd
        } else {
            WinShellKind::PowerShell
        };
        let has_powershell = os == HostOs::Windows
            && (has_cli_in_dirs(&dirs, "pwsh")
                || has_cli_in_dirs(&dirs, "powershell")
                || std::env::var_os("SystemRoot")
                    .map(|sr| {
                        PathBuf::from(sr)
                            .join("System32")
                            .join("WindowsPowerShell")
                            .join("v1.0")
                            .join("powershell.exe")
                            .is_file()
                    })
                    .unwrap_or(false));
        Self {
            os,
            win_shell,
            has_curl: has_cli_in_dirs(&dirs, "curl"),
            has_brew: has_cli_in_dirs(&dirs, "brew"),
            has_npm: has_cli_in_dirs(&dirs, "npm"),
            has_winget: os == HostOs::Windows && has_cli_in_dirs(&dirs, "winget"),
            has_uv: has_cli_in_dirs(&dirs, "uv"),
            has_python: has_cli_in_dirs(&dirs, "python3") || has_cli_in_dirs(&dirs, "python"),
            has_powershell,
        }
    }

    pub fn has_tool(&self, tool: &str) -> bool {
        match tool {
            "curl" => self.has_curl,
            "brew" => self.has_brew,
            "npm" => self.has_npm,
            "winget" => self.has_winget,
            "uv" => self.has_uv,
            "python" => self.has_python,
            "powershell" => self.has_powershell,
            _ => true,
        }
    }
}

pub fn format_command_for_env(method: &InstallMethod, env: &InstallEnv) -> String {
    if env.os == HostOs::Windows && method.powershell_syntax && env.win_shell == WinShellKind::Cmd {
        format!(
            "powershell -NoProfile -ExecutionPolicy Bypass -Command \"{}\"",
            method.command.replace('"', "\\\"")
        )
    } else {
        method.command.to_string()
    }
}

pub fn prereq_install_for(tool: &str, env: &InstallEnv) -> Option<PrereqInstall> {
    match tool {
        "npm" => Some(PrereqInstall {
            tool: "npm",
            display_name: "Node.js",
            command: match env.os {
                HostOs::MacOs if env.has_brew => Some("brew install node".into()),
                HostOs::Windows if env.has_winget => Some("winget install OpenJS.NodeJS.LTS".into()),
                _ => None,
            },
            docs_url: "https://nodejs.org/",
        }),
        "uv" => Some(PrereqInstall {
            tool: "uv",
            display_name: "uv",
            command: match env.os {
                HostOs::MacOs | HostOs::Linux if env.has_curl => {
                    Some("curl -LsSf https://astral.sh/uv/install.sh | sh".into())
                }
                HostOs::Windows if env.has_powershell => Some(if env.win_shell == WinShellKind::Cmd {
                    "powershell -NoProfile -ExecutionPolicy Bypass -Command \"irm https://astral.sh/uv/install.ps1 | iex\""
                        .into()
                } else {
                    "irm https://astral.sh/uv/install.ps1 | iex".into()
                }),
                _ => None,
            },
            docs_url: "https://docs.astral.sh/uv/getting-started/installation/",
        }),
        "brew" => Some(PrereqInstall {
            tool: "brew",
            display_name: "Homebrew",
            command: (env.os == HostOs::MacOs && env.has_curl)
                .then(|| crate::brew::INSTALL_CMD.to_string()),
            docs_url: "https://brew.sh/",
        }),
        "python" => Some(PrereqInstall {
            tool: "python",
            display_name: "Python",
            command: match env.os {
                HostOs::MacOs if env.has_brew => Some("brew install python".into()),
                HostOs::Windows if env.has_winget => Some("winget install Python.Python.3.12".into()),
                _ => None,
            },
            docs_url: "https://www.python.org/downloads/",
        }),
        _ => None,
    }
}

const CLAUDE_METHODS: &[InstallMethod] = &[
    InstallMethod {
        id: "script-unix",
        kind: MethodKind::Script,
        os: OsMask::UNIX,
        requires: Some("curl"),
        powershell_syntax: false,
        command: "curl -fsSL https://claude.ai/install.sh | bash",
    },
    InstallMethod {
        id: "script-win",
        kind: MethodKind::Script,
        os: OsMask::WINDOWS,
        requires: Some("powershell"),
        powershell_syntax: true,
        command: "irm https://claude.ai/install.ps1 | iex",
    },
    InstallMethod {
        id: "brew",
        kind: MethodKind::Homebrew,
        os: OsMask::UNIX,
        requires: Some("brew"),
        powershell_syntax: false,
        command: "brew install --cask claude-code",
    },
    InstallMethod {
        id: "winget",
        kind: MethodKind::Winget,
        os: OsMask::WINDOWS,
        requires: Some("winget"),
        powershell_syntax: false,
        command: "winget install Anthropic.ClaudeCode",
    },
    InstallMethod {
        id: "npm",
        kind: MethodKind::Npm,
        os: OsMask::ALL,
        requires: Some("npm"),
        powershell_syntax: false,
        command: "npm install -g @anthropic-ai/claude-code",
    },
];

const CODEX_METHODS: &[InstallMethod] = &[
    InstallMethod {
        id: "script-unix",
        kind: MethodKind::Script,
        os: OsMask::UNIX,
        requires: Some("curl"),
        powershell_syntax: false,
        command: "curl -fsSL https://chatgpt.com/codex/install.sh | sh",
    },
    InstallMethod {
        id: "brew",
        kind: MethodKind::Homebrew,
        os: OsMask::MACOS,
        requires: Some("brew"),
        powershell_syntax: false,
        command: "brew install --cask codex",
    },
    InstallMethod {
        id: "npm",
        kind: MethodKind::Npm,
        os: OsMask::ALL,
        requires: Some("npm"),
        powershell_syntax: false,
        command: "npm install -g @openai/codex",
    },
];

const OPENCODE_METHODS: &[InstallMethod] = &[
    InstallMethod {
        id: "script-unix",
        kind: MethodKind::Script,
        os: OsMask::UNIX,
        requires: Some("curl"),
        powershell_syntax: false,
        command: "curl -fsSL https://opencode.ai/install | bash",
    },
    InstallMethod {
        id: "brew",
        kind: MethodKind::Homebrew,
        os: OsMask::UNIX,
        requires: Some("brew"),
        powershell_syntax: false,
        command: "brew install anomalyco/tap/opencode",
    },
    InstallMethod {
        id: "npm",
        kind: MethodKind::Npm,
        os: OsMask::ALL,
        requires: Some("npm"),
        powershell_syntax: false,
        command: "npm install -g opencode-ai",
    },
];

const GEMINI_METHODS: &[InstallMethod] = &[
    InstallMethod {
        id: "brew",
        kind: MethodKind::Homebrew,
        os: OsMask::UNIX,
        requires: Some("brew"),
        powershell_syntax: false,
        command: "brew install gemini-cli",
    },
    InstallMethod {
        id: "npm",
        kind: MethodKind::Npm,
        os: OsMask::ALL,
        requires: Some("npm"),
        powershell_syntax: false,
        command: "npm install -g @google/gemini-cli",
    },
];

const CURSOR_METHODS: &[InstallMethod] = &[
    InstallMethod {
        id: "script-unix",
        kind: MethodKind::Script,
        os: OsMask::UNIX,
        requires: Some("curl"),
        powershell_syntax: false,
        command: "curl https://cursor.com/install -fsS | bash",
    },
    InstallMethod {
        id: "brew",
        kind: MethodKind::Homebrew,
        os: OsMask::MACOS,
        requires: Some("brew"),
        powershell_syntax: false,
        command: "brew install --cask cursor-cli",
    },
];

const GROK_METHODS: &[InstallMethod] = &[
    InstallMethod {
        id: "script-unix",
        kind: MethodKind::Script,
        os: OsMask::UNIX,
        requires: Some("curl"),
        powershell_syntax: false,
        command: "curl -fsSL https://x.ai/cli/unified/install.sh | bash",
    },
    InstallMethod {
        id: "script-win",
        kind: MethodKind::Script,
        os: OsMask::WINDOWS,
        requires: Some("powershell"),
        powershell_syntax: true,
        command: "irm https://x.ai/cli/unified/install.ps1 | iex",
    },
];

const COPILOT_METHODS: &[InstallMethod] = &[
    InstallMethod {
        id: "brew",
        kind: MethodKind::Homebrew,
        os: OsMask::UNIX,
        requires: Some("brew"),
        powershell_syntax: false,
        command: "brew install --cask copilot-cli",
    },
    InstallMethod {
        id: "winget",
        kind: MethodKind::Winget,
        os: OsMask::WINDOWS,
        requires: Some("winget"),
        powershell_syntax: false,
        command: "winget install GitHub.Copilot",
    },
    InstallMethod {
        id: "npm",
        kind: MethodKind::Npm,
        os: OsMask::ALL,
        requires: Some("npm"),
        powershell_syntax: false,
        command: "npm install -g @github/copilot",
    },
];

const AMP_METHODS: &[InstallMethod] = &[
    InstallMethod {
        id: "script-unix",
        kind: MethodKind::Script,
        os: OsMask::UNIX,
        requires: Some("curl"),
        powershell_syntax: false,
        command: "curl -fsSL https://ampcode.com/install.sh | bash",
    },
    InstallMethod {
        id: "npm",
        kind: MethodKind::Npm,
        os: OsMask::ALL,
        requires: Some("npm"),
        powershell_syntax: false,
        command: "npm install -g @sourcegraph/amp",
    },
];

const QWEN_METHODS: &[InstallMethod] = &[
    InstallMethod {
        id: "script-unix",
        kind: MethodKind::Script,
        os: OsMask::UNIX,
        requires: Some("curl"),
        powershell_syntax: false,
        command: "curl -fsSL https://qwen-code-assets.oss-cn-hangzhou.aliyuncs.com/installation/install-qwen-standalone.sh | bash",
    },
    InstallMethod {
        id: "script-win",
        kind: MethodKind::Script,
        os: OsMask::WINDOWS,
        requires: Some("powershell"),
        powershell_syntax: true,
        command: "irm https://qwen-code-assets.oss-cn-hangzhou.aliyuncs.com/installation/install-qwen-standalone.ps1 | iex",
    },
    InstallMethod {
        id: "brew",
        kind: MethodKind::Homebrew,
        os: OsMask::UNIX,
        requires: Some("brew"),
        powershell_syntax: false,
        command: "brew install qwen-code",
    },
    InstallMethod {
        id: "npm",
        kind: MethodKind::Npm,
        os: OsMask::ALL,
        requires: Some("npm"),
        powershell_syntax: false,
        command: "npm install -g @qwen-code/qwen-code@latest",
    },
];

const KIMI_METHODS: &[InstallMethod] = &[
    InstallMethod {
        id: "script-unix",
        kind: MethodKind::Script,
        os: OsMask::UNIX,
        requires: Some("curl"),
        powershell_syntax: false,
        command: "curl -fsSL https://code.kimi.com/kimi-code/install.sh | bash",
    },
    InstallMethod {
        id: "script-win",
        kind: MethodKind::Script,
        os: OsMask::WINDOWS,
        requires: Some("powershell"),
        powershell_syntax: true,
        command: "irm https://code.kimi.com/kimi-code/install.ps1 | iex",
    },
    InstallMethod {
        id: "npm",
        kind: MethodKind::Npm,
        os: OsMask::ALL,
        requires: Some("npm"),
        powershell_syntax: false,
        command: "npm install -g @moonshot-ai/kimi-code",
    },
];

const DROID_METHODS: &[InstallMethod] = &[
    InstallMethod {
        id: "script-unix",
        kind: MethodKind::Script,
        os: OsMask::UNIX,
        requires: Some("curl"),
        powershell_syntax: false,
        command: "curl -fsSL https://app.factory.ai/cli | sh",
    },
    InstallMethod {
        id: "script-win",
        kind: MethodKind::Script,
        os: OsMask::WINDOWS,
        requires: Some("powershell"),
        powershell_syntax: true,
        command: "irm https://app.factory.ai/cli/windows | iex",
    },
];

const CLINE_METHODS: &[InstallMethod] = &[InstallMethod {
    id: "npm",
    kind: MethodKind::Npm,
    os: OsMask::ALL,
    requires: Some("npm"),
    powershell_syntax: false,
    command: "npm install -g cline",
}];

const KILO_METHODS: &[InstallMethod] = &[
    InstallMethod {
        id: "script-unix",
        kind: MethodKind::Script,
        os: OsMask::UNIX,
        requires: Some("curl"),
        powershell_syntax: false,
        command: "curl -fsSL https://kilo.ai/cli/install | bash",
    },
    InstallMethod {
        id: "npm",
        kind: MethodKind::Npm,
        os: OsMask::ALL,
        requires: Some("npm"),
        powershell_syntax: false,
        command: "npm install -g @kilocode/cli",
    },
];

const PI_METHODS: &[InstallMethod] = &[
    InstallMethod {
        id: "script-unix",
        kind: MethodKind::Script,
        os: OsMask::UNIX,
        requires: Some("curl"),
        powershell_syntax: false,
        command: "curl -fsSL https://pi.dev/install.sh | sh",
    },
    InstallMethod {
        id: "script-win",
        kind: MethodKind::Script,
        os: OsMask::WINDOWS,
        requires: Some("powershell"),
        powershell_syntax: true,
        command: "irm https://pi.dev/install.ps1 | iex",
    },
    InstallMethod {
        id: "npm",
        kind: MethodKind::Npm,
        os: OsMask::ALL,
        requires: Some("npm"),
        powershell_syntax: false,
        command: "npm install -g --ignore-scripts @earendil-works/pi-coding-agent",
    },
];

const ANTIGRAVITY_METHODS: &[InstallMethod] = &[
    InstallMethod {
        id: "script-unix",
        kind: MethodKind::Script,
        os: OsMask::UNIX,
        requires: Some("curl"),
        powershell_syntax: false,
        command: "curl -fsSL https://antigravity.google/cli/install.sh | bash",
    },
    InstallMethod {
        id: "script-win",
        kind: MethodKind::Script,
        os: OsMask::WINDOWS,
        requires: Some("powershell"),
        powershell_syntax: true,
        command: "irm https://antigravity.google/cli/install.ps1 | iex",
    },
];

const AIDER_METHODS: &[InstallMethod] = &[
    InstallMethod {
        id: "script-unix",
        kind: MethodKind::Script,
        os: OsMask::UNIX,
        requires: Some("curl"),
        powershell_syntax: false,
        command: "curl -LsSf https://aider.chat/install.sh | sh",
    },
    InstallMethod {
        id: "script-win",
        kind: MethodKind::Script,
        os: OsMask::WINDOWS,
        requires: Some("powershell"),
        powershell_syntax: true,
        command: "irm https://aider.chat/install.ps1 | iex",
    },
    InstallMethod {
        id: "uv",
        kind: MethodKind::Uv,
        os: OsMask::ALL,
        requires: Some("uv"),
        powershell_syntax: false,
        command: "uv tool install aider-chat",
    },
    InstallMethod {
        id: "pip",
        kind: MethodKind::Pip,
        os: OsMask::ALL,
        requires: Some("python"),
        powershell_syntax: false,
        command: "python -m pip install aider-install && aider-install",
    },
];

const GOOSE_METHODS: &[InstallMethod] = &[
    InstallMethod {
        id: "script-unix",
        kind: MethodKind::Script,
        os: OsMask::UNIX,
        requires: Some("curl"),
        powershell_syntax: false,
        command: "curl -fsSL https://github.com/aaif-goose/goose/releases/download/stable/download_cli.sh | bash",
    },
    InstallMethod {
        id: "brew",
        kind: MethodKind::Homebrew,
        os: OsMask::UNIX,
        requires: Some("brew"),
        powershell_syntax: false,
        command: "brew install block-goose-cli",
    },
];

pub const SPECS: &[AgentInstallSpec] = &[
    AgentInstallSpec {
        agent_id: "claude",
        docs_url: "https://docs.anthropic.com/en/docs/claude-code/setup",
        methods: CLAUDE_METHODS,
    },
    AgentInstallSpec {
        agent_id: "codex",
        docs_url: "https://github.com/openai/codex",
        methods: CODEX_METHODS,
    },
    AgentInstallSpec {
        agent_id: "opencode",
        docs_url: "https://opencode.ai/docs",
        methods: OPENCODE_METHODS,
    },
    AgentInstallSpec {
        agent_id: "gemini",
        docs_url: "https://github.com/google-gemini/gemini-cli",
        methods: GEMINI_METHODS,
    },
    AgentInstallSpec {
        agent_id: "cursor",
        docs_url: "https://cursor.com/cli",
        methods: CURSOR_METHODS,
    },
    AgentInstallSpec {
        agent_id: "grok",
        docs_url: "https://docs.x.ai/",
        methods: GROK_METHODS,
    },
    AgentInstallSpec {
        agent_id: "copilot",
        docs_url: "https://docs.github.com/en/copilot/how-tos/use-copilot-agents/use-copilot-cli",
        methods: COPILOT_METHODS,
    },
    AgentInstallSpec {
        agent_id: "amp",
        docs_url: "https://ampcode.com/manual",
        methods: AMP_METHODS,
    },
    AgentInstallSpec {
        agent_id: "qwen",
        docs_url: "https://github.com/QwenLM/qwen-code",
        methods: QWEN_METHODS,
    },
    AgentInstallSpec {
        agent_id: "kimi",
        docs_url: "https://code.kimi.com/",
        methods: KIMI_METHODS,
    },
    AgentInstallSpec {
        agent_id: "droid",
        docs_url: "https://docs.factory.ai/cli/getting-started/quickstart",
        methods: DROID_METHODS,
    },
    AgentInstallSpec {
        agent_id: "cline",
        docs_url: "https://docs.cline.bot/",
        methods: CLINE_METHODS,
    },
    AgentInstallSpec {
        agent_id: "kilo",
        docs_url: "https://kilo.ai/docs",
        methods: KILO_METHODS,
    },
    AgentInstallSpec {
        agent_id: "pi",
        docs_url: "https://pi.dev/",
        methods: PI_METHODS,
    },
    AgentInstallSpec {
        agent_id: "agy",
        docs_url: "https://antigravity.google/docs",
        methods: ANTIGRAVITY_METHODS,
    },
    AgentInstallSpec {
        agent_id: "aider",
        docs_url: "https://aider.chat/docs/install.html",
        methods: AIDER_METHODS,
    },
    AgentInstallSpec {
        agent_id: "goose",
        docs_url: "https://block.github.io/goose/docs/getting-started/installation",
        methods: GOOSE_METHODS,
    },
];

pub fn spec_for(agent_id: &str) -> Option<&'static AgentInstallSpec> {
    let norm = normalize_id(agent_id);
    SPECS.iter().find(|s| s.agent_id == norm)
}

/// Filter methods for `env.os`, evaluate prerequisites, and stable-partition ready methods first.
pub fn resolve_methods(agent_id: &str, env: &InstallEnv) -> Vec<ResolvedMethod> {
    let Some(spec) = spec_for(agent_id) else {
        return Vec::new();
    };
    let mut ready = Vec::new();
    let mut missing = Vec::new();
    for &method in spec.methods {
        if !method.os.contains(env.os) {
            continue;
        }
        let prereq_met = method.requires.is_none_or(|tool| env.has_tool(tool));
        let prereq_install = if prereq_met {
            None
        } else {
            method.requires.and_then(|tool| prereq_install_for(tool, env))
        };
        let item = ResolvedMethod {
            method,
            shell_command: format_command_for_env(&method, env),
            prereq_met,
            prereq_install,
        };
        if prereq_met {
            ready.push(item);
        } else {
            missing.push(item);
        }
    }
    ready.extend(missing);
    ready
}

#[cfg(test)]
mod tests {
    use super::*;

    fn test_env(os: HostOs) -> InstallEnv {
        InstallEnv {
            os,
            win_shell: WinShellKind::PowerShell,
            has_curl: true,
            has_brew: os == HostOs::MacOs,
            has_npm: true,
            has_winget: os == HostOs::Windows,
            has_uv: false,
            has_python: false,
            has_powershell: os == HostOs::Windows,
        }
    }

    #[test]
    fn every_known_agent_cli_has_install_spec() {
        for &(id, _, _) in crate::agent::KNOWN_AGENT_CLIS {
            let spec = spec_for(id).unwrap_or_else(|| panic!("missing spec for {id}"));
            assert!(!spec.docs_url.is_empty(), "{id}");
            assert!(!spec.methods.is_empty(), "{id}");
        }
    }

    #[test]
    fn macos_prefers_native_or_available_method() {
        let env_all = test_env(HostOs::MacOs);
        let claude = resolve_methods("claude", &env_all);
        assert_eq!(claude[0].method.kind, MethodKind::Script);
        assert!(claude[0].prereq_met);

        let mut env_no_npm = test_env(HostOs::MacOs);
        env_no_npm.has_npm = false;
        let gemini = resolve_methods("gemini", &env_no_npm);
        assert_eq!(gemini[0].method.kind, MethodKind::Homebrew);
        assert!(gemini[0].prereq_met);
        assert_eq!(gemini[1].method.kind, MethodKind::Npm);
        assert!(!gemini[1].prereq_met);
    }

    #[test]
    fn windows_cmd_wraps_powershell_syntax_commands() {
        let mut env_cmd = test_env(HostOs::Windows);
        env_cmd.win_shell = WinShellKind::Cmd;
        let claude_cmd = resolve_methods("claude", &env_cmd);
        assert_eq!(claude_cmd[0].method.kind, MethodKind::Script);
        assert!(claude_cmd[0]
            .shell_command
            .starts_with("powershell -NoProfile -ExecutionPolicy Bypass -Command \""));
        assert!(claude_cmd[0]
            .shell_command
            .contains("irm https://claude.ai/install.ps1 | iex"));

        let env_ps = test_env(HostOs::Windows);
        let claude_ps = resolve_methods("claude", &env_ps);
        assert_eq!(
            claude_ps[0].shell_command,
            "irm https://claude.ai/install.ps1 | iex"
        );
    }

    #[test]
    fn missing_npm_attaches_node_prereq_installer() {
        let mut mac_env = test_env(HostOs::MacOs);
        mac_env.has_npm = false;
        let cline_mac = resolve_methods("cline", &mac_env);
        assert!(!cline_mac[0].prereq_met);
        assert_eq!(
            cline_mac[0]
                .prereq_install
                .as_ref()
                .and_then(|p| p.command.as_deref()),
            Some("brew install node")
        );

        let mut win_env = test_env(HostOs::Windows);
        win_env.has_npm = false;
        let cline_win = resolve_methods("cline", &win_env);
        assert!(!cline_win[0].prereq_met);
        assert_eq!(
            cline_win[0]
                .prereq_install
                .as_ref()
                .and_then(|p| p.command.as_deref()),
            Some("winget install OpenJS.NodeJS.LTS")
        );
    }

    #[test]
    fn cursor_on_windows_falls_back_to_docs_url() {
        let win_env = test_env(HostOs::Windows);
        assert!(resolve_methods("cursor", &win_env).is_empty());
        assert_eq!(
            spec_for("cursor").map(|s| s.docs_url),
            Some("https://cursor.com/cli")
        );
    }
}
