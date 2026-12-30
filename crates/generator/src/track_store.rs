//! `TrackStore` on D1. Column names follow `migrations/0010_tracked.sql`.
//! The state is one batch of three reads (`tracked_texts` is written, never
//! read here) and a write is one batch (one transaction). Read failures are returned as `Err`, never as no rows.
//! `SummaryStore` (`migrations/0011_tracked_summaries.sql`): each call is
//! one query; the kv calls are the insight step's own statements.
//! `FiguresStore` (`migrations/0012_tracked_figures.sql`): each call is one
//! query. `track_state` never reads its table, so the check runs without it.
//! `TextStore` and `CompareStore` (`migrations/0013_tracked_comparisons.sql`):
//! each call is one query or one batch. The lists never return a section's
//! body, a brief or a record.

use async_trait::async_trait;
use prebell_core::insight::step::InsightStore;
use prebell_core::track::compare::brief::Section;
use prebell_core::track::compare::read::{ReadRow, ReportRow, SectionText, TextStore};
use prebell_core::track::compare::step::{
    CompareCandidate, CompareRow, CompareStore, StoredCompare,
};
use prebell_core::track::store::{
    DeadlineRow, FigureCandidate, FiguresRow, FiguresStore, FilingRow, NoticeRow, SummaryCandidate,
    SummaryRow, SummarySource, SummaryStore, TrackState, TrackStore, TrackWrite,
};
use serde::de::DeserializeOwned;
use serde::Deserialize;
use worker::wasm_bindgen::JsValue;

use crate::store::{err, int, opt, s, D1Store};

/// A nullable 0/1 column.
fn flag(v: Option<bool>) -> JsValue {
    v.map_or(JsValue::NULL, |b| int(i64::from(b)))
}

#[derive(Deserialize)]
struct FilingRec {
    accession: String,
    ticker: String,
    cik: i64,
    form: String,
    items: String,
    filing_date: String,
    accepted_at: String,
    period: Option<String>,
    index_url: String,
    doc_url: Option<String>,
    read_state: String,
    attempts: i64,
    first_seen_at: String,
}

#[derive(Deserialize)]
struct NoticeRec {
    accession: String,
    ticker: String,
    late_form: Option<String>,
    period_end: Option<String>,
    seeks_extension: Option<f64>,
    change_expected: Option<f64>,
    reason: Option<String>,
    reason_cut: f64,
}

#[derive(Deserialize)]
struct DeadlineRec {
    ticker: String,
    form: String,
    period_end: String,
    due_date: String,
    rule_days: i64,
    filer: String,
    extended_due: Option<String>,
    notice_accession: Option<String>,
    filed_accession: Option<String>,
    filed_date: Option<String>,
    updated_at: String,
}

const FILING_COLS: &str = "accession, ticker, cik, form, items, filing_date, accepted_at, period, \
     index_url, doc_url, read_state, attempts, first_seen_at";
const NOTICE_COLS: &str = "accession, ticker, late_form, period_end, seeks_extension, \
     change_expected, reason, reason_cut";
const TEXT_COLS: &str = "accession, ticker, body, body_cut";
const DEADLINE_COLS: &str = "ticker, form, period_end, due_date, rule_days, filer, extended_due, \
     notice_accession, filed_accession, filed_date, updated_at";

/// `INSERT ... ON CONFLICT(pk) DO UPDATE SET` every other column.
fn upsert(table: &str, cols: &str, pk: &[&str]) -> String {
    let names: Vec<&str> = cols.split(',').map(str::trim).collect();
    let marks: Vec<String> = (1..=names.len()).map(|i| format!("?{i}")).collect();
    let set: Vec<String> = names
        .iter()
        .filter(|c| !pk.contains(c))
        .map(|c| format!("{c} = excluded.{c}"))
        .collect();
    format!(
        "INSERT INTO {table} ({cols}) VALUES ({}) ON CONFLICT({}) DO UPDATE SET {}",
        marks.join(", "),
        pk.join(", "),
        set.join(", ")
    )
}

fn rows<T: DeserializeOwned>(r: &worker::D1Result, ctx: &str) -> Result<Vec<T>, String> {
    r.results::<T>().map_err(|e| err(ctx, e))
}

