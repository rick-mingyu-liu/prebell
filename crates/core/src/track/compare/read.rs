//! The `track:text` step: one message reads one report's document (design
//! section 3), and which reports a new one is compared with (section 2).

use std::cell::{Cell, RefCell};
use std::cmp::Reverse;

use async_trait::async_trait;
use chrono::{DateTime, Duration, NaiveDate, Utc};

use super::brief::{ReportFacts, ReportText, Section};
use super::text::{self, TEXT_VERSION};
use crate::clock::et;
use crate::edgar::Edgar;
use crate::jobs::alert_once_today;
use crate::providers::{Http, ProviderError, Timer};
use crate::store::Store;
use crate::track::fiscal::Report;
use crate::track::iso;

/// A report is compared when it was filed at most this many days ago.
pub const COMPARE_DAYS: i64 = 45;
/// Bytes of a report's document read at most (the annual reports measured
/// are 2.0 to 2.6 MB).
pub const TEXT_MAX_BYTES: usize = 6 * 1024 * 1024;
/// Bytes of prose one section may have: it is one D1 value, at most 2 MB, and
/// no real one comes near.
pub const SECTION_MAX_BYTES: usize = 1_500_000;
/// Tries a document gets before its report is `failed`.
pub const TEXT_MAX_TRIES: i64 = 3;

/// A tracked 10-Q or 10-K with the state of its text and its comparison.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct ReportRow {
    pub accession: String,
    pub ticker: String,
    pub form: String,
    /// YYYY-MM-DD.
    pub filing_date: String,
    pub accepted_at: String,
    pub period: Option<String>,
    pub doc_url: Option<String>,
    /// `tracked_report_reads` columns; `None`, 0 and `None` without a row.
    pub read_state: Option<String>,
    pub read_attempts: i64,
    pub rule_version: Option<String>,
    /// `tracked_comparisons.state`; `None` without a row.
    pub comparison: Option<String>,
}

impl ReportRow {
    /// What `ReportText` and the brief say of the report; `None` for another
    /// form or an unreadable date.
    pub fn facts(&self) -> Option<ReportFacts> {
        Some(ReportFacts {
            accession: self.accession.clone(),
            report: Report::of_form(&self.form)?,
            period: self.period.as_deref()?.parse().ok()?,
            filed: self.filing_date.parse().ok()?,
        })
    }

    /// The state of its text under the rules of today.
    fn state(&self) -> Option<&str> {
        self.read_state
            .as_deref()
            .filter(|_| self.rule_version.as_deref() == Some(TEXT_VERSION))
    }

    pub fn is_read(&self) -> bool {
        self.state() == Some("read")
    }

    pub fn is_failed(&self) -> bool {
        self.state() == Some("failed")
    }

    fn is_filed_since(&self, day: NaiveDate) -> bool {
        self.filing_date
            .parse::<NaiveDate>()
            .is_ok_and(|d| d >= day)
    }
}

/// `tracked_report_reads` row (`migrations/0013_tracked_comparisons.sql`).
#[derive(Debug, Clone, PartialEq, Default)]
pub struct ReadRow {
    pub accession: String,
    pub ticker: String,
    /// pending | read | failed
    pub state: String,
    pub attempts: i64,
    pub rule_version: String,
    /// Section keys, comma separated.
    pub missing: String,
    pub cut: bool,
    pub chars: i64,
    pub updated_at: String,
}

/// `tracked_report_texts` row: one section's paragraphs, one a line. A
/// section found without prose has an empty body.
#[derive(Debug, Clone, PartialEq)]
pub struct SectionText {
    pub accession: String,
    pub section: Section,
    pub ticker: String,
    pub body: String,
}

/// What the text step reads and writes; each call is one D1 query or batch.
#[async_trait(?Send)]
pub trait TextStore {
    /// Every tracked 10-Q and 10-K (no amendment, no transition report),
    /// whatever its age, in any order. Never a body.
    async fn report_rows(&self) -> Result<Vec<ReportRow>, String>;
    /// Insert or replace the row by accession.
    async fn read_write(&self, row: &ReadRow) -> Result<(), String>;
    /// One batch: the row, and `texts` in place of every section stored for
    /// its accession.
    async fn text_write(&self, row: &ReadRow, texts: &[SectionText]) -> Result<(), String>;
    /// The stored sections of these reports, in any order.
    async fn report_texts(&self, accessions: &[&str]) -> Result<Vec<SectionText>, String>;
}

