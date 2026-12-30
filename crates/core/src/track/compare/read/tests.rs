use std::cell::Cell;
use std::collections::HashMap;

use super::*;
use crate::edgar::tests::{FakeHttp, RecTimer};
use crate::store::MemStore;

fn block_on<T>(f: impl std::future::Future<Output = T>) -> T {
    let rt = tokio::runtime::Builder::new_current_thread().build();
    rt.unwrap().block_on(f)
}

/// Every 10-Q and 10-K of the four companies, from EDGAR's submissions.
const HISTORY: &str = include_str!("../../../../tests/fixtures/edgar_track_report_history.tsv");

/// `TICKER form period` as the accession.
fn row(ticker: &str, form: &str, period: &str, filed: &str) -> ReportRow {
    let accession = format!("{ticker} {form} {period}");
    ReportRow {
        doc_url: Some(format!("https://sec.test/{ticker}-{form}-{period}.htm")),
        accession,
        ticker: ticker.into(),
        form: form.into(),
        filing_date: filed.into(),
        accepted_at: format!("{filed}T21:00:00Z"),
        period: Some(period.into()),
        ..Default::default()
    }
}

fn history() -> Vec<ReportRow> {
    HISTORY
        .lines()
        .filter(|l| !l.starts_with('#') && !l.is_empty())
        .map(|l| {
            let c: Vec<&str> = l.split('\t').collect();
            row(c[0], c[1], c[2], c[3])
        })
        .collect()
}

fn find<'a>(rows: &'a [ReportRow], accession: &str) -> &'a ReportRow {
    rows.iter().find(|r| r.accession == accession).unwrap()
}

/// (previous, like for like, others, not held).
type Found = (String, bool, Vec<String>, Vec<String>);

fn against(rows: &[ReportRow], new: &str) -> Found {
    match plan(rows, find(rows, new)) {
        Some(Plan::Against(a)) => (
            a.previous.accession.clone(),
            a.like_for_like,
            a.others.iter().map(|r| r.accession.clone()).collect(),
            a.not_held,
        ),
        other => panic!("{new}: {other:?}"),
    }
}

fn looked_for(rows: &[ReportRow], new: &str) -> String {
    match plan(rows, find(rows, new)) {
        Some(Plan::NoPrevious { looked_for }) => looked_for,
        other => panic!("{new}: {other:?}"),
    }
}

fn strings(of: &[&str]) -> Vec<String> {
    of.iter().map(|s| s.to_string()).collect()
}

#[test]
fn a_quarter_is_compared_with_the_one_before_and_its_year_s_reports() {
    let rows = history();
    assert_eq!(
        against(&rows, "NVDA 10-Q 2026-10-25"),
        (
            "NVDA 10-Q 2026-07-26".into(),
            true,
            strings(&["NVDA 10-Q 2026-04-26", "NVDA 10-K 2026-01-25"]),
            vec![]
        )
    );
    // A first quarter follows an annual report.
    assert_eq!(
        against(&rows, "NVDA 10-Q 2026-04-26"),
        ("NVDA 10-K 2026-01-25".into(), false, vec![], vec![])
    );
}

#[test]
fn a_year_is_compared_with_the_year_before_and_the_quarters_between() {
    assert_eq!(
        against(&history(), "TSLA 10-K 2025-12-31"),
        (
            "TSLA 10-K 2024-12-31".into(),
            true,
            strings(&[
                "TSLA 10-Q 2025-09-30",
                "TSLA 10-Q 2025-06-30",
                "TSLA 10-Q 2025-03-31"
            ]),
            vec![]
        )
    );
}