#[async_trait(?Send)]
impl TrackStore for D1Store {
    async fn track_state(&self) -> Result<TrackState, String> {
        let ctx = "track_state";
        let sql = [
            format!("SELECT {FILING_COLS} FROM tracked_filings"),
            format!("SELECT {NOTICE_COLS} FROM tracked_notices"),
            format!("SELECT {DEADLINE_COLS} FROM tracked_deadlines"),
        ];
        let stmts = sql.iter().map(|q| self.db.prepare(q)).collect();
        self.query();
        let r = self.db.batch(stmts).await.map_err(|e| err(ctx, e))?;
        if let Some(bad) = r.iter().find(|x| !x.success()) {
            return Err(format!("{ctx}: {}", bad.error().unwrap_or_default()));
        }
        if r.len() != 3 {
            return Err(format!("{ctx}: {} results", r.len()));
        }
        Ok(TrackState {
            filings: rows::<FilingRec>(&r[0], ctx)?
                .into_iter()
                .map(|f| FilingRow {
                    accession: f.accession,
                    ticker: f.ticker,
                    cik: f.cik,
                    form: f.form,
                    items: f.items,
                    filing_date: f.filing_date,
                    accepted_at: f.accepted_at,
                    period: f.period,
                    index_url: f.index_url,
                    doc_url: f.doc_url,
                    read_state: f.read_state,
                    attempts: f.attempts,
                    first_seen_at: f.first_seen_at,
                })
                .collect(),
            notices: rows::<NoticeRec>(&r[1], ctx)?
                .into_iter()
                .map(|n| NoticeRow {
                    accession: n.accession,
                    ticker: n.ticker,
                    late_form: n.late_form,
                    period_end: n.period_end,
                    seeks_extension: n.seeks_extension.map(|v| v != 0.0),
                    change_expected: n.change_expected.map(|v| v != 0.0),
                    reason: n.reason,
                    reason_cut: n.reason_cut != 0.0,
                })
                .collect(),
            deadlines: rows::<DeadlineRec>(&r[2], ctx)?
                .into_iter()
                .map(|d| DeadlineRow {
                    ticker: d.ticker,
                    form: d.form,
                    period_end: d.period_end,
                    due_date: d.due_date,
                    rule_days: d.rule_days,
                    filer: d.filer,
                    extended_due: d.extended_due,
                    notice_accession: d.notice_accession,
                    filed_accession: d.filed_accession,
                    filed_date: d.filed_date,
                    updated_at: d.updated_at,
                })
                .collect(),
        })
    }

