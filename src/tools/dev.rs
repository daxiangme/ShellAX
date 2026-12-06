//! 开发类工具：格式化、类型生成、cron、命名、颜色、进制。
use std::collections::HashSet;
use std::sync::OnceLock;

use anyhow::{anyhow, bail, Result};
use serde_json::Value;

use super::{rows_text, Output, Row, RowFmt, Tone};
use crate::i18n::{t, tf};

fn json_err(e: serde_json::Error) -> anyhow::Error {
    anyhow!(tf(
        "tools.err_json",
        &[("line", &e.line()), ("col", &e.column()), ("msg", &e)]
    ))
}

/// JSON 格式化 / 压缩，并给出有效性横幅；写错时给出位置（行、列）和附近几行，不再只报一条错误。
pub fn json_output(s: &str, minify: bool, indent: &str, sort: bool) -> Output {
    if s.trim().is_empty() {
        return Output::default();
    }
    match serde_json::from_str::<Value>(s) {
        Ok(v) => match format_json_value(v, minify, indent, sort) {
            Ok(text) => Output::text(text).verdict(Tone::Good, t("tools.json_valid")),
            Err(e) => Output::fail(e.to_string(), vec![]),
        },
        Err(e) => {
            let (line, col) = (e.line().max(1), e.column().max(1));
            let mut rows = vec![
                Row::kv(t("tools.json_reason"), e.to_string()),
                Row::kv(
                    t("tools.json_pos"),
                    tf("tools.json_pos_v", &[("line", &line), ("col", &col)]),
                ),
            ];
            let lines: Vec<&str> = s.lines().collect();
            for n in line.saturating_sub(1).max(1)..=(line + 1).min(lines.len()) {
                let r = Row::kv(
                    n.to_string(),
                    json_excerpt(lines[n - 1], if n == line { col } else { 1 }),
                );
                rows.push(if n == line { r.tone(Tone::Danger) } else { r });
            }
            Output::fail(
                tf("tools.json_invalid_at", &[("line", &line), ("col", &col)]),
                rows,
            )
        }
    }
}

/// 长行只留出错位置附近的一段。
fn json_excerpt(line: &str, col: usize) -> String {
    const SPAN: usize = 60;
    let chars: Vec<char> = line.chars().collect();
    if chars.len() <= SPAN * 2 {
        return line.to_string();
    }
    let c = col.saturating_sub(1).min(chars.len());
    let (a, b) = (c.saturating_sub(SPAN), (c + SPAN).min(chars.len()));
    format!(
        "{}{}{}",
        if a > 0 { "…" } else { "" },
        chars[a..b].iter().collect::<String>(),
        if b < chars.len() { "…" } else { "" }
    )
}

fn sort_value(v: Value) -> Value {
    match v {
        Value::Object(m) => {
            let mut e: Vec<_> = m.into_iter().collect();
            e.sort_by(|a, b| a.0.cmp(&b.0));
            Value::Object(e.into_iter().map(|(k, v)| (k, sort_value(v))).collect())
        }
        Value::Array(a) => Value::Array(a.into_iter().map(sort_value).collect()),
        v => v,
    }
}

fn format_json_value(mut v: Value, minify: bool, indent: &str, sort: bool) -> Result<String> {
    if sort {
        v = sort_value(v);
    }
    if minify {
        return Ok(serde_json::to_string(&v)?);
    }
    let ind: Vec<u8> = match indent {
        "4" => b"    ".to_vec(),
        "tab" => b"\t".to_vec(),
        _ => b"  ".to_vec(),
    };
    let mut buf = vec![];
    let mut ser = serde_json::Serializer::with_formatter(
        &mut buf,
        serde_json::ser::PrettyFormatter::with_indent(&ind),
    );
    serde::Serialize::serialize(&v, &mut ser)?;
    Ok(String::from_utf8(buf)?)
}

pub fn json(s: &str, minify: bool, indent: &str, sort: bool) -> Result<String> {
    if s.trim().is_empty() {
        return Ok(String::new());
    }
    let v: Value = serde_json::from_str(s).map_err(json_err)?;
    format_json_value(v, minify, indent, sort)
}

fn pascal(s: &str) -> String {
    let p = split_words(s).iter().map(|w| cap(w)).collect::<String>();
    if p.is_empty() {
        "Item".into()
    } else if p.chars().next().unwrap().is_ascii_digit() {
        format!("T{p}")
    } else {
        p
    }
}
fn cap(w: &str) -> String {
    let mut c = w.chars();
    match c.next() {
        Some(f) => f.to_uppercase().collect::<String>() + &c.as_str().to_lowercase(),
        None => String::new(),
    }
}

/// JSON 样例 → TypeScript interface。
pub fn json_ts(s: &str, root: &str) -> Result<String> {
    if s.trim().is_empty() {
        return Ok(String::new());
    }
    let v: Value = serde_json::from_str(s).map_err(json_err)?;
    let mut defs: Vec<(String, String)> = vec![];
    fn ty(v: &Value, name: &str, defs: &mut Vec<(String, String)>) -> String {
        match v {
            Value::Null => "null".into(),
            Value::Bool(_) => "boolean".into(),
            Value::Number(_) => "number".into(),
            Value::String(_) => "string".into(),
            Value::Array(a) => {
                if a.is_empty() {
                    return "unknown[]".into();
                }
                // 对象数组：合并字段
                if a.iter().all(|x| x.is_object()) {
                    let mut merged = serde_json::Map::new();
                    for x in a {
                        for (k, v) in x.as_object().unwrap() {
                            merged.entry(k.clone()).or_insert(v.clone());
                        }
                    }
                    let item = ty(&Value::Object(merged), &format!("{name}Item"), defs);
                    return format!("{item}[]");
                }
                let mut ts: Vec<String> = a
                    .iter()
                    .map(|x| ty(x, &format!("{name}Item"), defs))
                    .collect();
                ts.dedup();
                ts.sort();
                ts.dedup();
                if ts.len() == 1 {
                    format!("{}[]", ts[0])
                } else {
                    format!("({})[]", ts.join(" | "))
                }
            }
            Value::Object(m) => {
                let name = pascal(name);
                let mut body = String::new();
                for (k, v) in m {
                    let key = if k
                        .chars()
                        .all(|c| c.is_alphanumeric() || c == '_' || c == '$')
                        && !k.starts_with(|c: char| c.is_ascii_digit())
                    {
                        k.clone()
                    } else {
                        format!("{k:?}")
                    };
                    body.push_str(&format!(
                        "  {key}: {};\n",
                        ty(v, &format!("{name}{}", pascal(k)), defs)
                    ));
                }
                let mut nm = name.clone();
                let mut i = 2;
                while defs.iter().any(|d| d.0 == nm) {
                    nm = format!("{name}{i}");
                    i += 1;
                }
                defs.push((nm.clone(), body));
                nm
            }
        }
    }
    let top = ty(
        &v,
        if root.trim().is_empty() {
            "Root"
        } else {
            root.trim()
        },
        &mut defs,
    );
    let mut out: Vec<String> = defs
        .iter()
        .rev()
        .map(|(n, b)| format!("export interface {n} {{\n{b}}}"))
        .collect();
    if !v.is_object() {
        out.push(format!(
            "export type {} = {top};",
            pascal(if root.trim().is_empty() { "Root" } else { root })
        ));
    }
    Ok(out.join("\n\n"))
}

/// JSON 样例 → Go struct。
pub fn json_to_go(s: &str, root: &str) -> Result<String> {
    if s.trim().is_empty() {
        return Ok(String::new());
    }
    let v: Value = serde_json::from_str(s).map_err(json_err)?;
    let mut defs: Vec<(String, String)> = vec![];
    let mut used: HashSet<String> = HashSet::new();
    fn go_name(k: &str) -> String {
        split_words(k)
            .iter()
            .map(|w| {
                let l = w.to_lowercase();
                if ["id", "url", "http", "api", "json", "uuid", "ip", "sql"].contains(&l.as_str()) {
                    l.to_uppercase()
                } else {
                    cap(w)
                }
            })
            .collect::<String>()
    }
    fn ty(
        v: &Value,
        name: &str,
        defs: &mut Vec<(String, String)>,
        used: &mut HashSet<String>,
    ) -> String {
        match v {
            Value::Null => "interface{}".into(),
            Value::Bool(_) => "bool".into(),
            Value::String(_) => "string".into(),
            Value::Number(n) => {
                if n.is_f64() {
                    "float64".into()
                } else {
                    "int64".into()
                }
            }
            Value::Array(a) => match a.first() {
                None => "[]interface{}".into(),
                Some(Value::Object(_)) => {
                    let mut merged = serde_json::Map::new();
                    for x in a {
                        if let Some(o) = x.as_object() {
                            for (k, v) in o {
                                merged.entry(k.clone()).or_insert(v.clone());
                            }
                        }
                    }
                    format!("[]{}", ty(&Value::Object(merged), name, defs, used))
                }
                Some(f) => format!("[]{}", ty(f, name, defs, used)),
            },
            Value::Object(m) => {
                let base = pascal(name);
                let mut nm = base.clone();
                let mut i = 2;
                while !used.insert(nm.clone()) {
                    nm = format!("{base}{i}");
                    i += 1;
                }
                let w = m.keys().map(|k| go_name(k).len()).max().unwrap_or(0);
                let mut body = String::new();
                for (k, v) in m {
                    let f = {
                        let g = go_name(k);
                        if g.is_empty() || g.starts_with(|c: char| c.is_ascii_digit()) {
                            format!("F{g}")
                        } else {
                            g
                        }
                    };
                    let tt = ty(v, &f, defs, used);
                    body.push_str(&format!("\t{f:w$} {tt} `json:\"{k}\"`\n"));
                }
                defs.push((nm.clone(), body));
                nm
            }
        }
    }
    let r = if root.trim().is_empty() {
        "Root"
    } else {
        root.trim()
    };
    let top = ty(&v, r, &mut defs, &mut used);
    let mut out: Vec<String> = defs
        .iter()
        .rev()
        .map(|(n, b)| format!("type {n} struct {{\n{b}}}"))
        .collect();
    if !v.is_object() {
        out.insert(0, format!("type {} {top}", pascal(r)));
    }
    Ok(out.join("\n\n"))
}

