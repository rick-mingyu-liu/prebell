//! The watchlist check (`track:check`, queued by an earnings poll): one
//! company per message, the one checked longest ago. One EDGAR submissions
//! JSON, the new filings whose forms are kept, at most one document read (a
//! late-filing notice, `notice`, before an 8-K's text, `body`), then that
//! company's deadline rows recomputed (`fiscal`).
//!
//! Free plan per message: at most 2 EDGAR requests, paced like the poll (it
//! shares the poll's serial queue, so the two never read EDGAR at once);
//! D1: the state read, the marks read and written, and one or two batch
//! writes (two when a document is read: its attempt is recorded first).

use std::collections::BTreeMap;

use async_trait::async_trait;
use chrono::{DateTime, Duration, NaiveDate, Utc};
use serde::Deserialize;

use super::body;
use super::fiscal::{due_date, extended_due, notice_deadline, period_ends, rule_days, Report};
use super::notice;
use super::store::{
    DeadlineRow, FilingRow, NoticeRow, TextRow, TrackState, TrackStore, TrackWrite,
};
use super::{
    due, is_kept, is_notice, iso, read_checked, write_checked, Filer, Tracked, AHEAD_DAYS,
    LOOKBACK_DAYS,
};
use crate::clock::et;
use crate::earnings::store::EarningsStore;
use crate::edgar::{filing_url, Edgar};
use crate::ipo::check::{doc_url, submissions_url};
use crate::jobs::alert_once_today;
use crate::providers::{Http, ProviderError, Timer};
use crate::store::Store;

/// A document that fails this many reads is given up (and alerted).
pub const MAX_READ_ATTEMPTS: i64 = 3;

/// One filing in a submissions JSON.
#[derive(Debug, Clone, PartialEq)]
pub struct Submission {
    pub accession: String,
    pub form: String,
    pub filing_date: String,
    /// RFC 3339 UTC, to the second.
    pub accepted_at: String,
    pub items: String,
    pub period: Option<String>,
    pub primary_doc: String,
}

/// A company's submissions JSON, as the check reads it.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct Company {
    /// EDGAR's size class ("Large accelerated filer"); empty when absent.
    pub category: String,
    /// The filings whose forms are kept, newest first as EDGAR lists them.
    pub filings: Vec<Submission>,
    /// Kept filings dropped for a date or time that does not parse.
    pub unreadable: usize,
}

#[derive(Deserialize)]
struct Root {
    #[serde(default)]
    category: Option<String>,
    filings: SubFilings,
}
#[derive(Deserialize)]
struct SubFilings {
    recent: Recent,
}
#[derive(Deserialize)]
struct Recent {
    #[serde(rename = "accessionNumber")]
    accession: Vec<String>,
    form: Vec<String>,
    #[serde(rename = "filingDate")]
    filing_date: Vec<String>,
    #[serde(rename = "acceptanceDateTime")]
    accepted: Vec<String>,
    items: Vec<String>,
    #[serde(rename = "reportDate")]
    report_date: Vec<String>,
    #[serde(rename = "primaryDocument")]
    primary: Vec<String>,
}

fn is_date(s: &str) -> bool {
    s.len() == 10 && s.parse::<NaiveDate>().is_ok()
}

/// The `filings.recent` table of `https://data.sec.gov/submissions/CIK##########.json`,
/// only the rows whose form is kept. Columns of unequal length are a parse
/// error; a kept row whose filing date or acceptance time does not parse is
/// dropped and counted, never guessed.
pub fn parse_submissions(json: &str) -> Result<Company, ProviderError> {
    let root: Root = serde_json::from_str(json).map_err(|e| ProviderError::Parse(e.to_string()))?;
    let r = root.filings.recent;
    let n = r.accession.len();
    if [
        r.form.len(),
        r.filing_date.len(),
        r.accepted.len(),
        r.items.len(),
        r.report_date.len(),
        r.primary.len(),
    ]
    .iter()
    .any(|len| *len != n)
    {
        return Err(ProviderError::Parse(
            "submissions: columns of unequal length".into(),
        ));
    }
    let mut out = Company {
        category: root.category.unwrap_or_default(),
        ..Default::default()
    };
    for i in (0..n).filter(|i| is_kept(&r.form[*i])) {
        let accepted = DateTime::parse_from_rfc3339(&r.accepted[i])
            .ok()
            .map(|t| iso(t.with_timezone(&Utc)));
        let (Some(accepted_at), true) = (accepted, is_date(&r.filing_date[i])) else {
            out.unreadable += 1;
            continue;
        };
        out.filings.push(Submission {
            accession: r.accession[i].clone(),
            form: r.form[i].clone(),
            filing_date: r.filing_date[i].clone(),
            accepted_at,
            items: r.items[i].trim().to_string(),
            period: Some(r.report_date[i].clone()).filter(|d| is_date(d)),
            primary_doc: r.primary[i].clone(),
        });
    }
    Ok(out)
}

/// EDGAR as the check reads it.
#[async_trait(?Send)]
pub trait TrackFilings {
    async fn submissions(&self, cik: u64) -> Result<Company, ProviderError>;
    /// A filed document (a late-filing notice, an 8-K) as plain text.
    async fn doc_text(&self, url: &str) -> Result<String, ProviderError>;
}

#[async_trait(?Send)]
impl<H: Http, T: Timer> TrackFilings for Edgar<H, T> {
    async fn submissions(&self, cik: u64) -> Result<Company, ProviderError> {
        parse_submissions(&self.get_json(&submissions_url(cik)).await?)
    }
    async fn doc_text(&self, url: &str) -> Result<String, ProviderError> {
        Ok(notice::text(
            &self.document_html(url, notice::MAX_BYTES).await?,
        ))
    }
}

#[derive(Debug, Clone, Default, PartialEq)]
pub struct CheckOutcome {
    /// The company checked; empty when none was due.
    pub ticker: String,
    /// Accessions added.
    pub new_filings: Vec<String>,
    /// `accession: read|unread|retry|failed` for the document tried.
    pub doc: Option<String>,
    /// The document tried was read and its text stored (`doc` is `read`):
    /// what queues a watchlist summary (`jobs::track_summary_after_check`).
    pub read_document: bool,
    /// A new original 10-Q or 10-K was stored: what queues its figures
    /// (`jobs::track_figures_after_check`).
    pub new_report: bool,
    /// Deadline rows written and dropped.
    pub deadlines: usize,
    pub dropped: usize,
    pub throttled: bool,
    pub errors: Vec<String>,
}

/// Records every company as checked now (for a missing table or a config
/// error, so polls do not queue the check again every 5 minutes).
pub async fn mark_all_checked(
    es: &dyn EarningsStore,
    list: &[Tracked],
    now: DateTime<Utc>,
) -> Result<(), String> {
    let checked = list.iter().map(|t| (t.ticker.clone(), iso(now))).collect();
    write_checked(es, &checked, now).await
}

fn ymd(d: NaiveDate) -> String {
    d.format("%Y-%m-%d").to_string()
}

/// What `deadlines` decides for one company.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct DeadlinePlan {
    /// Rows that are new or changed.
    pub rows: Vec<DeadlineRow>,
    /// Stored rows of reports not yet filed that the rule no longer gives.
    pub drops: Vec<(String, String, String)>,
    /// A filed report whose period the company's fiscal rule does not give:
    /// the rule is wrong for it, so no row is written for a report not yet
    /// filed (a wrong one could read as overdue).
    pub mismatch: Option<String>,
}

