//! The watchlist check's Wasm CPU probe (not shipped): exports that parse
//! Nvidia's submissions JSON (160 KB, 1,005 filings), read its late-filing
//! notice, read an 8-K's item text, build a report's figures table, split a
//! report into its sections, build a comparison's brief and check its points,
//! for timing under node. Build: `cargo build -p prebell-core
//! --release --example track-cpu --target wasm32-unknown-unknown`.

use std::sync::OnceLock;

use prebell_core::edgar::Concept;
use prebell_core::track::compare::brief::{
    Brief, Kind, ReportFacts, ReportText, Run, Section, Unit,
};
use prebell_core::track::compare::{check, diff, read::SectionText, text, write};
use prebell_core::track::figures::{table, Filed, Metric, Tagged};
use prebell_core::track::fiscal::Report;
use prebell_core::track::summary::{company_name, warm_check};
use prebell_core::track::{body, check::parse_submissions, notice};
use serde_json::{json, Value};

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

/// A stored brief at its ceiling and a writer's reply of 8 points on it, as
/// JSON: 8 units of a run at the run cap beside its earlier wording, joined
/// from the real brief's passages, then that brief's own units, again and
/// again to the ceiling. Each point quotes the last 400 characters or less of
/// its run, and beside them those of the earlier wording: words that stand
/// nowhere else, so every passage of the brief is read for them.
fn check_input() -> &'static (String, Value) {
    static INPUT: OnceLock<(String, Value)> = OnceLock::new();
    INPUT.get_or_init(|| {
        let r: Vec<ReportText> = REPORTS.iter().map(report_text).collect();
        let mut b = diff::brief(&r[0], &r[1], &r[2..]);
        let real = std::mem::take(&mut b.units);
        let words: Vec<&str> = real
            .iter()
            .flat_map(|u| &u.now)
            .flat_map(|r| r.text.split(' '))
            .collect();
        let mut words = words.into_iter().peekable();
        let mut points = Vec::new();
        for id in 1..=write::MAX_POINTS as u32 {
            let mut text = String::new();
            while let Some(w) =
                words.next_if(|w| text.chars().count() + w.chars().count() < diff::RUN_MAX_CHARS)
            {
                text = format!("{text} {w}").trim_start().to_string();
            }
            let mut tail = "";
            for (at, _) in text.rmatch_indices(' ') {
                if text[at + 1..].chars().count() > 390 {
                    break;
                }
                tail = &text[at + 1..];
            }
            points.push(json!({"unit": id,
                "quote": format!("{tail} now{id}"),
                "was": format!("{tail} then{id}"),
                "en": "Nvidia says that as of October 25, 2026 it had accrued $107 million for the estimated settlement of a securities class action lawsuit filed on December 21, 2018, which the parties agreed in principle to settle in September 2026.",
                "zh": "英伟达称，截至2026年10月25日，公司已就2018年12月21日提起的证券集体诉讼的预计和解金额计提1.07亿美元，各方已于2026年9月原则上达成和解。"}));
            let run = |end: &str| Run {
                text: format!("{text} {end}{id}"),
                ..Default::default()
            };
            b.units.push(Unit {
                id,
                section: Section::Risks,
                kind: Kind::Changed,
                now: vec![run("now")],
                earlier: vec![run("then")],
                gone: vec![],
                context: None,
                cut: false,
            });
        }
        let mut chars: usize = b.units.iter().map(Unit::sent_chars).sum();
        for u in real.iter().cycle() {
            if chars + u.sent_chars() > diff::BRIEF_MAX_CHARS {
                break;
            }
            chars += u.sent_chars();
            b.units.push(Unit {
                id: b.units.len() as u32 + 1,
                ..u.clone()
            });
        }
        b.chars = chars as u32;
        (
            serde_json::to_string(&b).expect("json"),
            json!({ "points": points }),
        )
    })
}

/// Nvidia's third quarter as stored, its sections again and again to 500 KB.
fn new_text() -> &'static [SectionText] {
    static TEXT: OnceLock<Vec<SectionText>> = OnceLock::new();
    TEXT.get_or_init(|| {
        let r = report_text(&REPORTS[0]);
        let mut size = 0;
        let sections = r.sections.iter().cycle().map(|(section, p)| SectionText {
            accession: r.facts.accession.clone(),
            section: *section,
            ticker: "NVDA".into(),
            body: p.join("\n"),
        });
        sections
            .take_while(|t| {
                size += t.body.len();
                size - t.body.len() < 500_000
            })
            .collect()
    })
}

/// Makes the check stage's input, so the next export's first call times the
/// stage alone; returns the brief's characters.
#[no_mangle]
pub extern "C" fn track_compare_input() -> u32 {
    let b: Brief = serde_json::from_str(&check_input().0).expect("brief");
    new_text();
    b.chars
}

/// The code half of a `track:compare` check stage: reads the stored brief,
/// compiles the patterns, reads the reply and checks its 8 points; returns
/// the points found in their passages (all 8, so every check ran). Then it
/// looks for the words of one was-point, which stand nowhere, in the new
/// report's text, repeated to 500 KB.
#[no_mangle]
pub extern "C" fn track_compare_check() -> u32 {
    let (brief, reply) = check_input();
    let b: Brief = serde_json::from_str(brief).expect("brief");
    warm_check();
    let Ok(write::Written::Points(items)) = write::parse(reply) else {
        panic!("points");
    };
    let name = company_name("NVDA");
    let mut kept = Vec::new();
    for p in items.into_iter().flatten() {
        let refusals = check::check(&p, &b, "NVDA", &name, &kept);
        if !refusals.iter().any(|r| r.contains("word for word")) {
            kept.push(p);
        }
    }
    let was = kept[0].was.as_deref().expect("was");
    let refused = check::still_said(&[was], &b, new_text());
    assert!(refused == [None]);
    kept.len() as u32
}
