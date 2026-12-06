//! Saved commands (snippets). Stored beside config, not inside config.toml.
use serde::{Deserialize, Serialize};

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Snippet {
    pub id: String,
    pub name: String,
    #[serde(default)]
    pub group: String,
    #[serde(default)]
    pub note: String,
    #[serde(default)]
    pub body: String,
    /// Legacy field: older files grouped snippets by module (terminal | sftp | database | redis |
    /// docker). The list is now shared by every module, so the value is read but ignored and
    /// never written back.
    #[serde(default, skip_serializing)]
    pub module: String,
}

/// Example snippets offered when the whole list is empty: terminal, SQL, Redis and Docker
/// examples together, told apart by their group. (name, group, body)
pub fn starters() -> Vec<(&'static str, &'static str, &'static str)> {
    ["terminal", "database", "redis", "docker"]
        .into_iter()
        .flat_map(|m| starters_for(m).iter().copied())
        .collect()
}

fn starters_for(module: &str) -> &'static [(&'static str, &'static str, &'static str)] {
    match module {
        "terminal" => &[("disk", "ops", "df -h"), ("listening ports", "ops", "ss -tlnp"), ("tail log", "ops", "tail -n 200 -f {{file}}"), ("top memory", "ops", "ps aux --sort=-%mem | head -n 15")],
        "database" => &[("row count", "sql", "SELECT COUNT(*) FROM {{table}};"), ("latest rows", "sql", "SELECT * FROM {{table}} ORDER BY {{column}} DESC LIMIT 50;"), ("duplicates", "sql", "SELECT {{column}}, COUNT(*) FROM {{table}} GROUP BY {{column}} HAVING COUNT(*) > 1;")],
        "redis" => &[("memory", "info", "INFO memory"), ("key type / ttl", "keys", "TYPE {{key}}"), ("scan prefix", "keys", "SCAN 0 MATCH {{prefix}}* COUNT 100"), ("slow log", "info", "SLOWLOG GET 20")],
        "docker" => &[("containers", "docker", "docker ps -a"), ("logs", "docker", "docker logs --tail 200 -f {{container}}"), ("disk usage", "docker", "docker system df"), ("prune images", "docker", "docker image prune -f")],
        _ => &[],
    }
}

#[derive(Default, Serialize, Deserialize)]
struct Store {
    #[serde(default)]
    snippets: Vec<Snippet>,
}

pub fn path() -> std::path::PathBuf {
    crate::platform::config_dir().join("snippets.toml")
}

pub fn new_id() -> String {
    let n = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    format!("{n:x}")
}

pub fn load() -> Vec<Snippet> {
    load_from(&path())
}

pub fn load_from(path: &std::path::Path) -> Vec<Snippet> {
    let Ok(body) = std::fs::read_to_string(path) else {
        return vec![];
    };
    match toml::from_str::<Store>(&body) {
        Ok(s) => s.snippets,
        Err(e) => {
            eprintln!("snippets: {e}");
            vec![]
        }
    }
}

pub fn save(items: &[Snippet]) -> Result<(), String> {
    save_to(&path(), items)
}

pub fn save_to(path: &std::path::Path, items: &[Snippet]) -> Result<(), String> {
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir).map_err(|e| e.to_string())?;
    }
    let body = toml::to_string_pretty(&Store {
        snippets: items.to_vec(),
    })
    .map_err(|e| e.to_string())?;
    std::fs::write(path, body).map_err(|e| e.to_string())
}

pub fn upsert(item: Snippet) -> Result<(), String> {
    let mut all = load();
    if let Some(slot) = all.iter_mut().find(|s| s.id == item.id) {
        *slot = item;
    } else {
        all.push(item);
    }
    save(&all)
}

pub fn delete(id: &str) -> Result<(), String> {
    let mut all = load();
    all.retain(|s| s.id != id);
    save(&all)
}

pub fn duplicate(id: &str) -> Result<Option<Snippet>, String> {
    let mut all = load();
    let Some(src) = all.iter().find(|s| s.id == id).cloned() else {
        return Ok(None);
    };
    let copy = Snippet {
        id: new_id(),
        name: format!("{} (2)", src.name),
        ..src
    };
    all.push(copy.clone());
    save(&all)?;
    Ok(Some(copy))
}