    async fn track_write(&self, w: &TrackWrite) -> Result<(), String> {
        let ctx = "track_write";
        if w.is_empty() {
            return Ok(());
        }
        let mut stmts = Vec::new();
        let mut add = |sql: &str, args: &[JsValue]| -> Result<(), String> {
            stmts.push(self.db.prepare(sql).bind(args).map_err(|e| err(ctx, e))?);
            Ok(())
        };
        let sql = upsert("tracked_filings", FILING_COLS, &["accession"]);
        for f in &w.filings {
            add(
                &sql,
                &[
                    s(&f.accession),
                    s(&f.ticker),
                    int(f.cik),
                    s(&f.form),
                    s(&f.items),
                    s(&f.filing_date),
                    s(&f.accepted_at),
                    opt(f.period.as_deref()),
                    s(&f.index_url),
                    opt(f.doc_url.as_deref()),
                    s(&f.read_state),
                    int(f.attempts),
                    s(&f.first_seen_at),
                ],
            )?;
        }
        let sql = upsert("tracked_notices", NOTICE_COLS, &["accession"]);
        for n in &w.notices {
            add(
                &sql,
                &[
                    s(&n.accession),
                    s(&n.ticker),
                    opt(n.late_form.as_deref()),
                    opt(n.period_end.as_deref()),
                    flag(n.seeks_extension),
                    flag(n.change_expected),
                    opt(n.reason.as_deref()),
                    int(i64::from(n.reason_cut)),
                ],
            )?;
        }
        let sql = upsert("tracked_texts", TEXT_COLS, &["accession"]);
        for t in &w.texts {
            add(
                &sql,
                &[
                    s(&t.accession),
                    s(&t.ticker),
                    s(&t.body),
                    int(i64::from(t.body_cut)),
                ],
            )?;
        }
        // Deletes before upserts, as `TrackState::apply` does.
        for (ticker, form, period_end) in &w.drop_deadlines {
            add(
                "DELETE FROM tracked_deadlines WHERE ticker = ?1 AND form = ?2 AND period_end = ?3",
                &[s(ticker), s(form), s(period_end)],
            )?;
        }
        let sql = upsert(
            "tracked_deadlines",
            DEADLINE_COLS,
            &["ticker", "form", "period_end"],
        );
        for d in &w.deadlines {
            add(
                &sql,
                &[
                    s(&d.ticker),
                    s(&d.form),
                    s(&d.period_end),
                    s(&d.due_date),
                    int(d.rule_days),
                    s(&d.filer),
                    opt(d.extended_due.as_deref()),
                    opt(d.notice_accession.as_deref()),
                    opt(d.filed_accession.as_deref()),
                    opt(d.filed_date.as_deref()),
                    s(&d.updated_at),
                ],
            )?;
        }
        self.query();
        let results = self.db.batch(stmts).await.map_err(|e| err(ctx, e))?;
        if let Some(r) = results.iter().find(|r| !r.success()) {
            return Err(format!("{ctx}: {}", r.error().unwrap_or_default()));
        }
        Ok(())
    }
}

const SUMMARY_COLS: &str = "accession, ticker, state, attempts, calls, points, record, \
     writer_version, judge_version, created_at, updated_at";

/// Every 8-K and late notice filed on `?1` or later, whether it has stored
/// text, and its summary row; a record only while the row is pending (the
/// only one the step carries forward).
pub(crate) const SUMMARY_CANDIDATES: &str = "SELECT f.accession, f.ticker, f.form, \
     f.filing_date, f.accepted_at, \
     CASE WHEN f.form IN ('NT 10-K', 'NT 10-Q') THEN n.reason IS NOT NULL \
     ELSE t.accession IS NOT NULL END AS has_text, \
     s.state, s.attempts, s.calls, CASE WHEN s.state = 'pending' THEN s.record END AS record, \
     s.created_at \
     FROM tracked_filings f \
     LEFT JOIN tracked_texts t ON t.accession = f.accession \
     LEFT JOIN tracked_notices n ON n.accession = f.accession \
     LEFT JOIN tracked_summaries s ON s.accession = f.accession \
     WHERE f.form IN ('8-K', '8-K/A', 'NT 10-K', 'NT 10-Q') AND f.filing_date >= ?1";

/// One filing's stored text: an 8-K's body or a notice's reason and fields.
pub(crate) const SUMMARY_SOURCE: &str = "SELECT f.accession, f.ticker, f.form, f.items, \
     f.filing_date, \
     CASE WHEN f.form IN ('NT 10-K', 'NT 10-Q') THEN n.reason ELSE t.body END AS text, \
     CASE WHEN f.form IN ('NT 10-K', 'NT 10-Q') THEN n.reason_cut ELSE t.body_cut END AS cut, \
     n.late_form, n.period_end, n.seeks_extension, n.change_expected \
     FROM tracked_filings f \
     LEFT JOIN tracked_texts t ON t.accession = f.accession \
     LEFT JOIN tracked_notices n ON n.accession = f.accession \
     WHERE f.accession = ?1";

/// Insert, or replace every column but the key and `created_at`.
fn summary_upsert() -> String {
    let names: Vec<&str> = SUMMARY_COLS.split(',').map(str::trim).collect();
    let marks: Vec<String> = (1..=names.len()).map(|i| format!("?{i}")).collect();
    let set: Vec<String> = names
        .iter()
        .filter(|c| !["accession", "created_at"].contains(c))
        .map(|c| format!("{c} = excluded.{c}"))
        .collect();
    format!(
        "INSERT INTO tracked_summaries ({SUMMARY_COLS}) VALUES ({}) \
         ON CONFLICT(accession) DO UPDATE SET {}",
        marks.join(", "),
        set.join(", ")
    )
}