/// The deadline rows of `t` as of `today`, from the stored filings and
/// notices: one per 10-Q or 10-K filed for a period in the last
/// `LOOKBACK_DAYS`, and one per period the fiscal rule gives in that window
/// or the next `AHEAD_DAYS` that is after the company's first stored
/// report's period and has no report filed. A company with no report stored
/// has none: there is nothing to anchor its calendar to.
pub fn deadlines(
    today: NaiveDate,
    now: DateTime<Utc>,
    t: &Tracked,
    filer: Filer,
    st: &TrackState,
) -> DeadlinePlan {
    let from = today - Duration::days(LOOKBACK_DAYS);
    let to = today + Duration::days(AHEAD_DAYS);
    // (period end, report) -> the first filing of that report.
    let mut reports: BTreeMap<(NaiveDate, Report), &FilingRow> = BTreeMap::new();
    // The period of the earliest report stored, in the window or before it.
    let mut first: Option<NaiveDate> = None;
    // Reports no row can be matched to: an amendment or a transition
    // report, or a 10-Q or 10-K EDGAR gives no period for.
    let mut loose: Vec<(&FilingRow, Report, Option<NaiveDate>)> = Vec::new();
    for f in st.filings_of(&t.ticker) {
        let period = f
            .period
            .as_deref()
            .and_then(|p| p.parse::<NaiveDate>().ok());
        let (Some(report), Some(period)) = (Report::of_form(&f.form), period) else {
            if let Some(kind) = Report::family(&f.form) {
                loose.push((f, kind, period));
            }
            continue;
        };
        first = Some(first.map_or(period, |p| p.min(period)));
        if period < from {
            continue;
        }
        let slot = reports.entry((period, report)).or_insert(f);
        if f.accepted_at < slot.accepted_at {
            *slot = f;
        }
    }
    let rule = period_ends(t.fiscal, from, to);
    let mut plan = DeadlinePlan {
        mismatch: reports
            .keys()
            .find(|k| !rule.contains(k))
            .map(|(period, report)| {
                format!(
                    "{} filed a {} for the period ended {period}, which its fiscal rule in tracked.tsv does not give",
                    t.ticker,
                    report.form()
                )
            }),
        ..Default::default()
    };
    // Periods that are not missing though no row matches a report to them:
    // the period of an amendment or a transition report (as either kind: a
    // 10-KT can stand where the rule expected a 10-Q), and for a 10-Q or
    // 10-K with no period, the latest period of its kind that ended before
    // it was filed and has no report. An amendment with no period covers
    // nothing: it is about an earlier report, not the latest period.
    let mut covered: Vec<(NaiveDate, Report)> = Vec::new();
    for (f, kind, period) in loose {
        match period {
            Some(p) => covered.extend([(p, Report::Quarterly), (p, Report::Annual)]),
            None if Report::of_form(&f.form).is_some() => {
                let filed = f.filing_date.parse::<NaiveDate>().ok();
                covered.extend(rule.iter().rfind(|k| {
                    k.1 == kind && filed.is_some_and(|d| k.0 < d) && !reports.contains_key(k)
                }));
            }
            None => {}
        }
    }
    let mut wanted: Vec<(NaiveDate, Report)> = reports.keys().copied().collect();
    // Not only the periods after the latest report: a report still missing
    // when a later one is filed stays, as overdue.
    if let (None, Some(first)) = (&plan.mismatch, first) {
        wanted.extend(
            rule.iter()
                .filter(|k| k.0 > first && !reports.contains_key(k) && !covered.contains(k)),
        );
    }
    for (period, report) in &wanted {
        let key = (t.ticker.clone(), report.form().to_string(), ymd(*period));
        let existing = st.deadlines.iter().find(|d| d.key() == key);
        // A report already on file keeps the due date it was given, so a
        // later change of the company's size class never rewrites history.
        let kept = existing
            .filter(|e| e.filed_accession.is_some())
            .and_then(|e| {
                Some((
                    e.due_date.parse::<NaiveDate>().ok()?,
                    e.rule_days,
                    e.filer.clone(),
                ))
            });
        let (due, days, filer_code) = kept.unwrap_or_else(|| {
            (
                due_date(*period, *report, filer),
                rule_days(*report, filer),
                filer.code().to_string(),
            )
        });
        // The notices for this report, each with its filing. One gives the
        // extension when its box is checked and it was filed in time (no
        // later than one business day after the due date); the row names
        // that one, else the newest.
        let last_day = ymd(notice_deadline(due));
        let mut notices: Vec<(&NoticeRow, &FilingRow)> = st
            .notices_of(&t.ticker)
            .filter(|n| {
                n.late_form.as_deref() == Some(report.form())
                    && n.period_end.as_deref() == Some(key.2.as_str())
            })
            .filter_map(|n| Some((n, st.filing(&n.accession)?)))
            .collect();
        notices.sort_by(|a, b| a.1.accepted_at.cmp(&b.1.accepted_at));
        let extending = notices
            .iter()
            .rev()
            .find(|(n, f)| n.seeks_extension == Some(true) && f.filing_date <= last_day);
        let notice = extending.or(notices.last()).map(|(n, _)| *n);
        let filed = reports.get(&(*period, *report));
        let mut row = DeadlineRow {
            ticker: key.0.clone(),
            form: key.1.clone(),
            period_end: key.2.clone(),
            due_date: ymd(due),
            rule_days: days,
            filer: filer_code,
            extended_due: extending.map(|_| ymd(extended_due(due, *report))),
            notice_accession: notice.map(|n| n.accession.clone()),
            filed_accession: filed.map(|f| f.accession.clone()),
            filed_date: filed.map(|f| f.filing_date.clone()),
            updated_at: iso(now),
        };
        if let Some(e) = existing {
            row.updated_at = e.updated_at.clone();
            if row == *e {
                continue;
            }
            row.updated_at = iso(now);
        }
        plan.rows.push(row);
    }
    plan.drops = st
        .deadlines_of(&t.ticker)
        .filter(|d| d.filed_accession.is_none())
        .filter(|d| {
            !wanted
                .iter()
                .any(|(p, r)| d.form == r.form() && d.period_end == ymd(*p))
        })
        .map(DeadlineRow::key)
        .collect();
    plan
}