/// Parsed `{{name}}` or `{{name:default}}` variable placeholder.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PlaceholderSpec {
    pub name: String,
    pub default: Option<String>,
}

/// Split inner placeholder text (`"port:8080"` -> `("port", Some("8080"))`).
fn split_placeholder(inner: &str) -> Option<(String, Option<String>)> {
    let trimmed = inner.trim();
    if trimmed.is_empty() {
        return None;
    }
    if let Some((n, d)) = trimmed.split_once(':') {
        let name = n.trim();
        if name.is_empty() {
            return None;
        }
        let def = d.trim();
        Some((
            name.to_string(),
            (!def.is_empty()).then(|| def.to_string()),
        ))
    } else {
        Some((trimmed.to_string(), None))
    }
}

/// `{{name}}` or `{{name:default}}` placeholders, first-seen order, unique by name.
pub fn placeholders(body: &str) -> Vec<PlaceholderSpec> {
    static RE: std::sync::LazyLock<regex::Regex> =
        std::sync::LazyLock::new(|| regex::Regex::new(r"\{\{\s*([^{}\n]+?)\s*\}\}").unwrap());
    let mut out: Vec<PlaceholderSpec> = vec![];
    for c in RE.captures_iter(body) {
        let Some((name, default)) = split_placeholder(&c[1]) else {
            continue;
        };
        if let Some(existing) = out.iter_mut().find(|p| p.name == name) {
            if existing.default.is_none() && default.is_some() {
                existing.default = default;
            }
        } else {
            out.push(PlaceholderSpec { name, default });
        }
    }
    out
}

/// `{{name}}` placeholder names, first-seen order, trimmed, unique.
pub fn placeholder_names(body: &str) -> Vec<String> {
    placeholders(body).into_iter().map(|p| p.name).collect()
}

/// Replace every placeholder (`{{name}}` or `{{name:default}}`).
/// If a value is empty/missing and the placeholder defines a default, the default is used.
/// Remaining empty/missing required names are returned as the error list.
pub fn fill(body: &str, values: &[(String, String)]) -> Result<String, Vec<String>> {
    let specs = placeholders(body);
    let mut resolved: Vec<(String, String)> = Vec::with_capacity(specs.len());
    let mut missing = Vec::new();
    for spec in specs {
        let val = values
            .iter()
            .find(|(k, _)| k == &spec.name)
            .map(|(_, v)| v.as_str())
            .filter(|v| !v.trim().is_empty())
            .map(str::to_string)
            .or(spec.default);
        match val {
            Some(v) => resolved.push((spec.name, v)),
            None => missing.push(spec.name),
        }
    }
    if !missing.is_empty() {
        return Err(missing);
    }
    static RE: std::sync::LazyLock<regex::Regex> =
        std::sync::LazyLock::new(|| regex::Regex::new(r"\{\{\s*([^{}\n]+?)\s*\}\}").unwrap());
    Ok(RE
        .replace_all(body, |c: &regex::Captures| {
            let Some((name, _)) = split_placeholder(&c[1]) else {
                return c[0].to_string();
            };
            resolved
                .iter()
                .find(|(k, _)| k == &name)
                .map(|(_, v)| v.clone())
                .unwrap_or_default()
        })
        .into_owned())
}

/// Token kinds for syntax-highlighted command preview.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CmdTokenKind {
    Plain,
    Keyword,
    Flag,
    Variable,
    FilledVar,
    StringLit,
    Operator,
    Comment,
}