/// Every report of the four companies has its previous one, except the
/// first ones the list has and a company's first of a kind.
#[test]
fn the_period_rules_hold_over_the_companies_history() {
    let rows = history();
    let mut checked = 0;
    for r in &rows {
        let period = |a: &str| a.rsplit(' ').next().unwrap().parse::<NaiveDate>().unwrap();
        let new = period(&r.accession);
        let is_earlier = |o: &&ReportRow| o.ticker == r.ticker && period(&o.accession) < new;
        let Some(Plan::Against(a)) = plan(&rows, r) else {
            // Nothing of the company's is a quarter (a year) before it.
            let days = if r.form == "10-K" {
                350..=380
            } else {
                80..=100
            };
            assert!(!rows
                .iter()
                .filter(is_earlier)
                .filter(|o| r.form == "10-Q" || o.form == "10-K")
                .any(|o| days.contains(&(new - period(&o.accession)).num_days())));
            continue;
        };
        checked += 1;
        assert_eq!(a.previous.ticker, r.ticker);
        assert!(a.others.len() <= 3, "{}", r.accession);
        assert!(a
            .others
            .windows(2)
            .all(|w| period(&w[0].accession) > period(&w[1].accession)));
    }
    assert!(checked > 40, "{checked}");
}

#[test]
fn a_first_report_has_no_previous_one() {
    // SpaceX's first: nothing before it in the table.
    assert_eq!(
        looked_for(&history(), "SPCX 10-Q 2026-06-30"),
        "10-Q or 10-K for a period ended 80 to 100 days before 2026-06-30"
    );
    // A 10-K is not compared with the third quarter.
    let rows = [
        row("SPCX", "10-Q", "2026-09-30", "2026-10-22"),
        row("SPCX", "10-K", "2026-12-31", "2027-02-10"),
    ];
    assert_eq!(
        looked_for(&rows, "SPCX 10-K 2026-12-31"),
        "10-K for a year ended 350 to 380 days before 2026-12-31"
    );
    // The latest earlier period is two quarters back.
    let mut rows = history();
    rows.retain(|r| r.accession != "NVDA 10-Q 2026-07-26");
    assert!(looked_for(&rows, "NVDA 10-Q 2026-10-25").ends_with("before 2026-10-25"));
    // Another form, or no period: no comparison at all.
    let mut odd = row("NVDA", "8-K", "2026-10-25", "2026-12-09");
    assert_eq!(plan(&rows, &odd), None);
    (odd.form, odd.period) = ("10-Q".into(), None);
    assert_eq!(plan(&rows, &odd), None);
}

#[test]
fn baseline_reports_the_table_does_not_hold_are_named() {
    let mut rows = history();
    rows.retain(|r| r.accession != "NVDA 10-Q 2026-04-26");
    assert_eq!(
        against(&rows, "NVDA 10-Q 2026-10-25"),
        (
            "NVDA 10-Q 2026-07-26".into(),
            true,
            strings(&["NVDA 10-K 2026-01-25"]),
            strings(&["10-Q for a period between 2026-01-25 and 2026-07-26"])
        )
    );
    assert_eq!(
        against(&history(), "SPCX 10-Q 2026-09-30"),
        (
            "SPCX 10-Q 2026-06-30".into(),
            true,
            vec![],
            strings(&["10-K for the fiscal year before 2026-06-30"])
        )
    );
}

#[test]
fn a_baseline_report_given_up_is_named_by_its_accession() {
    let mut rows = history();
    for r in &mut rows {
        if r.accession == "NVDA 10-Q 2026-04-26" {
            r.read_state = Some("failed".into());
            r.rule_version = Some(TEXT_VERSION.into());
        }
    }
    let Some(Plan::Against(a)) = plan(&rows, find(&rows, "NVDA 10-Q 2026-10-25")) else {
        panic!("no plan");
    };
    assert_eq!(a.baseline_missing(), ["NVDA 10-Q 2026-04-26"]);
}

type Reply = Result<(String, bool), ProviderError>;

/// EDGAR for the tests: a document or an error by address, and what was
/// asked for.
#[derive(Default)]
struct Docs {
    replies: RefCell<HashMap<String, Reply>>,
    asked: RefCell<Vec<String>>,
}

