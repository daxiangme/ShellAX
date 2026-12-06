//! 日期时间工具。
use std::collections::HashSet;
use std::sync::OnceLock;

use anyhow::{anyhow, bail, Result};
use chrono::{DateTime, Datelike, Duration, Local, NaiveDate, NaiveDateTime, TimeZone, Utc};

use super::{rows_text, Args, Output, OutKind, Row, RowFmt, Tone};
use crate::i18n::{t, tf};

/// 解析常见日期时间写法（本地时区）。
pub fn parse_dt(s: &str) -> Option<DateTime<Local>> {
    let s = s.trim();
    if s.is_empty() {
        return None;
    }
    if let Ok(d) = DateTime::parse_from_rfc3339(s) {
        return Some(d.with_timezone(&Local));
    }
    if let Ok(d) = DateTime::parse_from_rfc2822(s) {
        return Some(d.with_timezone(&Local));
    }
    let s2 = s
        .replace(['/', '.'], "-")
        .replace('T', " ")
        .replace(['年', '月'], "-")
        .replace('日', " ")
        .trim()
        .to_string();
    for f in [
        "%Y-%m-%d %H:%M:%S%.f",
        "%Y-%m-%d %H:%M:%S",
        "%Y-%m-%d %H:%M",
        "%Y%m%d %H%M%S",
        "%Y%m%d%H%M%S",
    ] {
        if let Ok(n) = NaiveDateTime::parse_from_str(&s2, f) {
            return Local.from_local_datetime(&n).earliest();
        }
    }
    for f in ["%Y-%m-%d", "%Y%m%d"] {
        if let Ok(d) = NaiveDate::parse_from_str(&s2, f) {
            return Local
                .from_local_datetime(&d.and_hms_opt(0, 0, 0)?)
                .earliest();
        }
    }
    None
}

pub fn parse_date(s: &str) -> Option<NaiveDate> {
    parse_dt(s).map(|d| d.date_naive())
}

/// 数字时间戳 → 时间：按位数判断秒 / 毫秒 / 微秒 / 纳秒。
pub fn from_ts(n: i64) -> Option<DateTime<Utc>> {
    let a = n.unsigned_abs();
    if a < 100_000_000_000 {
        Utc.timestamp_opt(n, 0).single()
    } else if a < 100_000_000_000_000 {
        Utc.timestamp_millis_opt(n).single()
    } else if a < 100_000_000_000_000_000 {
        let secs = n.div_euclid(1_000_000);
        let micros = n.rem_euclid(1_000_000) as u32;
        Utc.timestamp_opt(secs, micros * 1_000).single()
    } else {
        let secs = n.div_euclid(1_000_000_000);
        let nanos = n.rem_euclid(1_000_000_000) as u32;
        Utc.timestamp_opt(secs, nanos).single()
    }
}

/// 一个时间点的各种写法；本地时间为主结果。
fn describe_rows(d: DateTime<Local>) -> Vec<Row> {
    let wd = [
        "tools.wd_mon",
        "tools.wd_tue",
        "tools.wd_wed",
        "tools.wd_thu",
        "tools.wd_fri",
        "tools.wd_sat",
        "tools.wd_sun",
    ][d.weekday().num_days_from_monday() as usize];
    vec![
        Row::kv(t("tools.ts_s"), d.timestamp().to_string()),
        Row::kv(t("tools.ts_ms"), d.timestamp_millis().to_string()),
        Row::kv(
            t("tools.ts_local"),
            format!("{} {}", d.format("%Y-%m-%d %H:%M:%S"), t(wd)),
        )
        .primary(),
        Row::kv(
            "UTC",
            d.with_timezone(&Utc)
                .format("%Y-%m-%d %H:%M:%S")
                .to_string(),
        ),
        Row::kv("ISO 8601", d.to_rfc3339()),
        Row::kv("RFC 2822", d.to_rfc2822()),
        Row::kv(
            t("tools.ts_week"),
            tf(
                "tools.ts_week_v",
                &[
                    ("y", &d.iso_week().year()),
                    ("w", &d.iso_week().week()),
                    ("d", &d.ordinal()),
                ],
            ),
        ),
    ]
}

pub fn timestamp(s: &str, now: DateTime<Local>) -> Result<String> {
    Ok(rows_text(&timestamp_rows(s, now)?, RowFmt::Colon))
}