/// Lightweight command tokenizer returning `(kind, byte_range)` spans over `body` for `StyledText`.
pub fn tokenize_command(body: &str) -> Vec<(CmdTokenKind, std::ops::Range<usize>)> {
    let mut out = Vec::new();
    let bytes = body.as_bytes();
    let len = bytes.len();
    let mut i = 0usize;
    let mut at_cmd_start = true;

    while i < len {
        // Newline resets command start
        if bytes[i] == b'\n' {
            i += 1;
            at_cmd_start = true;
            continue;
        }
        if bytes[i].is_ascii_whitespace() {
            i += 1;
            continue;
        }
        // Full-line or inline `#` comment
        if bytes[i] == b'#' && (i == 0 || bytes[i - 1].is_ascii_whitespace()) {
            let start = i;
            while i < len && bytes[i] != b'\n' {
                i += 1;
            }
            out.push((CmdTokenKind::Comment, start..i));
            continue;
        }
        // `{{var}}` placeholder
        if bytes[i] == b'{' && i + 1 < len && bytes[i + 1] == b'{' {
            if let Some(rel_end) = body[i + 2..].find("}}") {
                let end = i + 2 + rel_end + 2;
                if !body[i..end].contains('\n') {
                    out.push((CmdTokenKind::Variable, i..end));
                    i = end;
                    at_cmd_start = false;
                    continue;
                }
            }
        }
        // Quoted string literals (keep internal `{{var}}` highlighted separately!)
        if bytes[i] == b'"' || bytes[i] == b'\'' {
            let quote = bytes[i];
            let mut seg_start = i;
            i += 1;
            while i < len && bytes[i] != b'\n' {
                if bytes[i] == b'\\' && quote == b'"' && i + 1 < len {
                    i += 2;
                    continue;
                }
                if bytes[i] == b'{' && i + 1 < len && bytes[i + 1] == b'{' {
                    if let Some(rel_end) = body[i + 2..].find("}}") {
                        let end = i + 2 + rel_end + 2;
                        if !body[i..end].contains('\n') {
                            if seg_start < i {
                                out.push((CmdTokenKind::StringLit, seg_start..i));
                            }
                            out.push((CmdTokenKind::Variable, i..end));
                            i = end;
                            seg_start = i;
                            continue;
                        }
                    }
                }
                if bytes[i] == quote {
                    i += 1;
                    break;
                }
                i += 1;
            }
            if seg_start < i {
                out.push((CmdTokenKind::StringLit, seg_start..i));
            }
            at_cmd_start = false;
            continue;
        }
        // Operators: `&&`, `||`, `|`, `;`, `>>`, `>`, `<<`, `<`, `\` line continuation
        if matches!(bytes[i], b'|' | b'&' | b';' | b'>' | b'<') {
            let start = i;
            let b = bytes[i];
            i += 1;
            if i < len && bytes[i] == b && matches!(b, b'|' | b'&' | b'>' | b'<') {
                i += 1;
            }
            out.push((CmdTokenKind::Operator, start..i));
            if matches!(b, b'|' | b'&' | b';') {
                at_cmd_start = true;
            }
            continue;
        }
        if bytes[i] == b'\\' && (i + 1 == len || bytes[i + 1] == b'\n' || bytes[i + 1] == b'\r') {
            out.push((CmdTokenKind::Operator, i..i + 1));
            i += 1;
            continue;
        }

        // Word token (stop before whitespace, operators, quotes, or `{{`)
        let start = i;
        while i < len {
            let b = bytes[i];
            if b.is_ascii_whitespace() || matches!(b, b'|' | b'&' | b';' | b'>' | b'<' | b'"' | b'\'') {
                break;
            }
            if b == b'{' && i + 1 < len && bytes[i + 1] == b'{' && body[i + 2..].contains("}}") {
                break;
            }
            i += 1;
        }
        if start == i {
            // Unmatched single char (e.g. lone `{`), advance safely by one UTF-8 char
            let step = body[i..].chars().next().map_or(1, char::len_utf8);
            i += step;
            at_cmd_start = false;
            continue;
        }
        let tok = &body[start..i];
        let kind = if tok.starts_with('-') && tok.len() > 1 {
            CmdTokenKind::Flag
        } else if is_sql_keyword(tok) || at_cmd_start {
            CmdTokenKind::Keyword
        } else {
            CmdTokenKind::Plain
        };
        if kind != CmdTokenKind::Plain {
            out.push((kind, start..i));
        }
        // After `sudo` keep next word as Keyword
        at_cmd_start = tok == "sudo";
    }
    out
}

fn is_sql_keyword(tok: &str) -> bool {
    matches!(
        tok.to_ascii_uppercase().as_str(),
        "SELECT"
            | "FROM"
            | "WHERE"
            | "JOIN"
            | "LEFT"
            | "RIGHT"
            | "INNER"
            | "ON"
            | "GROUP"
            | "ORDER"
            | "BY"
            | "HAVING"
            | "LIMIT"
            | "OFFSET"
            | "INSERT"
            | "INTO"
            | "VALUES"
            | "UPDATE"
            | "SET"
            | "DELETE"
            | "CREATE"
            | "DROP"
            | "ALTER"
            | "TABLE"
            | "AS"
            | "AND"
            | "OR"
            | "NOT"
            | "IN"
            | "DESC"
            | "ASC"
            | "COUNT"
            | "DISTINCT"
            | "WITH"
    )
}