/// The stored text of the report `row` out of `texts`; `None` when it has
/// none.
pub fn report_text(row: &ReportRow, texts: &[SectionText]) -> Option<ReportText> {
    let sections: Vec<(Section, Vec<String>)> = Section::ALL
        .into_iter()
        .filter_map(|s| {
            let t = texts
                .iter()
                .find(|t| t.section == s && t.accession == row.accession)?;
            Some((s, t.body.lines().map(String::from).collect()))
        })
        .collect();
    let facts = row.facts().filter(|_| !sections.is_empty())?;
    Some(ReportText { facts, sections })
}

/// What a new report is compared with (design section 2).
#[derive(Debug, Clone, PartialEq)]
pub enum Plan<'a> {
    /// No report in the table meets the rule; what was looked for, in words.
    NoPrevious {
        looked_for: String,
    },
    Against(Against<'a>),
}

#[derive(Debug, Clone, PartialEq)]
pub struct Against<'a> {
    pub previous: &'a ReportRow,
    pub like_for_like: bool,
    /// The rest of the baseline in the table, newest first.
    pub others: Vec<&'a ReportRow>,
    /// Baseline reports the table does not hold, in words.
    pub not_held: Vec<String>,
}

impl Against<'_> {
    /// `Brief::baseline_missing`, once every document was read or given up.
    pub fn baseline_missing(&self) -> Vec<String> {
        self.others
            .iter()
            .filter(|r| r.is_failed())
            .map(|r| r.accession.clone())
            .chain(self.not_held.iter().cloned())
            .collect()
    }
}

/// Days from one quarter's end to the next one's, at most.
const QUARTER_MAX_DAYS: i64 = 100;
/// A 10-Q's period ends at most this many days after its last 10-K's: three
/// quarters and a week.
const ANNUAL_MAX_DAYS: i64 = 290;

/// What the report `new` is compared with, among the rows of its company
/// (any others are passed over). `None` when it is no 10-Q or 10-K with a
/// period.
pub fn plan<'a>(rows: &'a [ReportRow], new: &ReportRow) -> Option<Plan<'a>> {
    let facts = new.facts()?;
    let days_before = |period: NaiveDate| (facts.period - period).num_days();
    // Earlier periods, the latest first; one row for each period.
    let mut before: Vec<(ReportFacts, &ReportRow)> = rows
        .iter()
        .filter(|r| r.ticker == new.ticker)
        .filter_map(|r| Some((r.facts()?, r)))
        .filter(|(f, _)| f.period < facts.period)
        .collect();
    before.sort_by_key(|(f, r)| Reverse((f.period, r.accepted_at.as_str())));
    before.dedup_by_key(|(f, _)| f.period);

    let (previous, looked_for) = match facts.report {
        Report::Annual => (
            before.iter().position(|(f, _)| {
                f.report == Report::Annual && (350..=380).contains(&days_before(f.period))
            }),
            "10-K for a year ended 350 to 380 days before",
        ),
        Report::Quarterly => (
            before
                .first()
                .filter(|(f, _)| (80..=QUARTER_MAX_DAYS).contains(&days_before(f.period)))
                .map(|_| 0),
            "10-Q or 10-K for a period ended 80 to 100 days before",
        ),
    };
    let Some(at) = previous else {
        return Some(Plan::NoPrevious {
            looked_for: format!("{looked_for} {}", facts.period),
        });
    };

    // From the last 10-K on.
    let annual = match facts.report {
        Report::Annual => Some(at),
        Report::Quarterly => before.iter().position(|(f, _)| {
            f.report == Report::Annual && days_before(f.period) <= ANNUAL_MAX_DAYS
        }),
    };
    let mut not_held = Vec::new();
    let mut others = Vec::new();
    let mut after = facts.period;
    for (i, (f, r)) in before.iter().enumerate() {
        let is_gap = (after - f.period).num_days() > QUARTER_MAX_DAYS;
        if annual.map_or(is_gap, |k| i > k) {
            break;
        }
        if is_gap {
            not_held.push(format!(
                "10-Q for a period between {} and {after}",
                f.period
            ));
        }
        if i != at {
            others.push(*r);
        }
        after = f.period;
    }
    if annual.is_none() {
        not_held.push(format!("10-K for the fiscal year before {after}"));
    }
    let (f, previous) = &before[at];
    Some(Plan::Against(Against {
        previous,
        like_for_like: f.report == facts.report,
        others,
        not_held,
    }))
}