pub fn timestamp_rows(s: &str, now: DateTime<Local>) -> Result<Vec<Row>> {
    let s = s.trim();
    if s.is_empty() {
        return Ok(describe_rows(now));
    }
    if let Ok(n) = s.parse::<i64>() {
        let d = from_ts(n).ok_or_else(|| anyhow!(t("tools.err_ts")))?;
        return Ok(describe_rows(d.with_timezone(&Local)));
    }
    if let Ok(f) = s.parse::<f64>() {
        if let Some(d) = Utc
            .timestamp_millis_opt((f * 1000.).round() as i64)
            .single()
        {
            return Ok(describe_rows(d.with_timezone(&Local)));
        }
    }
    parse_dt(s)
        .map(describe_rows)
        .ok_or_else(|| anyhow!(tf("tools.err_date", &[("v", &s)])))
}

fn add_months(d: NaiveDateTime, m: i64) -> Option<NaiveDateTime> {
    let total = d.year() as i64 * 12 + d.month0() as i64 + m;
    let (y, mo) = (total.div_euclid(12) as i32, total.rem_euclid(12) as u32 + 1);
    let last = (28..=31)
        .rev()
        .find(|&x| NaiveDate::from_ymd_opt(y, mo, x).is_some())?;
    NaiveDate::from_ymd_opt(y, mo, d.day().min(last)).map(|x| x.and_time(d.time()))
}

pub fn date_calc(a: &Args) -> Result<String> {
    Ok(rows_text(&date_calc_rows(a)?, RowFmt::Colon))
}

pub fn date_calc_rows(a: &Args) -> Result<Vec<Row>> {
    let now = Local::now();
    let da = if a.get("a").trim().is_empty() {
        now
    } else {
        parse_dt(a.get("a")).ok_or_else(|| anyhow!(tf("tools.err_date", &[("v", &a.get("a"))])))?
    };
    if a.get("mode") == "add" {
        let n = a.num("n")?.round() as i64;
        let base = da.naive_local();
        let r = match a.get("unit") {
            "week" => Duration::try_weeks(n).and_then(|d| base.checked_add_signed(d)),
            "month" => add_months(base, n),
            "year" => n.checked_mul(12).and_then(|m| add_months(base, m)),
            "hour" => Duration::try_hours(n).and_then(|d| base.checked_add_signed(d)),
            _ => Duration::try_days(n).and_then(|d| base.checked_add_signed(d)),
        }
        .ok_or_else(|| anyhow!(t("tools.err_range")))?;
        let r = Local
            .from_local_datetime(&r)
            .earliest()
            .ok_or_else(|| anyhow!(t("tools.err_range")))?;
        return Ok(describe_rows(r));
    }
    let db = if a.get("b").trim().is_empty() {
        now
    } else {
        parse_dt(a.get("b")).ok_or_else(|| anyhow!(tf("tools.err_date", &[("v", &a.get("b"))])))?
    };
    let (x, y) = if da <= db { (da, db) } else { (db, da) };
    let dur = y - x;
    // 整月数
    let mut months = (y.year() - x.year()) as i64 * 12 + y.month() as i64 - x.month() as i64;
    if add_months(x.naive_local(), months).is_some_and(|m| m > y.naive_local()) {
        months -= 1;
    }
    let workdays = count_workdays(x.date_naive(), dur.num_days());
    Ok(vec![
        Row::item(tf("tools.diff_days", &[("n", &dur.num_days())])).primary(),
        Row::item(tf(
            "tools.diff_weeks",
            &[("w", &(dur.num_days() / 7)), ("d", &(dur.num_days() % 7))],
        )),
        Row::item(tf("tools.diff_months", &[("n", &months)])),
        Row::item(tf("tools.diff_hours", &[("n", &dur.num_hours())])),
        Row::item(tf("tools.diff_minutes", &[("n", &dur.num_minutes())])),
        Row::item(tf("tools.diff_seconds", &[("n", &dur.num_seconds())])),
        Row::item(tf("tools.diff_workdays", &[("n", &workdays)])),
    ])
}

/// O(1) 计算从 `start` 起连续 `days` 天中的工作日（周一至周五）天数。
fn count_workdays(start: NaiveDate, days: i64) -> i64 {
    if days <= 0 {
        return 0;
    }
    let full_weeks = days / 7;
    let rem = (days % 7) as u32;
    let start_wd = start.weekday().num_days_from_monday();
    let extra = (0..rem).filter(|i| (start_wd + i) % 7 < 5).count() as i64;
    full_weeks * 5 + extra
}