/// Build a live preview string + highlight ranges for the variable-fill form:
/// filled placeholders render with their substituted value (`FilledVar`), unfilled ones stay
/// `{{name}}` (`Variable`), and surrounding command tokens keep syntax colors.
pub fn preview_with_values(
    body: &str,
    values: &[(String, String)],
) -> (String, Vec<(CmdTokenKind, std::ops::Range<usize>)>) {
    static RE: std::sync::LazyLock<regex::Regex> =
        std::sync::LazyLock::new(|| regex::Regex::new(r"\{\{\s*([^{}\n]+?)\s*\}\}").unwrap());
    let mut rendered = String::with_capacity(body.len() + 32);
    let mut var_spans: Vec<(CmdTokenKind, std::ops::Range<usize>)> = Vec::new();
    let mut last = 0usize;

    for m in RE.captures_iter(body) {
        let whole = m.get(0).unwrap();
        rendered.push_str(&body[last..whole.start()]);
        let span_start = rendered.len();
        let mut kind = CmdTokenKind::Variable;
        if let Some((name, default)) = split_placeholder(&m[1]) {
            let chosen = values
                .iter()
                .find(|(k, _)| k == &name)
                .map(|(_, v)| v.as_str())
                .filter(|v| !v.trim().is_empty())
                .map(str::to_string)
                .or(default);
            if let Some(v) = chosen {
                rendered.push_str(&v);
                kind = CmdTokenKind::FilledVar;
            } else {
                rendered.push_str(whole.as_str());
            }
        } else {
            rendered.push_str(whole.as_str());
        }
        let span_end = rendered.len();
        if span_start < span_end {
            var_spans.push((kind, span_start..span_end));
        }
        last = whole.end();
    }
    rendered.push_str(&body[last..]);

    // Merge base syntax tokens with variable spans (variable spans take precedence).
    let base = tokenize_command(&rendered);
    let mut merged = Vec::with_capacity(base.len() + var_spans.len());
    for (k, r) in base {
        let overlaps = var_spans
            .iter()
            .any(|(_, vr)| r.start < vr.end && vr.start < r.end);
        if !overlaps {
            merged.push((k, r));
        }
    }
    merged.extend(var_spans);
    merged.sort_by_key(|(_, r)| r.start);
    (rendered, merged)
}

fn looks_like_sql(s: &str) -> bool {
    let first = s
        .split_whitespace()
        .next()
        .unwrap_or("")
        .to_ascii_uppercase();
    matches!(
        first.as_str(),
        "SELECT" | "INSERT" | "UPDATE" | "DELETE" | "WITH" | "CREATE" | "ALTER" | "DROP" | "EXPLAIN"
    )
}

