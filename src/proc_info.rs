//! Cross-platform foreground process & working directory inspection for local PTYs.
//!
//! Portions (marked [3p]) Copyright (c) herdr contributors. Licensed under the Apache License,
//! Version 2.0; modified by ShellAX. See THIRD_PARTY_NOTICES.md.

use std::path::PathBuf;

/// Normalize a raw command name + argv into the effective CLI tool name.
/// Unwraps script interpreters (`node`, `bun`, `deno`, `python*`) and strips login-shell `-`.
pub fn effective_command_name(comm: Option<&str>, argv: &[String]) -> Option<String> {
    let base = |s: &str| -> Option<String> {
        let b = s.rsplit(['/', '\\']).next().unwrap_or(s);
        let b = b.strip_prefix('-').unwrap_or(b).trim();
        (!b.is_empty()).then(|| b.to_string())
    };
    let strip_script_ext = |s: String| -> String {
        for ext in [".mjs", ".cjs", ".js", ".py", ".ts"] {
            if let Some(stem) = s.strip_suffix(ext) {
                if !stem.is_empty() {
                    return stem.to_string();
                }
            }
        }
        s
    };

    let argv0 = argv.first().and_then(|a| base(a));
    let head = argv0.or_else(|| comm.and_then(base))?;
    let lower = head.to_ascii_lowercase();
    if lower == "env" {
        // Skip `env` flags (`-S`, `-i`, `-u VAR`) and `KEY=VAL` assignments, then recurse.
        let mut i = 1;
        while i < argv.len() {
            let a = argv[i].as_str();
            if a == "-u" || a == "--unset" || a == "-C" || a == "--chdir" {
                i += 2;
                continue;
            }
            if a.starts_with('-') || a.contains('=') {
                i += 1;
                continue;
            }
            return effective_command_name(None, &argv[i..]);
        }
        return Some(head);
    }
    if matches!(
        lower.as_str(),
        "node"
            | "nodejs"
            | "bun"
            | "deno"
            | "python"
            | "python3"
            | "sh"
            | "bash"
            | "zsh"
            | "dash"
    ) {
        // Find the first positional script file argument (skip interpreter flags & `-c`/`-e` inline code).
        let mut skip_next = false;
        for arg in argv.iter().skip(1) {
            if skip_next {
                skip_next = false;
                continue;
            }
            if matches!(
                arg.as_str(),
                "-r" | "--require" | "--import" | "-e" | "-c" | "-o"
            ) {
                skip_next = true;
                continue;
            }
            if arg.starts_with('-') || arg.starts_with('+') {
                continue;
            }
            if let Some(script) = base(arg) {
                return Some(strip_script_ext(script));
            }
        }
    }
    Some(head)
}

/// Given a PTY foreground process group ID (e.g. from `tcgetpgrp`), return the effective foreground
/// command name. Checks all processes in the foreground group so wrapper scripts (`sh claude` ->
/// `node claude`) resolve to the inner CLI rather than `sh`.
pub fn fg_group_command(pgid: i32) -> Option<String> {
    if pgid <= 0 {
        return None;
    }
    let pgid = pgid as u32;
    #[cfg(target_os = "macos")]
    {
        return macos::fg_group_command(pgid);
    }
    #[cfg(target_os = "linux")]
    {
        return linux::fg_group_command(pgid);
    }
    #[allow(unreachable_code)]
    None
}

/// Read the foreground process group ID of a controlling terminal from its shell PID.
pub fn fg_pgid_of_shell(shell_pid: u32) -> Option<i32> {
    if shell_pid == 0 {
        return None;
    }
    #[cfg(target_os = "macos")]
    {
        return macos::foreground_process_group_id(shell_pid).map(|p| p as i32);
    }
    #[cfg(target_os = "linux")]
    {
        return linux::foreground_process_group_id(shell_pid);
    }
    #[allow(unreachable_code)]
    None
}

/// Read the effective command name of a specific PID.
pub fn process_command_name(pid: u32) -> Option<String> {
    if pid == 0 {
        return None;
    }
    #[cfg(target_os = "macos")]
    {
        return macos::process_command_name(pid);
    }
    #[cfg(target_os = "linux")]
    {
        return linux::process_command_name(pid);
    }
    #[allow(unreachable_code)]
    None
}

/// Read the current working directory of `pid`.
pub fn process_cwd(pid: u32) -> Option<PathBuf> {
    if pid == 0 {
        return None;
    }
    #[cfg(target_os = "macos")]
    {
        macos::process_cwd(pid)
    }
    #[cfg(target_os = "linux")]
    {
        std::fs::read_link(format!("/proc/{pid}/cwd")).ok()
    }
    #[cfg(not(any(target_os = "macos", target_os = "linux")))]
    {
        use sysinfo::{Pid, ProcessRefreshKind, ProcessesToUpdate, System, UpdateKind};
        let mut sys = System::new();
        let p = Pid::from_u32(pid);
        sys.refresh_processes_specifics(
            ProcessesToUpdate::Some(&[p]),
            ProcessRefreshKind::new().with_cwd(UpdateKind::Always),
        );
        sys.process(p)
            .and_then(|pr| pr.cwd())
            .filter(|d| !d.as_os_str().is_empty())
            .map(std::path::Path::to_path_buf)
    }
}

fn looks_like_version(name: &str) -> bool {
    let trimmed = name.trim();
    let body = trimmed.strip_prefix('v').unwrap_or(trimmed);
    !body.is_empty()
        && body.bytes().next().is_some_and(|b| b.is_ascii_digit())
        && body
            .bytes()
            .all(|b| b.is_ascii_digit() || matches!(b, b'.' | b'-' | b'_'))
}

/// Infer the effective CLI tool name from an executable path (e.g.
/// `~/.local/share/claude/versions/2.1.318` -> `"claude"`).
pub fn infer_command_from_exec_path(path: &str) -> Option<String> {
    let trimmed = path.trim();
    if trimmed.is_empty() {
        return None;
    }
    let parts: Vec<&str> = trimmed
        .split(['/', '\\'])
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .collect();
    let file = *parts.last()?;
    let clean_file = file
        .strip_suffix(".exe")
        .or_else(|| file.strip_suffix(".EXE"))
        .or_else(|| file.strip_suffix(".cmd"))
        .or_else(|| file.strip_suffix(".bat"))
        .unwrap_or(file);
    if !looks_like_version(clean_file) {
        return Some(clean_file.to_string());
    }
    // Match `/.../<tool>/versions/<ver>` (and `releases` / `current` layouts).
    for (idx, seg) in parts.iter().enumerate() {
        if idx > 0
            && matches!(
                seg.to_ascii_lowercase().as_str(),
                "versions" | "releases" | "current"
            )
        {
            let parent = parts[idx - 1];
            if !looks_like_version(parent)
                && !matches!(
                    parent.to_ascii_lowercase().as_str(),
                    "bin" | "lib" | "libexec" | "share" | "local" | "usr" | "opt"
                )
            {
                return Some(parent.to_string());
            }
        }
    }
    None
}

fn is_wrapper_shell(name: &str) -> bool {
    let base = strip_win_ext(name);
    matches!(
        base.to_ascii_lowercase().as_str(),
        "sh" | "bash"
            | "zsh"
            | "dash"
            | "fish"
            | "ksh"
            | "csh"
            | "tcsh"
            | "nu"
            | "pwsh"
            | "powershell"
            | "cmd"
            | "env"
    )
}

fn strip_win_ext(name: &str) -> &str {
    name.strip_suffix(".exe")
        .or_else(|| name.strip_suffix(".EXE"))
        .or_else(|| name.strip_suffix(".cmd"))
        .or_else(|| name.strip_suffix(".CMD"))
        .or_else(|| name.strip_suffix(".bat"))
        .or_else(|| name.strip_suffix(".BAT"))
        .unwrap_or(name)
}

fn is_console_helper(name: &str) -> bool {
    matches!(
        strip_win_ext(name).to_ascii_lowercase().as_str(),
        "conhost" | "openconsole" | "winpty-agent"
    )
}

fn is_language_server_name(name: &str) -> bool {
    strip_win_ext(name)
        .to_ascii_lowercase()
        .starts_with("language_server")
}