/// One `track:check` message.
pub async fn check_tick(
    now: DateTime<Utc>,
    list: &[Tracked],
    ts: &dyn TrackStore,
    es: &dyn EarningsStore,
    store: &dyn Store,
    src: &dyn TrackFilings,
) -> Result<CheckOutcome, String> {
    let mut out = CheckOutcome::default();
    // Read first: a missing table fails here, before anything is marked.
    let mut st = ts.track_state().await?;
    let mut checked = read_checked(es).await?;
    // A second message for the same firing finds nothing due.
    let Some(t) = due(list, &checked, now) else {
        return Ok(out);
    };
    out.ticker = t.ticker.clone();
    // Marked before EDGAR: a failing EDGAR is not asked again every poll.
    checked.retain(|k, _| list.iter().any(|x| x.ticker == *k));
    checked.insert(t.ticker.clone(), iso(now));
    write_checked(es, &checked, now).await?;

    let company = match src.submissions(t.cik).await {
        Ok(c) => c,
        Err(e) => {
            out.throttled = matches!(e, ProviderError::Http(403 | 429));
            out.errors.push(format!("{}: submissions: {e}", t.ticker));
            if out.throttled {
                throttled_alert(now, &out, store).await?;
            }
            return Ok(out);
        }
    };
    if company.unreadable > 0 {
        out.errors.push(format!(
            "{}: {} filings with an unreadable date were skipped",
            t.ticker, company.unreadable
        ));
    }
    let today = et(now).date_naive();
    let cutoff = ymd(today - Duration::days(LOOKBACK_DAYS));
    let text_cutoff = ymd(today - Duration::days(body::BODY_DAYS));
    let mut w = TrackWrite::default();
    for s in &company.filings {
        if s.filing_date < cutoff || st.filing(&s.accession).is_some() {
            continue;
        }
        let doc = (!s.primary_doc.is_empty()).then(|| doc_url(t.cik, &s.accession, &s.primary_doc));
        // Read later: every late-filing notice, and the text of a recent
        // 8-K that has an item other than its exhibit list.
        let wanted = is_notice(&s.form)
            || (body::is_read(&s.form) && body::has_text(&s.items) && s.filing_date >= text_cutoff);
        let read_state = match (wanted, &doc) {
            (true, Some(_)) => "pending",
            (true, None) => {
                out.errors.push(format!(
                    "{}: {} {} has no primary document",
                    t.ticker, s.form, s.accession
                ));
                "failed"
            }
            _ => "none",
        };
        out.new_filings.push(s.accession.clone());
        out.new_report |= Report::of_form(&s.form).is_some();
        w.filings.push(FilingRow {
            accession: s.accession.clone(),
            ticker: t.ticker.clone(),
            cik: t.cik as i64,
            form: s.form.clone(),
            items: s.items.clone(),
            filing_date: s.filing_date.clone(),
            accepted_at: s.accepted_at.clone(),
            period: s.period.clone(),
            index_url: filing_url(t.cik, &s.accession),
            doc_url: doc,
            read_state: read_state.into(),
            attempts: 0,
            first_seen_at: iso(now),
        });
    }
    st.apply(&w);

    // At most one document a message: a late-filing notice before an 8-K,
    // the newest first.
    let pending = st
        .filings_of(&t.ticker)
        .filter(|f| f.read_state == "pending" && (is_notice(&f.form) || body::is_read(&f.form)))
        .max_by(|a, b| {
            (is_notice(&a.form), &a.accepted_at).cmp(&(is_notice(&b.form), &b.accepted_at))
        })
        .cloned();
    if let Some(mut f) = pending {
        if f.attempts >= MAX_READ_ATTEMPTS {
            // Every earlier read began and none finished (the invocation
            // was killed, for CPU or a crash): no further read, so the rest
            // of this check is not lost to it again.
            out.errors.push(format!(
                "{}: {} {}: {} reads began and none finished",
                f.ticker, f.form, f.accession, f.attempts
            ));
            give_up(&mut f, "none of its reads finished", store, &mut out).await;
        } else {
            // This read's attempt is written first, so a read killed for
            // CPU still counts toward `MAX_READ_ATTEMPTS`.
            f.attempts += 1;
            set_filing(&mut w, &f);
            ts.track_write(&w).await?;
            w = TrackWrite::default();
            let url = f.doc_url.clone().unwrap_or_default();
            match src.doc_text(&url).await {
                Ok(text) => {
                    f.read_state = "read".into();
                    let known = if is_notice(&f.form) {
                        let n = notice::read(&text);
                        let known = !n.is_empty();
                        w.notices.push(NoticeRow {
                            accession: f.accession.clone(),
                            ticker: f.ticker.clone(),
                            late_form: notice::late_form(&f.form).map(String::from),
                            period_end: n.period_end.map(ymd),
                            seeks_extension: n.seeks_extension,
                            change_expected: n.change_expected,
                            reason: n.reason,
                            reason_cut: n.reason_cut,
                        });
                        known
                    } else {
                        let b = body::read(&text);
                        let known = b.text.is_some();
                        if let Some(body) = b.text {
                            w.texts.push(TextRow {
                                accession: f.accession.clone(),
                                ticker: f.ticker.clone(),
                                body,
                                body_cut: b.cut,
                            });
                        }
                        known
                    };
                    if known {
                        out.doc = Some(format!("{}: read", f.accession));
                        out.read_document = true;
                    } else {
                        out.doc = Some(format!("{}: unread", f.accession));
                        let key = format!("track-unread:{}", f.accession);
                        if !store.has_alert(&key).await? {
                            let msg = format!(
                                "Watchlist: the {} that {} filed on {} is not in a shape the reader knows; the page lists it without its text",
                                f.form, f.ticker, f.filing_date
                            );
                            store.add_alert(&key, "warn", &msg).await?;
                        }
                    }
                }
                Err(e) => {
                    out.errors
                        .push(format!("{}: {} {}: {e}", f.ticker, f.form, f.accession));
                    if matches!(e, ProviderError::Http(403 | 429)) {
                        // EDGAR refusing requests says nothing about this
                        // document: the try is not counted.
                        out.throttled = true;
                        f.attempts -= 1;
                        out.doc = Some(format!("{}: retry", f.accession));
                    } else if f.attempts >= MAX_READ_ATTEMPTS {
                        give_up(&mut f, &e.to_string(), store, &mut out).await;
                    } else {
                        out.doc = Some(format!("{}: retry", f.accession));
                    }
                }
            }
        }
        set_filing(&mut w, &f);
        st.apply(&w);
    }
    if out.throttled {
        throttled_alert(now, &out, store).await?;
    }

    let filer = Filer::of_category(&company.category).unwrap_or(t.filer);
    let plan = deadlines(today, now, t, filer, &st);
    if let Some(msg) = &plan.mismatch {
        out.errors.push(msg.clone());
        alert_once_today(
            now,
            &format!("track-fiscal:{}", t.ticker),
            "warn",
            &format!(
                "Watchlist: {msg}; its upcoming deadlines are not shown until the rule is fixed"
            ),
            store,
        )
        .await?;
    }
    out.deadlines = plan.rows.len();
    out.dropped = plan.drops.len();
    w.deadlines = plan.rows;
    w.drop_deadlines = plan.drops;
    if !w.is_empty() {
        ts.track_write(&w).await?;
    }
    Ok(out)
}

/// Marks a document as given up, with one alert for it. An alert that
/// cannot be written is logged and does not undo the giving up: the state
/// must reach the store, or the document is tried again on every check.
async fn give_up(f: &mut FilingRow, why: &str, store: &dyn Store, out: &mut CheckOutcome) {
    f.read_state = "failed".into();
    out.doc = Some(format!("{}: failed", f.accession));
    let key = format!("track-read-failed:{}", f.accession);
    let msg = format!(
        "Watchlist: gave up reading the {} that {} filed on {} after {} tries: {why}",
        f.form, f.ticker, f.filing_date, f.attempts
    );
    let alerted = match store.has_alert(&key).await {
        Ok(true) => Ok(()),
        Ok(false) => store.add_alert(&key, "error", &msg).await,
        Err(e) => Err(e),
    };
    if let Err(e) = alerted {
        out.errors.push(format!("{}: alert {key}: {e}", f.ticker));
    }
}

fn set_filing(w: &mut TrackWrite, f: &FilingRow) {
    match w.filings.iter_mut().find(|x| x.accession == f.accession) {
        Some(x) => *x = f.clone(),
        None => w.filings.push(f.clone()),
    }
}