/// Format a snippet command for readability (SQL via `sqlformat` with `{{var}}` protection;
/// long shell pipelines / `&&` / `||` chains / multi-flag CLI commands broken onto indented lines).
pub fn format_command(body: &str) -> String {
    let normalized = body.replace("\r\n", "\n").replace('\r', "\n");
    let trimmed_all = normalized.trim();
    if trimmed_all.is_empty() {
        return String::new();
    }

    // 1. SQL formatting (protect `{{...}}` placeholders with safe tokens so sqlformat never splits them)
    if looks_like_sql(trimmed_all) {
        static RE: std::sync::LazyLock<regex::Regex> =
            std::sync::LazyLock::new(|| regex::Regex::new(r"\{\{\s*([^{}\n]+?)\s*\}\}").unwrap());
        let mut saved: Vec<(String, String)> = Vec::new();
        let masked = RE
            .replace_all(trimmed_all, |c: &regex::Captures| {
                let tok = format!("__SHELLAX_VAR_{}__", saved.len());
                saved.push((tok.clone(), c[0].to_string()));
                tok
            })
            .into_owned();
        let opts = sqlformat::FormatOptions {
            indent: sqlformat::Indent::Spaces(2),
            uppercase: Some(true),
            lines_between_queries: 1,
            ..Default::default()
        };
        let mut formatted = sqlformat::format(&masked, &sqlformat::QueryParams::None, &opts);
        for (tok, orig) in saved {
            formatted = formatted.replace(&tok, &orig);
        }
        return formatted.trim().to_string();
    }

    // 2. Shell / CLI formatting:
    // Collapse existing `\` line continuations when formatting a single logical command,
    // while preserving multi-line scripts (multiple statements / comments) line-by-line.
    let raw_lines: Vec<&str> = normalized.lines().collect();
    let has_comments = raw_lines.iter().any(|l| l.trim_start().starts_with('#'));
    let is_continuation_block = raw_lines.len() > 1
        && !has_comments
        && raw_lines[..raw_lines.len() - 1]
            .iter()
            .all(|l| l.trim_end().ends_with('\\'));

    if raw_lines.len() == 1 || is_continuation_block {
        let joined = if is_continuation_block {
            raw_lines
                .iter()
                .map(|l| l.trim().trim_end_matches('\\').trim_end())
                .collect::<Vec<_>>()
                .join(" ")
        } else {
            trimmed_all.to_string()
        };
        return format_single_shell_cmd(&joined);
    }

    // Multi-statement script: clean trailing spaces & format individual long lines
    raw_lines
        .into_iter()
        .map(|l| {
            let t = l.trim_end();
            if t.trim().is_empty() || t.trim_start().starts_with('#') {
                t.to_string()
            } else {
                format_single_shell_cmd(t)
            }
        })
        .collect::<Vec<_>>()
        .join("\n")
        .trim()
        .to_string()
}

fn format_single_shell_cmd(cmd: &str) -> String {
    // Collapse redundant unquoted spaces while keeping quoted strings intact
    let clean = collapse_unquoted_spaces(cmd.trim());
    if clean.chars().count() <= 56 {
        return clean;
    }

    // Split on unquoted ` && `, ` || `, ` | ` if present
    let segs = split_unquoted_chain(&clean);
    if segs.len() >= 2 {
        let mut out = String::new();
        for (idx, (op, part)) in segs.into_iter().enumerate() {
            if idx == 0 {
                out.push_str(part.trim());
            } else {
                out.push_str(" \\\n  ");
                out.push_str(op);
                out.push(' ');
                out.push_str(part.trim());
            }
        }
        return out;
    }

    // Long CLI command with >= 3 `--flag` options (e.g. docker run / curl / kubectl)
    let flag_positions = find_unquoted_long_flags(&clean);
    if flag_positions.len() >= 3 {
        let mut out = String::new();
        let mut last = 0usize;
        for pos in flag_positions {
            let chunk = clean[last..pos].trim_end();
            if !chunk.is_empty() {
                if !out.is_empty() {
                    out.push_str(" \\\n  ");
                }
                out.push_str(chunk.trim_start());
            }
            last = pos;
        }
        let tail = clean[last..].trim();
        if !tail.is_empty() {
            if !out.is_empty() {
                out.push_str(" \\\n  ");
            }
            out.push_str(tail);
        }
        return out;
    }

    clean
}

fn collapse_unquoted_spaces(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut quote: Option<char> = None;
    let mut prev_ws = false;
    let mut chars = s.chars().peekable();
    while let Some(ch) = chars.next() {
        if let Some(q) = quote {
            out.push(ch);
            if ch == '\\' && q == '"' {
                if let Some(next) = chars.next() {
                    out.push(next);
                }
            } else if ch == q {
                quote = None;
            }
            prev_ws = false;
            continue;
        }
        if ch == '"' || ch == '\'' {
            quote = Some(ch);
            out.push(ch);
            prev_ws = false;
            continue;
        }
        if ch.is_whitespace() {
            if !prev_ws {
                out.push(' ');
                prev_ws = true;
            }
        } else {
            out.push(ch);
            prev_ws = false;
        }
    }
    out.trim().to_string()
}