/// A comparison of `row` is not final and was not given up for its age.
fn is_open(row: &ReportRow, since: NaiveDate) -> bool {
    row.facts().is_some()
        && row.is_filed_since(since)
        && matches!(row.comparison.as_deref(), None | Some("pending"))
}

/// The first document the comparison of `new` still needs: its own, the
/// previous report's, the rest of its baseline. None when it has nothing to
/// compare with, or cannot be made without a text that was given up.
fn needed<'a>(rows: &'a [ReportRow], new: &'a ReportRow) -> Option<&'a ReportRow> {
    let Plan::Against(p) = plan(rows, new)? else {
        return None;
    };
    if new.is_failed() || p.previous.is_failed() {
        return None;
    }
    [new, p.previous]
        .into_iter()
        .chain(p.others)
        .find(|r| !r.is_read() && !r.is_failed())
}

/// What the message queues after it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Next {
    /// Another document waits: `track:text`.
    Text,
    /// No document can be read now and a report is open: `track:compare`,
    /// which also closes a comparison that is past its days.
    Compare,
    /// Nothing now; the next hourly message goes on.
    Nothing,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TextOutcome {
    /// For the log.
    pub line: String,
    pub next: Next,
}

/// The document to read first, newest new report first, or what comes when
/// there is none.
fn wanted(rows: &[ReportRow], since: NaiveDate) -> Result<&ReportRow, Next> {
    let mut open: Vec<&ReportRow> = rows.iter().filter(|r| is_open(r, since)).collect();
    open.sort_by_key(|r| Reverse((r.accepted_at.as_str(), r.accession.as_str())));
    if let Some(r) = open.iter().find_map(|new| needed(rows, new)) {
        return Ok(r);
    }
    // One begun and past its days is still to be closed as failed.
    let is_overdue =
        |r: &ReportRow| r.comparison.as_deref() == Some("pending") && !r.is_filed_since(since);
    if open.is_empty() && !rows.iter().any(is_overdue) {
        Err(Next::Nothing)
    } else {
        Err(Next::Compare)
    }
}

/// A report's document as sent, and whether it was cut at `TEXT_MAX_BYTES`.
#[async_trait(?Send)]
pub trait ReportDocs {
    async fn report_html(&self, url: &str) -> Result<(String, bool), ProviderError>;
}

#[async_trait(?Send)]
impl<H: Http, T: Timer> ReportDocs for Edgar<H, T> {
    async fn report_html(&self, url: &str) -> Result<(String, bool), ProviderError> {
        let html = self.document_html(url, TEXT_MAX_BYTES).await?;
        // A character split by the cap is dropped: up to 3 bytes.
        let cut = html.len() + 4 > TEXT_MAX_BYTES;
        Ok((html, cut))
    }
}

/// The error before migration 0013 is applied.
fn missing_table(err: &str) -> bool {
    [
        "tracked_report_reads",
        "tracked_report_texts",
        "tracked_comparisons",
    ]
    .iter()
    .any(|t| err.contains(&format!("no such table: {t}")))
}

