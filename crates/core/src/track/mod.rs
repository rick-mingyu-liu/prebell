//! Rick's watchlist: every filing that matters from a short list of
//! companies (`data/tracked.tsv`), the late-filing notice read by code, and
//! the SEC deadline of each quarterly and annual report. Written by code,
//! with no model. Contract:
//! `docs/superpowers/specs/2026-12-11-watchlist-contract.md`.
//!
//! No cron of its own: an earnings poll queues one `track:check` message
//! (`check`) for the company checked longest ago, behind `TRACK_ENABLED`.

pub mod body;
pub mod check;
pub mod compare;
pub mod figures;
pub mod fiscal;
pub mod notice;
pub mod store;
pub mod summary;

use std::collections::BTreeMap;
use std::sync::OnceLock;

use chrono::{DateTime, Duration, SecondsFormat, Utc};

use crate::earnings::store::EarningsStore;
use crate::schedule::EarningsStep;

const DATA: &str = include_str!("../../data/tracked.tsv");

/// Rows the list may hold: each costs one EDGAR request per check.
pub const MAX_TRACKED: usize = 12;
/// A company is checked again once its last check is this old (the check
/// rides the earnings poll, one company per poll).
pub const CHECK_EVERY_MINUTES: i64 = 15;
/// kv: JSON `{ticker: RFC 3339}`, when each company's last check started.
pub const KV_CHECKED: &str = "track_checked";
/// Filings and period ends this many days back are kept.
pub const LOOKBACK_DAYS: i64 = 400;
/// Deadlines are written for periods that end within this many days.
pub const AHEAD_DAYS: i64 = 100;

/// The company's size class, which sets its deadline rule (`fiscal`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Filer {
    Large,
    Accelerated,
    Other,
}

impl Filer {
    /// The value stored in `tracked_deadlines.filer` and written in the list.
    pub fn code(self) -> &'static str {
        match self {
            Filer::Large => "large",
            Filer::Accelerated => "accelerated",
            Filer::Other => "other",
        }
    }

    fn parse(s: &str) -> Option<Filer> {
        match s {
            "large" => Some(Filer::Large),
            "accelerated" => Some(Filer::Accelerated),
            "other" => Some(Filer::Other),
            _ => None,
        }
    }

    /// EDGAR's `category` for a company in its submissions JSON ("Large
    /// accelerated filer", "Accelerated filer", "Non-accelerated filer",
    /// each sometimes followed by "<br>Smaller reporting company" and the
    /// like). `None` for anything else, so the list's value is used.
    pub fn of_category(category: &str) -> Option<Filer> {
        let first = category
            .split("<br>")
            .next()
            .unwrap_or_default()
            .trim()
            .to_ascii_lowercase();
        match first.as_str() {
            "large accelerated filer" => Some(Filer::Large),
            "accelerated filer" => Some(Filer::Accelerated),
            "non-accelerated filer" => Some(Filer::Other),
            _ => None,
        }
    }
}

/// How the company's fiscal year and quarters end.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Fiscal {
    /// The year ends on the last day of this month; quarters on month ends.
    MonthEnd(u32),
    /// A 52/53-week year ending on the last Sunday of this month; quarters
    /// 13 weeks apart.
    LastSunday(u32),
}

impl Fiscal {
    fn parse(s: &str) -> Option<Fiscal> {
        let (kind, month) = s.split_once(':')?;
        let month: u32 = month.parse().ok().filter(|m| (1..=12).contains(m))?;
        match kind {
            "month-end" => Some(Fiscal::MonthEnd(month)),
            "last-sunday" => Some(Fiscal::LastSunday(month)),
            _ => None,
        }
    }
}

/// One tracked company, from `data/tracked.tsv`.
#[derive(Debug, Clone, PartialEq)]
pub struct Tracked {
    pub ticker: String,
    pub cik: u64,
    /// The list's size class, used when EDGAR's own is not recognised.
    pub filer: Filer,
    pub fiscal: Fiscal,
}

fn ticker_ok(s: &str) -> bool {
    !s.is_empty()
        && s.len() <= 8
        && s.chars()
            .all(|c| c.is_ascii_uppercase() || c.is_ascii_digit() || c == '.')
}

