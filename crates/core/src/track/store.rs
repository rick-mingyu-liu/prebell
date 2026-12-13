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
