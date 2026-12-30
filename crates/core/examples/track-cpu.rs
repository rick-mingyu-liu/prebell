//! The watchlist check's Wasm CPU probe (not shipped): exports that parse
//! Nvidia's submissions JSON (160 KB, 1,005 filings), read its late-filing
//! notice, read an 8-K's item text and build a report's figures table, for
//! timing under node. Build: `cargo build -p prebell-core
//! --release --example track-cpu --target wasm32-unknown-unknown`.

use prebell_core::edgar::Concept;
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
