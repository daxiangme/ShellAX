//! Completion candidates from keywords and the schema loaded in the tree.
use std::collections::HashMap;

use super::lex::{self, Tok};

#[derive(Debug, Clone, Default)]
pub struct Schema {
    pub tables: Vec<String>,
    /// Lower-cased table name -> columns (filled for tables whose columns were loaded).
    pub columns: HashMap<String, Vec<String>>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    Keyword,
    Table,
    Column,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Item {
    pub label: String,
    pub kind: Kind,
    pub detail: String,
}

fn unquote(s: &str) -> String {
    s.trim_matches(|c| c == '`' || c == '"' || c == '[' || c == ']')
        .to_string()
}

/// Clamp `i` to `<= s.len()` and walk back to a valid UTF-8 char boundary.
pub fn clamp_char_boundary(s: &str, mut i: usize) -> usize {
    i = i.min(s.len());
    while i > 0 && !s.is_char_boundary(i) {
        i -= 1;
    }
    i
}

/// Word prefix before `offset` and its `qualifier.` if any.
pub fn word_at(s: &str, offset: usize) -> (String, Option<String>) {
    let offset = clamp_char_boundary(s, offset);
    let before = &s[..offset];
    let w0 = before
        .trim_end_matches(|c: char| c.is_alphanumeric() || c == '_')
        .len();
    let prefix = before[w0..].to_string();
    let qual = before[..w0]
        .strip_suffix('.')
        .map(|q| {
            let qs = q
                .trim_end_matches(|c: char| c.is_alphanumeric() || c == '_' || c == '`' || c == '"')
                .len();
            unquote(&q[qs..])
        })
        .filter(|q| !q.is_empty());
    (prefix, qual)
}

/// Byte range of the identifier prefix immediately before `offset` to replace on completion.
pub fn replace_range(s: &str, offset: usize) -> std::ops::Range<usize> {
    let offset = clamp_char_boundary(s, offset);
    let w0 = s[..offset]
        .trim_end_matches(|c: char| c.is_alphanumeric() || c == '_')
        .len();
    w0..offset
}

/// First case-insensitive byte range in `label` matching `prefix`, for popup highlighting.
pub fn match_range(label: &str, prefix: &str) -> Option<std::ops::Range<usize>> {
    if label.is_empty() || prefix.is_empty() {
        return None;
    }
    if label.is_ascii() && prefix.is_ascii() {
        return label
            .as_bytes()
            .windows(prefix.len())
            .position(|w| w.eq_ignore_ascii_case(prefix.as_bytes()))
            .map(|p| p..p + prefix.len());
    }
    let orig: Vec<(usize, usize, char)> = label
        .char_indices()
        .map(|(s, ch)| (s, s + ch.len_utf8(), ch))
        .collect();
    let mut lower = Vec::with_capacity(orig.len());
    let mut origin_ix = Vec::with_capacity(orig.len());
    for (i, &(_, _, ch)) in orig.iter().enumerate() {
        for lc in ch.to_lowercase() {
            lower.push(lc);
            origin_ix.push(i);
        }
    }
    let p_chars: Vec<char> = prefix.chars().flat_map(char::to_lowercase).collect();
    let plen = p_chars.len();
    if plen == 0 || plen > lower.len() {
        return None;
    }
    let pos = lower.windows(plen).position(|w| w == p_chars.as_slice())?;
    let s = orig[origin_ix[pos]].0;
    let e = orig[origin_ix[pos + plen - 1]].1;
    Some(s..e)
}

/// Tables named after FROM / JOIN / UPDATE / INTO in `stmt`, with their aliases.
pub fn table_refs(stmt: &str) -> Vec<(String, Option<String>)> {
    let toks: Vec<(String, Tok)> = lex::tokens(stmt)
        .into_iter()
        .filter(|(_, t)| !matches!(t, Tok::Space | Tok::Comment))
        .map(|(r, t)| (stmt[r].to_string(), t))
        .collect();
    let mut out = vec![];
    let mut i = 0;
    while i < toks.len() {
        let kw = toks[i].0.to_ascii_uppercase();
        if matches!(kw.as_str(), "FROM" | "JOIN" | "UPDATE" | "INTO")
            || (kw == "," && out.len() > 0)
        {
            let mut j = i + 1;
            // schema.table → table
            let mut name = None;
            while j < toks.len() && matches!(toks[j].1, Tok::Ident | Tok::Quoted) {
                name = Some(unquote(&toks[j].0));
                if toks.get(j + 1).is_some_and(|t| t.0 == ".") {
                    j += 2;
                } else {
                    j += 1;
                    break;
                }
            }
            if let Some(n) = name {
                let mut alias = None;
                if toks.get(j).is_some_and(|t| t.0.eq_ignore_ascii_case("AS")) {
                    j += 1;
                }
                if let Some(t) = toks
                    .get(j)
                    .filter(|t| matches!(t.1, Tok::Ident | Tok::Quoted))
                {
                    alias = Some(unquote(&t.0));
                    j += 1;
                }
                out.push((n, alias));
                i = j;
                continue;
            }
        }
        i += 1;
    }
    out
}

fn matches(label: &str, prefix: &str) -> Option<u8> {
    let (l, p) = (label.to_lowercase(), prefix.to_lowercase());
    if l.starts_with(&p) {
        Some(0)
    } else if p.len() >= 2 && l.contains(&p) {
        Some(1)
    } else {
        None
    }
}

pub fn suggest(text: &str, offset: usize, schema: &Schema) -> Vec<Item> {
    let (prefix, qual) = word_at(text, offset);
    let stmt = &text[lex::statement_at(text, offset)];
    let refs = table_refs(stmt);
    let cols_of = |t: &str| {
        schema
            .columns
            .get(&t.to_lowercase())
            .cloned()
            .unwrap_or_default()
    };
    let mut items: Vec<(u8, u8, Item)> = vec![];
    if let Some(q) = qual {
        let table = refs
            .iter()
            .find(|(t, a)| {
                a.as_deref().is_some_and(|a| a.eq_ignore_ascii_case(&q))
                    || t.eq_ignore_ascii_case(&q)
            })
            .map(|(t, _)| t.clone())
            .unwrap_or(q);
        for c in cols_of(&table) {
            if let Some(r) = matches(&c, &prefix) {
                items.push((
                    r,
                    0,
                    Item {
                        label: c,
                        kind: Kind::Column,
                        detail: table.clone(),
                    },
                ));
            }
        }
    } else {
        if prefix.is_empty() {
            return vec![];
        }
        for (t, _) in &refs {
            for c in cols_of(t) {
                if let Some(r) = matches(&c, &prefix) {
                    items.push((
                        r,
                        0,
                        Item {
                            label: c,
                            kind: Kind::Column,
                            detail: t.clone(),
                        },
                    ));
                }
            }
        }
        for t in &schema.tables {
            if let Some(r) = matches(t, &prefix) {
                items.push((
                    r,
                    1,
                    Item {
                        label: t.clone(),
                        kind: Kind::Table,
                        detail: String::new(),
                    },
                ));
            }
        }
        for k in lex::KEYWORDS {
            if let Some(0) = matches(k, &prefix) {
                items.push((
                    0,
                    2,
                    Item {
                        label: k.to_string(),
                        kind: Kind::Keyword,
                        detail: String::new(),
                    },
                ));
            }
        }
    }
    items.sort_by(|a, b| {
        (a.0, a.1, a.2.label.len(), &a.2.label).cmp(&(b.0, b.1, b.2.label.len(), &b.2.label))
    });
    let mut seen = std::collections::HashSet::new();
    items
        .into_iter()
        .map(|x| x.2)
        .filter(|i| seen.insert((i.label.clone(), i.kind as u8)))
        .filter(|i| !i.label.eq_ignore_ascii_case(&prefix) || i.kind != Kind::Keyword)
        .take(60)
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn schema() -> Schema {
        let mut s = Schema {
            tables: vec!["users".into(), "orders".into()],
            ..Default::default()
        };
        s.columns.insert(
            "users".into(),
            vec!["id".into(), "name".into(), "email".into()],
        );
        s.columns.insert(
            "orders".into(),
            vec!["id".into(), "user_id".into(), "total".into()],
        );
        s
    }

    #[test]
    fn suggests() {
        let q = "select u.na from users u join orders o on o.";
        assert_eq!(word_at(q, 11), ("na".into(), Some("u".into())));
        assert_eq!(
            table_refs(q),
            vec![
                ("users".into(), Some("u".into())),
                ("orders".into(), Some("o".into()))
            ]
        );
        let l: Vec<String> = suggest(q, 11, &schema())
            .into_iter()
            .map(|i| i.label)
            .collect();
        assert_eq!(l, vec!["name"]);
        let l: Vec<String> = suggest(q, q.len(), &schema())
            .into_iter()
            .map(|i| i.label)
            .collect();
        assert_eq!(l, vec!["id", "total", "user_id"]);
        let q2 = "select * from us";
        assert_eq!(suggest(q2, q2.len(), &schema())[0].label, "users");
        let q3 = "sel";
        assert_eq!(suggest(q3, 3, &schema())[0].label, "SELECT");
        let q4 = "select tot from public.orders";
        assert_eq!(suggest(q4, 10, &schema())[0].label, "total");
    }

    #[test]
    fn replace_range_and_match_range() {
        let q = "select * from T_REPORT_";
        let r = replace_range(q, q.len());
        assert_eq!(r, 14..23);
        let mut replaced = q.to_string();
        replaced.replace_range(r, "T_REPORT_EVENT_OUTBOX");
        assert_eq!(replaced, "select * from T_REPORT_EVENT_OUTBOX");

        let q_dot = "select u.";
        assert_eq!(replace_range(q_dot, q_dot.len()), 9..9);

        let q_qual = "select u.na";
        assert_eq!(replace_range(q_qual, q_qual.len()), 9..11);

        let q_utf8 = "-- 查询\nselect * from T_REPORT_";
        let r_utf8 = replace_range(q_utf8, q_utf8.len());
        assert_eq!(&q_utf8[r_utf8], "T_REPORT_");
        // Clamping inside a multi-byte char boundary doesn't panic.
        assert_eq!(clamp_char_boundary(q_utf8, 4), 3);

        assert_eq!(match_range("select", "se"), Some(0..2));
        assert_eq!(match_range("T_REPORT_SEAL", "T_REPORT_"), Some(0..9));
        assert_eq!(match_range("T_REPORT_SEAL", "t_report_"), Some(0..9));
        assert_eq!(match_range("T_REPORT_SEAL", "se"), Some(9..11));
        assert_eq!(match_range("用户_名称", "名称"), Some(7..13));
        assert_eq!(match_range("T_REPORT_SEAL", ""), None);
        assert_eq!(match_range("", "se"), None);
    }
}
