//! Persistence for Rick's watchlist: the tables of
//! `migrations/0010_tracked.sql`, column for column. A check reads the whole
//! (small) state once and writes its changes as one batch. An 8-K's text
//! (`tracked_texts`) is only ever written: the check has no use for it, so
//! it is not part of the state it reads. The generator
//! implements this on D1; `MemTrackStore` serves tests.

use std::cell::{Cell, RefCell};

use async_trait::async_trait;

/// `tracked_filings` row.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct FilingRow {
    pub accession: String,
    pub ticker: String,
    pub cik: i64,
    pub form: String,
    /// An 8-K's item numbers ("2.02,9.01"); empty otherwise.
    pub items: String,
    pub filing_date: String,
    /// RFC 3339 UTC.
    pub accepted_at: String,
    pub period: Option<String>,
    pub index_url: String,
    pub doc_url: Option<String>,
    /// none | pending | read | failed
    pub read_state: String,
    pub attempts: i64,
    pub first_seen_at: String,
}

/// `tracked_notices` row.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct NoticeRow {
    pub accession: String,
    pub ticker: String,
    pub late_form: Option<String>,
    pub period_end: Option<String>,
    pub seeks_extension: Option<bool>,
    pub change_expected: Option<bool>,
    pub reason: Option<String>,
    pub reason_cut: bool,
}

/// `tracked_texts` row: an 8-K's item text, word for word.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct TextRow {
    pub accession: String,
    pub ticker: String,
    pub body: String,
    pub body_cut: bool,
}

/// `tracked_deadlines` row.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct DeadlineRow {
    pub ticker: String,
    pub form: String,
    pub period_end: String,
    pub due_date: String,
    pub rule_days: i64,
    pub filer: String,
    pub extended_due: Option<String>,
    pub notice_accession: Option<String>,
    pub filed_accession: Option<String>,
    pub filed_date: Option<String>,
    pub updated_at: String,
}

impl DeadlineRow {
    pub fn key(&self) -> (String, String, String) {
        (
            self.ticker.clone(),
            self.form.clone(),
            self.period_end.clone(),
        )
    }
}

/// Everything stored, as one read.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct TrackState {
    pub filings: Vec<FilingRow>,
    pub notices: Vec<NoticeRow>,
    pub deadlines: Vec<DeadlineRow>,
}

impl TrackState {
    pub fn filing(&self, accession: &str) -> Option<&FilingRow> {
        self.filings.iter().find(|f| f.accession == accession)
    }
    pub fn filings_of<'a>(&'a self, ticker: &'a str) -> impl Iterator<Item = &'a FilingRow> {
        self.filings.iter().filter(move |f| f.ticker == ticker)
    }
    pub fn notices_of<'a>(&'a self, ticker: &'a str) -> impl Iterator<Item = &'a NoticeRow> {
        self.notices.iter().filter(move |n| n.ticker == ticker)
    }
    pub fn deadlines_of<'a>(&'a self, ticker: &'a str) -> impl Iterator<Item = &'a DeadlineRow> {
        self.deadlines.iter().filter(move |d| d.ticker == ticker)
    }

    /// The state after `w` is written (as D1 would leave it).
    pub fn apply(&mut self, w: &TrackWrite) {
        for r in &w.filings {
            upsert(&mut self.filings, r, |x| x.accession == r.accession);
        }
        for r in &w.notices {
            upsert(&mut self.notices, r, |x| x.accession == r.accession);
        }
        self.deadlines
            .retain(|d| !w.drop_deadlines.contains(&d.key()));
        for r in &w.deadlines {
            upsert(&mut self.deadlines, r, |x| x.key() == r.key());
        }
    }
}

/// One check's changes, written as one batch: the deadline keys to delete
/// first, then upserts by primary key.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct TrackWrite {
    pub filings: Vec<FilingRow>,
    pub notices: Vec<NoticeRow>,
    pub texts: Vec<TextRow>,
    pub drop_deadlines: Vec<(String, String, String)>,
    pub deadlines: Vec<DeadlineRow>,
}

impl TrackWrite {
    pub fn is_empty(&self) -> bool {
        self.filings.is_empty()
            && self.notices.is_empty()
            && self.texts.is_empty()
            && self.drop_deadlines.is_empty()
            && self.deadlines.is_empty()
    }
}

#[async_trait(?Send)]
pub trait TrackStore {
    /// Every row of the three tables a check reads (D1: one batch of three
    /// reads).
    async fn track_state(&self) -> Result<TrackState, String>;
    /// Deletes and upserts, as one batch (D1: one transaction).
    async fn track_write(&self, w: &TrackWrite) -> Result<(), String>;
}