impl Docs {
    fn set(&self, r: &ReportRow, reply: Reply) {
        let url = r.doc_url.clone().unwrap();
        self.replies.borrow_mut().insert(url, reply);
    }
    /// The accessions asked for since the last call.
    fn asked(&self) -> Vec<String> {
        let urls = self.asked.take();
        let name = |u: &String| u.replace("https://sec.test/", "").replace(".htm", "");
        urls.iter().map(name).collect()
    }
}

#[async_trait(?Send)]
impl ReportDocs for Docs {
    async fn report_html(&self, url: &str) -> Result<(String, bool), ProviderError> {
        self.asked.borrow_mut().push(url.into());
        self.replies.borrow().get(url).cloned().unwrap()
    }
}

fn paragraph(n: usize) -> String {
    format!(
        "In the period we sold more of our product number {n} than in any period before it, and \
         we expect that demand for it will continue to be strong for the rest of the year."
    )
}

/// A 10-Q with its discussion, its risk factors and an unanswered Item 5.
fn html(form: &str) -> String {
    let mda: String = (0..20)
        .map(|n| format!("<p>{}</p>", paragraph(n)))
        .collect();
    let risk = "<p>We depend on a few suppliers for most of our parts.</p>";
    if form == "10-K" {
        return format!(
            "<p>Item 1A. Risk Factors</p>{risk}<p>Item 7. Discussion</p>{mda}<p>Item 8. X</p>"
        );
    }
    format!(
        "<p>PART I</p><p>Item 2. Discussion</p>{mda}<p>PART II</p>\
         <p>Item 1A. Risk Factors</p>{risk}<p>Item 5. Other Information</p><p>None.</p>\
         <p>Item 6. Exhibits</p>"
    )
}

/// The newest two years of Nvidia's and Tesla's reports, every document
/// readable.
fn world() -> (MemTextStore, MemStore, Docs) {
    let (store, docs) = (MemTextStore::default(), Docs::default());
    let mut rows = history();
    rows.retain(|r| matches!(r.ticker.as_str(), "NVDA" | "TSLA") && *r.filing_date >= *"2025");
    for r in &rows {
        docs.set(r, Ok((html(&r.form), false)));
    }
    store.reports.replace(rows);
    (store, MemStore::default(), docs)
}

fn at(day: &str) -> DateTime<Utc> {
    format!("{day}T15:00:00Z").parse().unwrap()
}

/// The day after Nvidia's 10-Q of 2026-12-09, Tesla's of 2026-10-22 being 49
/// days old.
const DAY: &str = "2026-12-10";

fn tick(day: &str, w: &(MemTextStore, MemStore, Docs)) -> TextOutcome {
    block_on(text_tick(at(day), &w.0, &w.1, &w.2)).unwrap()
}

fn alerts(w: &(MemTextStore, MemStore, Docs)) -> Vec<String> {
    let of = w.1.alerts.borrow();
    of.iter().map(|(key, _, _)| key.clone()).collect()
}

#[test]
fn one_message_reads_one_document_the_new_report_first() {
    let w = world();
    for (asked, next) in [
        ("NVDA-10-Q-2026-10-25", Next::Text),
        ("NVDA-10-Q-2026-07-26", Next::Text),
        ("NVDA-10-Q-2026-04-26", Next::Text),
        ("NVDA-10-K-2026-01-25", Next::Compare),
    ] {
        w.0.calls.set(0);
        assert_eq!(tick(DAY, &w).next, next, "{asked}");
        assert_eq!(w.2.asked(), [asked]);
        // The candidates, the try and the text's batch.
        assert_eq!(w.0.calls.get(), 3);
    }
    // Nothing is read twice; the comparison waits until it is final.
    assert_eq!(tick(DAY, &w).next, Next::Compare);
    w.0.reports.borrow_mut()[0].comparison = Some("passed".into());
    assert_eq!(w.0.reports.borrow()[0].accession, "NVDA 10-Q 2026-10-25");
    assert_eq!(tick(DAY, &w).next, Next::Nothing);
    assert_eq!(w.2.asked(), [""; 0]);
    assert_eq!(alerts(&w), [""; 0]);
}