#[derive(Deserialize)]
struct CandidateRec {
    accession: String,
    ticker: String,
    form: String,
    filing_date: String,
    accepted_at: String,
    has_text: Option<f64>,
    state: Option<String>,
    attempts: Option<i64>,
    calls: Option<i64>,
    record: Option<String>,
    created_at: Option<String>,
}

#[derive(Deserialize)]
struct SourceRec {
    accession: String,
    ticker: String,
    form: String,
    items: String,
    filing_date: String,
    text: Option<String>,
    cut: Option<f64>,
    late_form: Option<String>,
    period_end: Option<String>,
    seeks_extension: Option<f64>,
    change_expected: Option<f64>,
}

#[async_trait(?Send)]
impl SummaryStore for D1Store {
    async fn summary_candidates(&self, since: &str) -> Result<Vec<SummaryCandidate>, String> {
        let rows: Vec<CandidateRec> = self.all(SUMMARY_CANDIDATES, &[s(since)]).await?;
        Ok(rows
            .into_iter()
            .map(|r| SummaryCandidate {
                accession: r.accession,
                ticker: r.ticker,
                form: r.form,
                filing_date: r.filing_date,
                accepted_at: r.accepted_at,
                has_text: r.has_text.is_some_and(|v| v != 0.0),
                state: r.state,
                attempts: r.attempts.unwrap_or(0),
                calls: r.calls.unwrap_or(0),
                record: r.record,
                created_at: r.created_at,
            })
            .collect())
    }

    async fn summary_source(&self, accession: &str) -> Result<Option<SummarySource>, String> {
        let row: Option<SourceRec> = self.first(SUMMARY_SOURCE, &[s(accession)]).await?;
        Ok(row.and_then(|r| {
            Some(SummarySource {
                text: r.text?,
                accession: r.accession,
                ticker: r.ticker,
                form: r.form,
                items: r.items,
                filing_date: r.filing_date,
                cut: r.cut.is_some_and(|v| v != 0.0),
                late_form: r.late_form,
                period_end: r.period_end,
                seeks_extension: r.seeks_extension.map(|v| v != 0.0),
                change_expected: r.change_expected.map(|v| v != 0.0),
            })
        }))
    }

    async fn summary_write(&self, r: &SummaryRow) -> Result<(), String> {
        self.run(
            &summary_upsert(),
            &[
                s(&r.accession),
                s(&r.ticker),
                s(&r.state),
                int(r.attempts),
                int(r.calls),
                opt(r.points.as_deref()),
                s(&r.record),
                s(&r.writer_version),
                s(&r.judge_version),
                s(&r.created_at),
                s(&r.updated_at),
            ],
        )
        .await
    }

    async fn kv_get(&self, key: &str) -> Result<Option<String>, String> {
        InsightStore::kv_get(self, key).await
    }

    async fn kv_claim(&self, key: &str, cap: u32, now: &str) -> Result<Option<u32>, String> {
        InsightStore::kv_claim(self, key, cap, now).await
    }
}

const FIGURES_COLS: &str = "accession, ticker, state, attempts, figures, updated_at";

/// Every 10-Q and 10-K (the original forms only) filed on `?1` or later and
/// its figures row's state.
pub(crate) const FIGURE_CANDIDATES: &str = "SELECT f.accession, f.ticker, f.cik, f.form, \
     f.filing_date, f.accepted_at, f.period, g.state, g.attempts \
     FROM tracked_filings f \
     LEFT JOIN tracked_figures g ON g.accession = f.accession \
     WHERE f.form IN ('10-Q', '10-K') AND f.filing_date >= ?1";

#[derive(Deserialize)]
struct FigureCandidateRec {
    accession: String,
    ticker: String,
    cik: i64,
    form: String,
    filing_date: String,
    accepted_at: String,
    period: Option<String>,
    state: Option<String>,
    attempts: Option<i64>,
}