/// A filing the summary step may summarise (`track::summary`): an 8-K or a
/// late-filing notice filed in the window, with its stored summary row's
/// state when it has one. Read without its text.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct SummaryCandidate {
    pub accession: String,
    pub ticker: String,
    pub form: String,
    pub filing_date: String,
    pub accepted_at: String,
    /// An 8-K's `tracked_texts` row, or a notice's stored `reason`.
    pub has_text: bool,
    /// `tracked_summaries` columns; `None` / 0 when the filing has no row.
    pub state: Option<String>,
    pub attempts: i64,
    pub calls: i64,
    pub record: Option<String>,
    pub created_at: Option<String>,
}

/// What the summary writer reads of one filing: its stored text and, for a
/// late-filing notice, what code read from the form.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct SummarySource {
    pub accession: String,
    pub ticker: String,
    pub form: String,
    /// An 8-K's item numbers ("5.02,9.01"); empty for a notice.
    pub items: String,
    pub filing_date: String,
    /// `tracked_texts.body` or `tracked_notices.reason`, word for word.
    pub text: String,
    /// `body_cut` or `reason_cut`: the stored text is not the whole.
    pub cut: bool,
    pub late_form: Option<String>,
    pub period_end: Option<String>,
    pub seeks_extension: Option<bool>,
    pub change_expected: Option<bool>,
}

/// `tracked_summaries` row (`migrations/0011_tracked_summaries.sql`).
#[derive(Debug, Clone, PartialEq, Default)]
pub struct SummaryRow {
    pub accession: String,
    pub ticker: String,
    /// pending | passed | empty | refused | failed
    pub state: String,
    pub attempts: i64,
    pub calls: i64,
    /// JSON array of `{quote, en, zh}`; only when passed.
    pub points: Option<String>,
    pub record: String,
    pub writer_version: String,
    pub judge_version: String,
    pub created_at: String,
    pub updated_at: String,
}

/// What the summary step reads and writes; each call is one D1 query.
#[async_trait(?Send)]
pub trait SummaryStore {
    /// Every 8-K, 8-K/A, NT 10-K and NT 10-Q filed on `since` (YYYY-MM-DD)
    /// or later, with its summary row's columns, in any order.
    async fn summary_candidates(&self, since: &str) -> Result<Vec<SummaryCandidate>, String>;
    /// The stored text of one filing; `None` when it has none.
    async fn summary_source(&self, accession: &str) -> Result<Option<SummarySource>, String>;
    /// Insert or replace the row by accession.
    async fn summary_write(&self, row: &SummaryRow) -> Result<(), String>;
    async fn kv_get(&self, key: &str) -> Result<Option<String>, String>;
    /// Adds one to the count in kv `key` when it is below `cap`, in one
    /// statement; the new count, or `None` at the cap.
    async fn kv_claim(&self, key: &str, cap: u32, now: &str) -> Result<Option<u32>, String>;
}

/// A report the figures step may read (`track::figures`): a 10-Q or 10-K
/// filed in the window, with its stored figures row's state when it has one.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct FigureCandidate {
    pub accession: String,
    pub ticker: String,
    pub cik: i64,
    pub form: String,
    pub filing_date: String,
    pub accepted_at: String,
    pub period: Option<String>,
    /// `tracked_figures` columns; `None` / 0 when the report has no row.
    pub state: Option<String>,
    pub attempts: i64,
}

/// `tracked_figures` row (`migrations/0012_tracked_figures.sql`).
#[derive(Debug, Clone, PartialEq, Default)]
pub struct FiguresRow {
    pub accession: String,
    pub ticker: String,
    /// pending | done | failed
    pub state: String,
    pub attempts: i64,
    /// JSON (`figures::Table`); set exactly when done.
    pub figures: Option<String>,
    pub updated_at: String,
}

/// What the figures step reads and writes; each call is one D1 query.
#[async_trait(?Send)]
pub trait FiguresStore {
    /// Every 10-Q and 10-K (no amendment, no transition report) filed on
    /// `since` (YYYY-MM-DD) or later, with its figures row's columns, in any
    /// order.
    async fn figure_candidates(&self, since: &str) -> Result<Vec<FigureCandidate>, String>;
    /// Insert or replace the row by accession.
    async fn figures_write(&self, row: &FiguresRow) -> Result<(), String>;
}