/// Go struct → JSON 样例（按字段类型给出示例值，读取 json 标签）。
pub fn go_to_json(s: &str) -> Result<String> {
    static RE: OnceLock<(regex::Regex, regex::Regex, regex::Regex)> = OnceLock::new();
    let (st, field, tag) = RE.get_or_init(|| {
        (
            regex::Regex::new(r"type\s+(\w+)\s+struct\s*\{").unwrap(),
            regex::Regex::new(r#"^\s*(\w+)\s+([\[\]\*\w\.\{\}]+)(?:\s+`([^`]*)`)?"#).unwrap(),
            regex::Regex::new(r#"json:"([^"]*)""#).unwrap(),
        )
    });
    // 解析所有结构体
    let mut structs: Vec<(String, Vec<(String, String)>)> = vec![];
    let mut cur: Option<(String, Vec<(String, String)>)> = None;
    for line in s.lines() {
        if let Some(c) = st.captures(line) {
            if let Some(x) = cur.take() {
                structs.push(x);
            }
            cur = Some((c[1].to_string(), vec![]));
            continue;
        }
        if line.trim_start().starts_with('}') {
            if let Some(x) = cur.take() {
                structs.push(x);
            }
            continue;
        }
        if let (Some((_, fields)), Some(c)) = (cur.as_mut(), field.captures(line)) {
            let (name, ty) = (c[1].to_string(), c[2].to_string());
            if name == "type" || name.starts_with("//") {
                continue;
            }
            let key = match c.get(3).and_then(|tg| tag.captures(tg.as_str())) {
                Some(j) => {
                    let k = j[1].split(',').next().unwrap_or("").to_string();
                    if k == "-" {
                        continue;
                    }
                    if k.is_empty() {
                        name.clone()
                    } else {
                        k
                    }
                }
                None => name.clone(),
            };
            if name.chars().next().is_some_and(|c| c.is_lowercase()) && c.get(3).is_none() {
                continue;
            }
            fields.push((key, ty));
        }
    }
    if let Some(x) = cur.take() {
        structs.push(x);
    }
    if structs.is_empty() {
        bail!(t("tools.err_no_struct"));
    }
    fn sample(ty: &str, structs: &[(String, Vec<(String, String)>)], depth: usize) -> Value {
        let ty = ty.trim_start_matches('*');
        if let Some(inner) = ty.strip_prefix("[]") {
            return Value::Array(vec![sample(inner, structs, depth)]);
        }
        if ty.starts_with("map[") {
            return Value::Object(Default::default());
        }
        match ty {
            "string" => "".into(),
            "bool" => false.into(),
            "int" | "int8" | "int16" | "int32" | "int64" | "uint" | "uint8" | "uint16"
            | "uint32" | "uint64" | "byte" | "rune" => 0.into(),
            "float32" | "float64" => 0.0.into(),
            "time.Time" => "2006-01-02T15:04:05Z".into(),
            other => match structs.iter().find(|s| s.0 == other) {
                Some((_, fs)) if depth < 8 => Value::Object(
                    fs.iter()
                        .map(|(k, t)| (k.clone(), sample(t, structs, depth + 1)))
                        .collect(),
                ),
                _ => Value::Null,
            },
        }
    }
    let v = sample(&structs[0].0, &structs, 0);
    Ok(serde_json::to_string_pretty(&v)?)
}

pub fn sql(s: &str, minify: bool, upper: bool) -> String {
    if minify {
        // 合并空白（保留字符串字面量），去掉注释
        let mut out = String::new();
        let cs: Vec<char> = s.chars().collect();
        let mut i = 0;
        let mut space = false;
        while i < cs.len() {
            let c = cs[i];
            if c == '\'' || c == '"' || c == '`' {
                if space && !out.is_empty() {
                    out.push(' ');
                }
                space = false;
                out.push(c);
                i += 1;
                while i < cs.len() {
                    out.push(cs[i]);
                    if cs[i] == c {
                        if i + 1 < cs.len() && cs[i + 1] == c {
                            out.push(c);
                            i += 2;
                            continue;
                        }
                        break;
                    }
                    i += 1;
                }
                i += 1;
                continue;
            }
            if c == '-' && cs.get(i + 1) == Some(&'-') {
                while i < cs.len() && cs[i] != '\n' {
                    i += 1;
                }
                space = true;
                continue;
            }
            if c == '/' && cs.get(i + 1) == Some(&'*') {
                i += 2;
                while i + 1 < cs.len() && !(cs[i] == '*' && cs[i + 1] == '/') {
                    i += 1;
                }
                i += 2;
                space = true;
                continue;
            }
            if c.is_whitespace() {
                space = true;
                i += 1;
                continue;
            }
            if space && !out.is_empty() && !"(),;".contains(c) && !out.ends_with('(') {
                out.push(' ');
            }
            space = false;
            out.push(c);
            i += 1;
        }
        return out;
    }
    let opts = sqlformat::FormatOptions {
        uppercase: Some(upper),
        lines_between_queries: 2,
        ..Default::default()
    };
    sqlformat::format(s, &sqlformat::QueryParams::None, &opts)
}

/// 判断 CSS 中的 `:` 是否属于属性声明（而非伪类/伪元素选择器，如 `@media { a:hover { ... } }`）。
fn is_css_decl_colon(cs: &[char], colon_idx: usize) -> bool {
    if cs.get(colon_idx + 1) == Some(&':')
        || (colon_idx > 0 && cs[colon_idx - 1] == ':')
    {
        return false;
    }
    let mut j = colon_idx + 1;
    let mut paren = 0usize;
    while j < cs.len() {
        let ch = cs[j];
        if ch == '"' || ch == '\'' {
            j += 1;
            while j < cs.len() {
                if cs[j] == '\\' && j + 1 < cs.len() {
                    j += 2;
                    continue;
                }
                if cs[j] == ch {
                    break;
                }
                j += 1;
            }
            j += 1;
            continue;
        }
        if ch == '/' && cs.get(j + 1) == Some(&'*') {
            j += 2;
            while j + 1 < cs.len() && !(cs[j] == '*' && cs[j + 1] == '/') {
                j += 1;
            }
            j = (j + 2).min(cs.len());
            continue;
        }
        match ch {
            '(' => paren += 1,
            ')' => paren = paren.saturating_sub(1),
            '{' if paren == 0 => return false,
            ';' | '}' if paren == 0 => return true,
            _ => {}
        }
        j += 1;
    }
    true
}

/// CSS 格式化/压缩：按字符扫描，保留字符串与注释（压缩时去掉注释）。
pub fn css(s: &str, minify: bool) -> String {
    let cs: Vec<char> = s.chars().collect();
    let mut out = String::new();
    let mut depth = 0usize;
    let mut paren_depth = 0usize;
    let mut i = 0;
    let ind = |d: usize| "  ".repeat(d);
    let mut pending_space = false;
    while i < cs.len() {
        let c = cs[i];
        if c == '"' || c == '\'' {
            if pending_space
                && !out.is_empty()
                && !out.ends_with(['\n', ' ', '(', '{', '}', ';', ':', ','])
            {
                out.push(' ');
            }
            pending_space = false;
            out.push(c);
            i += 1;
            while i < cs.len() {
                out.push(cs[i]);
                if cs[i] == '\\' && i + 1 < cs.len() {
                    out.push(cs[i + 1]);
                    i += 2;
                    continue;
                }
                if cs[i] == c {
                    break;
                }
                i += 1;
            }
            i += 1;
            continue;
        }
        if c == '/' && cs.get(i + 1) == Some(&'*') {
            let start = i;
            i += 2;
            while i + 1 < cs.len() && !(cs[i] == '*' && cs[i + 1] == '/') {
                i += 1;
            }
            i = (i + 2).min(cs.len());
            if !minify {
                let cm: String = cs[start..i].iter().collect();
                if !out.is_empty() && !out.ends_with('\n') {
                    out.push('\n');
                }
                out.push_str(&ind(depth));
                out.push_str(&cm);
                out.push('\n');
            }
            continue;
        }
        if c.is_whitespace() {
            pending_space = true;
            i += 1;
            continue;
        }
        match c {
            '{' => {
                let t = out.trim_end().len();
                out.truncate(t);
                if minify {
                    out.push('{');
                    depth += 1;
                } else {
                    out.push_str(" {\n");
                    depth += 1;
                    out.push_str(&ind(depth));
                }
            }
            '}' => {
                let t = out.trim_end().len();
                out.truncate(t);
                if minify {
                    if out.ends_with(';') {
                        out.pop();
                    }
                    out.push('}');
                    depth = depth.saturating_sub(1);
                } else {
                    depth = depth.saturating_sub(1);
                    if !out.ends_with('{')
                        && !out.ends_with(';')
                        && !out.ends_with('}')
                        && !out.ends_with("*/")
                    {
                        out.push(';');
                    }
                    out.push('\n');
                    out.push_str(&ind(depth));
                    out.push_str("}\n");
                    if depth == 0 {
                        out.push('\n');
                    }
                    out.push_str(&ind(depth));
                }
            }
            ';' => {
                let t = out.trim_end().len();
                out.truncate(t);
                out.push(';');
                if !minify {
                    out.push('\n');
                    out.push_str(&ind(depth));
                }
            }
            ':' if depth > 0 && paren_depth == 0 && is_css_decl_colon(&cs, i) => {
                let t = out.trim_end().len();
                out.truncate(t);
                out.push(':');
                if !minify {
                    out.push(' ');
                }
            }
            '(' => {
                if pending_space
                    && !out.is_empty()
                    && !out.ends_with(['\n', ' ', '{', '}', ';', ':', ',', '('])
                {
                    out.push(' ');
                }
                paren_depth += 1;
                out.push('(');
            }
            ')' => {
                paren_depth = paren_depth.saturating_sub(1);
                out.push(')');
            }
            ',' => {
                let t = out.trim_end().len();
                out.truncate(t);
                out.push(',');
                if !minify {
                    out.push(if depth == 0 { '\n' } else { ' ' });
                }
            }
            _ => {
                if pending_space
                    && !out.is_empty()
                    && !out.ends_with(['\n', ' ', '{', '}', ';', ':', ',', '('])
                {
                    out.push(' ');
                }
                out.push(c);
            }
        }
        pending_space = false;
        i += 1;
    }
    let lines: Vec<String> = out.lines().map(|l| l.trim_end().to_string()).collect();
    let mut res = lines.join("\n").trim().to_string();
    while res.contains("\n\n\n") {
        res = res.replace("\n\n\n", "\n\n");
    }
    res
}

const VOID: &[&str] = &[
    "area", "base", "br", "col", "embed", "hr", "img", "input", "link", "meta", "param", "source",
    "track", "wbr", "!doctype",
];
const RAW: &[&str] = &["pre", "script", "style", "textarea"];
const INLINE: &[&str] = &[
    "a", "b", "i", "em", "strong", "span", "code", "small", "sub", "sup", "u", "label", "abbr",
];

/// 在 UTF-8 字符串中按 ASCII 大小写不敏感查找纯 ASCII 子串；返回的一定是合法 UTF-8 边界。
fn find_ascii_ci(hay: &str, needle: &str) -> Option<usize> {
    let hb = hay.as_bytes();
    let nb = needle.as_bytes();
    if nb.is_empty() || nb.len() > hb.len() {
        return None;
    }
    hb.windows(nb.len())
        .position(|w| w.eq_ignore_ascii_case(nb))
}

/// HTML 格式化/压缩：标签级缩进，`pre/script/style/textarea` 内容原样保留。
pub fn html(s: &str, minify: bool) -> String {
    #[derive(Debug)]
    enum Tok {
        Open(String, String, bool),
        Close(String, String),
        Text(String),
        Comment(String),
        Raw(String),
    }
    let mut toks = vec![];
    let mut rest = s;
    while !rest.is_empty() {
        if rest.starts_with("<!--") {
            let end = rest.find("-->").map(|e| e + 3).unwrap_or(rest.len());
            toks.push(Tok::Comment(rest[..end].to_string()));
            rest = &rest[end..];
            continue;
        }
        if rest.starts_with('<')
            && rest[1..].starts_with(|c: char| c.is_ascii_alphabetic() || c == '/' || c == '!')
        {
            // 找到标签结束（忽略引号内的 >）
            let b = rest.as_bytes();
            let mut i = 1;
            let mut q = 0u8;
            while i < b.len() {
                let c = b[i];
                if q != 0 {
                    if c == q {
                        q = 0;
                    }
                } else if c == b'"' || c == b'\'' {
                    q = c;
                } else if c == b'>' {
                    break;
                }
                i += 1;
            }
            let end = (i + 1).min(rest.len());
            let tag = &rest[..end];
            let name: String = tag
                .trim_start_matches(['<', '/'])
                .chars()
                .take_while(|c| !c.is_whitespace() && *c != '>' && *c != '/')
                .collect::<String>()
                .to_lowercase();
            if tag.starts_with("</") {
                toks.push(Tok::Close(name, tag.to_string()));
                rest = &rest[end..];
                continue;
            }
            let self_close = tag.ends_with("/>") || VOID.contains(&name.as_str());
            toks.push(Tok::Open(name.clone(), tag.to_string(), self_close));
            rest = &rest[end..];
            if RAW.contains(&name.as_str()) {
                let close = format!("</{name}");
                let at = find_ascii_ci(rest, &close).unwrap_or(rest.len());
                if at > 0 {
                    toks.push(Tok::Raw(rest[..at].to_string()));
                }
                rest = &rest[at..];
            }
            continue;
        }
        let first_len = rest.chars().next().map(|c| c.len_utf8()).unwrap_or(0);
        let next = rest[first_len..]
            .find('<')
            .map(|x| x + first_len)
            .unwrap_or(rest.len());
        toks.push(Tok::Text(rest[..next].to_string()));
        rest = &rest[next..];
    }
    static HTML_RE: OnceLock<(regex::Regex, regex::Regex)> = OnceLock::new();
    let (ws, between_tags) = HTML_RE.get_or_init(|| {
        (
            regex::Regex::new(r"\s+").unwrap(),
            regex::Regex::new(r">\s+<").unwrap(),
        )
    });
    let mut out = String::new();
    let mut depth = 0usize;
    let nl = |out: &mut String, d: usize| {
        if !out.is_empty() {
            out.push('\n');
        }
        out.push_str(&"  ".repeat(d));
    };
    for tk in toks {
        match tk {
            Tok::Comment(c) => {
                if !minify {
                    nl(&mut out, depth);
                    out.push_str(&c);
                }
            }
            Tok::Raw(r) => {
                if minify {
                    out.push_str(&r)
                } else if r.trim().is_empty() {
                } else {
                    out.push_str(&r)
                }
            }
            Tok::Text(x) => {
                let x = ws.replace_all(&x, " ");
                if minify {
                    out.push_str(&x);
                } else {
                    let tx = x.trim();
                    if !tx.is_empty() {
                        nl(&mut out, depth);
                        out.push_str(tx);
                    }
                }
            }
            Tok::Open(name, raw, sc) => {
                if minify {
                    out.push_str(&raw);
                } else {
                    nl(&mut out, depth);
                    out.push_str(&ws.replace_all(&raw, " "));
                }
                if !sc && !name.starts_with('!') {
                    depth += 1;
                }
                let _ = INLINE;
            }
            Tok::Close(name, raw) => {
                depth = depth.saturating_sub(1);
                if minify {
                    out.push_str(&raw);
                } else if RAW.contains(&name.as_str()) {
                    out.push_str(&raw);
                } else {
                    nl(&mut out, depth);
                    out.push_str(&raw);
                }
            }
        }
    }
    if minify {
        between_tags.replace_all(out.trim(), "><").into_owned()
    } else {
        out
    }
}

pub fn cron_next(expr: &str, count: usize, now: chrono::DateTime<chrono::Local>) -> Result<String> {
    Ok(rows_text(&cron_rows(expr, count, now)?, RowFmt::Pad(4)))
}

/// 含义（主结果）+ 之后若干次触发时间。
pub fn cron_rows(
    expr: &str,
    count: usize,
    now: chrono::DateTime<chrono::Local>,
) -> Result<Vec<Row>> {
    use croner::parser::{CronParser, Seconds};
    let e = expr.trim();
    if e.is_empty() {
        bail!(t("tools.err_empty"));
    }
    let cron = CronParser::builder()
        .seconds(Seconds::Optional)
        .build()
        .parse(e)
        .map_err(|x| anyhow!(tf("tools.err_cron", &[("msg", &x)])))?;
    let mut rows = vec![
        Row::kv(t("tools.cron_meaning"), cron.describe().to_string()).primary(),
        Row::head(t("tools.cron_next_runs")),
    ];
    for (i, dt) in cron.iter_after(now).take(count).enumerate() {
        rows.push(Row::kv(
            format!("{}.", i + 1),
            dt.format("%Y-%m-%d %H:%M:%S %a").to_string(),
        ));
    }
    Ok(rows)
}

/// 拆词：驼峰、下划线、连字符、空格、点。
pub fn split_words(s: &str) -> Vec<String> {
    let mut words = vec![];
    let mut cur = String::new();
    let cs: Vec<char> = s.chars().collect();
    for (i, &c) in cs.iter().enumerate() {
        if !c.is_alphanumeric() {
            if !cur.is_empty() {
                words.push(std::mem::take(&mut cur));
            }
            continue;
        }
        if c.is_uppercase() && !cur.is_empty() {
            let prev = cs[i - 1];
            let next_lower = cs.get(i + 1).is_some_and(|n| n.is_lowercase());
            if prev.is_lowercase() || prev.is_ascii_digit() || (prev.is_uppercase() && next_lower) {
                words.push(std::mem::take(&mut cur));
            }
        }
        cur.push(c);
    }
    if !cur.is_empty() {
        words.push(cur);
    }
    words
}

pub fn naming(s: &str) -> String {
    rows_text(&naming_rows(s), RowFmt::Pad(16))
}

/// 每个输入行一组 8 种写法；多行输入时每组前加分组标题（原输入）。
pub fn naming_rows(s: &str) -> Vec<Row> {
    let lines: Vec<&str> = s.lines().filter(|l| !l.trim().is_empty()).collect();
    let multi = lines.len() > 1;
    let mut rows = vec![];
    for l in lines {
        let w: Vec<String> = split_words(l).iter().map(|x| x.to_lowercase()).collect();
        if w.is_empty() {
            continue;
        }
        if multi {
            rows.push(Row::head(l.trim()));
        }
        let camel = w[0].clone() + &w[1..].iter().map(|x| cap(x)).collect::<String>();
        let pas: String = w.iter().map(|x| cap(x)).collect();
        for (k, v) in [
            ("camelCase", camel),
            ("PascalCase", pas),
            ("snake_case", w.join("_")),
            ("SCREAMING_SNAKE", w.join("_").to_uppercase()),
            ("kebab-case", w.join("-")),
            ("dot.case", w.join(".")),
            (
                "Title Case",
                w.iter().map(|x| cap(x)).collect::<Vec<_>>().join(" "),
            ),
            ("path/case", w.join("/")),
        ] {
            rows.push(Row::kv(k, v));
        }
    }
    rows
}

fn hsl_to_rgb(h: f64, s: f64, l: f64) -> (f64, f64, f64) {
    let c = (1. - (2. * l - 1.).abs()) * s;
    let hp = (h.rem_euclid(360.)) / 60.;
    let x = c * (1. - (hp % 2. - 1.).abs());
    let (r, g, b) = match hp as u32 {
        0 => (c, x, 0.),
        1 => (x, c, 0.),
        2 => (0., c, x),
        3 => (0., x, c),
        4 => (x, 0., c),
        _ => (c, 0., x),
    };
    let m = l - c / 2.;
    (r + m, g + m, b + m)
}
fn rgb_to_hsl(r: f64, g: f64, b: f64) -> (f64, f64, f64) {
    let (mx, mn) = (r.max(g).max(b), r.min(g).min(b));
    let l = (mx + mn) / 2.;
    if mx == mn {
        return (0., 0., l);
    }
    let d = mx - mn;
    let s = if l > 0.5 {
        d / (2. - mx - mn)
    } else {
        d / (mx + mn)
    };
    let h = if mx == r {
        (g - b) / d + if g < b { 6. } else { 0. }
    } else if mx == g {
        (b - r) / d + 2.
    } else {
        (r - g) / d + 4.
    };
    (h * 60., s, l)
}

/// 解析 HEX / rgb() / rgba() / hsl() / hsla()，输出各种格式与 RGBA 值。
pub fn color(s: &str) -> Result<(String, [u8; 4])> {
    let (rows, rgba) = color_rows(s)?;
    Ok((rows_text(&rows, RowFmt::Pad(5)), rgba))
}

/// 各种写法（第一行小写 HEX 为主结果）与 RGBA 值（给色块用）。
pub fn color_rows(s: &str) -> Result<(Vec<Row>, [u8; 4])> {
    let s = s.trim().to_lowercase();
    let bad = || anyhow!(tf("tools.err_color", &[("v", &s)]));
    let nums = |inner: &str| -> Vec<f64> {
        inner
            .split([',', ' ', '/'])
            .filter(|x| !x.is_empty())
            .map(|x| {
                let p = x.ends_with('%');
                let v: f64 = x
                    .trim_end_matches(['%', 'g', 'e', 'd'])
                    .parse()
                    .unwrap_or(f64::NAN);
                if p {
                    v / 100.
                } else {
                    v
                }
            })
            .collect()
    };
    let (r, g, b, a): (f64, f64, f64, f64) = if let Some(h) = s.strip_prefix('#').or_else(|| {
        if s.chars().all(|c| c.is_ascii_hexdigit()) && [3, 4, 6, 8].contains(&s.len()) {
            Some(s.as_str())
        } else {
            None
        }
    }) {
        let h: String = if h.len() <= 4 {
            h.chars().flat_map(|c| [c, c]).collect()
        } else {
            h.to_string()
        };
        if !(h.len() == 6 || h.len() == 8) || !h.chars().all(|c| c.is_ascii_hexdigit()) {
            return Err(bad());
        }
        let p = |i: usize| u8::from_str_radix(&h[i..i + 2], 16).unwrap() as f64;
        (
            p(0) / 255.,
            p(2) / 255.,
            p(4) / 255.,
            if h.len() == 8 { p(6) / 255. } else { 1. },
        )
    } else if let Some(inner) = s
        .strip_prefix("rgba(")
        .or_else(|| s.strip_prefix("rgb("))
        .and_then(|x| x.strip_suffix(')'))
    {
        let raw: Vec<&str> = inner
            .split([',', ' ', '/'])
            .filter(|x| !x.is_empty())
            .collect();
        let v = nums(inner);
        if v.len() < 3 || v.iter().any(|x| x.is_nan()) {
            return Err(bad());
        }
        let ch = |i: usize| {
            if raw[i].ends_with('%') {
                v[i]
            } else {
                v[i] / 255.
            }
        };
        (ch(0), ch(1), ch(2), v.get(3).copied().unwrap_or(1.))
    } else if let Some(inner) = s
        .strip_prefix("hsla(")
        .or_else(|| s.strip_prefix("hsl("))
        .and_then(|x| x.strip_suffix(')'))
    {
        let v = nums(inner);
        if v.len() < 3 || v.iter().any(|x| x.is_nan()) {
            return Err(bad());
        }
        let (sat, l) = (
            if v[1] > 1. { v[1] / 100. } else { v[1] },
            if v[2] > 1. { v[2] / 100. } else { v[2] },
        );
        let (r, g, b) = hsl_to_rgb(v[0], sat, l);
        (r, g, b, v.get(3).copied().unwrap_or(1.))
    } else {
        return Err(bad());
    };
    let a = a.clamp(0., 1.);
    let c8 = |x: f64| (x.clamp(0., 1.) * 255.).round() as u8;
    let (r8, g8, b8, a8) = (c8(r), c8(g), c8(b), c8(a));
    let (h, sl, l) = rgb_to_hsl(r8 as f64 / 255., g8 as f64 / 255., b8 as f64 / 255.);
    let mx = (r8.max(g8).max(b8)) as f64 / 255.;
    let sv = if mx == 0. {
        0.
    } else {
        (mx - (r8.min(g8).min(b8)) as f64 / 255.) / mx
    };
    let mut rows = vec![
        Row::kv("HEX", format!("#{r8:02x}{g8:02x}{b8:02x}")).primary(),
        Row::kv("HEX", format!("#{r8:02X}{g8:02X}{b8:02X}")).tag(t("tools.k_upper"), Tone::Muted),
    ];
    if a8 < 255 {
        rows.push(Row::kv(
            "HEXA",
            format!("#{r8:02x}{g8:02x}{b8:02x}{a8:02x}"),
        ));
    }
    rows.push(Row::kv("RGB", format!("rgb({r8}, {g8}, {b8})")));
    if a8 < 255 {
        rows.push(Row::kv("RGBA", format!("rgba({r8}, {g8}, {b8}, {:.2})", a)));
    }
    rows.push(Row::kv(
        "HSL",
        format!(
            "hsl({}, {}%, {}%)",
            h.round(),
            (sl * 100.).round(),
            (l * 100.).round()
        ),
    ));
    rows.push(Row::kv(
        "HSV",
        format!(
            "hsv({}, {}%, {}%)",
            h.round(),
            (sv * 100.).round(),
            (mx * 100.).round()
        ),
    ));
    rows.push(Row::kv(
        "ARGB",
        format!("0x{a8:02X}{r8:02X}{g8:02X}{b8:02X}"),
    ));
    Ok((rows, [r8, g8, b8, a8]))
}

fn to_base(mut n: u128, b: u32) -> String {
    if n == 0 {
        return "0".into();
    }
    let digits = b"0123456789abcdefghijklmnopqrstuvwxyz";
    let mut v = vec![];
    while n > 0 {
        v.push(digits[(n % b as u128) as usize]);
        n /= b as u128;
    }
    v.reverse();
    String::from_utf8(v).unwrap()
}

pub fn radix(s: &str, from: &str) -> Result<String> {
    Ok(rows_text(&radix_rows(s, from)?, RowFmt::Pad(4)))
}

/// 各进制写法；输入为空时没有行。
pub fn radix_rows(s: &str, from: &str) -> Result<Vec<Row>> {
    let raw: String = s
        .trim()
        .chars()
        .filter(|c| !matches!(c, '_' | ' ' | ','))
        .collect();
    if raw.is_empty() {
        return Ok(vec![]);
    }
    let (neg, body) = match raw.strip_prefix('-') {
        Some(r) => (true, r.to_string()),
        None => (false, raw.clone()),
    };
    let lower = body.to_lowercase();
    let (base, digits) = match from {
        "auto" | "" => {
            if let Some(x) = lower.strip_prefix("0x") {
                (16, x.to_string())
            } else if let Some(x) = lower.strip_prefix("0b") {
                (2, x.to_string())
            } else if let Some(x) = lower.strip_prefix("0o") {
                (8, x.to_string())
            } else {
                (10, lower.clone())
            }
        }
        b => {
            let b: u32 = b
                .parse()
                .map_err(|_| anyhow!(tf("tools.err_bad_number", &[("v", &b)])))?;
            let stripped = match b {
                16 => lower.strip_prefix("0x").unwrap_or(&lower),
                2 => lower.strip_prefix("0b").unwrap_or(&lower),
                8 => lower.strip_prefix("0o").unwrap_or(&lower),
                _ => lower.as_str(),
            };
            (b, stripped.to_string())
        }
    };
    let n = u128::from_str_radix(&digits, base)
        .map_err(|_| anyhow!(tf("tools.err_radix", &[("v", &body), ("b", &base)])))?;
    let sg = if neg { "-" } else { "" };
    let mut rows = vec![];
    for (b, name) in [
        (2, "BIN"),
        (8, "OCT"),
        (10, "DEC"),
        (16, "HEX"),
        (32, "B32"),
        (36, "B36"),
    ] {
        rows.push(Row::kv(name, format!("{sg}{}", to_base(n, b))));
    }
    rows.push(Row::kv(
        "HEX",
        format!("{sg}0x{}", to_base(n, 16).to_uppercase()),
    ));
    if !neg && n <= u32::MAX as u128 {
        rows.push(Row::kv(
            t("tools.radix_bits"),
            format!("{:032b}", n as u32)
                .as_bytes()
                .chunks(8)
                .map(|c| std::str::from_utf8(c).unwrap())
                .collect::<Vec<_>>()
                .join(" "),
        ));
    }
    Ok(rows)
}

fn tr_dev(en: &'static str, zh: &'static str) -> &'static str {
    match crate::i18n::current() {
        crate::i18n::Lang::ZhCn => zh,
        crate::i18n::Lang::En => en,
    }
}

fn decode_b64url(seg: &str) -> Result<Vec<u8>> {
    use base64::Engine as _;
    let norm = seg
        .trim()
        .replace('-', "+")
        .replace('_', "/")
        .trim_end_matches('=')
        .to_string();
    base64::engine::general_purpose::STANDARD_NO_PAD
        .decode(&norm)
        .map_err(|_| anyhow!(t("tools.err_base64")))
}

fn fmt_jwt_duration(mut secs: i64) -> String {
    let neg = secs < 0;
    if neg {
        secs = secs.saturating_neg();
    }
    let days = secs / 86_400;
    let hours = (secs % 86_400) / 3600;
    let mins = (secs % 3600) / 60;
    let rem_s = secs % 60;
    let zh = crate::i18n::current() == crate::i18n::Lang::ZhCn;
    if days > 0 {
        if zh {
            format!("{days} 天 {hours} 小时")
        } else {
            format!("{days}d {hours}h")
        }
    } else if hours > 0 {
        if zh {
            format!("{hours} 小时 {mins} 分钟")
        } else {
            format!("{hours}h {mins}m")
        }
    } else if mins > 0 {
        if zh {
            format!("{mins} 分钟 {rem_s} 秒")
        } else {
            format!("{mins}m {rem_s}s")
        }
    } else if zh {
        format!("{rem_s} 秒")
    } else {
        format!("{rem_s}s")
    }
}

fn fmt_jwt_ts(ts: i64) -> String {
    use chrono::TimeZone as _;
    match chrono::Utc.timestamp_opt(ts, 0).single() {
        Some(utc) => {
            let local = utc.with_timezone(&chrono::Local);
            format!(
                "{} UTC ({} Local)",
                utc.format("%Y-%m-%d %H:%M:%S"),
                local.format("%Y-%m-%d %H:%M:%S")
            )
        }
        None => ts.to_string(),
    }
}

fn verify_jwt_hmac(alg: &str, signing_input: &str, sig_bytes: &[u8], secret: &str) -> Option<bool> {
    use hmac::{Hmac, Mac};
    macro_rules! check_mac {
        ($d:ty) => {{
            let mut m = <Hmac<$d> as Mac>::new_from_slice(secret.as_bytes()).ok()?;
            m.update(signing_input.as_bytes());
            let expected = m.finalize().into_bytes();
            let eq = expected.len() == sig_bytes.len()
                && expected
                    .iter()
                    .zip(sig_bytes.iter())
                    .fold(0u8, |acc, (a, b)| acc | (a ^ b))
                    == 0;
            Some(eq)
        }};
    }
    match alg {
        "HS256" => check_mac!(sha2::Sha256),
        "HS384" => check_mac!(sha2::Sha384),
        "HS512" => check_mac!(sha2::Sha512),
        _ => None,
    }
}

/// JWT 解码器：解析 Header / Payload JSON、`exp`/`iat`/`nbf` 时间与剩余有效期，以及可选 HS256/384/512 验签。
pub fn jwt_output(token: &str, secret: &str, now: chrono::DateTime<chrono::Utc>) -> Result<Output> {
    let raw = token.trim();
    if raw.is_empty() {
        return Ok(Output::default());
    }
    let raw = raw
        .strip_prefix("Bearer ")
        .or_else(|| raw.strip_prefix("bearer "))
        .unwrap_or(raw)
        .trim();
    let parts: Vec<&str> = raw.split('.').collect();
    if parts.len() != 3 || parts[0].is_empty() || parts[1].is_empty() {
        bail!(tr_dev(
            "Invalid JWT format: expected 3 dot-separated Base64URL segments",
            "JWT 格式无效：应为由点号分隔的 3 段 Base64URL"
        ));
    }
    let (h_b64, p_b64, s_b64) = (parts[0], parts[1], parts[2]);
    let header_bytes = decode_b64url(h_b64).map_err(|_| {
        anyhow!(tr_dev("Failed to Base64URL-decode JWT header", "JWT Header Base64URL 解码失败"))
    })?;
    let payload_bytes = decode_b64url(p_b64).map_err(|_| {
        anyhow!(tr_dev("Failed to Base64URL-decode JWT payload", "JWT Payload Base64URL 解码失败"))
    })?;
    let header: Value = serde_json::from_slice(&header_bytes).map_err(|e| {
        anyhow!("{}: {e}", tr_dev("Invalid JWT header JSON", "JWT Header JSON 无效"))
    })?;
    let payload: Value = serde_json::from_slice(&payload_bytes).map_err(|e| {
        anyhow!("{}: {e}", tr_dev("Invalid JWT payload JSON", "JWT Payload JSON 无效"))
    })?;

    let alg = header
        .get("alg")
        .and_then(|v| v.as_str())
        .unwrap_or("unknown");
    let typ = header.get("typ").and_then(|v| v.as_str()).unwrap_or("");
    let kid = header.get("kid").and_then(|v| v.as_str()).unwrap_or("");

    let mut rows = Vec::new();
    let alg_disp = if typ.is_empty() {
        alg.to_string()
    } else {
        format!("{alg} · {typ}")
    };
    let mut alg_row = Row::kv(tr_dev("Algorithm", "算法"), alg_disp).primary();
    if alg.eq_ignore_ascii_case("none") {
        alg_row = alg_row.tone(Tone::Warn).tag(tr_dev("Unsigned", "无签名"), Tone::Warn);
    }
    rows.push(alg_row);
    if !kid.is_empty() {
        rows.push(Row::kv("Key ID (kid)", kid));
    }

    // Optional HMAC verification
    let secret = secret.trim();
    let mut sig_verified: Option<bool> = None;
    if !secret.is_empty() {
        let signing_input = format!("{h_b64}.{p_b64}");
        let sig_bytes = decode_b64url(s_b64).unwrap_or_default();
        match verify_jwt_hmac(alg, &signing_input, &sig_bytes, secret) {
            Some(true) => {
                sig_verified = Some(true);
                rows.push(
                    Row::kv(
                        tr_dev("Signature", "签名校验"),
                        tr_dev("Verified (HMAC valid)", "校验通过（HMAC 签名有效）"),
                    )
                    .tone(Tone::Good),
                );
            }
            Some(false) => {
                sig_verified = Some(false);
                rows.push(
                    Row::kv(
                        tr_dev("Signature", "签名校验"),
                        tr_dev("Invalid signature", "签名无效"),
                    )
                    .tone(Tone::Danger),
                );
            }
            None => {
                rows.push(
                    Row::kv(
                        tr_dev("Signature", "签名校验"),
                        if crate::i18n::current() == crate::i18n::Lang::ZhCn {
                            format!("仅支持 HS256/HS384/HS512 验签（当前为 {alg}）")
                        } else {
                            format!("Secret verify supports HS256/HS384/HS512 only (got {alg})")
                        },
                    )
                    .tone(Tone::Warn),
                );
            }
        }
    }

    // Standard time claims
    let now_ts = now.timestamp();
    let exp = payload.get("exp").and_then(|v| v.as_i64());
    let nbf = payload.get("nbf").and_then(|v| v.as_i64());
    let iat = payload.get("iat").and_then(|v| v.as_i64());

    let mut is_expired = false;
    let mut is_not_yet_valid = false;
    let mut exp_summary = String::new();

    if let Some(e) = exp {
        let diff = e - now_ts;
        let dur_str = fmt_jwt_duration(diff);
        if diff < 0 {
            is_expired = true;
            exp_summary = if crate::i18n::current() == crate::i18n::Lang::ZhCn {
                format!("已过期 {dur_str}")
            } else {
                format!("Expired {dur_str} ago")
            };
            rows.push(
                Row::kv(tr_dev("Expires (exp)", "过期时间 (exp)"), fmt_jwt_ts(e))
                    .tone(Tone::Danger)
                    .tag(exp_summary.clone(), Tone::Danger),
            );
        } else {
            exp_summary = if crate::i18n::current() == crate::i18n::Lang::ZhCn {
                format!("剩余 {dur_str}")
            } else {
                format!("{dur_str} left")
            };
            rows.push(
                Row::kv(tr_dev("Expires (exp)", "过期时间 (exp)"), fmt_jwt_ts(e))
                    .tone(Tone::Good)
                    .tag(exp_summary.clone(), Tone::Good),
            );
        }
    }
    if let Some(n) = nbf {
        let mut r = Row::kv(tr_dev("Not Before (nbf)", "生效时间 (nbf)"), fmt_jwt_ts(n));
        if n > now_ts {
            is_not_yet_valid = true;
            r = r
                .tone(Tone::Warn)
                .tag(tr_dev("Not yet valid", "尚未生效"), Tone::Warn);
        }
        rows.push(r);
    }
    if let Some(i) = iat {
        rows.push(Row::kv(
            tr_dev("Issued At (iat)", "签发时间 (iat)"),
            fmt_jwt_ts(i),
        ));
    }

    for (claim, label_en, label_zh) in [
        ("iss", "Issuer (iss)", "签发者 (iss)"),
        ("sub", "Subject (sub)", "主题 (sub)"),
        ("aud", "Audience (aud)", "受众 (aud)"),
        ("jti", "JWT ID (jti)", "令牌 ID (jti)"),
    ] {
        if let Some(val) = payload.get(claim) {
            let text = match val {
                Value::String(s) => s.clone(),
                other => other.to_string(),
            };
            rows.push(Row::kv(tr_dev(label_en, label_zh), text));
        }
    }

    rows.push(Row::kv(
        tr_dev("Header JSON", "Header JSON"),
        serde_json::to_string_pretty(&header)?,
    ));
    rows.push(Row::kv(
        tr_dev("Payload JSON", "Payload JSON"),
        serde_json::to_string_pretty(&payload)?,
    ));
    if !s_b64.is_empty() {
        rows.push(Row::kv(tr_dev("Signature (B64URL)", "签名 (B64URL)"), s_b64));
    }

    let (tone, banner) = if sig_verified == Some(false) {
        (
            Tone::Danger,
            tr_dev("JWT signature verification failed", "JWT 签名校验失败").to_string(),
        )
    } else if is_expired {
        let b = if sig_verified == Some(true) {
            if crate::i18n::current() == crate::i18n::Lang::ZhCn {
                format!("签名有效但令牌{exp_summary}")
            } else {
                format!("Signature valid, but token {exp_summary}")
            }
        } else if crate::i18n::current() == crate::i18n::Lang::ZhCn {
            format!("令牌{exp_summary}")
        } else {
            format!("Token {exp_summary}")
        };
        (Tone::Danger, b)
    } else if is_not_yet_valid {
        (
            Tone::Warn,
            tr_dev("Token not yet valid (nbf in future)", "令牌尚未生效（nbf 在未来）")
                .to_string(),
        )
    } else if alg.eq_ignore_ascii_case("none") {
        (
            Tone::Warn,
            tr_dev("Unsigned JWT (alg=none)", "未签名 JWT（alg=none）").to_string(),
        )
    } else if sig_verified == Some(true) {
        let b = if exp_summary.is_empty() {
            tr_dev("JWT signature valid", "JWT 签名有效").to_string()
        } else if crate::i18n::current() == crate::i18n::Lang::ZhCn {
            format!("JWT 签名有效 · {exp_summary}")
        } else {
            format!("JWT signature valid · {exp_summary}")
        };
        (Tone::Good, b)
    } else {
        let b = if exp_summary.is_empty() {
            if crate::i18n::current() == crate::i18n::Lang::ZhCn {
                format!("JWT 已解码 · {alg}")
            } else {
                format!("JWT decoded · {alg}")
            }
        } else if crate::i18n::current() == crate::i18n::Lang::ZhCn {
            format!("JWT 有效 · {alg} · {exp_summary}")
        } else {
            format!("JWT valid · {alg} · {exp_summary}")
        };
        (Tone::Good, b)
    };

    Ok(Output::kv(rows, RowFmt::Colon).verdict(tone, banner))
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum DiffOp {
    Eq,
    Del,
    Add,
}

fn lcs_diff_lines<'a>(a: &[&'a str], b: &[&'a str], ignore_ws: bool) -> Vec<(DiffOp, &'a str)> {
    let eq = |x: &str, y: &str| -> bool {
        if ignore_ws {
            x.split_whitespace().eq(y.split_whitespace())
        } else {
            x == y
        }
    };

    // Trim common prefix and suffix in O(N)
    let mut prefix = 0;
    while prefix < a.len() && prefix < b.len() && eq(a[prefix], b[prefix]) {
        prefix += 1;
    }
    let mut suffix = 0;
    while suffix < (a.len() - prefix)
        && suffix < (b.len() - prefix)
        && eq(a[a.len() - 1 - suffix], b[b.len() - 1 - suffix])
    {
        suffix += 1;
    }

    let mut out = Vec::with_capacity(a.len() + b.len());
    for line in &a[..prefix] {
        out.push((DiffOp::Eq, *line));
    }

    let ma = &a[prefix..a.len() - suffix];
    let mb = &b[prefix..b.len() - suffix];

    if ma.is_empty() {
        for line in mb {
            out.push((DiffOp::Add, *line));
        }
    } else if mb.is_empty() {
        for line in ma {
            out.push((DiffOp::Del, *line));
        }
    } else if ma.len().saturating_mul(mb.len()) <= 4_000_000 {
        let m = ma.len();
        let n = mb.len();
        let cols = n + 1;
        let mut dp = vec![0u32; (m + 1) * cols];
        for i in (0..m).rev() {
            for j in (0..n).rev() {
                dp[i * cols + j] = if eq(ma[i], mb[j]) {
                    dp[(i + 1) * cols + (j + 1)] + 1
                } else {
                    dp[(i + 1) * cols + j].max(dp[i * cols + (j + 1)])
                };
            }
        }
        let (mut i, mut j) = (0, 0);
        while i < m && j < n {
            if eq(ma[i], mb[j]) {
                out.push((DiffOp::Eq, ma[i]));
                i += 1;
                j += 1;
            } else if dp[(i + 1) * cols + j] >= dp[i * cols + (j + 1)] {
                out.push((DiffOp::Del, ma[i]));
                i += 1;
            } else {
                out.push((DiffOp::Add, mb[j]));
                j += 1;
            }
        }
        while i < m {
            out.push((DiffOp::Del, ma[i]));
            i += 1;
        }
        while j < n {
            out.push((DiffOp::Add, mb[j]));
            j += 1;
        }
    } else {
        // Fallback for very large diffs: emit deletions then additions in changed middle
        for line in ma {
            out.push((DiffOp::Del, *line));
        }
        for line in mb {
            out.push((DiffOp::Add, *line));
        }
    }

    for line in &a[a.len() - suffix..] {
        out.push((DiffOp::Eq, *line));
    }
    out
}

/// 文本 / JSON 对比工具：支持按行对比或 JSON 规范化（键排序）对比，输出统一 `+`/`-`/`=` 视图与摘要横幅。
pub fn diff_output(a: &str, b: &str, mode: &str, ignore_ws: bool) -> Result<Output> {
    if a.is_empty() && b.is_empty() {
        return Ok(Output::default());
    }
    let (norm_a, norm_b) = if mode == "json" {
        let va: Value = serde_json::from_str(a).map_err(|e| {
            anyhow!(
                "{}: {e}",
                tr_dev("Text A is not valid JSON", "文本 A 不是合法 JSON")
            )
        })?;
        let vb: Value = serde_json::from_str(b).map_err(|e| {
            anyhow!(
                "{}: {e}",
                tr_dev("Text B is not valid JSON", "文本 B 不是合法 JSON")
            )
        })?;
        (
            format_json_value(va, false, "2", true)?,
            format_json_value(vb, false, "2", true)?,
        )
    } else {
        (a.to_string(), b.to_string())
    };
    let la: Vec<&str> = norm_a.lines().collect();
    let lb: Vec<&str> = norm_b.lines().collect();
    let ops = lcs_diff_lines(&la, &lb, ignore_ws && mode != "json");
    let mut added = 0usize;
    let mut removed = 0usize;
    let mut unchanged = 0usize;
    let mut lines = Vec::with_capacity(ops.len());
    for (op, text) in ops {
        match op {
            DiffOp::Add => {
                added += 1;
                lines.push(format!("+ {text}"));
            }
            DiffOp::Del => {
                removed += 1;
                lines.push(format!("- {text}"));
            }
            DiffOp::Eq => {
                unchanged += 1;
                lines.push(format!("= {text}"));
            }
        }
    }
    let (tone, banner) = if added == 0 && removed == 0 {
        let b = if crate::i18n::current() == crate::i18n::Lang::ZhCn {
            format!("内容完全一致（共 {unchanged} 行）")
        } else {
            format!("Identical ({unchanged} lines)")
        };
        (Tone::Good, b)
    } else {
        let b = if crate::i18n::current() == crate::i18n::Lang::ZhCn {
            format!("+{added} 新增 / -{removed} 删除（{unchanged} 行未变）")
        } else {
            format!("+{added} / -{removed} ({unchanged} unchanged)")
        };
        (Tone::Accent, b)
    };
    Ok(Output::text(lines.join("\n")).verdict(tone, banner))
}

fn parse_structured_input(s: &str, from: &str) -> Result<(&'static str, Value)> {
    let trimmed = s.trim();
    match from {
        "json" => Ok(("JSON", serde_json::from_str::<Value>(trimmed).map_err(json_err)?)),
        "yaml" => {
            let v: Value = serde_yaml::from_str(trimmed).map_err(|e| anyhow!("YAML: {e}"))?;
            Ok(("YAML", v))
        }
        "toml" => {
            let tv: toml::Value = toml::from_str(trimmed).map_err(|e| anyhow!("TOML: {e}"))?;
            let v = serde_json::to_value(tv)?;
            Ok(("TOML", v))
        }
        _ => {
            // Auto-detect: JSON if starts with { or [ and parses cleanly;
            // else try TOML if it looks like TOML (contains `=` and parses as a non-empty TOML table);
            // else YAML, with TOML fallback.
            if (trimmed.starts_with('{') || trimmed.starts_with('['))
                && serde_json::from_str::<Value>(trimmed).is_ok()
            {
                return Ok(("JSON", serde_json::from_str::<Value>(trimmed).unwrap()));
            }
            let looks_toml = trimmed.lines().any(|l| {
                let l = l.trim();
                !l.is_empty()
                    && !l.starts_with('#')
                    && ((l.starts_with('[') && l.ends_with(']'))
                        || (l.contains('=') && !l.contains(": ")))
            });
            if looks_toml {
                if let Ok(tv) = toml::from_str::<toml::Table>(trimmed) {
                    if !tv.is_empty() {
                        return Ok(("TOML", serde_json::to_value(tv)?));
                    }
                }
            }
            if let Ok(v) = serde_yaml::from_str::<Value>(trimmed) {
                return Ok(("YAML", v));
            }
            if let Ok(tv) = toml::from_str::<toml::Value>(trimmed) {
                return Ok(("TOML", serde_json::to_value(tv)?));
            }
            bail!(tr_dev(
                "Could not parse input as JSON, YAML, or TOML",
                "无法将输入解析为 JSON、YAML 或 TOML"
            ))
        }
    }
}

fn value_contains_null(v: &Value) -> bool {
    match v {
        Value::Null => true,
        Value::Array(a) => a.iter().any(value_contains_null),
        Value::Object(m) => m.values().any(value_contains_null),
        _ => false,
    }
}

/// YAML ↔ JSON ↔ TOML 互转工具。
pub fn yaml_json_output(s: &str, from: &str, to: &str, pretty: bool) -> Result<Output> {
    if s.trim().is_empty() {
        return Ok(Output::default());
    }
    let (detected, val) = parse_structured_input(s, from)?;
    let (target_label, out) = match to {
        "yaml" => ("YAML", serde_yaml::to_string(&val)?),
        "toml" => {
            if !val.is_object() {
                bail!(tr_dev(
                    "TOML requires a top-level object/table",
                    "TOML 要求顶层为对象（表）"
                ));
            }
            if value_contains_null(&val) {
                bail!(tr_dev(
                    "TOML does not support null values",
                    "TOML 不支持 null 值"
                ));
            }
            let s = if pretty {
                toml::to_string_pretty(&val).map_err(|e| anyhow!("TOML: {e}"))?
            } else {
                toml::to_string(&val).map_err(|e| anyhow!("TOML: {e}"))?
            };
            ("TOML", s)
        }
        _ => (
            "JSON",
            if pretty {
                serde_json::to_string_pretty(&val)?
            } else {
                serde_json::to_string(&val)?
            },
        ),
    };
    Ok(Output::text(out).verdict(Tone::Good, format!("{detected} → {target_label}")))
}

fn parse_chmod_mode(raw: &str) -> Result<u16> {
    let s = raw.trim();
    if s.is_empty() {
        bail!(t("tools.err_empty"));
    }
    // 1. Octal: e.g. 755, 0755, 4755, 0o755
    let oct = s.strip_prefix("0o").or_else(|| s.strip_prefix("0O")).unwrap_or(s);
    if (1..=4).contains(&oct.len()) && oct.bytes().all(|b| (b'0'..=b'7').contains(&b)) {
        let mode = u16::from_str_radix(oct, 8)?;
        if mode <= 0o7777 {
            return Ok(mode);
        }
    }
    // 2. 9-char or 10-char ls-style symbolic: `rwxr-xr-x`, `-rwxr-xr-x`, `drwxr-xr-x`, `rwsr-sr-t`
    let sym = if s.len() == 10 && matches!(s.as_bytes()[0], b'-' | b'd' | b'l' | b'c' | b'b' | b'p' | b's') {
        &s[1..]
    } else {
        s
    };
    if sym.len() == 9 && sym.is_ascii() {
        let b = sym.as_bytes();
        let parse_triad = |r: u8, w: u8, x: u8, sp_lo: u8, sp_hi: u8| -> Option<(u16, bool)> {
            let mut bits = 0u16;
            match r {
                b'r' => bits |= 4,
                b'-' => {}
                _ => return None,
            }
            match w {
                b'w' => bits |= 2,
                b'-' => {}
                _ => return None,
            }
            let sp = match x {
                b'x' => {
                    bits |= 1;
                    false
                }
                b'-' => false,
                c if c == sp_lo => {
                    bits |= 1;
                    true
                }
                c if c == sp_hi => true,
                _ => return None,
            };
            Some((bits, sp))
        };
        if let (Some((u, suid)), Some((g, sgid)), Some((o, sticky))) = (
            parse_triad(b[0], b[1], b[2], b's', b'S'),
            parse_triad(b[3], b[4], b[5], b's', b'S'),
            parse_triad(b[6], b[7], b[8], b't', b'T'),
        ) {
            let sp = (if suid { 4 } else { 0 })
                | (if sgid { 2 } else { 0 })
                | (if sticky { 1 } else { 0 });
            return Ok((sp << 9) | (u << 6) | (g << 3) | o);
        }
    }
    // 3. Symbolic chmod clause(s): e.g. `u=rwx,go=rx`, `a=rx`, `u+rwx,g+rx,o+rx`, `u+s,u=rwx,go=rx`
    if s.contains(['=', '+', '-']) {
        let mut mode: u16 = 0;
        let mut parsed_any = false;
        for clause in s.split(',') {
            let clause = clause.trim();
            if clause.is_empty() {
                continue;
            }
            let op_pos = clause.find(['=', '+', '-']).ok_or_else(|| {
                anyhow!(tr_dev(
                    "Invalid chmod expression (try 755, 4755, rwxr-xr-x, or u=rwx,go=rx)",
                    "无效的 chmod 权限格式（支持 755、4755、rwxr-xr-x 或 u=rwx,go=rx）"
                ))
            })?;
            let who_str = &clause[..op_pos];
            let op = clause.as_bytes()[op_pos];
            let perms_str = &clause[op_pos + 1..];
            let mut who_u = false;
            let mut who_g = false;
            let mut who_o = false;
            if who_str.is_empty() {
                who_u = true;
                who_g = true;
                who_o = true;
            } else {
                for ch in who_str.chars() {
                    match ch {
                        'u' => who_u = true,
                        'g' => who_g = true,
                        'o' => who_o = true,
                        'a' => {
                            who_u = true;
                            who_g = true;
                            who_o = true;
                        }
                        _ => bail!(tr_dev(
                            "Invalid chmod target (use u, g, o, or a)",
                            "无效的权限对象（仅支持 u、g、o、a）"
                        )),
                    }
                }
            }
            let mut rwx: u16 = 0;
            let mut set_s = false;
            let mut set_t = false;
            for ch in perms_str.chars() {
                match ch {
                    'r' => rwx |= 4,
                    'w' => rwx |= 2,
                    'x' => rwx |= 1,
                    's' => set_s = true,
                    't' => set_t = true,
                    _ => bail!(tr_dev(
                        "Invalid chmod permission character (use r, w, x, s, t)",
                        "无效的权限位字符（仅支持 r、w、x、s、t）"
                    )),
                }
            }
            let mut mask = 0u16;
            let mut target_bits = 0u16;
            if who_u {
                mask |= 0o0700;
                target_bits |= rwx << 6;
                if set_s {
                    mask |= 0o4000;
                    target_bits |= 0o4000;
                }
            }
            if who_g {
                mask |= 0o0070;
                target_bits |= rwx << 3;
                if set_s {
                    mask |= 0o2000;
                    target_bits |= 0o2000;
                }
            }
            if who_o {
                mask |= 0o0007;
                target_bits |= rwx;
            }
            if set_t {
                mask |= 0o1000;
                target_bits |= 0o1000;
            }
            match op {
                b'=' => mode = (mode & !mask) | target_bits,
                b'+' => mode |= target_bits,
                b'-' => mode &= !target_bits,
                _ => {}
            }
            parsed_any = true;
        }
        if parsed_any {
            return Ok(mode);
        }
    }
    bail!(tr_dev(
        "Invalid chmod format (try 755, 4755, rwxr-xr-x, or u=rwx,go=rx)",
        "无效的 chmod 权限格式（支持 755、4755、rwxr-xr-x 或 u=rwx,go=rx）"
    ))
}

fn format_chmod_symbolic(mode: u16) -> String {
    let suid = (mode & 0o4000) != 0;
    let sgid = (mode & 0o2000) != 0;
    let sticky = (mode & 0o1000) != 0;
    let triad = |bits: u16, sp: bool, sp_lo: char, sp_hi: char| -> [char; 3] {
        [
            if bits & 4 != 0 { 'r' } else { '-' },
            if bits & 2 != 0 { 'w' } else { '-' },
            match (bits & 1 != 0, sp) {
                (true, true) => sp_lo,
                (false, true) => sp_hi,
                (true, false) => 'x',
                (false, false) => '-',
            },
        ]
    };
    let u = triad((mode >> 6) & 7, suid, 's', 'S');
    let g = triad((mode >> 3) & 7, sgid, 's', 'S');
    let o = triad(mode & 7, sticky, 't', 'T');
    u.into_iter().chain(g).chain(o).collect()
}

fn describe_rwx(bits: u16) -> String {
    let sym = format!(
        "{}{}{}",
        if bits & 4 != 0 { 'r' } else { '-' },
        if bits & 2 != 0 { 'w' } else { '-' },
        if bits & 1 != 0 { 'x' } else { '-' },
    );
    let mut names = Vec::new();
    if bits & 4 != 0 {
        names.push(tr_dev("Read", "读"));
    }
    if bits & 2 != 0 {
        names.push(tr_dev("Write", "写"));
    }
    if bits & 1 != 0 {
        names.push(tr_dev("Execute", "执行"));
    }
    let desc = if names.is_empty() {
        tr_dev("None", "无权限").to_string()
    } else {
        names.join(", ")
    };
    format!("{sym} ({bits}) · {desc}")
}

fn clause_rwx(bits: u16) -> String {
    let mut s = String::new();
    if bits & 4 != 0 {
        s.push('r');
    }
    if bits & 2 != 0 {
        s.push('w');
    }
    if bits & 1 != 0 {
        s.push('x');
    }
    s
}

/// Unix 权限计算器：支持八进制（`755`/`4755`）、符号串（`rwxr-xr-x`）和 `chmod` 子句（`u=rwx,go=rx`）。
pub fn chmod_output(input: &str) -> Result<Output> {
    if input.trim().is_empty() {
        return Ok(Output::default());
    }
    let mode = parse_chmod_mode(input)?;
    let sp = (mode >> 9) & 7;
    let u = (mode >> 6) & 7;
    let g = (mode >> 3) & 7;
    let o = mode & 7;

    let octal = if sp > 0 {
        format!("{sp}{u}{g}{o}")
    } else {
        format!("{u}{g}{o}")
    };
    let octal4 = format!("{sp}{u}{g}{o}");
    let symbolic = format_chmod_symbolic(mode);
    let cmd = format!("chmod {octal} <path>");

    let mut clause_parts = vec![
        format!("u={}", clause_rwx(u)),
        format!("g={}", clause_rwx(g)),
        format!("o={}", clause_rwx(o)),
    ];
    if sp & 4 != 0 {
        clause_parts.push("u+s".into());
    }
    if sp & 2 != 0 {
        clause_parts.push("g+s".into());
    }
    if sp & 1 != 0 {
        clause_parts.push("+t".into());
    }
    let clause = clause_parts.join(",");

    let mut sp_names = Vec::new();
    if sp & 4 != 0 {
        sp_names.push("SUID (4)");
    }
    if sp & 2 != 0 {
        sp_names.push("SGID (2)");
    }
    if sp & 1 != 0 {
        sp_names.push("Sticky (1)");
    }
    let sp_text = if sp_names.is_empty() {
        tr_dev("None (0)", "无 (0)").to_string()
    } else {
        sp_names.join(" · ")
    };

    let binary = if sp > 0 {
        format!("{sp:03b} {u:03b} {g:03b} {o:03b}")
    } else {
        format!("{u:03b} {g:03b} {o:03b}")
    };

    let mut rows = vec![
        Row::kv(tr_dev("Octal", "八进制"), octal.clone())
            .primary()
            .tag(format!("0{octal4}"), Tone::Muted),
        Row::kv(tr_dev("Symbolic", "符号表示"), symbolic.clone()),
        Row::kv(tr_dev("Command", "chmod 命令"), cmd),
        Row::kv(tr_dev("Symbolic Clause", "符号子句"), clause),
        Row::kv(tr_dev("Owner (u)", "所有者 (u)"), describe_rwx(u)),
        Row::kv(tr_dev("Group (g)", "所属组 (g)"), describe_rwx(g)),
        Row::kv(tr_dev("Other (o)", "其他人 (o)"), describe_rwx(o)),
    ];
    let mut sp_row = Row::kv(tr_dev("Special Bits", "特殊权限位"), sp_text);
    if sp > 0 {
        sp_row = sp_row.tone(Tone::Warn);
    }
    rows.push(sp_row);
    rows.push(Row::kv(tr_dev("Binary", "二进制位"), binary));

    let world_writable = (o & 2) != 0 && (sp & 1) == 0;
    let (tone, banner) = if world_writable {
        (
            Tone::Warn,
            if crate::i18n::current() == crate::i18n::Lang::ZhCn {
                format!("{octal} ({symbolic}) · 注意：其他人可写")
            } else {
                format!("{octal} ({symbolic}) · Warning: world-writable")
            },
        )
    } else if (sp & 6) != 0 {
        (
            Tone::Warn,
            if crate::i18n::current() == crate::i18n::Lang::ZhCn {
                format!("{octal} ({symbolic}) · 含 SUID/SGID 特殊权限")
            } else {
                format!("{octal} ({symbolic}) · SUID/SGID special bit set")
            },
        )
    } else {
        (Tone::Good, format!("{octal} ({symbolic})"))
    };

    Ok(Output::kv(rows, RowFmt::Colon).verdict(tone, banner))
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn json_fmt() {
        assert_eq!(
            json("{\"b\":1,\"a\":[1,2]}", true, "2", false).unwrap(),
            "{\"b\":1,\"a\":[1,2]}"
        );
        assert_eq!(
            json("{\"b\":1,\"a\":2}", true, "2", true).unwrap(),
            "{\"a\":2,\"b\":1}"
        );
        assert_eq!(
            json("{\"a\":1}", false, "4", false).unwrap(),
            "{\n    \"a\": 1\n}"
        );
        let e = json("{\"a\":}", false, "2", false).unwrap_err().to_string();
        assert!(e.contains('1'), "{e}");
    }
    #[test]
    fn types() {
        let ts = json_ts(r#"{"id":1,"name":"x","tags":["a"],"owner":{"login":"y"},"items":[{"n":1},{"m":true}]}"#, "User").unwrap();
        assert!(
            ts.contains("export interface User {")
                && ts.contains("owner: UserOwner;")
                && ts.contains("tags: string[];"),
            "{ts}"
        );
        assert!(ts.contains("n: number;") && ts.contains("m: boolean;"));
        let go = json_to_go(
            r#"{"user_id":1,"score":1.5,"tags":["a"],"profile":{"home_url":"x"}}"#,
            "Root",
        )
        .unwrap();
        assert!(
            go.contains("UserID")
                && go.contains("float64")
                && go.contains("[]string")
                && go.contains("HomeURL")
                && go.contains("`json:\"home_url\"`"),
            "{go}"
        );
        let j = go_to_json("type A struct {\n Name string `json:\"name\"`\n Age int `json:\"age,omitempty\"`\n Skip int `json:\"-\"`\n B B\n}\ntype B struct {\n X []bool `json:\"x\"`\n}").unwrap();
        let v: Value = serde_json::from_str(&j).unwrap();
        assert_eq!(v["name"], "");
        assert_eq!(v["age"], 0);
        assert!(v.get("Skip").is_none());
        assert_eq!(v["B"]["x"][0], false);
    }
    #[test]
    fn formatters() {
        let s = sql("select a,b from t where x=1", false, true);
        assert!(s.contains("SELECT") && s.contains('\n'));
        assert_eq!(
            sql(
                "select  a ,\n b -- c\n from t where s = 'a  b'",
                true,
                false
            ),
            "select a, b from t where s = 'a  b'"
        );
        let c = css("a,b{color:red;margin:0 auto}/*x*/ .c{top:0}", false);
        assert!(
            c.contains("a,\nb {\n  color: red;\n  margin: 0 auto;\n}"),
            "{c}"
        );
        assert_eq!(
            css("a { color : red ; }\n/* c */ .b { x: 'a b' }", true),
            "a{color:red}.b{x:'a b'}"
        );
        let h = html("<div><p>Hi <b>x</b></p><br><pre>  a\n b</pre></div>", false);
        assert!(
            h.contains("<div>\n  <p>\n    Hi") && h.contains("<pre>  a\n b</pre>"),
            "{h}"
        );
        assert_eq!(
            html("<div>\n  <p> a  b </p>\n</div><!-- c -->", true),
            "<div><p> a b </p></div>"
        );
    }
    #[test]
    fn crons() {
        use chrono::TimeZone;
        let now = chrono::Local
            .with_ymd_and_hms(2026, 1, 1, 0, 0, 30)
            .unwrap();
        let r = cron_next("*/15 * * * *", 3, now).unwrap();
        assert!(
            r.contains("2026-01-01 00:15:00") && r.contains("2026-01-01 00:45:00"),
            "{r}"
        );
        assert!(cron_next("61 * * * *", 3, now).is_err());
    }
    #[test]
    fn names_colors_radix() {
        assert_eq!(
            split_words("parseHTTPResponse_code"),
            ["parse", "HTTP", "Response", "code"]
        );
        let n = naming("user name");
        assert!(
            n.contains("userName")
                && n.contains("UserName")
                && n.contains("USER_NAME")
                && n.contains("user-name")
        );
        let (s, c) = color("#3b82f6").unwrap();
        assert_eq!(c, [0x3b, 0x82, 0xf6, 255]);
        assert!(
            s.contains("rgb(59, 130, 246)") && s.contains("hsl(217, 91%, 60%)"),
            "{s}"
        );
        assert_eq!(color("rgb(255, 0, 0)").unwrap().1, [255, 0, 0, 255]);
        assert_eq!(color("hsl(120, 100%, 50%)").unwrap().1, [0, 255, 0, 255]);
        assert_eq!(color("#f008").unwrap().1, [255, 0, 0, 0x88]);
        assert!(color("nope").is_err());
        let r = radix("0xff", "auto").unwrap();
        assert!(r.contains("BIN  11111111") && r.contains("DEC  255") && r.contains("OCT  377"));
        assert!(radix("102", "2").is_err());
        assert!(radix("-10", "10").unwrap().contains("BIN  -1010"));
    }

    #[test]
    fn html_utf8_and_turkish_i_safe() {
        let zh = html("<p>你好</p>", false);
        assert!(zh.contains("<p>\n  你好\n</p>"), "{zh}");
        let lead = html("你好<b>世界</b>", false);
        assert!(lead.contains("你好") && lead.contains("世界"), "{lead}");
        // Turkish capital dotted I (U+0130) expands from 2 to 3 UTF-8 bytes when lowercased.
        let tr = html("<script>var s = \"İstanbul\";</SCRIPT><p>ok</p>", false);
        assert!(tr.contains("İstanbul") && tr.contains("<p>\n  ok\n</p>"), "{tr}");
    }

    #[test]
    fn radix_prefix_stripping_respects_base() {
        // Hex "0b" must parse as 11, NOT strip "0b"
        let r = radix("0b", "16").unwrap();
        assert!(r.contains("DEC  11\n"), "{r}");
        let r2 = radix("0b10", "16").unwrap();
        assert!(r2.contains("DEC  2832\n"), "{r2}");
        // Explicit base 16 still strips 0x
        assert!(radix("0xff", "16").unwrap().contains("DEC  255\n"));
        // Explicit base 2 strips 0b
        assert!(radix("0b1010", "2").unwrap().contains("DEC  10\n"));
        // Explicit base 8 strips 0o
        assert!(radix("0o77", "8").unwrap().contains("DEC  63\n"));
        // Base 36 must not strip 0x or 0b (0x10_36 = 33*36^2 + 1*36 = 42804)
        assert!(radix("0x10", "36").unwrap().contains("DEC  42804\n"));
        assert!(radix("0b10", "36").unwrap().contains("DEC  14292\n"));
    }

    #[test]
    fn json_go_dedup_css_nested_and_color_alpha() {
        let go = json_to_go(
            r#"{"a":{"meta":{"x":1}},"b":{"meta":{"y":"s"}}}"#,
            "Root",
        )
        .unwrap();
        assert!(go.contains("type Meta struct"), "{go}");
        assert!(go.contains("type Meta2 struct"), "{go}");
        assert_eq!(go.matches("type Meta struct").count(), 1, "{go}");

        let c = css(
            "@media (max-width: 600px) { a:hover { color: red; background: url(https://a.b/c.png); } }",
            false,
        );
        assert!(c.contains("a:hover {"), "{c}");
        assert!(c.contains("color: red;"), "{c}");
        assert!(c.contains("https://a.b/c.png"), "{c}");

        let (s_hi, c_hi) = color("rgba(255, 0, 0, 2.0)").unwrap();
        assert_eq!(c_hi, [255, 0, 0, 255]);
        assert!(!s_hi.contains("2.00"), "{s_hi}");
        let (s_lo, c_lo) = color("rgba(255, 0, 0, -0.5)").unwrap();
        assert_eq!(c_lo, [255, 0, 0, 0]);
        assert!(s_lo.contains("rgba(255, 0, 0, 0.00)"), "{s_lo}");
    }

    #[test]
    fn jwt_decode_and_hs256_verify() {
        use base64::Engine as _;
        use chrono::TimeZone as _;
        use hmac::{Hmac, Mac};

        let b64u = |b: &[u8]| base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(b);
        let h = b64u(br#"{"alg":"HS256","typ":"JWT"}"#);
        let p = b64u(br#"{"sub":"alice","iss":"shellax","iat":1700000000,"nbf":1700000000,"exp":1700003600}"#);
        let signing = format!("{h}.{p}");
        let mut mac = <Hmac<sha2::Sha256> as Mac>::new_from_slice(b"my-secret").unwrap();
        mac.update(signing.as_bytes());
        let sig = b64u(&mac.finalize().into_bytes());
        let token = format!("Bearer {signing}.{sig}");

        let now_valid = chrono::Utc.timestamp_opt(1_700_001_000, 0).unwrap();
        let o = jwt_output(&token, "my-secret", now_valid).unwrap();
        assert_eq!(o.verdict.as_ref().unwrap().tone, Tone::Good);
        assert!(o.text.contains("alice") && o.text.contains("HS256"), "{}", o.text);

        let bad_sig = jwt_output(&token, "wrong-secret", now_valid).unwrap();
        assert_eq!(bad_sig.verdict.as_ref().unwrap().tone, Tone::Danger);

        let now_expired = chrono::Utc.timestamp_opt(1_700_010_000, 0).unwrap();
        let exp = jwt_output(&token, "my-secret", now_expired).unwrap();
        assert_eq!(exp.verdict.as_ref().unwrap().tone, Tone::Danger);

        let now_early = chrono::Utc.timestamp_opt(1_699_999_000, 0).unwrap();
        let early = jwt_output(&token, "", now_early).unwrap();
        assert_eq!(early.verdict.as_ref().unwrap().tone, Tone::Warn);

        assert!(jwt_output("not-a-jwt", "", now_valid).is_err());
    }

    #[test]
    fn diff_line_and_json_canonical() {
        let o = diff_output("a\nb\nc", "a\nx\nc\nd", "line", false).unwrap();
        assert_eq!(o.verdict.as_ref().unwrap().tone, Tone::Accent);
        assert!(o.text.contains("= a") && o.text.contains("- b") && o.text.contains("+ x") && o.text.contains("+ d"), "{}", o.text);

        let same = diff_output("  a  b \n", "a b\n", "line", true).unwrap();
        assert_eq!(same.verdict.as_ref().unwrap().tone, Tone::Good);

        let json_same = diff_output(r#"{"b":2,"a":1}"#, r#"{"a":1,"b":2}"#, "json", false).unwrap();
        assert_eq!(json_same.verdict.as_ref().unwrap().tone, Tone::Good);

        let json_diff = diff_output(r#"{"a":1}"#, r#"{"a":2}"#, "json", false).unwrap();
        assert!(json_diff.text.contains("-   \"a\": 1") && json_diff.text.contains("+   \"a\": 2"), "{}", json_diff.text);
    }

    #[test]
    fn yaml_json_toml_conversions() {
        let j = yaml_json_output("name: shellax\nport: 22\n", "auto", "json", false).unwrap();
        let v: Value = serde_json::from_str(&j.text).unwrap();
        assert_eq!(v["name"], "shellax");
        assert_eq!(v["port"], 22);

        let y = yaml_json_output(r#"{"host":"127.0.0.1","ok":true}"#, "auto", "yaml", true).unwrap();
        assert!(y.text.contains("host:") && y.text.contains("ok: true"), "{}", y.text);

        let tml = yaml_json_output(r#"{"server":{"port":8080}}"#, "json", "toml", true).unwrap();
        assert!(tml.text.contains("[server]") && tml.text.contains("port = 8080"), "{}", tml.text);

        let from_tml = yaml_json_output("[server]\nhost = \"localhost\"\nport = 443\n", "auto", "json", false).unwrap();
        let vt: Value = serde_json::from_str(&from_tml.text).unwrap();
        assert_eq!(vt["server"]["host"], "localhost");
        assert_eq!(vt["server"]["port"], 443);

        // TOML rejects null and top-level arrays
        assert!(yaml_json_output(r#"{"a":null}"#, "json", "toml", true).is_err());
        assert!(yaml_json_output("[1,2,3]", "json", "toml", true).is_err());
    }

    #[test]
    fn chmod_conversions() {
        let o = chmod_output("755").unwrap();
        assert_eq!(o.verdict.as_ref().unwrap().tone, Tone::Good);
        assert!(o.text.contains("rwxr-xr-x") && o.text.contains("chmod 755 <path>"), "{}", o.text);

        let suid = chmod_output("4755").unwrap();
        assert_eq!(suid.verdict.as_ref().unwrap().tone, Tone::Warn);
        assert!(suid.text.contains("rwsr-xr-x") && suid.text.contains("SUID"), "{}", suid.text);

        let sticky = chmod_output("1777").unwrap();
        assert_eq!(sticky.verdict.as_ref().unwrap().tone, Tone::Good);
        assert!(sticky.text.contains("rwxrwxrwt") && sticky.text.contains("Sticky"), "{}", sticky.text);

        let ww = chmod_output("777").unwrap();
        assert_eq!(ww.verdict.as_ref().unwrap().tone, Tone::Warn);

        let from_sym = chmod_output("-rw-r--r--").unwrap();
        assert!(from_sym.rows[0].value == "644", "{}", from_sym.text);

        let from_clause = chmod_output("u=rwx,go=rx").unwrap();
        assert!(from_clause.rows[0].value == "755", "{}", from_clause.text);

        assert!(chmod_output("999").is_err());
        assert!(chmod_output("invalid").is_err());
    }
}