#[test]
fn the_newest_report_s_documents_come_before_another_s() {
    let w = world();
    // Both companies' third quarters are new on this day.
    let day = "2026-12-05";
    w.0.reports.borrow_mut()[0].filing_date = "2026-12-04".into();
    w.0.reports.borrow_mut()[0].accepted_at = "2026-12-04T21:00:00Z".into();
    let mut order = Vec::new();
    while tick(day, &w).next == Next::Text {
        order.extend(w.2.asked());
    }
    order.extend(w.2.asked());
    assert_eq!(
        order,
        [
            "NVDA-10-Q-2026-10-25",
            "NVDA-10-Q-2026-07-26",
            "NVDA-10-Q-2026-04-26",
            "NVDA-10-K-2026-01-25",
            "TSLA-10-Q-2026-09-30",
            "TSLA-10-Q-2026-06-30",
            "TSLA-10-Q-2026-03-31",
            "TSLA-10-K-2025-12-31",
        ]
    );
}

#[test]
fn a_report_s_sections_are_stored_and_come_back_as_they_were() {
    let w = world();
    let line = tick(DAY, &w).line;
    let row = w.0.read("NVDA 10-Q 2026-10-25").unwrap();
    assert_eq!((row.state.as_str(), row.attempts), ("read", 1));
    assert_eq!(row.rule_version, "report-text/v1");
    assert_eq!(row.updated_at, "2026-12-10T15:00:00Z");
    assert!(!row.cut);
    let missing: Vec<&str> = row.missing.split(',').collect();
    assert_eq!(missing.len(), 4);
    for s in ["controls", "legal", "market", "notes"] {
        assert!(missing.contains(&s), "{s}");
    }
    assert!(line.starts_with("track:text NVDA 10-Q 2026-10-25 (NVDA 10-Q of 2026-12-09): read, 3"));

    let rows = block_on(w.0.report_rows()).unwrap();
    let texts = w.0.texts.borrow();
    let t = report_text(find(&rows, "NVDA 10-Q 2026-10-25"), &texts).unwrap();
    assert_eq!(t.facts.filed.to_string(), "2026-12-09");
    let mda: Vec<String> = (0..20).map(paragraph).collect();
    assert_eq!(t.section(Section::Mda), Some(mda.as_slice()));
    let risk = "We depend on a few suppliers for most of our parts.";
    assert_eq!(t.section(Section::Risks), Some(&[risk.to_string()][..]));
    // Answered with "None.": there, and empty. Not found: not there.
    assert_eq!(t.section(Section::Other), Some(&[][..]));
    assert_eq!(t.section(Section::Legal), None);
    let chars: usize = mda.iter().map(|p| p.chars().count()).sum();
    assert_eq!(row.chars as usize, chars + risk.len());
    // A report not read has no text.
    assert_eq!(
        report_text(find(&rows, "NVDA 10-Q 2026-07-26"), &texts),
        None
    );
}

#[test]
fn a_document_cut_at_the_cap_loses_the_open_section() {
    let w = world();
    let first = w.0.reports.borrow()[0].clone();
    let whole = html("10-Q");
    let cut = &whole[..whole.find("on a few suppliers").unwrap()];
    // The first item stays, so there is one section too few.
    w.2.set(&first, Ok((cut.to_string(), true)));
    tick(DAY, &w);
    assert_eq!(w.0.read(&first.accession).unwrap().state, "failed");

    let w = world();
    let cut = &whole[..whole.find("None.").unwrap()];
    w.2.set(&first, Ok((cut.to_string(), true)));
    assert!(tick(DAY, &w).line.ends_with("cut at the cap"));
    let row = w.0.read(&first.accession).unwrap();
    assert_eq!((row.state.as_str(), row.cut), ("read", true));
    assert!(row.missing.contains("other"));
}

