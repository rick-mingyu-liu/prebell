//! The watchlist check's Wasm CPU probe (not shipped): exports that parse
//! Nvidia's submissions JSON (160 KB, 1,005 filings), read its late-filing
//! notice, read an 8-K's item text, build a report's figures table, split a
//! report into its sections and build a comparison's brief, for timing under
//! node. Build: `cargo build -p prebell-core
//! --release --example track-cpu --target wasm32-unknown-unknown`.

use std::sync::OnceLock;

use prebell_core::edgar::Concept;
use prebell_core::track::compare::brief::{ReportFacts, ReportText, Section};
use prebell_core::track::compare::{diff, text};
use prebell_core::track::figures::{table, Filed, Metric, Tagged};
use prebell_core::track::fiscal::Report;
use prebell_core::track::{body, check::parse_submissions, notice};

static SUBMISSIONS: &str = include_str!("../tests/fixtures/edgar_track_submissions_nvda.json");
static NOTICE: &str = include_str!("../tests/fixtures/edgar_track_nt10q_nvda.htm");
static EIGHT_K: &str = include_str!("../tests/fixtures/edgar_track_8k_nvda_502.htm");

/// Parses the submissions JSON; returns the number of filings kept.
#[no_mangle]
pub extern "C" fn track_parse() -> u32 {
    parse_submissions(SUBMISSIONS)
        .expect("submissions")
        .filings
        .len() as u32
}

/// Makes the notice's text and reads it; returns the reason's bytes.
#[no_mangle]
pub extern "C" fn track_notice() -> u32 {
    let n = notice::read(&notice::text(NOTICE));
    n.reason.map_or(0, |r| r.len()) as u32
}

/// Makes an 8-K's text and reads its items; returns their bytes.
#[no_mangle]
pub extern "C" fn track_body() -> u32 {
    let b = body::read(&notice::text(EIGHT_K));
    b.text.map_or(0, |t| t.len()) as u32
}

macro_rules! concept {
    ($metric:expr, $tag:literal) => {
        (
            $metric,
            $tag,
            include_str!(concat!(
                "../tests/fixtures/edgar_concept_NVDA_",
                $tag,
                ".json"
            )),
        )
    };
}

/// Nvidia's five concept documents (217 KB together, the most of the four
/// companies), as EDGAR served them on 2026-12-29.
static CONCEPTS: [(Metric, &str, &str); 5] = [
    concept!(Metric::Revenue, "Revenues"),
    concept!(Metric::GrossProfit, "GrossProfit"),
    concept!(Metric::OperatingIncome, "OperatingIncomeLoss"),
    concept!(Metric::NetIncome, "NetIncomeLoss"),
    concept!(Metric::EpsDiluted, "EarningsPerShareDiluted"),
];

/// What a `track:figures` message computes for one report: parses the five
/// documents, builds the table of Nvidia's 10-Q for the quarter ended
/// 2026-10-25 and writes its JSON; returns the JSON's bytes.
#[no_mangle]
pub extern "C" fn track_figures() -> u32 {
    let concepts: Vec<Tagged> = CONCEPTS
        .iter()
        .map(|(metric, tag, body)| Tagged {
            metric: *metric,
            tag,
            concept: serde_json::from_str::<Concept>(body).expect("concept"),
        })
        .collect();
    let report = Filed {
        report: Report::Quarterly,
        accession: "0001045810-26-000101",
        period: "2026-10-25".parse().expect("date"),
        filing_date: "2026-12-09",
    };
    let json = serde_json::to_string(&table(&report, &concepts)).expect("json");
    json.len() as u32
}

/// Lines of Nvidia's 10-K for fiscal 2026 (25 KB of its 1.9 MB document's).
static LINES: &str = include_str!("../tests/fixtures/compare_lines_nvda_10k_20260125.txt");

/// Joins a report's lines and splits them into sections; returns the
/// characters of prose.
#[no_mangle]
pub extern "C" fn track_sections() -> u32 {
    text::sections(&text::join_lines(LINES), Report::Annual).chars as u32
}

macro_rules! report {
    ($report:ident, $period:literal, $name:literal) => {
        (
            Report::$report,
            $period,
            include_str!(concat!("../tests/fixtures/compare_nvda_", $name, ".txt")),
        )
    };
}

/// Nvidia's third quarter and its baseline: controls, legal proceedings,
/// risk factors and the notes' lawsuits (330 KB together).
static REPORTS: [(Report, &str, &str); 4] = [
    report!(Quarterly, "2026-10-25", "10q_20261025"),
    report!(Quarterly, "2026-07-26", "10q_20260726"),
    report!(Quarterly, "2026-04-26", "10q_20260426"),
    report!(Annual, "2026-01-25", "10k_20260125"),
];

fn report_text((report, period, fixture): &(Report, &str, &str)) -> ReportText {
    let mut sections: Vec<(Section, Vec<String>)> = Vec::new();
    for l in fixture.lines() {
        if let Some(s) = l.strip_prefix("## ").and_then(Section::of_key) {
            sections.push((s, Vec::new()));
        } else if let Some((_, paragraphs)) = sections.last_mut() {
            paragraphs.push(l.to_string());
        }
    }
    let period = period.parse().expect("period");
    ReportText {
        facts: ReportFacts {
            accession: format!("{period}"),
            report: *report,
            period,
            filed: period,
        },
        sections,
    }
}

/// Builds the brief of the four reports (parsed by the first call); returns
/// its characters.
#[no_mangle]
pub extern "C" fn track_brief() -> u32 {
    static TEXTS: OnceLock<Vec<ReportText>> = OnceLock::new();
    let r = TEXTS.get_or_init(|| REPORTS.iter().map(report_text).collect());
    diff::brief(&r[0], &r[1], &r[2..]).chars
}
