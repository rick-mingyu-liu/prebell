//! The watchlist check's Wasm CPU probe (not shipped): exports that parse
//! Nvidia's submissions JSON (160 KB, 1,005 filings) and read its late-filing
//! notice, for timing under node. Build: `cargo build -p prebell-core
//! --release --example track-cpu --target wasm32-unknown-unknown`.

use prebell_core::track::{check::parse_submissions, notice};

static SUBMISSIONS: &str = include_str!("../tests/fixtures/edgar_track_submissions_nvda.json");
static NOTICE: &str = include_str!("../tests/fixtures/edgar_track_nt10q_nvda.htm");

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