#[async_trait(?Send)]
impl FiguresStore for D1Store {
    async fn figure_candidates(&self, since: &str) -> Result<Vec<FigureCandidate>, String> {
        let rows: Vec<FigureCandidateRec> = self.all(FIGURE_CANDIDATES, &[s(since)]).await?;
        Ok(rows
            .into_iter()
            .map(|r| FigureCandidate {
                accession: r.accession,
                ticker: r.ticker,
                cik: r.cik,
                form: r.form,
                filing_date: r.filing_date,
                accepted_at: r.accepted_at,
                period: r.period,
                state: r.state,
                attempts: r.attempts.unwrap_or(0),
            })
            .collect())
    }

    async fn figures_write(&self, r: &FiguresRow) -> Result<(), String> {
        self.run(
            &upsert("tracked_figures", FIGURES_COLS, &["accession"]),
            &[
                s(&r.accession),
                s(&r.ticker),
                s(&r.state),
                int(r.attempts),
                opt(r.figures.as_deref()),
                s(&r.updated_at),
            ],
        )
        .await
    }
}

const READ_COLS: &str = "accession, ticker, state, attempts, rule_version, missing, cut, \
     chars, updated_at";
const SECTION_COLS: &str = "accession, section, ticker, body";
const COMPARE_COLS: &str = "accession, ticker, previous, state, attempts, calls, brief, points, \
     record, writer_version, judge_version, created_at, updated_at";

/// Every 10-Q and 10-K (the original forms only), whatever its age, and the
/// states of its text and of its comparison.
pub(crate) const REPORT_ROWS: &str = "SELECT f.accession, f.ticker, f.form, f.filing_date, \
     f.accepted_at, f.period, f.doc_url, r.state AS read_state, r.attempts AS read_attempts, \
     r.rule_version, c.state AS comparison \
     FROM tracked_filings f \
     LEFT JOIN tracked_report_reads r ON r.accession = f.accession \
     LEFT JOIN tracked_comparisons c ON c.accession = f.accession \
     WHERE f.form IN ('10-Q', '10-K')";

/// Every 10-Q and 10-K filed on `?1` or later, and any older one whose
/// comparison is pending, with that row's state and stage. A record that is
/// not JSON has no stage, and a stage that is not text is read as text: no
/// row fails the query.
pub(crate) const COMPARE_CANDIDATES: &str = "SELECT f.accession, f.ticker, f.form, \
     f.filing_date, f.accepted_at, f.period, c.state, \
     CASE WHEN c.state = 'pending' AND json_valid(c.record) \
     THEN CAST(json_extract(c.record, '$.stage') AS TEXT) END AS stage, \
     c.attempts, c.calls \
     FROM tracked_filings f \
     LEFT JOIN tracked_comparisons c ON c.accession = f.accession \
     WHERE f.form IN ('10-Q', '10-K') AND (f.filing_date >= ?1 OR c.state = 'pending')";

/// The stored sections of `n` reports.
fn report_texts_sql(n: usize) -> String {
    let marks: Vec<String> = (1..=n).map(|i| format!("?{i}")).collect();
    format!(
        "SELECT {SECTION_COLS} FROM tracked_report_texts WHERE accession IN ({})",
        marks.join(", ")
    )
}

/// Insert, or replace every column but the key and `created_at`; a stored
/// `brief` or `previous` is kept when the new row has none.
fn compare_upsert() -> String {
    let names: Vec<&str> = COMPARE_COLS.split(',').map(str::trim).collect();
    let marks: Vec<String> = (1..=names.len()).map(|i| format!("?{i}")).collect();
    let set: Vec<String> = names
        .iter()
        .filter(|c| !["accession", "created_at"].contains(c))
        .map(|c| match *c {
            "brief" | "previous" => {
                format!("{c} = COALESCE(excluded.{c}, tracked_comparisons.{c})")
            }
            _ => format!("{c} = excluded.{c}"),
        })
        .collect();
    format!(
        "INSERT INTO tracked_comparisons ({COMPARE_COLS}) VALUES ({}) \
         ON CONFLICT(accession) DO UPDATE SET {}",
        marks.join(", "),
        set.join(", ")
    )
}