const MAX_DATE_LIST_DAYS: usize = 3660;

fn date_list(s: &str) -> Result<HashSet<NaiveDate>> {
    let mut set = HashSet::new();
    for w in s.split(|c: char| c.is_whitespace() || c == ',' || c == '，' || c == ';') {
        if w.is_empty() {
            continue;
        }
        // 支持区间 2026-10-01~2026-10-07
        if let Some((a, b)) = w.split_once(['~', '～']) {
            let (a, b) = (
                parse_date(a).ok_or_else(|| anyhow!(tf("tools.err_date", &[("v", &a)])))?,
                parse_date(b).ok_or_else(|| anyhow!(tf("tools.err_date", &[("v", &b)])))?,
            );
            if a <= b {
                let span = (b - a).num_days() + 1;
                if span as usize > MAX_DATE_LIST_DAYS || set.len() + span as usize > MAX_DATE_LIST_DAYS {
                    bail!(t("tools.err_range"));
                }
                let mut d = a;
                while d <= b {
                    set.insert(d);
                    d += Duration::days(1);
                }
            }
        } else {
            if set.len() >= MAX_DATE_LIST_DAYS {
                bail!(t("tools.err_range"));
            }
            set.insert(parse_date(w).ok_or_else(|| anyhow!(tf("tools.err_date", &[("v", &w)])))?);
        }
    }
    Ok(set)
}

pub fn is_workday(d: NaiveDate, holidays: &[NaiveDate], extra: &[NaiveDate]) -> bool {
    if extra.contains(&d) {
        return true;
    }
    if holidays.contains(&d) {
        return false;
    }
    d.weekday().num_days_from_monday() < 5
}

fn is_workday_set(d: NaiveDate, holidays: &HashSet<NaiveDate>, extra: &HashSet<NaiveDate>) -> bool {
    if extra.contains(&d) {
        return true;
    }
    if holidays.contains(&d) {
        return false;
    }
    d.weekday().num_days_from_monday() < 5
}

pub fn workday(a: &Args) -> Result<String> {
    Ok(rows_text(&workday_rows(a)?, RowFmt::Colon))
}

pub fn workday_rows(a: &Args) -> Result<Vec<Row>> {
    let start = if a.get("start").trim().is_empty() {
        Local::now().date_naive()
    } else {
        parse_date(a.get("start"))
            .ok_or_else(|| anyhow!(tf("tools.err_date", &[("v", &a.get("start"))])))?
    };
    let n = a.num("n")?.round() as i64;
    if n.abs() > 100_000 {
        bail!(t("tools.err_range"));
    }
    let (hol, extra) = (date_list(a.get("holidays"))?, date_list(a.get("workdays"))?);
    let step = if n >= 0 { 1 } else { -1 };
    let mut d = start;
    let mut left = n.abs();
    let mut skipped = 0;
    while left > 0 {
        d += Duration::days(step);
        if is_workday_set(d, &hol, &extra) {
            left -= 1;
        } else {
            skipped += 1;
        }
    }
    let wd = [
        "tools.wd_mon",
        "tools.wd_tue",
        "tools.wd_wed",
        "tools.wd_thu",
        "tools.wd_fri",
        "tools.wd_sat",
        "tools.wd_sun",
    ][d.weekday().num_days_from_monday() as usize];
    Ok(vec![
        Row::kv(
            t("tools.wk_result"),
            format!("{} {}", d.format("%Y-%m-%d"), t(wd)),
        )
        .primary(),
        Row::item(tf(
            "tools.wk_calendar",
            &[("n", &(d - start).num_days().abs())],
        )),
        Row::item(tf("tools.wk_skipped", &[("n", &skipped)])),
        Row::kv(
            t("tools.wk_start_is"),
            if is_workday_set(start, &hol, &extra) {
                t("tools.wk_workday")
            } else {
                t("tools.wk_restday")
            },
        ),
    ])
}