/// One `track:text` message: one report's document. `Err` is a store error.
///
/// D1 queries (each store call is one): the candidates, the try's write and
/// the text's batch; 2 more for an alert.
pub async fn text_tick(
    now: DateTime<Utc>,
    store: &dyn TextStore,
    alerts: &dyn Store,
    src: &dyn ReportDocs,
) -> Result<TextOutcome, String> {
    let outcome = |line: String, next: Next| Ok(TextOutcome { line, next });
    let mut rows = match store.report_rows().await {
        Ok(r) => r,
        Err(e) if missing_table(&e) => {
            return outcome(
                "track:text: tables missing (apply migration 0013); skipped".into(),
                Next::Nothing,
            )
        }
        Err(e) => return Err(e),
    };
    let since = et(now).date_naive() - Duration::days(COMPARE_DAYS);
    let r = match wanted(&rows, since) {
        Ok(r) => r.clone(),
        Err(next) => return outcome("track:text: no document waits".into(), next),
    };
    let label = format!(
        "track:text {} ({} {} of {})",
        r.accession, r.ticker, r.form, r.filing_date
    );
    let mut row = ReadRow {
        accession: r.accession.clone(),
        ticker: r.ticker.clone(),
        state: "pending".into(),
        attempts: r.state().map_or(0, |_| r.read_attempts),
        rule_version: TEXT_VERSION.into(),
        updated_at: iso(now),
        ..Default::default()
    };
    let given_up = match (&r.doc_url, row.attempts >= TEXT_MAX_TRIES) {
        (None, _) => Err("EDGAR's filing list names no document for it".to_string()),
        // The last try began and never finished (the message was killed).
        (Some(_), true) => Err("its last try did not finish".to_string()),
        (Some(url), false) => Ok(url),
    };
    let line = match given_up {
        Err(why) => give_up(&mut row, &r, &why, store, alerts).await?,
        Ok(url) => {
            // Counted before EDGAR is asked, so a killed message counts too.
            row.attempts += 1;
            store.read_write(&row).await?;
            match src.report_html(url).await {
                Ok((html, _)) if html.trim().is_empty() => {
                    failed_try(&mut row, &r, "the document came empty", store, alerts).await?
                }
                Ok((html, cut)) => keep(&mut row, &r, &html, cut, store, alerts).await?,
                Err(e @ ProviderError::Http(403 | 429)) => {
                    // EDGAR refusing requests says nothing about this
                    // report: the try is not counted, and the next request
                    // waits for the hour. The comparison step makes none, and
                    // closes a report refused for all its days.
                    row.attempts -= 1;
                    store.read_write(&row).await?;
                    let msg = format!(
                        "SEC EDGAR refused requests (403/429) in the watchlist's report texts: {}: {e}",
                        r.accession
                    );
                    alert_once_today(now, "sec-throttled", "error", &msg, alerts).await?;
                    return outcome(
                        format!("{label}: {e}; refused by EDGAR, try not counted"),
                        Next::Compare,
                    );
                }
                Err(e) => failed_try(&mut row, &r, &e.to_string(), store, alerts).await?,
            }
        }
    };
    let line = format!("{label}: {line}");
    if row.state == "pending" {
        // Tried again in an hour.
        return outcome(line, Next::Compare);
    }
    for of in rows.iter_mut().filter(|x| x.accession == row.accession) {
        of.read_state = Some(row.state.clone());
        of.read_attempts = row.attempts;
        of.rule_version = Some(row.rule_version.clone());
    }
    let next = wanted(&rows, since).map_or_else(|next| next, |_| Next::Text);
    outcome(line, next)
}

/// Stores the document's sections, or gives the report up when it does not
/// have the shape the rules know; the log note.
async fn keep(
    row: &mut ReadRow,
    r: &ReportRow,
    html: &str,
    cut: bool,
    store: &dyn TextStore,
    alerts: &dyn Store,
) -> Result<String, String> {
    let report = Report::of_form(&r.form).ok_or("not a 10-Q or 10-K")?;
    let mut lines = text::lines(html);
    if cut {
        lines = text::before_cut(lines);
    }
    let found = text::sections(&lines, report);
    let missing: Vec<&str> = found.missing.iter().map(|s| s.key()).collect();
    row.missing = missing.join(",");
    row.cut = cut;
    row.chars = found.chars as i64;
    if !found.is_readable() {
        let why = format!(
            "its document does not have the sections the rules know (missing: {})",
            missing.join(", ")
        );
        return give_up(row, r, &why, store, alerts).await;
    }
    let texts: Vec<SectionText> = found
        .found
        .into_iter()
        .map(|(section, paragraphs)| SectionText {
            accession: row.accession.clone(),
            section,
            ticker: row.ticker.clone(),
            body: paragraphs.join("\n"),
        })
        .collect();
    if let Some(t) = texts.iter().find(|t| t.body.len() > SECTION_MAX_BYTES) {
        let why = format!(
            "its section {} has {} bytes of prose, too many to store",
            t.section.key(),
            t.body.len()
        );
        return give_up(row, r, &why, store, alerts).await;
    }
    row.state = "read".into();
    store.text_write(row, &texts).await?;
    let mut line = format!("read, {} sections, {} characters", texts.len(), row.chars);
    if !row.missing.is_empty() {
        line += &format!(", missing: {}", missing.join(", "));
    }
    if cut {
        line += ", cut at the cap";
    }
    Ok(line)
}