fn read_args(r: &ReadRow) -> [JsValue; 9] {
    [
        s(&r.accession),
        s(&r.ticker),
        s(&r.state),
        int(r.attempts),
        s(&r.rule_version),
        s(&r.missing),
        int(i64::from(r.cut)),
        int(r.chars),
        s(&r.updated_at),
    ]
}

#[derive(Deserialize)]
struct ReportRec {
    accession: String,
    ticker: String,
    form: String,
    filing_date: String,
    accepted_at: String,
    period: Option<String>,
    doc_url: Option<String>,
    read_state: Option<String>,
    read_attempts: Option<i64>,
    rule_version: Option<String>,
    comparison: Option<String>,
}

#[derive(Deserialize)]
struct SectionRec {
    accession: String,
    section: String,
    ticker: String,
    body: String,
}

#[derive(Deserialize)]
struct CompareCandidateRec {
    accession: String,
    ticker: String,
    form: String,
    filing_date: String,
    accepted_at: String,
    period: Option<String>,
    state: Option<String>,
    stage: Option<String>,
    attempts: Option<i64>,
    calls: Option<i64>,
}

#[derive(Deserialize)]
struct StoredCompareRec {
    brief: Option<String>,
    record: String,
}

#[async_trait(?Send)]
impl TextStore for D1Store {
    async fn report_rows(&self) -> Result<Vec<ReportRow>, String> {
        let rows: Vec<ReportRec> = self.all(REPORT_ROWS, &[]).await?;
        Ok(rows
            .into_iter()
            .map(|r| ReportRow {
                accession: r.accession,
                ticker: r.ticker,
                form: r.form,
                filing_date: r.filing_date,
                accepted_at: r.accepted_at,
                period: r.period,
                doc_url: r.doc_url,
                read_state: r.read_state,
                read_attempts: r.read_attempts.unwrap_or(0),
                rule_version: r.rule_version,
                comparison: r.comparison,
            })
            .collect())
    }

    async fn read_write(&self, row: &ReadRow) -> Result<(), String> {
        self.run(
            &upsert("tracked_report_reads", READ_COLS, &["accession"]),
            &read_args(row),
        )
        .await
    }

    async fn text_write(&self, row: &ReadRow, texts: &[SectionText]) -> Result<(), String> {
        let ctx = "text_write";
        let mut stmts = Vec::new();
        let mut add = |sql: &str, args: &[JsValue]| -> Result<(), String> {
            stmts.push(self.db.prepare(sql).bind(args).map_err(|e| err(ctx, e))?);
            Ok(())
        };
        add(
            &upsert("tracked_report_reads", READ_COLS, &["accession"]),
            &read_args(row),
        )?;
        // Every stored section goes, so none of an earlier rule stays.
        add(
            "DELETE FROM tracked_report_texts WHERE accession = ?1",
            &[s(&row.accession)],
        )?;
        let sql = upsert(
            "tracked_report_texts",
            SECTION_COLS,
            &["accession", "section"],
        );
        for t in texts {
            add(
                &sql,
                &[
                    s(&t.accession),
                    s(t.section.key()),
                    s(&t.ticker),
                    s(&t.body),
                ],
            )?;
        }
        self.query();
        let results = self.db.batch(stmts).await.map_err(|e| err(ctx, e))?;
        if let Some(r) = results.iter().find(|r| !r.success()) {
            return Err(format!("{ctx}: {}", r.error().unwrap_or_default()));
        }
        Ok(())
    }

    async fn report_texts(&self, accessions: &[&str]) -> Result<Vec<SectionText>, String> {
        let args: Vec<JsValue> = accessions.iter().map(|a| s(a)).collect();
        let rows: Vec<SectionRec> = self.all(&report_texts_sql(args.len()), &args).await?;
        rows.into_iter()
            .map(|r| {
                Ok(SectionText {
                    section: Section::of_key(&r.section)
                        .ok_or_else(|| format!("report_texts: unknown section {}", r.section))?,
                    accession: r.accession,
                    ticker: r.ticker,
                    body: r.body,
                })
            })
            .collect()
    }
}