fn split_unquoted_chain(s: &str) -> Vec<(&'static str, String)> {
    let bytes = s.as_bytes();
    let len = bytes.len();
    let mut quote: Option<u8> = None;
    let mut segs: Vec<(&'static str, String)> = Vec::new();
    let mut cur_op: &'static str = "";
    let mut start = 0usize;
    let mut i = 0usize;

    while i < len {
        let b = bytes[i];
        if let Some(q) = quote {
            if b == b'\\' && q == b'"' && i + 1 < len {
                i += 2;
                continue;
            }
            if b == q {
                quote = None;
            }
            i += 1;
            continue;
        }
        if b == b'"' || b == b'\'' {
            quote = Some(b);
            i += 1;
            continue;
        }
        let op: Option<(&'static str, usize)> = if i + 1 < len && bytes[i] == b'&' && bytes[i + 1] == b'&'
        {
            Some(("&&", 2))
        } else if i + 1 < len && bytes[i] == b'|' && bytes[i + 1] == b'|' {
            Some(("||", 2))
        } else if bytes[i] == b'|' {
            Some(("|", 1))
        } else {
            None
        };
        if let Some((sym, w)) = op {
            let part = s[start..i].trim();
            if !part.is_empty() {
                segs.push((cur_op, part.to_string()));
                cur_op = sym;
                start = i + w;
            }
            i += w;
            continue;
        }
        i += 1;
    }
    let tail = s[start..].trim();
    if !tail.is_empty() {
        segs.push((cur_op, tail.to_string()));
    }
    segs
}

fn find_unquoted_long_flags(s: &str) -> Vec<usize> {
    let bytes = s.as_bytes();
    let len = bytes.len();
    let mut quote: Option<u8> = None;
    let mut out = Vec::new();
    let mut i = 0usize;
    while i < len {
        let b = bytes[i];
        if let Some(q) = quote {
            if b == b'\\' && q == b'"' && i + 1 < len {
                i += 2;
                continue;
            }
            if b == q {
                quote = None;
            }
            i += 1;
            continue;
        }
        if b == b'"' || b == b'\'' {
            quote = Some(b);
            i += 1;
            continue;
        }
        if b == b'-'
            && i > 0
            && bytes[i - 1] == b' '
            && i + 2 < len
            && bytes[i + 1] == b'-'
            && bytes[i + 2].is_ascii_alphanumeric()
        {
            out.push(i);
        }
        i += 1;
    }
    out
}

/// Lines that would actually be sent. Blank lines and full-line `#` comments are skipped.
pub fn script_lines(body: &str) -> Vec<String> {
    body.lines()
        .filter(|l| {
            let t = l.trim();
            !t.is_empty() && !t.starts_with('#')
        })
        .map(|l| l.trim_end().to_string())
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn legacy_module_is_read_but_never_written() {
        let s: Store = toml::from_str("[[snippets]]\nid = \"x\"\nname = \"n\"\nbody = \"ls\"\n[[snippets]]\nid = \"y\"\nname = \"q\"\nbody = \"INFO\"\nmodule = \"redis\"\n").unwrap();
        assert_eq!(s.snippets[0].module, "");
        assert_eq!(s.snippets[1].module, "redis");
        // every old snippet stays in the one shared list, whichever module it was saved under
        assert_eq!(s.snippets.len(), 2);
        let out = toml::to_string_pretty(&s).unwrap();
        assert!(!out.contains("module"), "{out}");
    }

    #[test]
    fn starters_cover_all_kinds_in_one_set() {
        let all = starters();
        for g in ["ops", "sql", "info", "keys", "docker"] {
            assert!(all.iter().any(|(_, gr, _)| *gr == g), "{g}");
        }
        let mut names: Vec<_> = all.iter().map(|(n, _, _)| *n).collect();
        names.sort();
        names.dedup();
        assert_eq!(names.len(), all.len(), "starter names must be unique");
    }

    #[test]
    fn round_trip_fill_and_script_lines() {
        let dir = std::env::temp_dir().join(format!("shellax-snip-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let p = dir.join("snippets.toml");
        let item = Snippet {
            id: "a".into(),
            name: "磁盘".into(),
            group: "巡检".into(),
            note: "df".into(),
            body: "df -h {{path}}".into(),
            module: String::new(),
        };
        save_to(&p, &[item.clone()]).unwrap();
        let loaded = load_from(&p);
        assert_eq!(loaded, vec![item]);
        assert_eq!(
            placeholder_names("echo {{ name }} {{name}} {{host}}"),
            vec!["name".to_string(), "host".into()]
        );
        assert_eq!(
            fill("echo {{name}}", &[("name".into(), "ok".into())]).unwrap(),
            "echo ok"
        );
        assert!(fill("echo {{name}}", &[("name".into(), "  ".into())]).is_err());
        let lines = script_lines("# comment\n\ndf -h\n  echo ok\n");
        assert_eq!(lines, vec!["df -h".to_string(), "  echo ok".into()]);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn placeholders_and_fill_support_defaults() {
        let specs = placeholders("tail -n {{lines:200}} -f {{file}} && echo {{lines}}");
        assert_eq!(
            specs,
            vec![
                PlaceholderSpec {
                    name: "lines".into(),
                    default: Some("200".into()),
                },
                PlaceholderSpec {
                    name: "file".into(),
                    default: None,
                },
            ]
        );
        // Missing `lines` uses default 200; explicit override replaces it
        assert_eq!(
            fill(
                "tail -n {{lines:200}} -f {{file}}",
                &[("file".into(), "/var/log/app.log".into())]
            )
            .unwrap(),
            "tail -n 200 -f /var/log/app.log"
        );
        assert_eq!(
            fill(
                "tail -n {{lines:200}} -f {{file}}",
                &[
                    ("lines".into(), "50".into()),
                    ("file".into(), "/var/log/app.log".into()),
                ]
            )
            .unwrap(),
            "tail -n 50 -f /var/log/app.log"
        );
        assert_eq!(
            fill("tail -n {{lines:200}} -f {{file}}", &[]).unwrap_err(),
            vec!["file".to_string()]
        );
    }

    #[test]
    fn format_command_handles_sql_pipes_and_flags() {
        let sql = format_command("select id, name from {{table}} where status = 'ok' order by id desc limit 20");
        assert!(sql.contains("SELECT"));
        assert!(sql.contains("FROM"));
        assert!(sql.contains("{{table}}"), "placeholder must stay intact: {sql}");

        let pipe = format_command(
            "journalctl -u {{service}} --since '1 hour ago' | grep -i error | tail -n {{lines:100}}",
        );
        assert!(pipe.contains("\\\n  | grep -i error"), "{pipe}");
        assert!(pipe.contains("\\\n  | tail -n {{lines:100}}"), "{pipe}");
        // Idempotent when run a second time
        assert_eq!(format_command(&pipe), pipe);

        let docker = format_command(
            "docker run --name {{name}} --restart always --publish {{port:8080}}:80 nginx:latest",
        );
        assert!(docker.contains("\\\n  --name {{name}}"), "{docker}");
        assert!(docker.contains("\\\n  --restart always"), "{docker}");
        assert!(docker.contains("\\\n  --publish {{port:8080}}:80"), "{docker}");
        assert_eq!(format_command(&docker), docker);
    }

    #[test]
    fn tokenize_and_preview_with_values_highlight_vars() {
        let cmd = "docker logs --tail {{lines:200}} {{container}} | grep \"err\"";
        let toks = tokenize_command(cmd);
        assert!(toks
            .iter()
            .any(|(k, r)| *k == CmdTokenKind::Keyword && &cmd[r.clone()] == "docker"));
        assert!(toks
            .iter()
            .any(|(k, r)| *k == CmdTokenKind::Flag && &cmd[r.clone()] == "--tail"));
        assert!(toks
            .iter()
            .any(|(k, r)| *k == CmdTokenKind::Variable && &cmd[r.clone()] == "{{lines:200}}"));
        assert!(toks
            .iter()
            .any(|(k, r)| *k == CmdTokenKind::Operator && &cmd[r.clone()] == "|"));
        assert!(toks
            .iter()
            .any(|(k, r)| *k == CmdTokenKind::StringLit && &cmd[r.clone()] == "\"err\""));

        let (rendered, spans) =
            preview_with_values(cmd, &[("container".into(), "api-web".into())]);
        assert_eq!(rendered, "docker logs --tail 200 api-web | grep \"err\"");
        assert!(spans
            .iter()
            .any(|(k, r)| *k == CmdTokenKind::FilledVar && &rendered[r.clone()] == "api-web"));
    }
}