/// 1.5 MB of risk factors cannot be one value of the database.
#[test]
fn a_section_too_long_to_store_fails_the_report_at_once() {
    for (chars, state) in [(1_400_000, "read"), (1_600_000, "failed")] {
        let w = world();
        let first = w.0.reports.borrow()[0].clone();
        let risk = "<p>We depend on a few suppliers for most of our parts.</p>";
        let words = chars / "parts ".len();
        let long = format!("<p>We depend on {}and more.</p>", "parts ".repeat(words));
        w.2.set(&first, Ok((html("10-Q").replace(risk, &long), false)));
        tick(DAY, &w);
        assert_eq!(w.0.read(&first.accession).unwrap().state, state);
        let key = format!("track-text-failed:{}", first.accession);
        assert_eq!(alerts(&w).contains(&key), state == "failed");
    }
}

/// Records how the row stood while EDGAR was asked.
struct Watching<'a> {
    store: &'a MemTextStore,
    seen: Cell<Option<i64>>,
}

#[async_trait(?Send)]
impl ReportDocs for Watching<'_> {
    async fn report_html(&self, _: &str) -> Result<(String, bool), ProviderError> {
        let row = self.store.read("NVDA 10-Q 2026-10-25").unwrap();
        assert_eq!(row.state, "pending");
        self.seen.set(Some(row.attempts));
        Err(ProviderError::Http(502))
    }
}

#[test]
fn a_try_is_counted_before_edgar_is_asked() {
    let (store, alerts, _) = world();
    let src = Watching {
        store: &store,
        seen: Cell::new(None),
    };
    let out = block_on(text_tick(at(DAY), &store, &alerts, &src)).unwrap();
    assert_eq!(src.seen.get(), Some(1));
    // It waits for the next hour, and nothing else is read before it; the
    // comparison step goes on, and closes what is past its days.
    assert_eq!(out.next, Next::Compare);
    assert!(out.line.ends_with("try 1 of 3"), "{}", out.line);
}

#[test]
fn three_failed_tries_give_the_report_up_with_one_alert() {
    let w = world();
    let (new, previous) = {
        let rows = w.0.reports.borrow();
        (rows[0].clone(), rows[1].clone())
    };
    w.2.set(&previous, Err(ProviderError::Http(500)));
    tick(DAY, &w);
    for n in 1..=2 {
        assert_eq!(tick(DAY, &w).next, Next::Compare);
        let row = w.0.read(&previous.accession).unwrap();
        assert_eq!((row.state.as_str(), row.attempts), ("pending", n));
    }
    assert_eq!(alerts(&w), [""; 0]);
    // Its comparison is settled by that: the rest of the baseline is not
    // read, and the comparison can move (to `unreadable`).
    assert_eq!(tick(DAY, &w).next, Next::Compare);
    let row = w.0.read(&previous.accession).unwrap();
    assert_eq!((row.state.as_str(), row.attempts), ("failed", 3));
    assert_eq!(alerts(&w), ["track-text-failed:NVDA 10-Q 2026-07-26"]);
    w.2.asked();
    assert_eq!(tick(DAY, &w).next, Next::Compare);
    assert_eq!(w.2.asked(), [""; 0]);
    assert_eq!(alerts(&w).len(), 1);
    assert_eq!(w.0.read(&new.accession).unwrap().state, "read");
}

#[test]
fn an_older_baseline_report_given_up_does_not_stop_the_rest() {
    let w = world();
    let q1 = find(&w.0.reports.borrow(), "NVDA 10-Q 2026-04-26").clone();
    w.2.set(&q1, Ok((" ".into(), false)));
    for _ in 0..4 {
        tick(DAY, &w);
    }
    w.2.asked();
    assert_eq!(tick(DAY, &w).next, Next::Text);
    assert_eq!(w.0.read(&q1.accession).unwrap().state, "failed");
    assert_eq!(tick(DAY, &w).next, Next::Compare);
    assert_eq!(
        w.2.asked(),
        ["NVDA-10-Q-2026-04-26", "NVDA-10-K-2026-01-25"]
    );
}