#[async_trait(?Send)]
impl CompareStore for D1Store {
    async fn compare_candidates(&self, since: &str) -> Result<Vec<CompareCandidate>, String> {
        let rows: Vec<CompareCandidateRec> = self.all(COMPARE_CANDIDATES, &[s(since)]).await?;
        Ok(rows
            .into_iter()
            .map(|r| CompareCandidate {
                accession: r.accession,
                ticker: r.ticker,
                form: r.form,
                filing_date: r.filing_date,
                accepted_at: r.accepted_at,
                period: r.period,
                state: r.state,
                stage: r.stage,
                attempts: r.attempts.unwrap_or(0),
                calls: r.calls.unwrap_or(0),
            })
            .collect())
    }

    async fn compare_stored(&self, accession: &str) -> Result<Option<StoredCompare>, String> {
        let row: Option<StoredCompareRec> = self
            .first(
                "SELECT brief, record FROM tracked_comparisons WHERE accession = ?1",
                &[s(accession)],
            )
            .await?;
        Ok(row.map(|r| StoredCompare {
            brief: r.brief,
            record: r.record,
        }))
    }

    async fn compare_write(&self, r: &CompareRow) -> Result<(), String> {
        self.run(
            &compare_upsert(),
            &[
                s(&r.accession),
                s(&r.ticker),
                opt(r.previous.as_deref()),
                s(&r.state),
                int(r.attempts),
                int(r.calls),
                opt(r.brief.as_deref()),
                opt(r.points.as_deref()),
                s(&r.record),
                s(&r.writer_version),
                s(&r.judge_version),
                s(&r.created_at),
                s(&r.updated_at),
            ],
        )
        .await
    }

    async fn kv_get(&self, key: &str) -> Result<Option<String>, String> {
        InsightStore::kv_get(self, key).await
    }