/// 单行转换；`None` 表示这一行转换失败。
fn batch_line(
    x: &str,
    mode: &str,
    ms: bool,
    num: &regex::Regex,
    re: &regex::Regex,
) -> Option<String> {
    let is_ts = num.is_match(x);
    if (mode == "to_date" || (mode == "auto" && is_ts)) && is_ts {
        return x.parse::<i64>().ok().and_then(from_ts).map(|d| {
            d.with_timezone(&Local)
                .format("%Y-%m-%d %H:%M:%S")
                .to_string()
        });
    }
    if mode == "to_date" {
        return None;
    }
    // 行内可能含日志前缀：取第一个能解析的日期时间片段
    let cand = re.find(x).map(|m| m.as_str()).unwrap_or(x);
    parse_dt(cand).map(|d| {
        if ms {
            d.timestamp_millis().to_string()
        } else {
            d.timestamp().to_string()
        }
    })
}

fn batch_regexes() -> (&'static regex::Regex, &'static regex::Regex) {
    static RE: OnceLock<(regex::Regex, regex::Regex)> = OnceLock::new();
    let (num, re) = RE.get_or_init(|| {
        (
            regex::Regex::new(r"^-?\d{9,19}$").unwrap(),
            regex::Regex::new(
                r"\d{4}[-/.]\d{1,2}[-/.]\d{1,2}(?:[ T]\d{1,2}:\d{2}(?::\d{2}(?:\.\d+)?)?)?(?:Z|[+-]\d{2}:?\d{2})?",
            )
            .unwrap(),
        )
    });
    (num, re)
}

pub fn batch(s: &str, mode: &str, ms: bool) -> String {
    let (num, re) = batch_regexes();
    s.lines()
        .map(|l| {
            let x = l.trim();
            if x.is_empty() {
                return String::new();
            }
            batch_line(x, mode, ms, num, re).unwrap_or_else(|| format!("{x}  ✗"))
        })
        .collect::<Vec<_>>()
        .join("\n")
}

/// 每个非空输入行一行结果：左侧原文，右侧转换结果，失败的标红。行数过多时返回 `None`，界面退回纯文本。
pub fn batch_rows(s: &str, mode: &str, ms: bool) -> Option<Vec<Row>> {
    const MAX: usize = 300;
    let (num, re) = batch_regexes();
    let lines: Vec<&str> = s
        .lines()
        .map(|l| l.trim())
        .filter(|l| !l.is_empty())
        .collect();
    if lines.is_empty() || lines.len() > MAX {
        return None;
    }
    Some(
        lines
            .into_iter()
            .map(|x| match batch_line(x, mode, ms, num, re) {
                Some(v) => Row::kv(x, v),
                None => Row::kv(x, "✗").tone(Tone::Danger),
            })
            .collect(),
    )
}