/// In-memory `TrackStore` for tests.
#[derive(Default)]
pub struct MemTrackStore {
    pub state: RefCell<TrackState>,
    /// `tracked_texts`, which the state does not carry.
    pub texts: RefCell<Vec<TextRow>>,
    /// Calls made (each one D1 query or batch in the generator).
    pub calls: Cell<usize>,
    /// When set, every call fails with this message (a missing table).
    pub fail: Option<String>,
    /// `tracked_summaries`.
    pub summaries: RefCell<Vec<SummaryRow>>,
    /// The kv rows the summary step counts its calls in.
    pub kv: RefCell<std::collections::BTreeMap<String, String>>,
    /// When set, every `SummaryStore` call fails with this message
    /// (migration 0011 not applied).
    pub summary_fail: Option<String>,
    /// When set, the first `summary_write` whose record contains this text
    /// stores the row and never returns: the message is killed right after
    /// it (once; tests only).
    pub summary_kill_after: RefCell<Option<String>>,
    /// `tracked_figures`.
    pub figures: RefCell<Vec<FiguresRow>>,
    /// When set, every `FiguresStore` call fails with this message
    /// (migration 0012 not applied).
    pub figures_fail: Option<String>,
}

impl MemTrackStore {
    fn summary_call(&self) -> Result<(), String> {
        self.calls.set(self.calls.get() + 1);
        match self.summary_fail.as_ref().or(self.fail.as_ref()) {
            Some(e) => Err(e.clone()),
            None => Ok(()),
        }
    }
    /// The stored summary row of `accession`.
    pub fn summary(&self, accession: &str) -> Option<SummaryRow> {
        self.summaries
            .borrow()
            .iter()
            .find(|r| r.accession == accession)
            .cloned()
    }
}

#[async_trait(?Send)]
impl SummaryStore for MemTrackStore {
    async fn summary_candidates(&self, since: &str) -> Result<Vec<SummaryCandidate>, String> {
        self.summary_call()?;
        let st = self.state.borrow();
        let texts = self.texts.borrow();
        let rows = self.summaries.borrow();
        Ok(st
            .filings
            .iter()
            .filter(|f| matches!(f.form.as_str(), "8-K" | "8-K/A" | "NT 10-K" | "NT 10-Q"))
            .filter(|f| f.filing_date.as_str() >= since)
            .map(|f| {
                let has_text = texts.iter().any(|t| t.accession == f.accession)
                    || st
                        .notices
                        .iter()
                        .any(|n| n.accession == f.accession && n.reason.is_some());
                let s = rows.iter().find(|r| r.accession == f.accession);
                SummaryCandidate {
                    accession: f.accession.clone(),
                    ticker: f.ticker.clone(),
                    form: f.form.clone(),
                    filing_date: f.filing_date.clone(),
                    accepted_at: f.accepted_at.clone(),
                    has_text,
                    state: s.map(|r| r.state.clone()),
                    attempts: s.map_or(0, |r| r.attempts),
                    calls: s.map_or(0, |r| r.calls),
                    record: s.map(|r| r.record.clone()),
                    created_at: s.map(|r| r.created_at.clone()),
                }
            })
            .collect())
    }
    async fn summary_source(&self, accession: &str) -> Result<Option<SummarySource>, String> {
        self.summary_call()?;
        let st = self.state.borrow();
        let Some(f) = st.filing(accession) else {
            return Ok(None);
        };
        let mut src = SummarySource {
            accession: f.accession.clone(),
            ticker: f.ticker.clone(),
            form: f.form.clone(),
            items: f.items.clone(),
            filing_date: f.filing_date.clone(),
            ..Default::default()
        };
        if let Some(t) = self
            .texts
            .borrow()
            .iter()
            .find(|t| t.accession == accession)
        {
            src.text = t.body.clone();
            src.cut = t.body_cut;
            return Ok(Some(src));
        }
        let Some(n) = st.notices.iter().find(|n| n.accession == accession) else {
            return Ok(None);
        };
        let Some(reason) = &n.reason else {
            return Ok(None);
        };
        src.text = reason.clone();
        src.cut = n.reason_cut;
        src.late_form = n.late_form.clone();
        src.period_end = n.period_end.clone();
        src.seeks_extension = n.seeks_extension;
        src.change_expected = n.change_expected;
        Ok(Some(src))
    }
    async fn summary_write(&self, row: &SummaryRow) -> Result<(), String> {
        self.summary_call()?;
        upsert(&mut self.summaries.borrow_mut(), row, |r| {
            r.accession == row.accession
        });
        let kill = self
            .summary_kill_after
            .borrow()
            .as_deref()
            .is_some_and(|m| row.record.contains(m));
        if kill {
            self.summary_kill_after.borrow_mut().take();
            std::future::pending::<()>().await;
        }
        Ok(())
    }
    async fn kv_get(&self, key: &str) -> Result<Option<String>, String> {
        self.summary_call()?;
        Ok(self.kv.borrow().get(key).cloned())
    }
    async fn kv_claim(&self, key: &str, cap: u32, _now: &str) -> Result<Option<u32>, String> {
        self.summary_call()?;
        let n: u32 = self
            .kv
            .borrow()
            .get(key)
            .map_or(0, |v| v.parse().unwrap_or(u32::MAX));
        if n >= cap {
            return Ok(None);
        }
        self.kv.borrow_mut().insert(key.into(), (n + 1).to_string());
        Ok(Some(n + 1))
    }
}