/// The list's rows; an error names the first bad line.
pub fn parse_list(data: &str) -> Result<Vec<Tracked>, String> {
    let mut out: Vec<Tracked> = Vec::new();
    for line in data.lines().map(str::trim_end) {
        if line.trim().is_empty() || line.starts_with('#') {
            continue;
        }
        let c: Vec<&str> = line.split('\t').map(str::trim).collect();
        let (Some(ticker), Some(cik), Some(filer), Some(fiscal)) =
            (c.first(), c.get(1), c.get(2), c.get(3))
        else {
            return Err(format!("tracked.tsv: too few columns: {line}"));
        };
        let cik: u64 = cik
            .parse()
            .map_err(|_| format!("tracked.tsv: bad cik: {line}"))?;
        let filer = Filer::parse(filer).ok_or(format!("tracked.tsv: bad filer: {line}"))?;
        let fiscal = Fiscal::parse(fiscal).ok_or(format!("tracked.tsv: bad fiscal: {line}"))?;
        if !ticker_ok(ticker) || cik == 0 {
            return Err(format!("tracked.tsv: bad row: {line}"));
        }
        if out.iter().any(|t| t.ticker == *ticker || t.cik == cik) {
            return Err(format!("tracked.tsv: duplicate ticker or cik: {line}"));
        }
        out.push(Tracked {
            ticker: ticker.to_string(),
            cik,
            filer,
            fiscal,
        });
    }
    if out.len() > MAX_TRACKED {
        return Err(format!(
            "tracked.tsv: {} rows, at most {MAX_TRACKED}",
            out.len()
        ));
    }
    Ok(out)
}

/// The tracked companies (a test keeps the file parsing).
pub fn tracked() -> &'static [Tracked] {
    static T: OnceLock<Vec<Tracked>> = OnceLock::new();
    T.get_or_init(|| parse_list(DATA).unwrap_or_default())
}

/// The forms the watchlist keeps. The contract carries the same list with
/// its labels; the site holds the labels.
pub const FORMS: &[&str] = &[
    "10-K", "10-K/A", "10-KT", "10-Q", "10-Q/A", "10-QT", "NT 10-K", "NT 10-Q", "8-K", "8-K/A",
    "DEF 14A", "DEFM14A", "DEF 14C", "PRE 14A", "PRE 14C", "S-1", "S-3", "S-3ASR", "S-4",
];

pub fn is_kept(form: &str) -> bool {
    FORMS.contains(&form)
}

/// A late-filing notice (Form 12b-25) whose document the check reads.
pub fn is_notice(form: &str) -> bool {
    matches!(form, "NT 10-K" | "NT 10-Q")
}

/// `TRACK_ENABLED`: on only when it is exactly `true` (no spaces, no other
/// case); unset or anything else is off.
pub fn enabled(raw: Option<&str>) -> bool {
    raw == Some("true")
}

pub(crate) fn iso(t: DateTime<Utc>) -> String {
    t.to_rfc3339_opts(SecondsFormat::Secs, true)
}

/// ticker -> when its last check started.
pub type Checked = BTreeMap<String, String>;

/// The check marks; unreadable JSON reads as none checked.
pub async fn read_checked(es: &dyn EarningsStore) -> Result<Checked, String> {
    Ok(es
        .kv_get(KV_CHECKED)
        .await?
        .and_then(|v| serde_json::from_str(&v).ok())
        .unwrap_or_default())
}

pub(crate) async fn write_checked(
    es: &dyn EarningsStore,
    checked: &Checked,
    now: DateTime<Utc>,
) -> Result<(), String> {
    let json = serde_json::to_string(checked).map_err(|e| e.to_string())?;
    es.kv_set(KV_CHECKED, &json, &iso(now)).await
}

/// When `t` was last checked; `None` for never, an unreadable mark, or one
/// from the future.
fn checked_at(t: &Tracked, checked: &Checked, now: DateTime<Utc>) -> Option<DateTime<Utc>> {
    checked
        .get(&t.ticker)
        .and_then(|v| DateTime::parse_from_rfc3339(v).ok())
        .map(|v| v.with_timezone(&Utc))
        .filter(|v| *v <= now)
}

/// The company to check now: the one checked longest ago (a never-checked
/// one first, in list order), when that check is `CHECK_EVERY_MINUTES` old.
pub fn due<'a>(list: &'a [Tracked], checked: &Checked, now: DateTime<Utc>) -> Option<&'a Tracked> {
    let stalest = list
        .iter()
        .take(MAX_TRACKED)
        .min_by_key(|t| checked_at(t, checked, now))?;
    match checked_at(stalest, checked, now) {
        Some(at) if now - at < Duration::minutes(CHECK_EVERY_MINUTES) => None,
        _ => Some(stalest),
    }
}