    async fn kv_claim(&self, key: &str, cap: u32, now: &str) -> Result<Option<u32>, String> {
        InsightStore::kv_claim(self, key, cap, now).await
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_summary_write_keeps_its_created_at() {
        let sql = summary_upsert();
        assert!(sql.starts_with(
            "INSERT INTO tracked_summaries (accession, ticker, state, attempts, calls, points, \
             record, writer_version, judge_version, created_at, updated_at) \
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11) ON CONFLICT(accession) DO UPDATE SET "
        ), "{sql}");
        assert!(sql.contains("updated_at = excluded.updated_at"));
        assert!(sql.contains("record = excluded.record"));
        assert!(!sql.contains("created_at = excluded.created_at"));
        assert!(!sql.contains("accession = excluded.accession"));
    }

    #[test]
    fn the_summary_reads_take_only_8ks_and_notices_with_their_own_text() {
        for q in [SUMMARY_CANDIDATES, SUMMARY_SOURCE] {
            assert!(q.starts_with("SELECT "), "{q}");
            assert!(q.contains("CASE WHEN f.form IN ('NT 10-K', 'NT 10-Q') THEN n."));
        }
        assert!(SUMMARY_CANDIDATES.contains(
            "WHERE f.form IN ('8-K', '8-K/A', 'NT 10-K', 'NT 10-Q') AND f.filing_date >= ?1"
        ));
        assert!(SUMMARY_CANDIDATES.contains("LEFT JOIN tracked_summaries s"));
        assert!(SUMMARY_SOURCE.ends_with("WHERE f.accession = ?1"));
    }

    #[test]
    fn the_figures_read_takes_only_original_reports() {
        assert!(
            FIGURE_CANDIDATES.ends_with("WHERE f.form IN ('10-Q', '10-K') AND f.filing_date >= ?1")
        );
        assert!(
            FIGURE_CANDIDATES.contains("LEFT JOIN tracked_figures g ON g.accession = f.accession")
        );
    }

    #[test]
    fn a_comparison_write_keeps_its_created_at_brief_and_previous() {
        let sql = compare_upsert();
        assert!(sql.starts_with(
            "INSERT INTO tracked_comparisons (accession, ticker, previous, state, attempts, calls, \
             brief, points, record, writer_version, judge_version, created_at, updated_at) \
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13) \
             ON CONFLICT(accession) DO UPDATE SET ticker = excluded.ticker, "
        ), "{sql}");
        for c in ["brief", "previous"] {
            assert!(sql.contains(&format!(
                "{c} = COALESCE(excluded.{c}, tracked_comparisons.{c})"
            )));
        }
        // Only a passed row has points (the table's CHECK).
        assert!(sql.contains(" points = excluded.points,"));
        assert!(!sql.contains("created_at = excluded.created_at"));
        assert!(!sql.contains("accession = excluded.accession"));
    }

    /// Original reports only, and never a body, a brief or a whole record.
    #[test]
    fn the_comparison_lists_carry_no_text() {
        for q in [REPORT_ROWS, COMPARE_CANDIDATES] {
            assert!(q.contains("WHERE f.form IN ('10-Q', '10-K')"), "{q}");
            for c in ["body", "brief", "points", "c.record,", "c.record "] {
                let q = q
                    .replace("json_valid(c.record) ", "")
                    .replace("json_extract(c.record, '$.stage')", "");
                assert!(!q.contains(c), "{c}: {q}");
            }
        }
        assert!(COMPARE_CANDIDATES.ends_with("(f.filing_date >= ?1 OR c.state = 'pending')"));
        // A number there would fail the whole list's decoding.
        assert!(COMPARE_CANDIDATES
            .contains("THEN CAST(json_extract(c.record, '$.stage') AS TEXT) END AS stage"));
        assert!(!REPORT_ROWS.contains("?1"));
        assert!(report_texts_sql(3).ends_with("WHERE accession IN (?1, ?2, ?3)"));
    }

    #[test]
    fn upserts_set_every_column_but_the_key() {
        assert_eq!(
            upsert("tracked_notices", NOTICE_COLS, &["accession"]),
            "INSERT INTO tracked_notices (accession, ticker, late_form, period_end, \
             seeks_extension, change_expected, reason, reason_cut) \
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8) ON CONFLICT(accession) DO UPDATE SET \
             ticker = excluded.ticker, late_form = excluded.late_form, \
             period_end = excluded.period_end, seeks_extension = excluded.seeks_extension, \
             change_expected = excluded.change_expected, reason = excluded.reason, \
             reason_cut = excluded.reason_cut"
        );
    }

    #[test]
    fn the_columns_are_the_migrations() {
        const SQL_0010: &str = include_str!("../../../migrations/0010_tracked.sql");
        const SQL_0011: &str = include_str!("../../../migrations/0011_tracked_summaries.sql");
        const SQL_0012: &str = include_str!("../../../migrations/0012_tracked_figures.sql");
        const SQL_0013: &str = include_str!("../../../migrations/0013_tracked_comparisons.sql");
        for (table, cols, sql) in [
            ("tracked_filings", FILING_COLS, SQL_0010),
            ("tracked_notices", NOTICE_COLS, SQL_0010),
            ("tracked_texts", TEXT_COLS, SQL_0010),
            ("tracked_deadlines", DEADLINE_COLS, SQL_0010),
            ("tracked_summaries", SUMMARY_COLS, SQL_0011),
            ("tracked_figures", FIGURES_COLS, SQL_0012),
            ("tracked_report_reads", READ_COLS, SQL_0013),
            ("tracked_report_texts", SECTION_COLS, SQL_0013),
            ("tracked_comparisons", COMPARE_COLS, SQL_0013),
        ] {
            let body = sql
                .split(&format!("CREATE TABLE {table} ("))
                .nth(1)
                // The closing line, not a ");" inside a comment.
                .and_then(|b| b.split("\n);").next())
                .unwrap_or_else(|| panic!("{table}"));
            let declared: Vec<&str> = body
                .lines()
                .map(str::trim)
                .filter(|l| !l.is_empty() && !l.starts_with("--") && !l.starts_with("PRIMARY KEY"))
                .filter_map(|l| l.split_whitespace().next())
                // Column names are lowercase; CHECK lines are not columns.
                .filter(|w| w.starts_with(|c: char| c.is_ascii_lowercase()))
                .collect();
            let mine: Vec<&str> = cols.split(',').map(str::trim).collect();
            assert_eq!(mine, declared, "{table}");
        }
    }
}