impl MemTrackStore {
    fn figures_call(&self) -> Result<(), String> {
        self.calls.set(self.calls.get() + 1);
        match self.figures_fail.as_ref().or(self.fail.as_ref()) {
            Some(e) => Err(e.clone()),
            None => Ok(()),
        }
    }
}

#[async_trait(?Send)]
impl FiguresStore for MemTrackStore {
    async fn figure_candidates(&self, since: &str) -> Result<Vec<FigureCandidate>, String> {
        self.figures_call()?;
        let rows = self.figures.borrow();
        Ok(self
            .state
            .borrow()
            .filings
            .iter()
            .filter(|f| matches!(f.form.as_str(), "10-Q" | "10-K"))
            .filter(|f| f.filing_date.as_str() >= since)
            .map(|f| {
                let g = rows.iter().find(|r| r.accession == f.accession);
                FigureCandidate {
                    accession: f.accession.clone(),
                    ticker: f.ticker.clone(),
                    cik: f.cik,
                    form: f.form.clone(),
                    filing_date: f.filing_date.clone(),
                    accepted_at: f.accepted_at.clone(),
                    period: f.period.clone(),
                    state: g.map(|r| r.state.clone()),
                    attempts: g.map_or(0, |r| r.attempts),
                }
            })
            .collect())
    }
    async fn figures_write(&self, row: &FiguresRow) -> Result<(), String> {
        self.figures_call()?;
        // The table's own check.
        if (row.state == "done") != row.figures.is_some() {
            return Err("CHECK constraint failed: tracked_figures".into());
        }
        upsert(&mut self.figures.borrow_mut(), row, |r| {
            r.accession == row.accession
        });
        Ok(())
    }
}

fn upsert<T: Clone>(v: &mut Vec<T>, row: &T, same: impl Fn(&T) -> bool) {
    match v.iter_mut().find(|r| same(r)) {
        Some(r) => *r = row.clone(),
        None => v.push(row.clone()),
    }
}

#[async_trait(?Send)]
impl TrackStore for MemTrackStore {
    async fn track_state(&self) -> Result<TrackState, String> {
        self.calls.set(self.calls.get() + 1);
        if let Some(e) = &self.fail {
            return Err(e.clone());
        }
        Ok(self.state.borrow().clone())
    }
    async fn track_write(&self, w: &TrackWrite) -> Result<(), String> {
        self.calls.set(self.calls.get() + 1);
        if let Some(e) = &self.fail {
            return Err(e.clone());
        }
        self.state.borrow_mut().apply(w);
        let mut texts = self.texts.borrow_mut();
        for r in &w.texts {
            upsert(&mut texts, r, |x| x.accession == r.accession);
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_write_upserts_and_drops() {
        let mut st = TrackState::default();
        let dl = |period: &str, due: &str| DeadlineRow {
            ticker: "NVDA".into(),
            form: "10-Q".into(),
            period_end: period.into(),
            due_date: due.into(),
            ..Default::default()
        };
        st.apply(&TrackWrite {
            filings: vec![FilingRow {
                accession: "a".into(),
                ticker: "NVDA".into(),
                read_state: "pending".into(),
                ..Default::default()
            }],
            deadlines: vec![dl("2026-10-25", "2026-12-04"), dl("2027-05-02", "x")],
            ..Default::default()
        });
        st.apply(&TrackWrite {
            filings: vec![FilingRow {
                accession: "a".into(),
                ticker: "NVDA".into(),
                read_state: "read".into(),
                ..Default::default()
            }],
            drop_deadlines: vec![dl("2027-05-02", "").key()],
            deadlines: vec![dl("2026-10-25", "2026-12-05")],
            ..Default::default()
        });
        assert_eq!(st.filings.len(), 1);
        assert_eq!(st.filing("a").unwrap().read_state, "read");
        assert_eq!(st.deadlines, vec![dl("2026-10-25", "2026-12-05")]);
        assert_eq!(st.filings_of("NVDA").count(), 1);
        assert_eq!(st.filings_of("TSLA").count(), 0);
        assert!(TrackWrite::default().is_empty());
    }
}
