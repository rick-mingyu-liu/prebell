//! `TrackStore` on D1. Column names follow `migrations/0010_tracked.sql`.
//! The state is one batch of three reads (`tracked_texts` is written, never
//! read here) and a write is one batch (one transaction). Read failures are returned as `Err`, never as no rows.

use async_trait::async_trait;
use prebell_core::track::store::{
    DeadlineRow, FilingRow, NoticeRow, TrackState, TrackStore, TrackWrite,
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

#[cfg(test)]
mod tests {
    use super::*;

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
        const SQL: &str = include_str!("../../../migrations/0010_tracked.sql");
        for (table, cols) in [
            ("tracked_filings", FILING_COLS),
            ("tracked_notices", NOTICE_COLS),
            ("tracked_texts", TEXT_COLS),
            ("tracked_deadlines", DEADLINE_COLS),
        ] {
            let body = SQL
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