/// The `track:check` message an earnings poll at `now` queues, inside the
/// earnings window, while a tracked company's check is due. Off (`raw` not
/// exactly `true`) is nothing, without touching the store.
pub async fn follow_up(
    raw: Option<&str>,
    es: &dyn EarningsStore,
    now: DateTime<Utc>,
) -> Result<Option<EarningsStep>, String> {
    follow_up_for(raw, tracked(), es, now).await
}

pub async fn follow_up_for(
    raw: Option<&str>,
    list: &[Tracked],
    es: &dyn EarningsStore,
    now: DateTime<Utc>,
) -> Result<Option<EarningsStep>, String> {
    if !enabled(raw) || list.is_empty() || !crate::earnings::in_window(now) {
        return Ok(None);
    }
    let checked = read_checked(es).await?;
    Ok(due(list, &checked, now).map(|_| EarningsStep::TrackCheck))
}

/// The error a job returns before migration 0010 is applied.
pub fn missing_table(err: &str) -> bool {
    err.contains("no such table: tracked_")
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::earnings::store::MemEarningsStore;
    use crate::earnings::watchlist;
    use crate::store::MemStore;
    use std::rc::Rc;

    fn utc(s: &str) -> DateTime<Utc> {
        s.parse().unwrap()
    }
    fn es() -> MemEarningsStore {
        MemEarningsStore::new(Rc::new(MemStore::default()))
    }
    fn two() -> Vec<Tracked> {
        parse_list("NVDA\t1045810\tlarge\tlast-sunday:01\nTSLA\t1318605\tlarge\tmonth-end:12\n")
            .unwrap()
    }

    #[test]
    fn the_list_parses_and_every_company_is_on_the_earnings_watchlist() {
        let list = parse_list(DATA).unwrap();
        let tickers: Vec<&str> = list.iter().map(|t| t.ticker.as_str()).collect();
        assert_eq!(tickers, ["NVDA", "TSLA", "META", "SPCX"]);
        assert_eq!(tracked(), &list[..]);
        for t in &list {
            let w = watchlist::find(&t.ticker).unwrap_or_else(|| panic!("{}", t.ticker));
            assert_eq!(w.cik, t.cik, "{}", t.ticker);
        }
        assert_eq!(list[0].fiscal, Fiscal::LastSunday(1));
        assert_eq!(list[3].filer, Filer::Other);
    }

    #[test]
    fn bad_rows_are_errors() {
        for (row, want) in [
            ("NVDA\t1045810\tlarge", "too few columns"),
            ("NVDA\tx\tlarge\tmonth-end:12", "bad cik"),
            ("NVDA\t1045810\thuge\tmonth-end:12", "bad filer"),
            ("NVDA\t1045810\tlarge\tmonth-end:13", "bad fiscal"),
            ("NVDA\t1045810\tlarge\tweekly:1", "bad fiscal"),
            ("nvda\t1045810\tlarge\tmonth-end:12", "bad row"),
            ("NVDA\t0\tlarge\tmonth-end:12", "bad row"),
            (
                "NVDA\t1\tlarge\tmonth-end:12\nNVDA\t2\tlarge\tmonth-end:12",
                "duplicate",
            ),
            (
                "A\t7\tlarge\tmonth-end:12\nB\t7\tlarge\tmonth-end:12",
                "duplicate",
            ),
        ] {
            let e = parse_list(row).unwrap_err();
            assert!(e.contains(want), "{row}: {e}");
        }
        let many: String = (1..=13)
            .map(|i| format!("T{i}\t{i}\tlarge\tmonth-end:12\n"))
            .collect();
        assert!(parse_list(&many).unwrap_err().contains("at most 12"));
        assert_eq!(parse_list("# only a comment\n\n").unwrap(), vec![]);
    }

    #[test]
    fn edgars_category_gives_the_filer() {
        assert_eq!(
            Filer::of_category("Large accelerated filer"),
            Some(Filer::Large)
        );
        assert_eq!(
            Filer::of_category("Accelerated filer<br>Smaller reporting company"),
            Some(Filer::Accelerated)
        );
        assert_eq!(
            Filer::of_category("Non-accelerated filer"),
            Some(Filer::Other)
        );
        assert_eq!(
            Filer::of_category("Non-accelerated filer<br>Emerging growth company"),
            Some(Filer::Other)
        );
        for other in ["", "Smaller reporting company", "accelerated"] {
            assert_eq!(Filer::of_category(other), None, "{other}");
        }
    }

    #[test]
    fn forms_kept_and_notices() {
        for f in ["10-Q", "NT 10-Q", "NT 10-K", "8-K", "8-K/A", "DEF 14C"] {
            assert!(is_kept(f), "{f}");
        }
        for f in ["4", "144", "DEFA14A", "424B5", "S-8", "13F-HR", "nt 10-q"] {
            assert!(!is_kept(f), "{f}");
        }
        assert!(is_notice("NT 10-Q") && is_notice("NT 10-K"));
        assert!(!is_notice("10-Q") && !is_notice("NT 20-F"));
    }

    #[test]
    fn only_exactly_true_is_on() {
        assert!(enabled(Some("true")));
        for off in [None, Some(""), Some("TRUE"), Some(" true"), Some("1")] {
            assert!(!enabled(off), "{off:?}");
        }
    }

    #[test]
    fn the_stalest_company_is_due_after_fifteen_minutes() {
        let list = two();
        let now = utc("2026-12-11T15:00:00Z");
        // Never checked: the first in list order.
        assert_eq!(due(&list, &Checked::new(), now).unwrap().ticker, "NVDA");
        let mut c = Checked::new();
        c.insert("NVDA".into(), "2026-12-11T14:58:00Z".into());
        // TSLA was never checked.
        assert_eq!(due(&list, &c, now).unwrap().ticker, "TSLA");
        c.insert("TSLA".into(), "2026-12-11T14:50:00Z".into());
        // Both recent: nothing until the older one is 15 minutes old.
        assert_eq!(due(&list, &c, now), None);
        assert_eq!(
            due(&list, &c, utc("2026-12-11T15:05:00Z")).unwrap().ticker,
            "TSLA"
        );
        // An unreadable mark, or one from the future, reads as never.
        c.insert("NVDA".into(), "soon".into());
        assert_eq!(due(&list, &c, now).unwrap().ticker, "NVDA");
        c.insert("NVDA".into(), "2026-12-12T00:00:00Z".into());
        assert_eq!(due(&list, &c, now).unwrap().ticker, "NVDA");
        assert_eq!(due(&[], &c, now), None);
    }

    #[tokio::test]
    async fn a_poll_queues_the_check_only_when_on_in_the_window_and_due() {
        let s = es();
        let list = two();
        // Friday 10:00 ET.
        let now = utc("2026-12-11T15:00:00Z");
        let on = Some("true");
        assert_eq!(
            follow_up_for(on, &list, &s, now).await.unwrap(),
            Some(EarningsStep::TrackCheck)
        );
        assert_eq!(follow_up_for(None, &list, &s, now).await.unwrap(), None);
        assert_eq!(
            follow_up_for(Some("TRUE"), &list, &s, now).await.unwrap(),
            None
        );
        assert_eq!(follow_up_for(on, &[], &s, now).await.unwrap(), None);
        // Saturday, and Friday 23:00 ET: outside the earnings window.
        for out in ["2026-12-12T15:00:00Z", "2026-12-12T04:00:00Z"] {
            assert_eq!(
                follow_up_for(on, &list, &s, utc(out)).await.unwrap(),
                None,
                "{out}"
            );
        }
        let mut c = Checked::new();
        c.insert("NVDA".into(), iso(now));
        c.insert("TSLA".into(), iso(now));
        write_checked(&s, &c, now).await.unwrap();
        assert_eq!(
            follow_up_for(on, &list, &s, now + Duration::minutes(10))
                .await
                .unwrap(),
            None
        );
        assert_eq!(
            follow_up_for(on, &list, &s, now + Duration::minutes(15))
                .await
                .unwrap(),
            Some(EarningsStep::TrackCheck)
        );
        assert_eq!(read_checked(&s).await.unwrap(), c);
    }

    #[test]
    fn a_missing_table_is_recognised() {
        assert!(missing_table(
            "track_state: D1_ERROR: no such table: tracked_filings: SQLITE_ERROR"
        ));
        assert!(!missing_table("no such table: ipo_watch"));
    }
}