#[test]
fn a_refusal_by_edgar_is_not_a_try() {
    for status in [403, 429] {
        let w = world();
        let new = w.0.reports.borrow()[0].clone();
        w.2.set(&new, Err(ProviderError::Http(status)));
        for _ in 0..4 {
            assert_eq!(tick(DAY, &w).next, Next::Compare);
            let row = w.0.read(&new.accession).unwrap();
            assert_eq!((row.state.as_str(), row.attempts), ("pending", 0));
        }
        // One shared alert a day.
        let keys = alerts(&w);
        assert_eq!(keys.len(), 1);
        assert!(keys[0].starts_with("sec-throttled"), "{keys:?}");
    }
}

#[test]
fn a_last_try_that_never_finished_is_given_up_before_any_request() {
    let w = world();
    w.0.reads.borrow_mut().push(ReadRow {
        accession: "NVDA 10-Q 2026-10-25".into(),
        ticker: "NVDA".into(),
        state: "pending".into(),
        attempts: 3,
        rule_version: TEXT_VERSION.into(),
        ..Default::default()
    });
    assert_eq!(tick(DAY, &w).next, Next::Compare);
    assert_eq!(w.2.asked(), [""; 0]);
    let row = w.0.read("NVDA 10-Q 2026-10-25").unwrap();
    assert_eq!((row.state.as_str(), row.attempts), ("failed", 3));
    assert_eq!(alerts(&w), ["track-text-failed:NVDA 10-Q 2026-10-25"]);
}

#[test]
fn a_report_without_an_address_is_given_up_at_once() {
    let w = world();
    w.0.reports.borrow_mut()[0].doc_url = None;
    let out = tick(DAY, &w);
    assert_eq!(out.next, Next::Compare);
    assert_eq!(w.2.asked(), [""; 0]);
    assert_eq!(w.0.read("NVDA 10-Q 2026-10-25").unwrap().state, "failed");
    assert_eq!(alerts(&w), ["track-text-failed:NVDA 10-Q 2026-10-25"]);
}

#[test]
fn a_document_of_another_shape_is_given_up_at_once() {
    let w = world();
    let new = w.0.reports.borrow()[0].clone();
    let odd = "<p>Item 1A. Risk Factors</p><p>There are many of them.</p>";
    w.2.set(&new, Ok((odd.into(), false)));
    assert_eq!(tick(DAY, &w).next, Next::Compare);
    let row = w.0.read(&new.accession).unwrap();
    assert_eq!((row.state.as_str(), row.attempts), ("failed", 1));
    assert!(row.missing.contains("mda"));
    assert_eq!(alerts(&w).len(), 1);
    assert_eq!(w.0.texts.borrow().len(), 0);
}

/// When the rules of `text` change, every document is read again.
#[test]
fn a_row_of_another_version_counts_as_not_tried() {
    for state in ["read", "failed", "pending"] {
        let w = world();
        w.0.reads.borrow_mut().push(ReadRow {
            accession: "NVDA 10-Q 2026-10-25".into(),
            state: state.into(),
            attempts: 3,
            rule_version: "report-text/v0".into(),
            ..Default::default()
        });
        assert_eq!(tick(DAY, &w).next, Next::Text, "{state}");
        assert_eq!(w.2.asked(), ["NVDA-10-Q-2026-10-25"]);
        let row = w.0.read("NVDA 10-Q 2026-10-25").unwrap();
        assert_eq!((row.attempts, row.rule_version.as_str()), (1, TEXT_VERSION));
    }
}