fn is_agent_infra_command(name: &str, command: &str) -> bool {
    let lower_name = strip_win_ext(name).to_ascii_lowercase();
    let lower_cmd = command.to_ascii_lowercase().replace('\\', "/");
    if matches!(lower_name.as_str(), "caffeinate") {
        return true;
    }
    lower_cmd.contains("/.gemini/config/plugins/")
        || lower_cmd.contains("/.gemini/extensions/")
        || lower_cmd.contains("/.claude/plugins/")
        || lower_cmd.contains("/.codex/plugins/")
        || lower_cmd.contains("@modelcontextprotocol/")
        || lower_cmd.contains("chrome-devtools-mcp")
        || lower_cmd.contains("mcp-server")
        || lower_cmd.contains("mcp_server")
        || lower_cmd.contains("fastmcp")
}

fn branch_is_agent_infra(
    root: &RawProcNode,
    children_map: &std::collections::HashMap<u32, Vec<&RawProcNode>>,
) -> bool {
    let mut stack = vec![root];
    let mut seen = std::collections::HashSet::new();
    while let Some(node) = stack.pop() {
        if !seen.insert(node.pid) {
            continue;
        }
        if is_agent_infra_command(&node.name, &node.command) {
            return true;
        }
        if let Some(kids) = children_map.get(&node.pid) {
            for &k in kids {
                stack.push(k);
            }
        }
    }
    false
}