/// A try that failed: the last one gives the report up.
async fn failed_try(
    row: &mut ReadRow,
    r: &ReportRow,
    why: &str,
    store: &dyn TextStore,
    alerts: &dyn Store,
) -> Result<String, String> {
    if row.attempts >= TEXT_MAX_TRIES {
        return give_up(row, r, why, store, alerts).await;
    }
    Ok(format!("{why}; try {} of {TEXT_MAX_TRIES}", row.attempts))
}

/// Stores the report as `failed`, with one alert for it. An alert that
/// cannot be written is logged and does not hold up the row.
async fn give_up(
    row: &mut ReadRow,
    r: &ReportRow,
    why: &str,
    store: &dyn TextStore,
    alerts: &dyn Store,
) -> Result<String, String> {
    row.state = "failed".into();
    let key = format!("track-text-failed:{}", row.accession);
    let msg = format!(
        "Watchlist: the text of the {} that {} filed on {} cannot be read, {} tries: {why}",
        r.form, r.ticker, r.filing_date, row.attempts
    );
    let alerted = match alerts.has_alert(&key).await {
        Ok(true) => Ok(()),
        Ok(false) => alerts.add_alert(&key, "warn", &msg).await,
        Err(e) => Err(e),
    };
    let note = alerted.map_or_else(|e| format!("; alert {key} failed: {e}"), |()| String::new());
    store.read_write(row).await?;
    Ok(format!("{why}; failed after {} tries{note}", row.attempts))
}

/// In-memory `TextStore` for tests.
#[derive(Default)]
pub struct MemTextStore {
    /// The tracked reports; their read columns come from `reads`.
    pub reports: RefCell<Vec<ReportRow>>,
    pub reads: RefCell<Vec<ReadRow>>,
    pub texts: RefCell<Vec<SectionText>>,
    /// Calls made (each one D1 query or batch in the generator).
    pub calls: Cell<usize>,
    /// When set, every call fails with this message (a missing table).
    pub fail: Option<String>,
}

impl MemTextStore {
    fn call(&self) -> Result<(), String> {
        self.calls.set(self.calls.get() + 1);
        self.fail.clone().map_or(Ok(()), Err)
    }

    pub fn read(&self, accession: &str) -> Option<ReadRow> {
        self.reads
            .borrow()
            .iter()
            .find(|r| r.accession == accession)
            .cloned()
    }

    fn put(&self, row: &ReadRow) {
        let mut reads = self.reads.borrow_mut();
        reads.retain(|r| r.accession != row.accession);
        reads.push(row.clone());
    }
}

#[async_trait(?Send)]
impl TextStore for MemTextStore {
    async fn report_rows(&self) -> Result<Vec<ReportRow>, String> {
        self.call()?;
        let rows = self.reports.borrow().clone();
        Ok(rows
            .into_iter()
            .map(|r| match self.read(&r.accession) {
                Some(read) => ReportRow {
                    read_state: Some(read.state),
                    read_attempts: read.attempts,
                    rule_version: Some(read.rule_version),
                    ..r
                },
                None => r,
            })
            .collect())
    }
    async fn read_write(&self, row: &ReadRow) -> Result<(), String> {
        self.call()?;
        self.put(row);
        Ok(())
    }
    async fn text_write(&self, row: &ReadRow, texts: &[SectionText]) -> Result<(), String> {
        self.call()?;
        self.put(row);
        let mut all = self.texts.borrow_mut();
        all.retain(|t| t.accession != row.accession);
        all.extend_from_slice(texts);
        Ok(())
    }
    async fn report_texts(&self, accessions: &[&str]) -> Result<Vec<SectionText>, String> {
        self.call()?;
        let all = self.texts.borrow();
        Ok(all
            .iter()
            .filter(|t| accessions.contains(&t.accession.as_str()))
            .cloned()
            .collect())
    }
}

#[cfg(test)]
mod tests;