/// 单遍完成批量转换，同时生成逐行文本与 KV 行（超过 300 行非空时退回纯文本），避免重复解析。
pub fn batch_output(s: &str, mode: &str, ms: bool) -> Output {
    const MAX: usize = 300;
    let (num, re) = batch_regexes();
    let mut text_lines = Vec::new();
    let mut rows = Vec::new();
    let mut non_empty = 0usize;
    let mut overflow = false;
    for l in s.lines() {
        let x = l.trim();
        if x.is_empty() {
            text_lines.push(String::new());
            continue;
        }
        non_empty += 1;
        let converted = batch_line(x, mode, ms, num, re);
        match converted {
            Some(v) => {
                if !overflow {
                    if non_empty <= MAX {
                        rows.push(Row::kv(x, v.clone()));
                    } else {
                        rows.clear();
                        overflow = true;
                    }
                }
                text_lines.push(v);
            }
            None => {
                if !overflow {
                    if non_empty <= MAX {
                        rows.push(Row::kv(x, "✗").tone(Tone::Danger));
                    } else {
                        rows.clear();
                        overflow = true;
                    }
                }
                text_lines.push(format!("{x}  ✗"));
            }
        }
    }
    let text = text_lines.join("\n");
    if non_empty == 0 || overflow {
        Output::text(text)
    } else {
        Output {
            text,
            kind: OutKind::Kv,
            rows,
            ..Default::default()
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn parse_and_ts() {
        assert!(parse_dt("2026-10-26 12:30:00").is_some());
        assert!(parse_dt("2026/10/26").is_some());
        assert!(parse_dt("2026年10月26日").is_some());
        assert!(parse_dt("2026-10-26T12:30:00Z").is_some());
        assert!(parse_dt("nope").is_none());
        assert_eq!(from_ts(1_700_000_000).unwrap().timestamp(), 1_700_000_000);
        assert_eq!(
            from_ts(1_700_000_000_123).unwrap().timestamp_millis(),
            1_700_000_000_123
        );
        let r = timestamp("1700000000", Local::now()).unwrap();
        assert!(
            r.contains("1700000000000") && r.contains("2023-11-14 22:13:20"),
            "{r}"
        );
        let r = timestamp("2023-11-14T22:13:20Z", Local::now()).unwrap();
        assert!(r.contains(": 1700000000\n"));
    }
    #[test]
    fn calc() {
        let mut a = Args::default();
        a.set("a", "2026-01-31")
            .set("mode", "add")
            .set("n", "1")
            .set("unit", "month");
        assert!(date_calc(&a).unwrap().contains("2026-02-28"));
        a.set("mode", "diff").set("b", "2026-03-02");
        let r = date_calc(&a).unwrap();
        assert!(
            r.contains("30") && r.contains(&tf("tools.diff_months", &[("n", &1)])),
            "{r}"
        );
    }
    #[test]
    fn workdays() {
        let mut a = Args::default();
        // 2026-10-23 是周五
        a.set("start", "2026-10-23").set("n", "1");
        assert!(workday(&a).unwrap().contains("2026-10-26"));
        a.set("holidays", "2026-10-26~2026-10-27")
            .set("workdays", "2026-10-24");
        assert!(workday(&a).unwrap().contains("2026-10-24"));
        a.set("n", "2");
        assert!(workday(&a).unwrap().contains("2026-10-28"));
        a.set("n", "-1").set("holidays", "").set("workdays", "");
        assert!(workday(&a).unwrap().contains("2026-10-22"));
    }
    #[test]
    fn batches() {
        let r = batch(
            "1700000000\n2023-11-14T22:13:20Z\n[INFO] 2023-11-14T22:13:20Z started\nxx",
            "auto",
            false,
        );
        let l: Vec<_> = r.lines().collect();
        assert_eq!(l[1], "1700000000");
        assert_eq!(l[2], "1700000000");
        assert!(l[3].ends_with('✗'));
        assert!(l[0].starts_with("2023-11-1"));
    }

    #[test]
    fn from_ts_no_overflow_and_o1_workdays() {
        // 17-digit timestamps in 9_223_372_036_854_776..10^17 previously overflowed n * 1000
        assert!(from_ts(9_223_372_036_854_776).is_some());
        assert!(from_ts(99_999_999_999_999_999).is_some());
        assert!(from_ts(i64::MAX).is_some());
        // i64::MIN / 1e9 is still valid in chrono; ensure no panic
        let _ = from_ts(i64::MIN);

        // Verify O(1) count_workdays against brute-force across all 7 weekdays and 0..21 days
        let base = NaiveDate::from_ymd_opt(2026, 1, 5).unwrap(); // Monday
        for wd_off in 0..7 {
            let start = base + Duration::days(wd_off);
            for days in 0..=21 {
                let brute = (0..days)
                    .filter(|i| {
                        (start + Duration::days(*i))
                            .weekday()
                            .num_days_from_monday()
                            < 5
                    })
                    .count() as i64;
                assert_eq!(count_workdays(start, days), brute, "wd={wd_off} days={days}");
            }
        }
        // Multi-millennium span finishes instantaneously
        let mut a = Args::default();
        a.set("a", "0001-01-01").set("b", "9999-12-31").set("mode", "diff");
        assert!(date_calc_rows(&a).is_ok());
    }

    #[test]
    fn date_list_range_cap_and_single_pass_batch() {
        assert!(date_list("2000-01-01~2050-01-01").is_err());
        let set = date_list("2026-10-01~2026-10-07").unwrap();
        assert_eq!(set.len(), 7);

        let o = batch_output("1700000000\nbad\n\n", "auto", false);
        assert_eq!(o.kind, OutKind::Kv);
        assert_eq!(o.rows.len(), 2);
        assert_eq!(o.text, batch("1700000000\nbad\n\n", "auto", false));

        // > 300 lines falls back to OutKind::Text in a single pass
        let big = "1700000000\n".repeat(305);
        let o_big = batch_output(&big, "auto", false);
        assert_eq!(o_big.kind, OutKind::Text);
        assert!(o_big.rows.is_empty());
        assert_eq!(o_big.text.lines().count(), 305);
    }
}