fn is_known_agent_cli(name: &str, agent_hint: Option<&str>) -> bool {
    let lower = strip_win_ext(name).to_ascii_lowercase();
    if let Some(hint) = agent_hint.filter(|s| !s.is_empty()) {
        let norm = crate::agent::normalize_id(hint);
        let cmd = crate::agent::default_cli_command(&norm).to_ascii_lowercase();
        if lower == norm || lower == cmd || lower == hint.to_ascii_lowercase() {
            return true;
        }
    }
    matches!(
        lower.as_str(),
        "claude"
            | "codex"
            | "grok"
            | "amp"
            | "agy"
            | "antigravity"
            | "cline"
            | "cursor-agent"
            | "cursor"
            | "devin"
            | "droid"
            | "gemini"
            | "copilot"
            | "hermes"
            | "kilo"
            | "kimi"
            | "kiro-cli"
            | "kiro"
            | "letta"
            | "maki"
            | "muse"
            | "opencode"
            | "pi"
            | "qodercli"
            | "qwen"
    )
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ChildTaskProc {
    pub pid: u32,
    pub name: String,
    pub command: String,
    pub started_secs: Option<u64>,
    pub subtree_pids: Vec<u32>,
}

#[derive(Clone, Debug)]
struct RawProcNode {
    pid: u32,
    ppid: u32,
    name: String,
    command: String,
    started_secs: Option<u64>,
}

fn format_cmd_line(name: &str, argv: &[String]) -> String {
    let raw = if argv.is_empty() {
        name.to_string()
    } else {
        let head = argv[0]
            .rsplit(['/', '\\'])
            .next()
            .filter(|s| !s.is_empty())
            .unwrap_or(&argv[0]);
        if argv.len() == 1 {
            head.to_string()
        } else {
            format!("{head} {}", argv[1..].join(" "))
        }
    };
    let clean = raw.split_whitespace().collect::<Vec<_>>().join(" ");
    let mut out = String::new();
    for (i, ch) in clean.chars().enumerate() {
        if i >= 240 {
            out.push('…');
            break;
        }
        out.push(ch);
    }
    if out.is_empty() {
        name.to_string()
    } else {
        out
    }
}

fn collect_subtree_postorder(
    root: u32,
    children_map: &std::collections::HashMap<u32, Vec<&RawProcNode>>,
    visited: &mut std::collections::HashSet<u32>,
    out: &mut Vec<u32>,
) {
    if !visited.insert(root) {
        return;
    }
    if let Some(kids) = children_map.get(&root) {
        for k in kids {
            if !is_console_helper(&k.name) {
                collect_subtree_postorder(k.pid, children_map, visited, out);
            }
        }
    }
    out.push(root);
}

fn collect_shell_tasks_from_nodes(
    shell_pid: u32,
    agent_hint: Option<&str>,
    nodes: &[RawProcNode],
) -> Vec<ChildTaskProc> {
    use std::collections::{HashMap, HashSet};

    let mut by_pid: HashMap<u32, &RawProcNode> = HashMap::with_capacity(nodes.len());
    let mut children_map: HashMap<u32, Vec<&RawProcNode>> = HashMap::new();
    for n in nodes {
        if n.pid == 0 || n.pid == n.ppid {
            continue;
        }
        by_pid.insert(n.pid, n);
        children_map.entry(n.ppid).or_default().push(n);
    }

    let mut out = Vec::new();
    let mut seen = HashSet::new();
    seen.insert(shell_pid);

    fn push_branch(
        root: &RawProcNode,
        children_map: &HashMap<u32, Vec<&RawProcNode>>,
        out: &mut Vec<ChildTaskProc>,
        seen: &mut HashSet<u32>,
    ) {
        let mut subtree_pids = Vec::new();
        let mut sub_seen = HashSet::new();
        collect_subtree_postorder(root.pid, children_map, &mut sub_seen, &mut subtree_pids);
        seen.extend(subtree_pids.iter().copied());

        // Unwrap single-child wrapper shells (e.g. `zsh -c "npm run dev"` -> `npm run dev`).
        let mut cur = root;
        let mut unwrap_guard = 0usize;
        while is_wrapper_shell(&cur.name) && unwrap_guard < 8 {
            unwrap_guard += 1;
            let non_helper: Vec<&RawProcNode> = children_map
                .get(&cur.pid)
                .map(|kids| {
                    kids.iter()
                        .copied()
                        .filter(|k| !is_console_helper(&k.name))
                        .collect()
                })
                .unwrap_or_default();
            if non_helper.len() == 1 {
                cur = non_helper[0];
            } else {
                break;
            }
        }

        let command = if cur.command.trim().is_empty() {
            cur.name.clone()
        } else {
            cur.command.clone()
        };
        out.push(ChildTaskProc {
            pid: cur.pid,
            name: cur.name.clone(),
            command,
            started_secs: cur.started_secs,
            subtree_pids,
        });
    }

    fn walk_shell(
        parent_pid: u32,
        agent_hint: Option<&str>,
        children_map: &HashMap<u32, Vec<&RawProcNode>>,
        out: &mut Vec<ChildTaskProc>,
        seen: &mut HashSet<u32>,
        depth: usize,
    ) {
        if depth > 6 {
            return;
        }
        let Some(kids) = children_map.get(&parent_pid) else {
            return;
        };
        for &child in kids {
            if !seen.insert(child.pid) || is_console_helper(&child.name) {
                continue;
            }
            if is_known_agent_cli(&child.name, agent_hint) {
                // Primary Agent CLI running in this terminal: do not list the agent itself as a
                // task; instead collect every task branch spawned underneath it (descending into
                // an embedded `language_server` if present rather than skipping its children).
                if let Some(agent_kids) = children_map.get(&child.pid) {
                    for &ak in agent_kids {
                        if !seen.insert(ak.pid) || is_console_helper(&ak.name) {
                            continue;
                        }
                        if is_language_server_name(&ak.name) {
                            if let Some(ls_kids) = children_map.get(&ak.pid) {
                                for &lk in ls_kids {
                                    if seen.contains(&lk.pid)
                                        || is_console_helper(&lk.name)
                                        || branch_is_agent_infra(lk, children_map)
                                    {
                                        continue;
                                    }
                                    push_branch(lk, children_map, out, seen);
                                }
                            }
                            continue;
                        }
                        if branch_is_agent_infra(ak, children_map) {
                            continue;
                        }
                        push_branch(ak, children_map, out, seen);
                    }
                }
            } else if is_wrapper_shell(&child.name) {
                let grandkids: Vec<&RawProcNode> = children_map
                    .get(&child.pid)
                    .map(|v| {
                        v.iter()
                            .copied()
                            .filter(|k| !is_console_helper(&k.name))
                            .collect()
                    })
                    .unwrap_or_default();
                let wraps_agent = grandkids
                    .iter()
                    .any(|g| is_known_agent_cli(&g.name, agent_hint));
                if wraps_agent {
                    walk_shell(child.pid, agent_hint, children_map, out, seen, depth + 1);
                } else if !grandkids.is_empty()
                    || child.command.contains(" -c ")
                    || child.command.contains(" /c ")
                {
                    push_branch(child, children_map, out, seen);
                }
            } else {
                push_branch(child, children_map, out, seen);
            }
        }
    }

    walk_shell(shell_pid, agent_hint, &children_map, &mut out, &mut seen, 0);
    out.sort_by_key(|t| (t.started_secs.unwrap_or(u64::MAX), t.pid));
    out
}

/// Enumerate active child task subtrees under `shell_pid` (excluding the interactive shell and
/// the primary Agent CLI process itself).
pub fn list_shell_tasks(shell_pid: u32, agent_hint: Option<&str>) -> Vec<ChildTaskProc> {
    if shell_pid == 0 {
        return Vec::new();
    }
    #[cfg(target_os = "macos")]
    {
        let nodes = macos::descendant_nodes(shell_pid);
        return collect_shell_tasks_from_nodes(shell_pid, agent_hint, &nodes);
    }
    #[cfg(target_os = "linux")]
    {
        let nodes = linux::descendant_nodes(shell_pid);
        return collect_shell_tasks_from_nodes(shell_pid, agent_hint, &nodes);
    }
    #[cfg(not(any(target_os = "macos", target_os = "linux")))]
    {
        let nodes = generic::descendant_nodes(shell_pid);
        return collect_shell_tasks_from_nodes(shell_pid, agent_hint, &nodes);
    }
}

/// Start timestamp (Unix seconds) of the primary Agent CLI process running under `shell_pid`,
/// if any. Used to avoid mistaking tasks from a previous exited CLI run for live ones.
pub fn agent_process_started_secs(shell_pid: u32, agent_hint: Option<&str>) -> Option<u64> {
    if shell_pid == 0 {
        return None;
    }
    let nodes = {
        #[cfg(target_os = "macos")]
        {
            macos::descendant_nodes(shell_pid)
        }
        #[cfg(target_os = "linux")]
        {
            linux::descendant_nodes(shell_pid)
        }
        #[cfg(not(any(target_os = "macos", target_os = "linux")))]
        {
            generic::descendant_nodes(shell_pid)
        }
    };
    nodes
        .iter()
        .filter(|n| is_known_agent_cli(&n.name, agent_hint))
        .filter_map(|n| n.started_secs)
        .max()
}

fn strip_shell_c_prefix(s: &str) -> &str {
    let trimmed = s.trim();
    for prefix in [
        "zsh -c ",
        "bash -c ",
        "sh -c ",
        "dash -c ",
        "fish -c ",
        "cmd /c ",
        "cmd.exe /c ",
        "pwsh -Command ",
        "powershell -Command ",
    ] {
        if let Some(rest) = trimmed.strip_prefix(prefix) {
            return rest.trim();
        }
    }
    trimmed
}

fn normalize_cmd_for_match(s: &str) -> String {
    let stripped = strip_shell_c_prefix(s);
    let stripped = stripped
        .strip_prefix('"')
        .and_then(|x| x.strip_suffix('"'))
        .or_else(|| {
            stripped
                .strip_prefix('\'')
                .and_then(|x| x.strip_suffix('\''))
        })
        .unwrap_or(stripped);
    stripped
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
        .to_ascii_lowercase()
}

fn contains_ordered_tokens(haystack: &str, needle_tokens: &[&str]) -> bool {
    if needle_tokens.is_empty() {
        return false;
    }
    let hay_tokens: Vec<&str> = haystack.split_whitespace().collect();
    let mut hi = 0usize;
    for &nt in needle_tokens {
        let mut found = false;
        while hi < hay_tokens.len() {
            let ht = hay_tokens[hi];
            hi += 1;
            let ht_base = ht.rsplit(['/', '\\']).next().unwrap_or(ht);
            if ht == nt || ht_base == nt || ht_base.strip_suffix(".cjs") == Some(nt) {
                found = true;
                break;
            }
        }
        if !found {
            return false;
        }
    }
    true
}

fn command_matches_hint(hint_cmd: &str, node_cmd: &str) -> bool {
    let h = normalize_cmd_for_match(hint_cmd);
    let n = normalize_cmd_for_match(node_cmd);
    if h.is_empty() || n.is_empty() {
        return false;
    }
    let n_clean = n.trim_end_matches('…');
    if h == n || (h.len() >= 4 && n.contains(&h)) || (n_clean.len() >= 8 && h.starts_with(n_clean))
    {
        return true;
    }
    let h_tokens: Vec<&str> = h.split_whitespace().collect();
    h_tokens.len() >= 2 && contains_ordered_tokens(&n, &h_tokens)
}

fn cwd_compatible(hint_cwd: &str, proc_cwd: &std::path::Path) -> bool {
    let hc = std::fs::canonicalize(hint_cwd).unwrap_or_else(|_| PathBuf::from(hint_cwd));
    let pc = std::fs::canonicalize(proc_cwd).unwrap_or_else(|_| proc_cwd.to_path_buf());
    pc == hc || pc.starts_with(&hc) || hc.starts_with(&pc)
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DetachedTaskHint {
    pub command: String,
    pub cwd: Option<String>,
    pub started_secs: Option<u64>,
    pub pid_hint: Option<u32>,
}

/// Extract `--conversation <id>` (or `--conversation=<id>`) from a running `agy` child under `shell_pid`.
pub fn agy_conversation_arg_for_shell(shell_pid: u32) -> Option<String> {
    if shell_pid == 0 {
        return None;
    }
    let nodes = {
        #[cfg(target_os = "macos")]
        {
            macos::descendant_nodes(shell_pid)
        }
        #[cfg(target_os = "linux")]
        {
            linux::descendant_nodes(shell_pid)
        }
        #[cfg(not(any(target_os = "macos", target_os = "linux")))]
        {
            generic::descendant_nodes(shell_pid)
        }
    };
    for n in &nodes {
        if !is_known_agent_cli(&n.name, Some("agy")) {
            continue;
        }
        let mut tokens = n.command.split_whitespace();
        while let Some(tok) = tokens.next() {
            if tok == "--conversation" || tok == "-c" {
                if let Some(val) = tokens.next() {
                    let v = val.trim_matches(|c| c == '"' || c == '\'').trim();
                    if !v.is_empty() && !v.starts_with('-') {
                        return Some(v.to_string());
                    }
                }
            } else if let Some(val) = tok.strip_prefix("--conversation=") {
                let v = val.trim_matches(|c| c == '"' || c == '\'').trim();
                if !v.is_empty() {
                    return Some(v.to_string());
                }
            }
        }
    }
    None
}

fn match_detached_tasks_from_nodes(
    hints: &[DetachedTaskHint],
    nodes: &[RawProcNode],
    existing_pids: &[u32],
    check_cwd: bool,
) -> Vec<(usize, ChildTaskProc)> {
    use std::collections::{HashMap, HashSet};

    if hints.is_empty() || nodes.is_empty() {
        return Vec::new();
    }
    let mut by_pid: HashMap<u32, &RawProcNode> = HashMap::with_capacity(nodes.len());
    let mut children_map: HashMap<u32, Vec<&RawProcNode>> = HashMap::new();
    for n in nodes {
        if n.pid == 0 || n.pid == n.ppid {
            continue;
        }
        by_pid.insert(n.pid, n);
        children_map.entry(n.ppid).or_default().push(n);
    }

    let mut candidates: Vec<&RawProcNode> = Vec::new();
    let mut cand_seen: HashSet<u32> = HashSet::new();
    for n in nodes {
        if is_language_server_name(&n.name) {
            if let Some(kids) = children_map.get(&n.pid) {
                for &k in kids {
                    if !is_console_helper(&k.name)
                        && !is_language_server_name(&k.name)
                        && !branch_is_agent_infra(k, &children_map)
                        && cand_seen.insert(k.pid)
                    {
                        candidates.push(k);
                    }
                }
            }
        } else if !by_pid.contains_key(&n.ppid)
            && !is_console_helper(&n.name)
            && !is_known_agent_cli(&n.name, None)
            && !branch_is_agent_infra(n, &children_map)
            && cand_seen.insert(n.pid)
        {
            candidates.push(n);
        }
    }

    let mut used_pids: HashSet<u32> = existing_pids.iter().copied().collect();
    let mut out = Vec::new();
    for (hi, hint) in hints.iter().enumerate() {
        for &root in &candidates {
            if used_pids.contains(&root.pid) {
                continue;
            }
            let mut subtree_pids = Vec::new();
            let mut sub_seen = HashSet::new();
            collect_subtree_postorder(root.pid, &children_map, &mut sub_seen, &mut subtree_pids);
            if subtree_pids.iter().any(|p| used_pids.contains(p)) {
                continue;
            }

            if let Some(target_pid) = hint.pid_hint {
                if !subtree_pids.contains(&target_pid) {
                    continue;
                }
            }

            let mut cur = root;
            let mut guard = 0usize;
            while is_wrapper_shell(&cur.name) && guard < 8 {
                guard += 1;
                let kids: Vec<&RawProcNode> = children_map
                    .get(&cur.pid)
                    .map(|v| {
                        v.iter()
                            .copied()
                            .filter(|k| !is_console_helper(&k.name))
                            .collect()
                    })
                    .unwrap_or_default();
                if kids.len() == 1 {
                    cur = kids[0];
                } else {
                    break;
                }
            }

            if hint.pid_hint.is_none() {
                if let (Some(hs), Some(ns)) =
                    (hint.started_secs, root.started_secs.or(cur.started_secs))
                {
                    // Allow up to 30s before `GENERIC` created_at (e.g. WaitMsBeforeAsync=10s) and
                    // reject ancient exited tasks matching much newer unrelated `ppid == 1` procs.
                    if ns + 30 < hs || (root.ppid == 1 && ns > hs + 120) {
                        continue;
                    }
                }

                let cmd_hit = subtree_pids.iter().any(|p| {
                    by_pid
                        .get(p)
                        .is_some_and(|n| command_matches_hint(&hint.command, &n.command))
                });
                if !cmd_hit {
                    continue;
                }
            }

            if check_cwd {
                if let Some(hc) = hint.cwd.as_deref().filter(|s| !s.is_empty()) {
                    if let Some(pc) = process_cwd(cur.pid).or_else(|| process_cwd(root.pid)) {
                        if !cwd_compatible(hc, &pc) {
                            continue;
                        }
                    }
                }
            }

            used_pids.extend(subtree_pids.iter().copied());
            let command = if cur.command.trim().is_empty() {
                hint.command.clone()
            } else {
                cur.command.clone()
            };
            out.push((
                hi,
                ChildTaskProc {
                    pid: cur.pid,
                    name: cur.name.clone(),
                    command,
                    started_secs: cur.started_secs.or(root.started_secs),
                    subtree_pids,
                },
            ));
            break;
        }
    }
    out
}

/// Match active Agent background task hints against OS processes hosted by `language_server*` or
/// detached (`ppid == 1`) subtrees outside `shell_pid`.
pub fn match_detached_agent_tasks(
    hints: &[DetachedTaskHint],
    existing_pids: &[u32],
) -> Vec<(usize, ChildTaskProc)> {
    if hints.is_empty() {
        return Vec::new();
    }
    let min_started = hints
        .iter()
        .filter_map(|h| h.started_secs)
        .min()
        .map(|s| s.saturating_sub(30));
    let nodes = {
        #[cfg(target_os = "macos")]
        {
            macos::detached_candidate_nodes(min_started)
        }
        #[cfg(target_os = "linux")]
        {
            linux::detached_candidate_nodes(min_started)
        }
        #[cfg(not(any(target_os = "macos", target_os = "linux")))]
        {
            generic::detached_candidate_nodes(min_started)
        }
    };
    match_detached_tasks_from_nodes(hints, &nodes, existing_pids, true)
}

/// Send graceful termination (`SIGTERM` on Unix) or force kill (`SIGKILL` / `TerminateProcess`)
/// to all PIDs in a task subtree. Returns `true` if at least one signal succeeded.
pub fn terminate_task_pids(pids: &[u32], force: bool) -> bool {
    let self_pid = std::process::id();
    #[cfg(unix)]
    {
        let sig = if force { libc::SIGKILL } else { libc::SIGTERM };
        let mut any = false;
        for &pid in pids {
            if pid <= 1 || pid == self_pid {
                continue;
            }
            let rc = unsafe { libc::kill(pid as libc::pid_t, sig) };
            if rc == 0 {
                any = true;
            }
        }
        any
    }
    #[cfg(not(unix))]
    {
        use sysinfo::{Pid, ProcessRefreshKind, ProcessesToUpdate, Signal, System};
        let target_pids: Vec<Pid> = pids
            .iter()
            .copied()
            .filter(|&p| p > 0 && p != self_pid)
            .map(Pid::from_u32)
            .collect();
        if target_pids.is_empty() {
            return false;
        }
        let mut sys = System::new();
        sys.refresh_processes_specifics(
            ProcessesToUpdate::Some(&target_pids),
            ProcessRefreshKind::new(),
        );
        let mut any = false;
        for p in target_pids {
            if let Some(proc_) = sys.process(p) {
                let ok = if force {
                    proc_.kill()
                } else {
                    proc_.kill_with(Signal::Term).unwrap_or_else(|| proc_.kill())
                };
                if ok {
                    any = true;
                }
            }
        }
        any
    }
}

#[cfg(not(any(target_os = "macos", target_os = "linux")))]
mod generic {
    use super::{effective_command_name, format_cmd_line, RawProcNode};
    use std::collections::{HashMap, HashSet};
    use sysinfo::{ProcessRefreshKind, ProcessesToUpdate, System, UpdateKind};

    pub fn descendant_nodes(root_pid: u32) -> Vec<RawProcNode> {
        let mut sys = System::new();
        sys.refresh_processes_specifics(
            ProcessesToUpdate::All,
            ProcessRefreshKind::new().with_cmd(UpdateKind::Always),
        );
        let mut children: HashMap<u32, Vec<u32>> = HashMap::new();
        for (pid, proc_) in sys.processes() {
            if let Some(ppid) = proc_.parent() {
                children
                    .entry(ppid.as_u32())
                    .or_default()
                    .push(pid.as_u32());
            }
        }
        let mut queue = std::collections::VecDeque::new();
        let mut seen = HashSet::new();
        queue.push_back(root_pid);
        seen.insert(root_pid);
        let mut out = Vec::new();
        while let Some(cur) = queue.pop_front() {
            let Some(kids) = children.get(&cur) else {
                continue;
            };
            for &kid in kids {
                if !seen.insert(kid) {
                    continue;
                }
                queue.push_back(kid);
                if let Some(proc_) = sys.process(sysinfo::Pid::from_u32(kid)) {
                    let raw_name = proc_.name().to_string_lossy().into_owned();
                    let argv: Vec<String> = proc_
                        .cmd()
                        .iter()
                        .map(|s| s.to_string_lossy().into_owned())
                        .collect();
                    let name = effective_command_name(Some(&raw_name), &argv)
                        .unwrap_or_else(|| raw_name.clone());
                    let command = format_cmd_line(&name, &argv);
                    let st = proc_.start_time();
                    out.push(RawProcNode {
                        pid: kid,
                        ppid: cur,
                        name,
                        command,
                        started_secs: (st > 0).then_some(st),
                    });
                }
            }
        }
        out
    }

    pub fn detached_candidate_nodes(min_started_secs: Option<u64>) -> Vec<RawProcNode> {
        let mut sys = System::new();
        sys.refresh_processes_specifics(
            ProcessesToUpdate::All,
            ProcessRefreshKind::new().with_cmd(UpdateKind::Always),
        );
        let mut children: HashMap<u32, Vec<u32>> = HashMap::new();
        let mut roots: Vec<u32> = Vec::new();
        let mut out = Vec::new();
        let mut seen = HashSet::new();
        for (pid, proc_) in sys.processes() {
            let p = pid.as_u32();
            if let Some(ppid) = proc_.parent() {
                children.entry(ppid.as_u32()).or_default().push(p);
            }
            let raw_name = proc_.name().to_string_lossy().into_owned();
            if super::is_language_server_name(&raw_name) {
                roots.push(p);
                let argv: Vec<String> = proc_
                    .cmd()
                    .iter()
                    .map(|s| s.to_string_lossy().into_owned())
                    .collect();
                let name = effective_command_name(Some(&raw_name), &argv)
                    .unwrap_or_else(|| raw_name.clone());
                let command = format_cmd_line(&name, &argv);
                let st = proc_.start_time();
                if seen.insert(p) {
                    out.push(RawProcNode {
                        pid: p,
                        ppid: proc_.parent().map(|x| x.as_u32()).unwrap_or(0),
                        name,
                        command,
                        started_secs: (st > 0).then_some(st),
                    });
                }
            } else if proc_.parent().is_none_or(|pp| pp.as_u32() <= 1) {
                let st = proc_.start_time();
                if min_started_secs.is_some_and(|ms| st > 0 && st >= ms) {
                    roots.push(p);
                    let argv: Vec<String> = proc_
                        .cmd()
                        .iter()
                        .map(|s| s.to_string_lossy().into_owned())
                        .collect();
                    let name = effective_command_name(Some(&raw_name), &argv)
                        .unwrap_or_else(|| raw_name.clone());
                    let command = format_cmd_line(&name, &argv);
                    if seen.insert(p) {
                        out.push(RawProcNode {
                            pid: p,
                            ppid: 1,
                            name,
                            command,
                            started_secs: (st > 0).then_some(st),
                        });
                    }
                }
            }
        }
        let mut queue: std::collections::VecDeque<u32> = roots.into_iter().collect();
        while let Some(cur) = queue.pop_front() {
            let Some(kids) = children.get(&cur) else {
                continue;
            };
            for &kid in kids {
                if !seen.insert(kid) {
                    continue;
                }
                queue.push_back(kid);
                if let Some(proc_) = sys.process(sysinfo::Pid::from_u32(kid)) {
                    let raw_name = proc_.name().to_string_lossy().into_owned();
                    let argv: Vec<String> = proc_
                        .cmd()
                        .iter()
                        .map(|s| s.to_string_lossy().into_owned())
                        .collect();
                    let name = effective_command_name(Some(&raw_name), &argv)
                        .unwrap_or_else(|| raw_name.clone());
                    let command = format_cmd_line(&name, &argv);
                    let st = proc_.start_time();
                    out.push(RawProcNode {
                        pid: kid,
                        ppid: cur,
                        name,
                        command,
                        started_secs: (st > 0).then_some(st),
                    });
                }
            }
        }
        out
    }
}

#[cfg(target_os = "linux")]
mod linux {
    use super::{effective_command_name, format_cmd_line, is_wrapper_shell, RawProcNode};

    fn parse_stat_ppid_state(stat: &str) -> Option<(char, u32)> {
        let idx = stat.rfind(')')?;
        let mut fields = stat[idx + 2..].split_whitespace();
        let state = fields.next()?.chars().next()?;
        let ppid: u32 = fields.next()?.parse().ok()?;
        Some((state, ppid))
    }

    pub fn descendant_nodes(root_pid: u32) -> Vec<RawProcNode> {
        use std::collections::{HashMap, HashSet, VecDeque};

        let Ok(rd) = std::fs::read_dir("/proc") else {
            return Vec::new();
        };
        let mut children: HashMap<u32, Vec<u32>> = HashMap::new();
        for ent in rd.flatten() {
            let Ok(pid) = ent.file_name().to_string_lossy().parse::<u32>() else {
                continue;
            };
            let Ok(stat) = std::fs::read_to_string(format!("/proc/{pid}/stat")) else {
                continue;
            };
            let Some((state, ppid)) = parse_stat_ppid_state(&stat) else {
                continue;
            };
            if state == 'Z' || ppid == 0 {
                continue;
            }
            children.entry(ppid).or_default().push(pid);
        }

        let mut out = Vec::new();
        let mut queue = VecDeque::new();
        let mut seen = HashSet::new();
        queue.push_back(root_pid);
        seen.insert(root_pid);
        while let Some(cur) = queue.pop_front() {
            let Some(kids) = children.get(&cur) else {
                continue;
            };
            for &kid in kids {
                if !seen.insert(kid) {
                    continue;
                }
                queue.push_back(kid);
                let comm = std::fs::read_to_string(format!("/proc/{kid}/comm"))
                    .ok()
                    .map(|s| s.trim().to_string());
                let cmdline = std::fs::read(format!("/proc/{kid}/cmdline")).unwrap_or_default();
                let argv: Vec<String> = cmdline
                    .split(|&b| b == 0)
                    .filter(|s| !s.is_empty())
                    .map(|a| String::from_utf8_lossy(a).into_owned())
                    .collect();
                let Some(name) = effective_command_name(comm.as_deref(), &argv).or(comm) else {
                    continue;
                };
                let command = format_cmd_line(&name, &argv);
                let started_secs = std::fs::metadata(format!("/proc/{kid}"))
                    .ok()
                    .and_then(|m| m.modified().ok())
                    .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
                    .map(|d| d.as_secs());
                out.push(RawProcNode {
                    pid: kid,
                    ppid: cur,
                    name,
                    command,
                    started_secs,
                });
            }
        }
        out
    }

    fn read_linux_node(pid: u32, ppid: u32) -> Option<RawProcNode> {
        let comm = std::fs::read_to_string(format!("/proc/{pid}/comm"))
            .ok()
            .map(|s| s.trim().to_string());
        let cmdline = std::fs::read(format!("/proc/{pid}/cmdline")).unwrap_or_default();
        let argv: Vec<String> = cmdline
            .split(|&b| b == 0)
            .filter(|s| !s.is_empty())
            .map(|a| String::from_utf8_lossy(a).into_owned())
            .collect();
        let name = effective_command_name(comm.as_deref(), &argv).or(comm)?;
        let command = format_cmd_line(&name, &argv);
        let started_secs = std::fs::metadata(format!("/proc/{pid}"))
            .ok()
            .and_then(|m| m.modified().ok())
            .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
            .map(|d| d.as_secs());
        Some(RawProcNode {
            pid,
            ppid,
            name,
            command,
            started_secs,
        })
    }

    pub fn detached_candidate_nodes(min_started_secs: Option<u64>) -> Vec<RawProcNode> {
        use std::collections::{HashMap, HashSet, VecDeque};

        let Ok(rd) = std::fs::read_dir("/proc") else {
            return Vec::new();
        };
        let mut children: HashMap<u32, Vec<u32>> = HashMap::new();
        let mut roots: Vec<u32> = Vec::new();
        let mut out = Vec::new();
        let mut seen = HashSet::new();
        for ent in rd.flatten() {
            let Ok(pid) = ent.file_name().to_string_lossy().parse::<u32>() else {
                continue;
            };
            let Ok(stat) = std::fs::read_to_string(format!("/proc/{pid}/stat")) else {
                continue;
            };
            let Some((state, ppid)) = parse_stat_ppid_state(&stat) else {
                continue;
            };
            if state == 'Z' || ppid == 0 {
                continue;
            }
            children.entry(ppid).or_default().push(pid);
            let comm = std::fs::read_to_string(format!("/proc/{pid}/comm"))
                .ok()
                .unwrap_or_default();
            if super::is_language_server_name(comm.trim()) {
                if seen.insert(pid) {
                    if let Some(node) = read_linux_node(pid, ppid) {
                        out.push(node);
                        roots.push(pid);
                    }
                }
            } else if ppid == 1 {
                let st = std::fs::metadata(format!("/proc/{pid}"))
                    .ok()
                    .and_then(|m| m.modified().ok())
                    .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
                    .map(|d| d.as_secs())
                    .unwrap_or(0);
                if min_started_secs.is_some_and(|ms| st >= ms) && seen.insert(pid) {
                    if let Some(node) = read_linux_node(pid, ppid) {
                        out.push(node);
                        roots.push(pid);
                    }
                }
            }
        }
        let mut queue: VecDeque<u32> = roots.into_iter().collect();
        while let Some(cur) = queue.pop_front() {
            let Some(kids) = children.get(&cur) else {
                continue;
            };
            for &kid in kids {
                if !seen.insert(kid) {
                    continue;
                }
                queue.push_back(kid);
                if let Some(node) = read_linux_node(kid, cur) {
                    out.push(node);
                }
            }
        }
        out
    }

    pub fn process_command_name(pid: u32) -> Option<String> {
        let comm = std::fs::read_to_string(format!("/proc/{pid}/comm")).ok()?;
        let cmdline = std::fs::read(format!("/proc/{pid}/cmdline")).unwrap_or_default();
        let argv: Vec<String> = cmdline
            .split(|&b| b == 0)
            .filter(|s| !s.is_empty())
            .map(|a| String::from_utf8_lossy(a).into_owned())
            .collect();
        effective_command_name(Some(comm.trim()), &argv)
    }

    pub fn foreground_process_group_id(pid: u32) -> Option<i32> {
        let stat = std::fs::read_to_string(format!("/proc/{pid}/stat")).ok()?;
        let rest = &stat[stat.rfind(')')? + 2..];
        let tpgid: i32 = rest.split_whitespace().nth(5)?.parse().ok()?;
        (tpgid > 0).then_some(tpgid)
    }

    pub fn fg_group_command(pgid: u32) -> Option<String> {
        let leader = process_command_name(pgid);
        if let Some(ref name) = leader {
            if !is_wrapper_shell(name) {
                return leader;
            }
        }
        // Scan `/proc` for non-shell child in the same process group if leader is a wrapper shell.
        if let Ok(rd) = std::fs::read_dir("/proc") {
            for ent in rd.flatten() {
                let Ok(pid) = ent.file_name().to_string_lossy().parse::<u32>() else {
                    continue;
                };
                if pid == pgid {
                    continue;
                }
                let Ok(stat) = std::fs::read_to_string(format!("/proc/{pid}/stat")) else {
                    continue;
                };
                let Some(idx) = stat.rfind(')') else {
                    continue;
                };
                let pgrp: Option<u32> = stat[idx + 2..]
                    .split_whitespace()
                    .nth(2)
                    .and_then(|s| s.parse().ok());
                if pgrp == Some(pgid) {
                    if let Some(name) = process_command_name(pid) {
                        if !is_wrapper_shell(&name) {
                            return Some(name);
                        }
                    }
                }
            }
        }
        leader
    }
}

// [3p] macOS libproc + sysctl(KERN_PROCARGS2) inspection, adapted from herdr src/platform/macos.rs
#[cfg(target_os = "macos")]
mod macos {
    use super::{effective_command_name, format_cmd_line, is_wrapper_shell, RawProcNode};
    use std::ffi::OsStr;
    use std::os::unix::ffi::OsStrExt;
    use std::path::PathBuf;

    const PROC_ALL_PIDS: u32 = 1;
    const PROC_PGRP_ONLY: u32 = 2;

    fn all_pids() -> Vec<u32> {
        let mut capacity = 256usize;
        for _ in 0..8 {
            let mut pids = vec![0 as libc::pid_t; capacity];
            let buffer_bytes = pids.len() * std::mem::size_of::<libc::pid_t>();
            let returned_bytes = unsafe {
                libc::proc_listpids(
                    PROC_ALL_PIDS,
                    0,
                    pids.as_mut_ptr() as *mut libc::c_void,
                    buffer_bytes as libc::c_int,
                )
            };
            if returned_bytes <= 0 {
                return Vec::new();
            }
            let returned_bytes = returned_bytes as usize;
            let count = returned_bytes / std::mem::size_of::<libc::pid_t>();
            if returned_bytes < buffer_bytes {
                return pids
                    .into_iter()
                    .take(count)
                    .filter(|&pid| pid > 0)
                    .map(|pid| pid as u32)
                    .collect();
            }
            capacity = capacity.saturating_mul(2);
        }
        Vec::new()
    }

    pub fn descendant_nodes(root_pid: u32) -> Vec<RawProcNode> {
        use std::collections::{HashMap, HashSet, VecDeque};

        let mut children: HashMap<u32, Vec<(u32, libc::proc_bsdinfo)>> = HashMap::new();
        for pid in all_pids() {
            let Some(info) = process_bsdinfo(pid) else {
                continue;
            };
            if info.pbi_status == libc::SZOMB || info.pbi_ppid == 0 {
                continue;
            }
            children.entry(info.pbi_ppid).or_default().push((pid, info));
        }

        let mut out = Vec::new();
        let mut queue = VecDeque::new();
        let mut seen = HashSet::new();
        queue.push_back(root_pid);
        seen.insert(root_pid);
        while let Some(cur) = queue.pop_front() {
            let Some(kids) = children.get(&cur) else {
                continue;
            };
            for &(kid, info) in kids {
                if !seen.insert(kid) {
                    continue;
                }
                queue.push_back(kid);
                let comm = comm_from_bsdinfo(&info);
                let argv = process_argv(kid).unwrap_or_default();
                let effective = effective_command_name(comm.as_deref(), &argv);
                let name = if argv.is_empty()
                    && effective
                        .as_deref()
                        .is_none_or(|n| super::looks_like_version(n) || n.len() >= 14)
                {
                    process_path(kid)
                        .as_deref()
                        .and_then(super::infer_command_from_exec_path)
                        .or(effective)
                } else {
                    effective
                };
                let Some(name) = name else {
                    continue;
                };
                let command = format_cmd_line(&name, &argv);
                let started_secs = u64::try_from(info.pbi_start_tvsec).ok().filter(|&s| s > 0);
                out.push(RawProcNode {
                    pid: kid,
                    ppid: cur,
                    name,
                    command,
                    started_secs,
                });
            }
        }
        out
    }

    fn build_macos_node(pid: u32, ppid: u32, info: &libc::proc_bsdinfo) -> Option<RawProcNode> {
        let comm = comm_from_bsdinfo(info);
        let argv = process_argv(pid).unwrap_or_default();
        let effective = effective_command_name(comm.as_deref(), &argv);
        let name = if argv.is_empty()
            && effective
                .as_deref()
                .is_none_or(|n| super::looks_like_version(n) || n.len() >= 14)
        {
            process_path(pid)
                .as_deref()
                .and_then(super::infer_command_from_exec_path)
                .or(effective)
        } else {
            effective
        }?;
        let command = format_cmd_line(&name, &argv);
        let started_secs = u64::try_from(info.pbi_start_tvsec).ok().filter(|&s| s > 0);
        Some(RawProcNode {
            pid,
            ppid,
            name,
            command,
            started_secs,
        })
    }

    pub fn detached_candidate_nodes(min_started_secs: Option<u64>) -> Vec<RawProcNode> {
        use std::collections::{HashMap, HashSet, VecDeque};

        let self_uid = unsafe { libc::getuid() };
        let mut children: HashMap<u32, Vec<(u32, libc::proc_bsdinfo)>> = HashMap::new();
        let mut queue = VecDeque::new();
        let mut seen = HashSet::new();
        let mut out = Vec::new();

        for pid in all_pids() {
            let Some(info) = process_bsdinfo(pid) else {
                continue;
            };
            if info.pbi_status == libc::SZOMB || info.pbi_ppid == 0 {
                continue;
            }
            children.entry(info.pbi_ppid).or_default().push((pid, info));
            if info.pbi_uid != self_uid {
                continue;
            }
            let comm = comm_from_bsdinfo(&info).unwrap_or_default();
            let st = u64::try_from(info.pbi_start_tvsec).unwrap_or(0);
            let is_ls = super::is_language_server_name(&comm);
            let is_recent_detached =
                info.pbi_ppid == 1 && min_started_secs.is_some_and(|ms| st >= ms);
            if (is_ls || is_recent_detached) && seen.insert(pid) {
                if let Some(node) = build_macos_node(pid, info.pbi_ppid, &info) {
                    out.push(node);
                    queue.push_back(pid);
                }
            }
        }

        while let Some(cur) = queue.pop_front() {
            let Some(kids) = children.get(&cur) else {
                continue;
            };
            for &(kid, info) in kids {
                if !seen.insert(kid) {
                    continue;
                }
                queue.push_back(kid);
                if let Some(node) = build_macos_node(kid, cur, &info) {
                    out.push(node);
                }
            }
        }
        out
    }

    pub fn fg_group_command(pgid: u32) -> Option<String> {
        // Check the foreground process-group leader first so an agent spawning short-lived
        // child tools (`git`, `cargo`, `sleep`) stays identified as the agent itself.
        let leader = process_command_name(pgid);
        if let Some(ref name) = leader {
            if !is_wrapper_shell(name) {
                return leader;
            }
        }
        let mut pids = process_group_pids(pgid);
        let mut fallback: Option<String> = leader;
        pids.sort_unstable();
        for &pid in pids.iter().rev() {
            if pid == pgid {
                continue;
            }
            let Some(info) = process_bsdinfo(pid) else {
                continue;
            };
            if info.pbi_pgid != pgid || info.pbi_status == libc::SZOMB {
                continue;
            }
            let comm = comm_from_bsdinfo(&info);
            let argv = process_argv(pid).unwrap_or_default();
            if let Some(name) = effective_command_name(comm.as_deref(), &argv) {
                if !is_wrapper_shell(&name) {
                    return Some(name);
                }
                if fallback.is_none() {
                    fallback = Some(name);
                }
            }
        }
        fallback
    }

    pub fn process_command_name(pid: u32) -> Option<String> {
        let info = process_bsdinfo(pid)?;
        if info.pbi_status == libc::SZOMB {
            return None;
        }
        let comm = comm_from_bsdinfo(&info);
        let argv = process_argv(pid).unwrap_or_default();
        let effective = effective_command_name(comm.as_deref(), &argv);
        if argv.is_empty()
            && effective
                .as_deref()
                .is_none_or(|n| super::looks_like_version(n) || n.len() >= 14)
        {
            if let Some(hint) = process_path(pid)
                .as_deref()
                .and_then(super::infer_command_from_exec_path)
            {
                return Some(hint);
            }
        }
        effective
    }

    fn process_path(pid: u32) -> Option<String> {
        let mut buf = vec![0u8; 4096];
        let ret = unsafe {
            libc::proc_pidpath(
                pid as libc::c_int,
                buf.as_mut_ptr() as *mut libc::c_void,
                buf.len() as u32,
            )
        };
        if ret <= 0 {
            return None;
        }
        let n = (ret as usize).min(buf.len());
        String::from_utf8(buf[..n].to_vec()).ok()
    }

    /// Read `e_tpgid` (foreground process group of the controlling terminal) for `pid`. [3p]
    pub fn foreground_process_group_id(pid: u32) -> Option<u32> {
        let info = process_bsdinfo(pid)?;
        let fg = info.e_tpgid;
        if fg > 0 {
            #[allow(clippy::unnecessary_cast)]
            Some(fg as u32)
        } else {
            None
        }
    }

    fn process_group_pids(process_group_id: u32) -> Vec<u32> {
        let mut capacity = 16usize;
        for _ in 0..8 {
            let mut pids = vec![0 as libc::pid_t; capacity];
            let buffer_bytes = pids.len() * std::mem::size_of::<libc::pid_t>();
            let returned_bytes = unsafe {
                libc::proc_listpids(
                    PROC_PGRP_ONLY,
                    process_group_id,
                    pids.as_mut_ptr() as *mut libc::c_void,
                    buffer_bytes as libc::c_int,
                )
            };
            if returned_bytes <= 0 {
                return Vec::new();
            }
            let returned_bytes = returned_bytes as usize;
            let count = returned_bytes / std::mem::size_of::<libc::pid_t>();
            if returned_bytes < buffer_bytes {
                return pids
                    .into_iter()
                    .take(count)
                    .filter(|&pid| pid > 0)
                    .map(|pid| pid as u32)
                    .collect();
            }
            capacity = capacity.saturating_mul(2);
        }
        Vec::new()
    }

    fn process_bsdinfo(pid: u32) -> Option<libc::proc_bsdinfo> {
        let mut info: libc::proc_bsdinfo = unsafe { std::mem::zeroed() };
        let size = std::mem::size_of::<libc::proc_bsdinfo>() as libc::c_int;
        let ret = unsafe {
            libc::proc_pidinfo(
                pid as libc::c_int,
                libc::PROC_PIDTBSDINFO,
                0,
                &mut info as *mut _ as *mut libc::c_void,
                size,
            )
        };
        (ret == size).then_some(info)
    }

    fn comm_from_bsdinfo(info: &libc::proc_bsdinfo) -> Option<String> {
        let end = info
            .pbi_comm
            .iter()
            .position(|&b| b == 0)
            .unwrap_or(info.pbi_comm.len());
        if end == 0 {
            return None;
        }
        let bytes: Vec<u8> = info.pbi_comm[..end].iter().map(|&b| b as u8).collect();
        String::from_utf8(bytes).ok()
    }

    fn kern_procargs2(pid: u32) -> Option<Vec<u8>> {
        unsafe {
            let mut mib = [libc::CTL_KERN, libc::KERN_PROCARGS2, pid as libc::c_int];
            let mut size: libc::size_t = 0;
            let ret = libc::sysctl(
                mib.as_mut_ptr(),
                3,
                std::ptr::null_mut(),
                &mut size,
                std::ptr::null_mut(),
                0,
            );
            if ret != 0 || size == 0 {
                return None;
            }
            let mut buf = vec![0u8; size];
            let ret = libc::sysctl(
                mib.as_mut_ptr(),
                3,
                buf.as_mut_ptr() as *mut libc::c_void,
                &mut size,
                std::ptr::null_mut(),
                0,
            );
            if ret != 0 {
                return None;
            }
            buf.truncate(size);
            Some(buf)
        }
    }

    fn process_argv(pid: u32) -> Option<Vec<String>> {
        let buf = kern_procargs2(pid)?;
        if buf.len() < 4 {
            return None;
        }
        let argc = i32::from_ne_bytes([buf[0], buf[1], buf[2], buf[3]]);
        if argc < 1 {
            return None;
        }
        let rest = &buf[4..];
        let exec_end = rest.iter().position(|&b| b == 0)?;
        let mut current = exec_end;
        while current < rest.len() && rest[current] == 0 {
            current += 1;
        }
        if current >= rest.len() {
            return None;
        }
        let mut argv = Vec::with_capacity(argc as usize);
        for _ in 0..argc {
            if current >= rest.len() {
                break;
            }
            let end = rest[current..]
                .iter()
                .position(|&b| b == 0)
                .map(|off| current + off)
                .unwrap_or(rest.len());
            if end == current {
                break;
            }
            argv.push(String::from_utf8_lossy(&rest[current..end]).into_owned());
            current = end + 1;
        }
        (!argv.is_empty()).then_some(argv)
    }

    /// Read current working directory via `proc_pidinfo(PROC_PIDVNODEPATHINFO)`. [3p]
    pub fn process_cwd(pid: u32) -> Option<PathBuf> {
        let mut pathinfo: libc::proc_vnodepathinfo = unsafe { std::mem::zeroed() };
        let size = std::mem::size_of::<libc::proc_vnodepathinfo>() as libc::c_int;
        let ret = unsafe {
            libc::proc_pidinfo(
                pid as libc::c_int,
                libc::PROC_PIDVNODEPATHINFO,
                0,
                &mut pathinfo as *mut _ as *mut libc::c_void,
                size,
            )
        };
        if ret != size {
            return None;
        }
        let vip_path = unsafe {
            std::slice::from_raw_parts(
                pathinfo.pvi_cdir.vip_path.as_ptr() as *const u8,
                libc::MAXPATHLEN as usize,
            )
        };
        let nul = vip_path.iter().position(|&b| b == 0)?;
        if nul == 0 {
            return None;
        }
        Some(PathBuf::from(OsStr::from_bytes(&vip_path[..nul])))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn unwraps_interpreters_and_login_shells() {
        assert_eq!(
            effective_command_name(Some("zsh"), &["-zsh".into()]),
            Some("zsh".into())
        );
        assert_eq!(
            effective_command_name(
                Some("node"),
                &["/opt/homebrew/bin/node".into(), "/opt/homebrew/bin/claude".into()]
            ),
            Some("claude".into())
        );
        assert_eq!(
            effective_command_name(
                Some("node"),
                &[
                    "node".into(),
                    "--no-warnings".into(),
                    "/usr/local/lib/node_modules/@openai/codex/bin/codex.js".into()
                ]
            ),
            Some("codex".into())
        );
    }

    #[test]
    fn self_cwd_matches_env_current_dir() {
        let expected = std::env::current_dir()
            .ok()
            .and_then(|p| std::fs::canonicalize(p).ok());
        let actual = process_cwd(std::process::id()).and_then(|p| std::fs::canonicalize(p).ok());
        assert_eq!(actual, expected);
    }

    #[cfg(unix)]
    #[test]
    fn child_sleep_command_detected() {
        let mut child = std::process::Command::new("sleep")
            .arg("2")
            .spawn()
            .expect("spawn sleep");
        let name = process_command_name(child.id());
        let _ = child.kill();
        let _ = child.wait();
        assert_eq!(name.as_deref(), Some("sleep"));
    }

    #[test]
    fn infers_versioned_claude_binary_from_exec_path() {
        assert_eq!(
            infer_command_from_exec_path("/Users/afeng/.local/share/claude/versions/2.1.318"),
            Some("claude".into())
        );
        assert_eq!(
            infer_command_from_exec_path("/Users/afeng/.local/bin/agy"),
            Some("agy".into())
        );
        assert_eq!(
            infer_command_from_exec_path(r"C:\Users\u\AppData\Local\claude\versions\2.1.318.exe"),
            Some("claude".into())
        );
    }

    #[test]
    fn collects_tasks_under_agent_and_unwraps_wrapper_shells() {
        let nodes = vec![
            RawProcNode {
                pid: 200,
                ppid: 100,
                name: "agy".into(),
                command: "agy".into(),
                started_secs: Some(10),
            },
            RawProcNode {
                pid: 201,
                ppid: 200,
                name: "zsh".into(),
                command: "zsh -c npm run dev".into(),
                started_secs: Some(20),
            },
            RawProcNode {
                pid: 202,
                ppid: 201,
                name: "npm".into(),
                command: "npm run dev".into(),
                started_secs: Some(21),
            },
            RawProcNode {
                pid: 203,
                ppid: 202,
                name: "vite".into(),
                command: "node vite --port 5173".into(),
                started_secs: Some(22),
            },
            RawProcNode {
                pid: 204,
                ppid: 200,
                name: "sleep".into(),
                command: "sleep 60".into(),
                started_secs: Some(30),
            },
        ];
        let tasks = collect_shell_tasks_from_nodes(100, Some("agy"), &nodes);
        assert_eq!(tasks.len(), 2);
        assert_eq!(tasks[0].name, "npm");
        assert_eq!(tasks[0].pid, 202);
        assert_eq!(tasks[0].command, "npm run dev");
        assert_eq!(tasks[0].subtree_pids, vec![203, 202, 201]);
        assert_eq!(tasks[1].name, "sleep");
        assert_eq!(tasks[1].pid, 204);
        assert_eq!(tasks[1].subtree_pids, vec![204]);
    }

    #[test]
    fn filters_agent_startup_mcp_and_plugin_servers() {
        let nodes = vec![
            RawProcNode {
                pid: 200,
                ppid: 100,
                name: "agy".into(),
                command: "agy".into(),
                started_secs: Some(10),
            },
            RawProcNode {
                pid: 201,
                ppid: 200,
                name: "npm".into(),
                command: "npm exec chrome-devtools-mcp@latest".into(),
                started_secs: Some(11),
            },
            RawProcNode {
                pid: 202,
                ppid: 200,
                name: "server".into(),
                command: "node /Users/afeng/.gemini/config/plugins/project-explorer/dist/server.js".into(),
                started_secs: Some(11),
            },
            RawProcNode {
                pid: 203,
                ppid: 200,
                name: "language_server_macos_arm".into(),
                command: "language_server_macos_arm".into(),
                started_secs: Some(11),
            },
            RawProcNode {
                pid: 204,
                ppid: 200,
                name: "sleep".into(),
                command: "sleep 60".into(),
                started_secs: Some(30),
            },
        ];
        let tasks = collect_shell_tasks_from_nodes(100, Some("agy"), &nodes);
        assert_eq!(tasks.len(), 1);
        assert_eq!(tasks[0].name, "sleep");
        assert_eq!(tasks[0].pid, 204);
    }

    #[test]
    fn descends_through_embedded_language_server_and_matches_detached_tasks() {
        let embedded_nodes = vec![
            RawProcNode {
                pid: 200,
                ppid: 100,
                name: "agy".into(),
                command: "agy".into(),
                started_secs: Some(10),
            },
            RawProcNode {
                pid: 201,
                ppid: 200,
                name: "language_server_macos_arm".into(),
                command: "language_server_macos_arm".into(),
                started_secs: Some(11),
            },
            RawProcNode {
                pid: 202,
                ppid: 201,
                name: "zsh".into(),
                command: "zsh -c pnpm dev".into(),
                started_secs: Some(20),
            },
            RawProcNode {
                pid: 203,
                ppid: 202,
                name: "pnpm".into(),
                command: "pnpm dev".into(),
                started_secs: Some(21),
            },
        ];
        let tasks = collect_shell_tasks_from_nodes(100, Some("agy"), &embedded_nodes);
        assert_eq!(tasks.len(), 1);
        assert_eq!(tasks[0].name, "pnpm");
        assert_eq!(tasks[0].pid, 203);

        let detached_nodes = vec![
            RawProcNode {
                pid: 500,
                ppid: 1,
                name: "language_server_macos_arm".into(),
                command: "language_server_macos_arm".into(),
                started_secs: Some(5),
            },
            RawProcNode {
                pid: 501,
                ppid: 500,
                name: "zsh".into(),
                command: "zsh -c pnpm dev".into(),
                started_secs: Some(100),
            },
            RawProcNode {
                pid: 502,
                ppid: 501,
                name: "pnpm".into(),
                command: "pnpm dev".into(),
                started_secs: Some(101),
            },
            RawProcNode {
                pid: 503,
                ppid: 502,
                name: "vite".into(),
                command: "node vite --port 9607".into(),
                started_secs: Some(102),
            },
        ];
        let hints = vec![DetachedTaskHint {
            command: "pnpm dev".to_string(),
            cwd: None,
            started_secs: Some(100),
            pid_hint: None,
        }];
        let matched = match_detached_tasks_from_nodes(&hints, &detached_nodes, &[], false);
        assert_eq!(matched.len(), 1);
        assert_eq!(matched[0].0, 0);
        assert_eq!(matched[0].1.pid, 502);
        assert_eq!(matched[0].1.subtree_pids, vec![503, 502, 501]);

        let pid_hints = vec![
            DetachedTaskHint {
                command: "pnpm dev".to_string(),
                cwd: None,
                started_secs: Some(115),
                pid_hint: Some(999),
            },
            DetachedTaskHint {
                command: "pnpm dev".to_string(),
                cwd: None,
                started_secs: Some(115),
                pid_hint: Some(502),
            },
        ];
        let pid_matched =
            match_detached_tasks_from_nodes(&pid_hints, &detached_nodes, &[], false);
        assert_eq!(pid_matched.len(), 1);
        assert_eq!(pid_matched[0].0, 1);
        assert_eq!(pid_matched[0].1.pid, 502);
    }

    #[test]
    fn collects_direct_shell_tasks_when_no_agent_is_running() {
        let nodes = vec![
            RawProcNode {
                pid: 300,
                ppid: 100,
                name: "zsh".into(),
                command: "-zsh".into(),
                started_secs: Some(10),
            },
            RawProcNode {
                pid: 301,
                ppid: 100,
                name: "cargo".into(),
                command: "cargo test".into(),
                started_secs: Some(15),
            },
        ];
        let tasks = collect_shell_tasks_from_nodes(100, None, &nodes);
        assert_eq!(tasks.len(), 1);
        assert_eq!(tasks[0].name, "cargo");
        assert_eq!(tasks[0].pid, 301);
    }

    #[cfg(unix)]
    #[test]
    fn lists_and_terminates_live_child_task() {
        let mut child = std::process::Command::new("sleep")
            .arg("30")
            .spawn()
            .expect("spawn sleep");
        let self_pid = std::process::id();
        let tasks = list_shell_tasks(self_pid, None);
        let found = tasks.iter().find(|t| t.pid == child.id());
        assert!(found.is_some(), "expected spawned sleep in {tasks:?}");
        let pids = found.unwrap().subtree_pids.clone();
        assert!(terminate_task_pids(&pids, false));
        let _ = child.wait();
    }
}