#[test]
fn a_report_is_taken_up_for_45_days() {
    let first = |day: &str| {
        let w = world();
        w.0.reports
            .borrow_mut()
            .retain(|r| r.accession != "NVDA 10-Q 2026-10-25");
        tick(day, &w);
        w.2.asked()
    };
    // Tesla's third quarter, filed on 2026-10-22.
    assert_eq!(first("2026-12-06"), ["TSLA-10-Q-2026-09-30"]);
    assert_eq!(first("2026-12-07"), [""; 0]);
}

#[test]
fn a_comparison_begun_and_overdue_can_still_be_closed() {
    let w = world();
    let later = "2027-01-28";
    assert_eq!(tick(later, &w).next, Next::Nothing);
    w.0.reports.borrow_mut()[0].comparison = Some("pending".into());
    assert_eq!(tick(later, &w).next, Next::Compare);
    assert_eq!(w.2.asked(), [""; 0]);
}

/// With no report in the window EDGAR is not asked, so it can neither refuse
/// nor fail, and no comparison waits.
#[test]
fn a_refusal_does_not_go_on_when_no_report_is_in_the_window() {
    for status in [403, 502] {
        let w = world();
        for r in w.0.reports.borrow().iter() {
            w.2.set(r, Err(ProviderError::Http(status)));
        }
        // The last day of Nvidia's third quarter, filed on 2026-12-09, and
        // the day after.
        assert_eq!(tick("2027-01-23", &w).next, Next::Compare);
        assert_eq!(w.2.asked().len(), 1);
        assert_eq!(tick("2027-01-24", &w).next, Next::Nothing);
        assert_eq!(w.2.asked(), [""; 0]);
    }
}

/// Nothing to compare with: no document is read, and the comparison step
/// records it.
#[test]
fn a_first_report_is_not_read() {
    let w = world();
    let rows = vec![row("SPCX", "10-Q", "2026-09-30", "2026-12-01")];
    w.0.reports.replace(rows);
    assert_eq!(tick(DAY, &w).next, Next::Compare);
    assert_eq!(w.2.asked(), [""; 0]);
}

#[test]
fn before_the_migration_the_step_is_skipped() {
    let mut w = world();
    w.0.fail = Some("D1_ERROR: no such table: tracked_report_reads: SQLITE_ERROR".into());
    let out = tick(DAY, &w);
    assert_eq!(out.next, Next::Nothing);
    assert!(out.line.contains("apply migration 0013"), "{}", out.line);
    w.0.fail = Some("D1_ERROR: database is locked".into());
    let r = block_on(text_tick(at(DAY), &w.0, &w.1, &w.2));
    assert_eq!(r, Err("D1_ERROR: database is locked".into()));
}

#[test]
fn an_alert_that_cannot_be_written_does_not_hold_up_the_row() {
    let w = world();
    w.0.reports.borrow_mut()[0].doc_url = None;
    w.1.fail_alerts.set(true);
    assert!(tick(DAY, &w).line.contains("alert track-text-failed:"));
    assert_eq!(w.0.read("NVDA 10-Q 2026-10-25").unwrap().state, "failed");
}

/// EDGAR's own reply: a document over the cap comes cut, and says so.
#[test]
fn a_document_over_the_cap_comes_cut() {
    let url = "https://www.sec.gov/Archives/edgar/data/1/a.htm";
    let read = |chars: usize| {
        let http = FakeHttp {
            routes: HashMap::from([(url.to_string(), (200, "é".repeat(chars)))]),
            ..Default::default()
        };
        let edgar = Edgar::new(http, RecTimer::default(), "support@prebell.site").unwrap();
        let (html, cut) = block_on(edgar.report_html(url)).unwrap();
        (html.len(), cut)
    };
    // Two bytes a character.
    assert_eq!(read(TEXT_MAX_BYTES / 2 + 1), (TEXT_MAX_BYTES, true));
    assert_eq!(read(1_000), (2_000, false));
}