async fn throttled_alert(
    now: DateTime<Utc>,
    out: &CheckOutcome,
    store: &dyn Store,
) -> Result<(), String> {
    let msg = format!(
        "SEC EDGAR refused requests (403/429) in the watchlist check: {}",
        out.errors.last().cloned().unwrap_or_default()
    );
    alert_once_today(now, "sec-throttled", "error", &msg, store).await?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::earnings::store::MemEarningsStore;
    use crate::edgar::tests::{FakeHttp, RecTimer};
    use crate::store::MemStore;
    use crate::track::notice::tests::NVDA as NT_NVDA;
    use crate::track::store::MemTrackStore;
    use crate::track::{parse_list, Checked, Fiscal};
    use std::rc::Rc;

    const NVDA: &str = include_str!("../../tests/fixtures/edgar_track_submissions_nvda.json");
    const SPCX: &str = include_str!("../../tests/fixtures/edgar_track_submissions_spcx.json");
    const NVDA_URL: &str = "https://data.sec.gov/submissions/CIK0001045810.json";
    const SPCX_URL: &str = "https://data.sec.gov/submissions/CIK0001181412.json";
    const NT_URL: &str =
        "https://www.sec.gov/Archives/edgar/data/1045810/000104581026000095/q3fy27nt10-q.htm";
    const NT: &str = "0001045810-26-000095";
    const Q3: &str = "0001045810-26-000101";
    /// Friday 2026-12-11, 10:00 ET.
    const NOW: &str = "2026-12-11T15:00:00Z";

    fn utc(s: &str) -> DateTime<Utc> {
        s.parse().unwrap()
    }
    fn nvda() -> Vec<Tracked> {
        parse_list("NVDA\t1045810\tlarge\tlast-sunday:01\n").unwrap()
    }
    fn spcx() -> Vec<Tracked> {
        parse_list("SPCX\t1181412\tlarge\tmonth-end:12\n").unwrap()
    }
    /// A small 8-K, for every 8-K document a test does not route itself.
    const EIGHT_K: &str = "<p>FORM 8-K</p><p>Item 8.01 Other Events.</p>\
        <p>The company announced something.</p><p>SIGNATURES</p>";

    /// The primary document of each 8-K in a submissions fixture, newest first.
    fn eight_k_urls(json: &str, cik: u64) -> Vec<(String, String)> {
        parse_submissions(json)
            .unwrap()
            .filings
            .iter()
            .filter(|s| body::is_read(&s.form))
            .map(|s| {
                (
                    s.accession.clone(),
                    doc_url(cik, &s.accession, &s.primary_doc),
                )
            })
            .collect()
    }

    fn edgar(routes: &[(&str, u16, &str)]) -> Edgar<FakeHttp, RecTimer> {
        let mut all: std::collections::HashMap<String, (u16, String)> =
            [(NVDA, 1045810), (SPCX, 1181412)]
                .iter()
                .flat_map(|(json, cik)| eight_k_urls(json, *cik))
                .map(|(_, url)| (url, (200, EIGHT_K.to_string())))
                .collect();
        all.extend(
            routes
                .iter()
                .map(|(u, s, b)| (u.to_string(), (*s, b.to_string()))),
        );
        let http = FakeHttp {
            routes: all,
            ..Default::default()
        };
        Edgar::new(http, RecTimer::default(), "support@prebell.site").unwrap()
    }
    fn sent(e: &Edgar<FakeHttp, RecTimer>) -> Vec<String> {
        e.http
            .seen
            .borrow()
            .iter()
            .map(|(u, _)| u.clone())
            .collect()
    }
    struct World {
        ts: MemTrackStore,
        base: Rc<MemStore>,
        es: MemEarningsStore,
    }
    fn world() -> World {
        let base = Rc::new(MemStore::default());
        World {
            ts: MemTrackStore::default(),
            es: MemEarningsStore::new(base.clone()),
            base,
        }
    }
    impl World {
        async fn run(
            &self,
            at: &str,
            list: &[Tracked],
            e: &Edgar<FakeHttp, RecTimer>,
        ) -> CheckOutcome {
            check_tick(utc(at), list, &self.ts, &self.es, &*self.base, e)
                .await
                .unwrap()
        }
        fn deadline(&self, form: &str, period: &str) -> Option<DeadlineRow> {
            self.ts
                .state
                .borrow()
                .deadlines
                .iter()
                .find(|d| d.form == form && d.period_end == period)
                .cloned()
        }
        fn alerts(&self) -> Vec<(String, String)> {
            self.base
                .alerts
                .borrow()
                .iter()
                .map(|(k, l, _)| (k.clone(), l.clone()))
                .collect()
        }
    }

    #[test]
    fn nvidias_submissions_parse_to_the_kept_forms() {
        let c = parse_submissions(NVDA).unwrap();
        assert_eq!(c.category, "Large accelerated filer");
        assert_eq!(c.unreadable, 0);
        assert!(c.filings.iter().all(|s| is_kept(&s.form)));
        // No Form 4 or 144 among them.
        assert!(c.filings.len() < 150, "{}", c.filings.len());
        let nt = c.filings.iter().find(|s| s.accession == NT).unwrap();
        assert_eq!(nt.form, "NT 10-Q");
        assert_eq!(nt.filing_date, "2026-12-04");
        assert_eq!(nt.accepted_at, "2026-12-04T21:45:13Z");
        assert_eq!(nt.items, "");
        assert_eq!(nt.primary_doc, "q3fy27nt10-q.htm");
        let q = c.filings.iter().find(|s| s.accession == Q3).unwrap();
        assert_eq!(q.form, "10-Q");
        assert_eq!(q.period.as_deref(), Some("2026-10-25"));
        assert_eq!(q.accepted_at, "2026-12-09T21:41:29Z");
        let k = c
            .filings
            .iter()
            .find(|s| s.accession == "0001045810-26-000088")
            .unwrap();
        assert_eq!((k.form.as_str(), k.items.as_str()), ("8-K", "2.02,9.01"));
        // Newest first, as EDGAR lists them.
        assert!(c
            .filings
            .windows(2)
            .all(|p| p[0].accepted_at >= p[1].accepted_at));
        assert_eq!(
            parse_submissions(SPCX).unwrap().category,
            "Non-accelerated filer"
        );
    }

    #[test]
    fn bad_submissions_are_errors_or_dropped_rows() {
        assert!(parse_submissions("<html>").is_err());
        let json = |accepted: &str, forms: &str| {
            format!(
                r#"{{"filings":{{"recent":{{"accessionNumber":["a","b"],"form":{forms},
                "filingDate":["2026-12-04","2026-12-0"],"acceptanceDateTime":["{accepted}","2026-12-04T21:45:13.000Z"],
                "items":["",""],"reportDate":["",""],"primaryDocument":["x.htm","y.htm"]}}}}}}"#
            )
        };
        // Columns of unequal length.
        assert!(parse_submissions(&json("2026-12-04T21:45:13.000Z", r#"["8-K"]"#)).is_err());
        // An unreadable time, and an unreadable date: both rows dropped.
        let c = parse_submissions(&json("yesterday", r#"["8-K","10-Q"]"#)).unwrap();
        assert_eq!((c.filings.len(), c.unreadable), (0, 2));
        assert_eq!(c.category, "");
        // A form that is not kept is not counted at all.
        let c = parse_submissions(&json("yesterday", r#"["4","144"]"#)).unwrap();
        assert_eq!((c.filings.len(), c.unreadable), (0, 0));
    }

    #[tokio::test]
    async fn the_first_check_stores_nvidias_year_and_its_late_10q() {
        let w = world();
        let e = edgar(&[(NVDA_URL, 200, NVDA), (NT_URL, 200, NT_NVDA)]);
        let o = w.run(NOW, &nvda(), &e).await;
        assert_eq!(o.ticker, "NVDA");
        assert_eq!(o.errors, Vec::<String>::new());
        assert_eq!(o.doc, Some(format!("{NT}: read")));
        assert!(o.read_document);
        assert!(o.new_report);
        assert_eq!(sent(&e), [NVDA_URL, NT_URL]);
        // The state read, the attempt and the final write.
        assert_eq!(w.ts.calls.get(), 3);
        let st = w.ts.state.borrow().clone();
        // Only the last 400 days, only kept forms, every row NVDA's.
        assert_eq!(o.new_filings.len(), st.filings.len());
        assert!(
            st.filings.len() >= 10 && st.filings.len() <= 40,
            "{}",
            st.filings.len()
        );
        assert!(st
            .filings
            .iter()
            .all(|f| f.filing_date.as_str() >= "2025-11-06"
                && is_kept(&f.form)
                && f.ticker == "NVDA"
                && f.cik == 1045810
                && f.first_seen_at == NOW));
        let nt = st.filing(NT).unwrap();
        assert_eq!((nt.read_state.as_str(), nt.attempts), ("read", 1));
        assert_eq!(nt.doc_url.as_deref(), Some(NT_URL));
        assert_eq!(
            nt.index_url,
            "https://www.sec.gov/Archives/edgar/data/1045810/000104581026000095/0001045810-26-000095-index.htm"
        );
        let q = st.filing(Q3).unwrap();
        assert_eq!((q.read_state.as_str(), q.attempts), ("none", 0));
        // The notice, read by code.
        assert_eq!(st.notices.len(), 1);
        let n = &st.notices[0];
        assert_eq!(n.accession, NT);
        assert_eq!(n.late_form.as_deref(), Some("10-Q"));
        assert_eq!(n.period_end.as_deref(), Some("2026-10-25"));
        assert_eq!(n.seeks_extension, Some(true));
        assert_eq!(n.change_expected, Some(true));
        assert!(n
            .reason
            .as_deref()
            .unwrap()
            .starts_with("NVIDIA Corporation, or NVIDIA,"));
        // The late 10-Q: due Dec 4, extended to Dec 9 by the notice, filed Dec 9.
        assert_eq!(
            w.deadline("10-Q", "2026-10-25").unwrap(),
            DeadlineRow {
                ticker: "NVDA".into(),
                form: "10-Q".into(),
                period_end: "2026-10-25".into(),
                due_date: "2026-12-04".into(),
                rule_days: 40,
                filer: "large".into(),
                extended_due: Some("2026-12-09".into()),
                notice_accession: Some(NT.into()),
                filed_accession: Some(Q3.into()),
                filed_date: Some("2026-12-09".into()),
                updated_at: NOW.into(),
            }
        );
        // The year's other reports, each filed, none with a notice.
        for (form, period, due) in [
            ("10-K", "2026-01-25", "2026-03-26"),
            ("10-Q", "2026-04-26", "2026-06-05"),
            ("10-Q", "2026-07-26", "2026-09-04"),
        ] {
            let d = w.deadline(form, period).unwrap();
            assert_eq!(d.due_date, due, "{period}");
            assert!(d.filed_date.as_deref().unwrap() <= due, "{period}");
            assert_eq!(
                (d.extended_due, d.notice_accession),
                (None, None),
                "{period}"
            );
        }
        // The next one: the fiscal 2027 10-K, not yet filed. The quarter
        // after it ends more than 100 days out and has no row yet.
        assert_eq!(
            w.deadline("10-K", "2027-01-31").unwrap(),
            DeadlineRow {
                ticker: "NVDA".into(),
                form: "10-K".into(),
                period_end: "2027-01-31".into(),
                due_date: "2027-04-01".into(),
                rule_days: 60,
                filer: "large".into(),
                updated_at: NOW.into(),
                ..Default::default()
            }
        );
        assert_eq!(st.deadlines.len(), 5);
        assert_eq!(o.deadlines, 5);
        assert_eq!(w.alerts(), vec![]);
    }

    #[tokio::test]
    async fn a_second_check_waits_and_then_writes_nothing_new() {
        let w = world();
        let routes = [(NVDA_URL, 200, NVDA), (NT_URL, 200, NT_NVDA)];
        w.run(NOW, &nvda(), &edgar(&routes)).await;
        let before = w.ts.state.borrow().clone();
        // Five minutes later the only company is not due: nothing is read.
        let e = edgar(&routes);
        let o = w.run("2026-12-11T15:05:00Z", &nvda(), &e).await;
        assert_eq!(o, CheckOutcome::default());
        assert!(sent(&e).is_empty());
        assert_eq!(*w.ts.state.borrow(), before);
        // Each later check reads one 8-K's text, the newest first, until
        // every 8-K of the last 120 days is read.
        let recent: Vec<(String, String)> = {
            let st = w.ts.state.borrow();
            eight_k_urls(NVDA, 1045810)
                .into_iter()
                .filter(|(acc, _)| {
                    st.filing(acc)
                        .is_some_and(|f| f.filing_date.as_str() >= "2026-08-13")
                })
                .collect()
        };
        assert!(recent.len() >= 5 && recent.len() <= 12, "{}", recent.len());
        let mut at = utc("2026-12-11T15:15:00Z");
        for (acc, url) in &recent {
            let e = edgar(&routes);
            let o = check_tick(at, &nvda(), &w.ts, &w.es, &*w.base, &e)
                .await
                .unwrap();
            assert_eq!(o.doc, Some(format!("{acc}: read")));
            assert!(o.read_document);
            assert!(!o.new_report);
            assert_eq!(sent(&e), [NVDA_URL, url.as_str()]);
            at += Duration::minutes(15);
        }
        let texts = w.ts.texts.borrow().clone();
        assert_eq!(
            texts
                .iter()
                .map(|t| t.accession.as_str())
                .collect::<Vec<_>>(),
            recent.iter().map(|(a, _)| a.as_str()).collect::<Vec<_>>()
        );
        assert!(texts.iter().all(|t| t.ticker == "NVDA"
            && !t.body_cut
            && t.body == "Item 8.01 Other Events.\nThe company announced something."));
        // An older 8-K is listed without its text, and never read.
        let st = w.ts.state.borrow().clone();
        let old: Vec<&FilingRow> = st
            .filings
            .iter()
            .filter(|f| body::is_read(&f.form) && f.filing_date.as_str() < "2026-08-13")
            .collect();
        assert!(!old.is_empty());
        assert!(old.iter().all(|f| f.read_state == "none"));
        assert!(st.filings.iter().all(|f| f.read_state != "pending"));
        // After that a check is one request and no write.
        let calls = w.ts.calls.get();
        let e = edgar(&routes);
        let o = check_tick(at, &nvda(), &w.ts, &w.es, &*w.base, &e)
            .await
            .unwrap();
        assert_eq!(o.ticker, "NVDA");
        assert_eq!((o.new_filings.len(), o.deadlines, o.dropped), (0, 0, 0));
        assert_eq!(o.doc, None);
        assert_eq!(sent(&e), [NVDA_URL]);
        assert_eq!(w.ts.calls.get(), calls + 1);
        assert_eq!(*w.ts.state.borrow(), st);
        assert_eq!(w.alerts(), vec![]);
    }

    #[tokio::test]
    async fn an_8ks_text_is_stored_word_for_word_after_the_notice() {
        let w = world();
        let newest = eight_k_urls(NVDA, 1045810)[0].clone();
        let routes = [
            (NVDA_URL, 200, NVDA),
            (NT_URL, 200, NT_NVDA),
            (newest.1.as_str(), 200, crate::track::body::tests::NVDA_502),
        ];
        // The notice comes first, though the 8-K is newer.
        let o = w.run(NOW, &nvda(), &edgar(&routes)).await;
        assert_eq!(o.doc, Some(format!("{NT}: read")));
        assert!(w.ts.texts.borrow().is_empty());
        assert_eq!(
            w.ts.state.borrow().filing(&newest.0).unwrap().read_state,
            "pending"
        );
        let o = w
            .run("2026-12-11T15:15:00Z", &nvda(), &edgar(&routes))
            .await;
        assert_eq!(o.doc, Some(format!("{}: read", newest.0)));
        let texts = w.ts.texts.borrow().clone();
        assert_eq!(texts.len(), 1);
        let want = body::read(&notice::text(crate::track::body::tests::NVDA_502));
        assert_eq!(texts[0].body, want.text.unwrap());
        assert!(texts[0]
            .body
            .starts_with("Item 5.02. Departure of Directors"));
        let f = w.ts.state.borrow().filing(&newest.0).cloned().unwrap();
        assert_eq!((f.read_state.as_str(), f.attempts), ("read", 1));
        // The 8-K's text changes no deadline.
        assert_eq!(o.deadlines, 0);
    }

    #[tokio::test]
    async fn an_8k_with_only_its_exhibit_list_is_not_read() {
        // The newest 8-K, as an amendment that only adds exhibits would be.
        let newest = eight_k_urls(NVDA, 1045810)[0].clone();
        let mut json: serde_json::Value = serde_json::from_str(NVDA).unwrap();
        let recent = &mut json["filings"]["recent"];
        let i = recent["accessionNumber"]
            .as_array()
            .unwrap()
            .iter()
            .position(|a| a.as_str() == Some(newest.0.as_str()))
            .unwrap();
        recent["items"][i] = "9.01".into();
        let json = json.to_string();
        let w = world();
        let routes = [(NVDA_URL, 200, json.as_str()), (NT_URL, 200, NT_NVDA)];
        w.run(NOW, &nvda(), &edgar(&routes)).await;
        let st = w.ts.state.borrow();
        let f = st.filing(&newest.0).unwrap();
        assert_eq!((f.items.as_str(), f.read_state.as_str()), ("9.01", "none"));
        // The others wait their turn, each with an item to read.
        let pending: Vec<_> = st
            .filings
            .iter()
            .filter(|f| f.read_state == "pending")
            .collect();
        assert!(!pending.is_empty());
        assert!(pending.iter().all(|f| body::has_text(&f.items)));
    }

    #[tokio::test]
    async fn an_8k_in_an_unknown_shape_is_listed_without_text_and_warned_once() {
        let w = world();
        let newest = eight_k_urls(NVDA, 1045810)[0].clone();
        let routes = [
            (NVDA_URL, 200, NVDA),
            (NT_URL, 200, NT_NVDA),
            (newest.1.as_str(), 200, "<p>See the attached exhibit.</p>"),
        ];
        w.run(NOW, &nvda(), &edgar(&routes)).await;
        let o = w
            .run("2026-12-11T15:15:00Z", &nvda(), &edgar(&routes))
            .await;
        assert_eq!(o.doc, Some(format!("{}: unread", newest.0)));
        assert!(w.ts.texts.borrow().is_empty());
        assert_eq!(
            w.ts.state.borrow().filing(&newest.0).unwrap().read_state,
            "read"
        );
        assert_eq!(
            w.alerts(),
            vec![(format!("track-unread:{}", newest.0), "warn".to_string())]
        );
    }

    #[tokio::test]
    async fn companies_take_turns_one_per_message() {
        let w = world();
        let list = parse_list(
            "NVDA\t1045810\tlarge\tlast-sunday:01\nSPCX\t1181412\tother\tmonth-end:12\n",
        )
        .unwrap();
        let routes = [
            (NVDA_URL, 200, NVDA),
            (NT_URL, 200, NT_NVDA),
            (SPCX_URL, 200, SPCX),
        ];
        let e = edgar(&routes);
        assert_eq!(w.run(NOW, &list, &e).await.ticker, "NVDA");
        assert_eq!(
            w.run("2026-12-11T15:05:00Z", &list, &e).await.ticker,
            "SPCX"
        );
        assert_eq!(w.run("2026-12-11T15:10:00Z", &list, &e).await.ticker, "");
        assert_eq!(
            w.run("2026-12-11T15:15:00Z", &list, &e).await.ticker,
            "NVDA"
        );
        // One submissions request a message (each also read one document).
        let subs: Vec<String> = sent(&e)
            .into_iter()
            .filter(|u| u.contains("/submissions/"))
            .collect();
        assert_eq!(subs, [NVDA_URL, SPCX_URL, NVDA_URL]);
        assert_eq!(sent(&e).len(), 6);
        // A ticker no longer on the list leaves the marks.
        let c: Checked =
            serde_json::from_str(w.es.kv.borrow().get(super::super::KV_CHECKED).unwrap()).unwrap();
        assert_eq!(c.keys().collect::<Vec<_>>(), ["NVDA", "SPCX"]);
        w.run("2026-12-11T15:20:00Z", &list[1..], &e).await;
        let c: Checked =
            serde_json::from_str(w.es.kv.borrow().get(super::super::KV_CHECKED).unwrap()).unwrap();
        assert_eq!(c.keys().collect::<Vec<_>>(), ["SPCX"]);
    }

    #[tokio::test]
    async fn a_new_registrant_gets_edgars_size_class_and_no_reports_before_its_first() {
        let w = world();
        // The list says large; EDGAR says non-accelerated, and EDGAR wins.
        let o = w.run(NOW, &spcx(), &edgar(&[(SPCX_URL, 200, SPCX)])).await;
        assert_eq!(o.errors, Vec::<String>::new());
        let st = w.ts.state.borrow().clone();
        let rows: Vec<(&str, &str, &str, i64, bool)> = {
            let mut v: Vec<_> = st
                .deadlines
                .iter()
                .map(|d| {
                    (
                        d.form.as_str(),
                        d.period_end.as_str(),
                        d.due_date.as_str(),
                        d.rule_days,
                        d.filed_date.is_some(),
                    )
                })
                .collect();
            v.sort_by_key(|r| r.1);
            v
        };
        // No row for 2025-12-31 or 2026-03-31: it had no report due then.
        assert_eq!(
            rows,
            vec![
                ("10-Q", "2026-06-30", "2026-08-14", 45, true),
                ("10-Q", "2026-09-30", "2026-11-16", 45, true),
                ("10-K", "2026-12-31", "2027-03-31", 90, false),
            ]
        );
        assert!(st.deadlines.iter().all(|d| d.filer == "other"));
        assert!(st.notices.is_empty());
    }

    #[tokio::test]
    async fn a_notice_read_on_a_later_check_still_gives_the_report_its_extension() {
        let w = world();
        // The notice's document fails on the first two checks.
        let bad = [(NVDA_URL, 200, NVDA), (NT_URL, 500, "oops")];
        let o = w.run(NOW, &nvda(), &edgar(&bad)).await;
        assert_eq!(o.doc, Some(format!("{NT}: retry")));
        assert!(!o.read_document);
        assert_eq!(o.errors.len(), 1);
        let d = w.deadline("10-Q", "2026-10-25").unwrap();
        assert_eq!((d.extended_due, d.notice_accession), (None, None));
        assert_eq!(d.filed_date.as_deref(), Some("2026-12-09"));
        let nt = w.ts.state.borrow().filing(NT).cloned().unwrap();
        assert_eq!((nt.read_state.as_str(), nt.attempts), ("pending", 1));
        // The third try works: the filed report's row gains the extension,
        // and keeps its due date.
        w.run("2026-12-11T15:15:00Z", &nvda(), &edgar(&bad)).await;
        let good = [(NVDA_URL, 200, NVDA), (NT_URL, 200, NT_NVDA)];
        let o = w.run("2026-12-11T15:30:00Z", &nvda(), &edgar(&good)).await;
        assert_eq!(o.doc, Some(format!("{NT}: read")));
        assert_eq!(o.deadlines, 1);
        let d = w.deadline("10-Q", "2026-10-25").unwrap();
        assert_eq!(d.due_date, "2026-12-04");
        assert_eq!(d.extended_due.as_deref(), Some("2026-12-09"));
        assert_eq!(d.notice_accession.as_deref(), Some(NT));
        assert_eq!(d.updated_at, "2026-12-11T15:30:00Z");
        let nt = w.ts.state.borrow().filing(NT).cloned().unwrap();
        assert_eq!((nt.read_state.as_str(), nt.attempts), ("read", 3));
        assert_eq!(w.alerts(), vec![]);
    }

    #[tokio::test]
    async fn a_notice_that_never_loads_is_given_up_with_one_alert() {
        let w = world();
        let bad = [(NVDA_URL, 200, NVDA), (NT_URL, 404, "Not Found")];
        for at in [NOW, "2026-12-11T15:15:00Z", "2026-12-11T15:30:00Z"] {
            w.run(at, &nvda(), &edgar(&bad)).await;
        }
        let nt = w.ts.state.borrow().filing(NT).cloned().unwrap();
        assert_eq!((nt.read_state.as_str(), nt.attempts), ("failed", 3));
        assert_eq!(
            w.alerts(),
            vec![(format!("track-read-failed:{NT}"), "error".to_string())]
        );
        // Not tried again: the next check goes on to an 8-K.
        let e = edgar(&bad);
        let o = w.run("2026-12-11T15:45:00Z", &nvda(), &e).await;
        assert!(o
            .doc
            .as_deref()
            .is_some_and(|d| !d.starts_with(NT) && d.ends_with(": read")));
        assert_eq!(sent(&e).len(), 2);
        assert!(!sent(&e).contains(&NT_URL.to_string()));
        assert!(w.ts.state.borrow().notices.is_empty());
    }

    #[tokio::test]
    async fn a_notice_whose_reads_were_all_killed_is_given_up_without_another_read() {
        let w = world();
        let routes = [(NVDA_URL, 200, NVDA), (NT_URL, 200, NT_NVDA)];
        w.run(NOW, &nvda(), &edgar(&routes)).await;
        // As three killed invocations leave it: three attempts written,
        // nothing read, and the deadline row never given its extension.
        {
            let mut st = w.ts.state.borrow_mut();
            let f = st.filings.iter_mut().find(|f| f.accession == NT).unwrap();
            f.read_state = "pending".into();
            f.attempts = 3;
            st.notices.clear();
            st.deadlines.retain(|d| d.period_end != "2027-01-31");
        }
        let e = edgar(&routes);
        let o = w.run("2026-12-11T15:15:00Z", &nvda(), &e).await;
        // No fourth read; the notice is given up with one alert, and the
        // rest of the check still runs (the missing deadline row is back).
        assert_eq!(sent(&e), [NVDA_URL]);
        assert_eq!(o.doc, Some(format!("{NT}: failed")));
        assert!(!o.read_document);
        let nt = w.ts.state.borrow().filing(NT).cloned().unwrap();
        assert_eq!((nt.read_state.as_str(), nt.attempts), ("failed", 3));
        assert!(w.deadline("10-K", "2027-01-31").is_some());
        assert_eq!(
            w.alerts(),
            vec![(format!("track-read-failed:{NT}"), "error".to_string())]
        );
    }

    #[tokio::test]
    async fn sec_refusing_a_notice_does_not_count_as_a_try() {
        let w = world();
        let refused = [(NVDA_URL, 200, NVDA), (NT_URL, 429, "slow down")];
        for at in [
            NOW,
            "2026-12-11T15:15:00Z",
            "2026-12-11T15:30:00Z",
            "2026-12-11T15:45:00Z",
        ] {
            let o = w.run(at, &nvda(), &edgar(&refused)).await;
            assert!(o.throttled);
            assert_eq!(o.doc, Some(format!("{NT}: retry")));
            assert!(!o.read_document);
        }
        let nt = w.ts.state.borrow().filing(NT).cloned().unwrap();
        assert_eq!((nt.read_state.as_str(), nt.attempts), ("pending", 0));
        assert_eq!(
            w.alerts(),
            vec![("sec-throttled:2026-12-11".to_string(), "error".to_string())]
        );
        // Once EDGAR answers, it is read.
        let good = [(NVDA_URL, 200, NVDA), (NT_URL, 200, NT_NVDA)];
        let o = w.run("2026-12-11T16:00:00Z", &nvda(), &edgar(&good)).await;
        assert_eq!(o.doc, Some(format!("{NT}: read")));
    }

    #[tokio::test]
    async fn a_notice_in_an_unknown_shape_is_stored_empty_with_a_warning() {
        let w = world();
        let e = edgar(&[
            (NVDA_URL, 200, NVDA),
            (NT_URL, 200, "<p>Please see the attached.</p>"),
        ]);
        let o = w.run(NOW, &nvda(), &e).await;
        assert_eq!(o.doc, Some(format!("{NT}: unread")));
        assert!(!o.read_document);
        let st = w.ts.state.borrow().clone();
        assert_eq!(st.filing(NT).unwrap().read_state, "read");
        assert_eq!(
            st.notices,
            vec![NoticeRow {
                accession: NT.into(),
                ticker: "NVDA".into(),
                late_form: Some("10-Q".into()),
                ..Default::default()
            }]
        );
        // With no period read, the report's row has no notice.
        assert_eq!(
            w.deadline("10-Q", "2026-10-25").unwrap().notice_accession,
            None
        );
        assert_eq!(
            w.alerts(),
            vec![(format!("track-unread:{NT}"), "warn".to_string())]
        );
    }

    #[tokio::test]
    async fn sec_refusing_the_request_alerts_and_stores_nothing() {
        let w = world();
        let e = edgar(&[(NVDA_URL, 403, "Forbidden")]);
        let o = w.run(NOW, &nvda(), &e).await;
        assert!(o.throttled);
        assert_eq!(o.errors, ["NVDA: submissions: http status 403"]);
        assert_eq!(*w.ts.state.borrow(), TrackState::default());
        assert_eq!(
            w.alerts(),
            vec![("sec-throttled:2026-12-11".to_string(), "error".to_string())]
        );
        // Marked all the same: not asked again on the next poll.
        let e = edgar(&[(NVDA_URL, 403, "Forbidden")]);
        w.run("2026-12-11T15:05:00Z", &nvda(), &e).await;
        assert!(sent(&e).is_empty());
        // Another failure is reported without the alert.
        let w = world();
        let o = w
            .run(NOW, &nvda(), &edgar(&[(NVDA_URL, 500, "oops")]))
            .await;
        assert!(!o.throttled);
        assert_eq!(w.alerts(), vec![]);
    }

    #[tokio::test]
    async fn a_wrong_fiscal_rule_writes_no_upcoming_deadline() {
        let w = world();
        // Nvidia's quarters do not end on month ends.
        let list = parse_list("NVDA\t1045810\tlarge\tmonth-end:01\n").unwrap();
        assert_eq!(list[0].fiscal, Fiscal::MonthEnd(1));
        let e = edgar(&[(NVDA_URL, 200, NVDA), (NT_URL, 200, NT_NVDA)]);
        let o = w.run(NOW, &list, &e).await;
        assert!(o.errors[0].contains("which its fiscal rule in tracked.tsv does not give"));
        let st = w.ts.state.borrow().clone();
        // The four filed reports have rows; nothing is shown as upcoming.
        assert_eq!(st.deadlines.len(), 4);
        assert!(st.deadlines.iter().all(|d| d.filed_accession.is_some()));
        assert_eq!(
            w.alerts(),
            vec![(
                "track-fiscal:NVDA:2026-12-11".to_string(),
                "warn".to_string()
            )]
        );
    }

    #[tokio::test]
    async fn a_missing_table_fails_before_anything_is_marked() {
        let base = Rc::new(MemStore::default());
        let es = MemEarningsStore::new(base.clone());
        let ts = MemTrackStore {
            fail: Some("track_state: no such table: tracked_filings".into()),
            ..Default::default()
        };
        let e = edgar(&[(NVDA_URL, 200, NVDA)]);
        let err = check_tick(utc(NOW), &nvda(), &ts, &es, &*base, &e)
            .await
            .unwrap_err();
        assert!(crate::track::missing_table(&err));
        assert!(sent(&e).is_empty());
        assert!(es.kv.borrow().is_empty());
        // The generator then marks every company, so polls wait 15 minutes.
        mark_all_checked(&es, &nvda(), utc(NOW)).await.unwrap();
        assert_eq!(
            crate::track::follow_up_for(Some("true"), &nvda(), &es, utc("2026-12-11T15:10:00Z"))
                .await
                .unwrap(),
            None
        );
    }

    #[test]
    fn only_a_notice_filed_in_time_with_its_box_checked_extends() {
        let t = &nvda()[0];
        let today: NaiveDate = "2026-12-20".parse().unwrap();
        let filing = |acc: &str, form: &str, period: &str, filed: &str| FilingRow {
            accession: acc.into(),
            ticker: "NVDA".into(),
            form: form.into(),
            period: Some(period.into()),
            filing_date: filed.into(),
            accepted_at: format!("{filed}T21:00:00Z"),
            ..Default::default()
        };
        let notice = |acc: &str, seeks: Option<bool>| NoticeRow {
            accession: acc.into(),
            ticker: "NVDA".into(),
            late_form: Some("10-Q".into()),
            period_end: Some("2026-10-25".into()),
            seeks_extension: seeks,
            ..Default::default()
        };
        let row = |st: &TrackState| {
            deadlines(today, utc(NOW), t, Filer::Large, st)
                .rows
                .into_iter()
                .find(|d| d.period_end == "2026-10-25")
                .unwrap()
        };
        let base = filing("q2", "10-Q", "2026-07-26", "2026-08-26");
        // Due Friday Dec 4. A notice on Monday Dec 7 is in time.
        let st = TrackState {
            filings: vec![
                base.clone(),
                filing("nt", "NT 10-Q", "2026-12-07", "2026-12-07"),
            ],
            notices: vec![notice("nt", Some(true))],
            ..Default::default()
        };
        let d = row(&st);
        assert_eq!(
            (d.extended_due.as_deref(), d.notice_accession.as_deref()),
            (Some("2026-12-09"), Some("nt"))
        );
        // One on Tuesday Dec 8 is not: no extension, though the row names it.
        let st = TrackState {
            filings: vec![
                base.clone(),
                filing("nt", "NT 10-Q", "2026-12-08", "2026-12-08"),
            ],
            notices: vec![notice("nt", Some(true))],
            ..Default::default()
        };
        let d = row(&st);
        assert_eq!(
            (d.extended_due.as_deref(), d.notice_accession.as_deref()),
            (None, Some("nt"))
        );
        // Two notices: an amended one without the box does not undo the
        // first one's extension, and the row names the one that extends.
        let st = TrackState {
            filings: vec![
                base.clone(),
                filing("nt1", "NT 10-Q", "2026-12-04", "2026-12-04"),
                filing("nt2", "NT 10-Q", "2026-12-07", "2026-12-07"),
            ],
            notices: vec![notice("nt1", Some(true)), notice("nt2", None)],
            ..Default::default()
        };
        let d = row(&st);
        assert_eq!(
            (d.extended_due.as_deref(), d.notice_accession.as_deref()),
            (Some("2026-12-09"), Some("nt1"))
        );
        // Neither extends: the row names the newest.
        let st = TrackState {
            filings: st.filings.clone(),
            notices: vec![notice("nt1", Some(false)), notice("nt2", None)],
            ..Default::default()
        };
        let d = row(&st);
        assert_eq!(
            (d.extended_due.as_deref(), d.notice_accession.as_deref()),
            (None, Some("nt2"))
        );
    }

    #[test]
    fn deadlines_follow_a_report_once_it_is_filed_and_drop_stale_rows() {
        let t = &nvda()[0];
        let today: NaiveDate = "2026-12-05".parse().unwrap();
        let filing = |acc: &str, form: &str, period: &str, filed: &str| FilingRow {
            accession: acc.into(),
            ticker: "NVDA".into(),
            form: form.into(),
            period: Some(period.into()),
            filing_date: filed.into(),
            accepted_at: format!("{filed}T21:00:00Z"),
            ..Default::default()
        };
        let mut st = TrackState {
            filings: vec![filing("q2", "10-Q", "2026-07-26", "2026-08-26")],
            ..Default::default()
        };
        // Dec 5: the Q3 10-Q is past due with no notice read yet.
        let plan = deadlines(today, utc(NOW), t, Filer::Large, &st);
        let q3 = plan
            .rows
            .iter()
            .find(|d| d.period_end == "2026-10-25")
            .unwrap();
        assert_eq!(
            (q3.due_date.as_str(), &q3.extended_due, &q3.filed_date),
            ("2026-12-04", &None, &None)
        );
        st.apply(&TrackWrite {
            deadlines: plan.rows.clone(),
            ..Default::default()
        });
        // A stale unfiled row (a period the rule does not give) is dropped;
        // a filed one never is.
        st.deadlines.push(DeadlineRow {
            ticker: "NVDA".into(),
            form: "10-Q".into(),
            period_end: "2026-10-31".into(),
            due_date: "2026-12-10".into(),
            ..Default::default()
        });
        // The notice arrives, with its box checked.
        st.filings
            .push(filing("nt", "NT 10-Q", "2026-12-04", "2026-12-04"));
        st.notices.push(NoticeRow {
            accession: "nt".into(),
            ticker: "NVDA".into(),
            late_form: Some("10-Q".into()),
            period_end: Some("2026-10-25".into()),
            seeks_extension: Some(true),
            ..Default::default()
        });
        let plan = deadlines(today, utc(NOW), t, Filer::Large, &st);
        assert_eq!(plan.rows.len(), 1);
        assert_eq!(plan.rows[0].extended_due.as_deref(), Some("2026-12-09"));
        assert_eq!(plan.rows[0].notice_accession.as_deref(), Some("nt"));
        assert_eq!(
            plan.drops,
            vec![(
                "NVDA".to_string(),
                "10-Q".to_string(),
                "2026-10-31".to_string()
            )]
        );
        st.apply(&TrackWrite {
            deadlines: plan.rows,
            drop_deadlines: plan.drops,
            ..Default::default()
        });
        // A notice without the box gives no extended date.
        st.notices[0].seeks_extension = Some(false);
        let plan = deadlines(today, utc(NOW), t, Filer::Large, &st);
        assert_eq!(plan.rows[0].extended_due, None);
        assert_eq!(plan.rows[0].notice_accession.as_deref(), Some("nt"));
        st.notices[0].seeks_extension = Some(true);
        // The 10-Q is filed: the row records it. Later the company's size
        // class changes; the filed row keeps the due date it had.
        st.filings
            .push(filing("q3", "10-Q", "2026-10-25", "2026-12-09"));
        let plan = deadlines(
            "2026-12-10".parse().unwrap(),
            utc(NOW),
            t,
            Filer::Large,
            &st,
        );
        st.apply(&TrackWrite {
            deadlines: plan.rows,
            ..Default::default()
        });
        let plan = deadlines(
            "2026-12-10".parse().unwrap(),
            utc(NOW),
            t,
            Filer::Other,
            &st,
        );
        let filed: Vec<&DeadlineRow> = plan
            .rows
            .iter()
            .filter(|d| d.filed_accession.is_some())
            .collect();
        assert_eq!(filed, Vec::<&DeadlineRow>::new());
        // Only the unfiled 10-K moves to the new class's 90 days.
        assert_eq!(plan.rows.len(), 1);
        assert_eq!(
            (
                plan.rows[0].form.as_str(),
                plan.rows[0].rule_days,
                plan.rows[0].due_date.as_str()
            ),
            ("10-K", 90, "2027-05-03")
        );
        // A report still missing when a later one is filed stays, overdue:
        // here the 10-K for fiscal 2027 arrives while Q3's 10-Q is not in.
        let mut late = TrackState {
            filings: vec![
                filing("q2", "10-Q", "2026-07-26", "2026-08-26"),
                filing("k", "10-K", "2027-01-31", "2027-03-20"),
            ],
            ..Default::default()
        };
        let day: NaiveDate = "2027-03-25".parse().unwrap();
        let plan = deadlines(day, utc(NOW), t, Filer::Large, &late);
        let q3 = plan
            .rows
            .iter()
            .find(|d| d.period_end == "2026-10-25")
            .unwrap();
        assert_eq!(
            (q3.due_date.as_str(), &q3.filed_date),
            ("2026-12-04", &None)
        );
        late.apply(&TrackWrite {
            deadlines: plan.rows,
            ..Default::default()
        });
        let plan = deadlines(day, utc(NOW), t, Filer::Large, &late);
        assert_eq!((plan.rows.len(), plan.drops.len()), (0, 0));
        // A period before the company's first stored report has no row.
        assert!(late
            .deadlines
            .iter()
            .all(|d| d.period_end.as_str() > "2026-07-26" || d.filed_accession.is_some()));
        // A report on file that no row can be matched to is not missing.
        // EDGAR gave the Q1 10-Q no period: Q1 is taken as filed, and a
        // quarter with nothing filed is still overdue.
        let mut loose = TrackState {
            filings: vec![
                filing("k0", "10-K", "2026-01-25", "2026-03-10"),
                FilingRow {
                    period: None,
                    ..filing("q1", "10-Q", "2026-04-26", "2026-05-20")
                },
                filing("q3", "10-Q", "2026-10-25", "2026-11-20"),
            ],
            ..Default::default()
        };
        let unfiled = |st: &TrackState| -> Vec<String> {
            deadlines(day, utc(NOW), t, Filer::Large, st)
                .rows
                .into_iter()
                .filter(|d| d.filed_accession.is_none() && d.period_end.as_str() < "2026-12-31")
                .map(|d| format!("{} {}", d.form, d.period_end))
                .collect()
        };
        assert_eq!(unfiled(&loose), vec!["10-Q 2026-07-26"]);
        // An amendment or a transition report for a period covers it, as
        // either kind (a 10-KT can stand where the rule expected a 10-Q).
        loose
            .filings
            .push(filing("kt", "10-KT", "2026-07-26", "2026-09-20"));
        assert_eq!(unfiled(&loose), Vec::<String>::new());
        // An amendment with no period covers nothing: one restating Q1,
        // filed after Q3's deadline, does not hide that Q3 is missing.
        let mut amended = TrackState {
            filings: vec![
                filing("k0", "10-K", "2026-01-25", "2026-03-10"),
                filing("q1", "10-Q", "2026-04-26", "2026-05-20"),
                filing("q2", "10-Q", "2026-07-26", "2026-08-26"),
            ],
            ..Default::default()
        };
        assert_eq!(unfiled(&amended), vec!["10-Q 2026-10-25"]);
        amended.filings.push(FilingRow {
            period: None,
            ..filing("q1a", "10-Q/A", "2026-04-26", "2026-12-10")
        });
        assert_eq!(unfiled(&amended), vec!["10-Q 2026-10-25"]);
        // A company with no report stored has no rows.
        let empty = TrackState::default();
        assert_eq!(
            deadlines(today, utc(NOW), t, Filer::Large, &empty),
            DeadlinePlan::default()
        );
    }
}
