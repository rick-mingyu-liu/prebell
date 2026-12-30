use super::*;
use crate::earnings::store::MemEarningsStore;
use crate::edgar::tests::{FakeHttp, RecTimer};
use crate::edgar::{concept_url, Edgar, FeedEntry, FilingDoc, Units};
use crate::store::MemStore;
use crate::track::store::{FilingRow, MemTrackStore};
use async_trait::async_trait;
use futures::FutureExt;
use serde_json::{json, Value};
use std::cell::Cell;
use std::rc::Rc;

macro_rules! fixture {
    ($name:literal) => {
        include_str!(concat!(
            "../../../tests/fixtures/edgar_concept_",
            $name,
            ".json"
        ))
    };
}

const CONTRACT_REVENUE: &str = "RevenueFromContractWithCustomerExcludingAssessedTax";
const NVDA: u64 = 1045810;
const SPCX: u64 = 1181412;
const META: u64 = 1326801;

/// A concept document EDGAR serves: company, tag, status, body.
type Doc = (u64, &'static str, u16, String);

/// A real report: company, form, accession, period, filing date.
type Real = (u64, &'static str, &'static str, &'static str, &'static str);
const NVDA_Q3: Real = (
    NVDA,
    "10-Q",
    "0001045810-26-000101",
    "2026-10-25",
    "2026-12-09",
);
const NVDA_Q1: Real = (
    NVDA,
    "10-Q",
    "0001045810-26-000052",
    "2026-04-26",
    "2026-05-20",
);
const NVDA_FY: Real = (
    NVDA,
    "10-K",
    "0001045810-26-000021",
    "2026-01-25",
    "2026-02-25",
);
const SPCX_Q2: Real = (
    SPCX,
    "10-Q",
    "0001628280-26-052535",
    "2026-06-30",
    "2026-08-04",
);
const META_Q3: Real = (
    META,
    "10-Q",
    "0001628280-26-066773",
    "2026-09-30",
    "2026-10-22",
);

fn docs(cik: u64, all: &[(&'static str, &str)]) -> Vec<Doc> {
    all.iter()
        .map(|(tag, body)| (cik, *tag, 200, body.to_string()))
        .collect()
}
fn nvda() -> Vec<Doc> {
    docs(
        NVDA,
        &[
            ("Revenues", fixture!("NVDA_Revenues")),
            ("GrossProfit", fixture!("NVDA_GrossProfit")),
            ("OperatingIncomeLoss", fixture!("NVDA_OperatingIncomeLoss")),
            ("NetIncomeLoss", fixture!("NVDA_NetIncomeLoss")),
            (
                "EarningsPerShareDiluted",
                fixture!("NVDA_EarningsPerShareDiluted"),
            ),
        ],
    )
}
fn spcx() -> Vec<Doc> {
    docs(
        SPCX,
        &[
            (
                CONTRACT_REVENUE,
                fixture!("SPCX_RevenueFromContractWithCustomerExcludingAssessedTax"),
            ),
            ("OperatingIncomeLoss", fixture!("SPCX_OperatingIncomeLoss")),
            ("NetIncomeLoss", fixture!("SPCX_NetIncomeLoss")),
            (
                "EarningsPerShareDiluted",
                fixture!("SPCX_EarningsPerShareDiluted"),
            ),
        ],
    )
}
fn meta() -> Vec<Doc> {
    docs(
        META,
        &[
            ("Revenues", fixture!("META_Revenues")),
            (
                CONTRACT_REVENUE,
                fixture!("META_RevenueFromContractWithCustomerExcludingAssessedTax"),
            ),
        ],
    )
}

/// EDGAR serving `docs`; every other tag is a 404 (never tagged).
fn edgar(docs: &[Doc]) -> Edgar<FakeHttp, RecTimer> {
    let http = FakeHttp {
        routes: docs
            .iter()
            .map(|(cik, tag, status, body)| (concept_url(*cik, tag), (*status, body.clone())))
            .collect(),
        ..Default::default()
    };
    Edgar::new(http, RecTimer::default(), "support@prebell.site").unwrap()
}
/// The tags asked for, in order.
fn asked(e: &Edgar<FakeHttp, RecTimer>) -> Vec<String> {
    e.http
        .seen
        .borrow()
        .iter()
        .map(|(u, _)| {
            let tag = u.rsplit('/').next().unwrap_or_default();
            tag.trim_end_matches(".json").to_string()
        })
        .collect()
}

fn utc(s: &str) -> DateTime<Utc> {
    s.parse().unwrap()
}
fn day(s: &str) -> NaiveDate {
    s.parse().unwrap()
}
fn filed(r: Real) -> Filed<'static> {
    Filed {
        report: Report::of_form(r.1).unwrap(),
        accession: r.2,
        period: day(r.3),
        filing_date: r.4,
    }
}

/// The stored JSON of `r`'s table, fetched from `docs`.
async fn built(r: Real, docs: &[Doc]) -> Value {
    let got = fetch(&edgar(docs), r.0, &filed(r)).await.unwrap();
    let json = serde_json::to_string(&table(&filed(r), &got.concepts)).unwrap();
    serde_json::from_str(&json).unwrap()
}

/// Span, column, start, end, value, derived.
type Shown = (
    &'static str,
    &'static str,
    &'static str,
    &'static str,
    f64,
    bool,
);
/// A row of the contract's JSON, an absent column left out.
fn row(metric: &str, tag: &str, cells: &[Shown]) -> Value {
    let eps = metric == "eps_diluted";
    let mut r = json!({
        "metric": metric,
        "tag": tag,
        "unit": if eps { "USD/shares" } else { "USD" },
    });
    for (span, col, start, end, value, derived) in cells {
        // Dollars are whole numbers in the JSON.
        let value = if eps {
            json!(value)
        } else {
            json!(*value as i64)
        };
        r[*span][*col] = json!({"start": start, "end": end, "value": value, "derived": derived});
    }
    r
}
fn rows(rows: &[Value]) -> Value {
    json!({"v": 1, "rows": rows})
}

/// The figures of the company's press release: revenue 115.844 billion
/// dollars, net income 65.287 billion, diluted EPS 2.70.
#[tokio::test]
async fn nvidias_third_quarter_has_every_column() {
    let got = built(NVDA_Q3, &nvda()).await;
    let want = rows(&[
        row(
            "revenue",
            "Revenues",
            &[
                (
                    "quarter",
                    "current",
                    "2026-07-27",
                    "2026-10-25",
                    115_844_000_000.0,
                    false,
                ),
                (
                    "quarter",
                    "previous",
                    "2026-04-27",
                    "2026-07-26",
                    96_221_000_000.0,
                    false,
                ),
                (
                    "quarter",
                    "year_ago",
                    "2025-07-28",
                    "2025-10-26",
                    57_006_000_000.0,
                    false,
                ),
            ],
        ),
        row(
            "gross_profit",
            "GrossProfit",
            &[
                (
                    "quarter",
                    "current",
                    "2026-07-27",
                    "2026-10-25",
                    86_676_000_000.0,
                    false,
                ),
                (
                    "quarter",
                    "previous",
                    "2026-04-27",
                    "2026-07-26",
                    72_142_000_000.0,
                    false,
                ),
                (
                    "quarter",
                    "year_ago",
                    "2025-07-28",
                    "2025-10-26",
                    41_849_000_000.0,
                    false,
                ),
            ],
        ),
        row(
            "operating_income",
            "OperatingIncomeLoss",
            &[
                (
                    "quarter",
                    "current",
                    "2026-07-27",
                    "2026-10-25",
                    77_520_000_000.0,
                    false,
                ),
                (
                    "quarter",
                    "previous",
                    "2026-04-27",
                    "2026-07-26",
                    63_734_000_000.0,
                    false,
                ),
                (
                    "quarter",
                    "year_ago",
                    "2025-07-28",
                    "2025-10-26",
                    36_010_000_000.0,
                    false,
                ),
            ],
        ),
        row(
            "net_income",
            "NetIncomeLoss",
            &[
                (
                    "quarter",
                    "current",
                    "2026-07-27",
                    "2026-10-25",
                    65_287_000_000.0,
                    false,
                ),
                (
                    "quarter",
                    "previous",
                    "2026-04-27",
                    "2026-07-26",
                    59_688_000_000.0,
                    false,
                ),
                (
                    "quarter",
                    "year_ago",
                    "2025-07-28",
                    "2025-10-26",
                    31_910_000_000.0,
                    false,
                ),
            ],
        ),
        row(
            "eps_diluted",
            "EarningsPerShareDiluted",
            &[
                ("quarter", "current", "2026-07-27", "2026-10-25", 2.7, false),
                (
                    "quarter",
                    "previous",
                    "2026-04-27",
                    "2026-07-26",
                    2.46,
                    false,
                ),
                (
                    "quarter",
                    "year_ago",
                    "2025-07-28",
                    "2025-10-26",
                    1.3,
                    false,
                ),
            ],
        ),
    ]);
    assert_eq!(got, want);
}

/// The quarter before a first quarter is a fourth quarter: the year less its
/// nine months, and nothing for EPS.
#[tokio::test]
async fn a_first_quarters_previous_quarter_is_derived() {
    let got = built(NVDA_Q1, &nvda()).await;
    let want = rows(&[
        row(
            "revenue",
            "Revenues",
            &[
                (
                    "quarter",
                    "current",
                    "2026-01-26",
                    "2026-04-26",
                    81_615_000_000.0,
                    false,
                ),
                (
                    "quarter",
                    "previous",
                    "2025-10-27",
                    "2026-01-25",
                    68_127_000_000.0,
                    true,
                ),
                (
                    "quarter",
                    "year_ago",
                    "2025-01-27",
                    "2025-04-27",
                    44_062_000_000.0,
                    false,
                ),
            ],
        ),
        row(
            "gross_profit",
            "GrossProfit",
            &[
                (
                    "quarter",
                    "current",
                    "2026-01-26",
                    "2026-04-26",
                    61_157_000_000.0,
                    false,
                ),
                (
                    "quarter",
                    "previous",
                    "2025-10-27",
                    "2026-01-25",
                    51_093_000_000.0,
                    true,
                ),
                (
                    "quarter",
                    "year_ago",
                    "2025-01-27",
                    "2025-04-27",
                    26_668_000_000.0,
                    false,
                ),
            ],
        ),
        row(
            "operating_income",
            "OperatingIncomeLoss",
            &[
                (
                    "quarter",
                    "current",
                    "2026-01-26",
                    "2026-04-26",
                    53_536_000_000.0,
                    false,
                ),
                (
                    "quarter",
                    "previous",
                    "2025-10-27",
                    "2026-01-25",
                    44_299_000_000.0,
                    true,
                ),
                (
                    "quarter",
                    "year_ago",
                    "2025-01-27",
                    "2025-04-27",
                    21_638_000_000.0,
                    false,
                ),
            ],
        ),
        row(
            "net_income",
            "NetIncomeLoss",
            &[
                (
                    "quarter",
                    "current",
                    "2026-01-26",
                    "2026-04-26",
                    58_321_000_000.0,
                    false,
                ),
                (
                    "quarter",
                    "previous",
                    "2025-10-27",
                    "2026-01-25",
                    42_960_000_000.0,
                    true,
                ),
                (
                    "quarter",
                    "year_ago",
                    "2025-01-27",
                    "2025-04-27",
                    18_775_000_000.0,
                    false,
                ),
            ],
        ),
        row(
            "eps_diluted",
            "EarningsPerShareDiluted",
            &[
                (
                    "quarter",
                    "current",
                    "2026-01-26",
                    "2026-04-26",
                    2.39,
                    false,
                ),
                (
                    "quarter",
                    "year_ago",
                    "2025-01-27",
                    "2025-04-27",
                    0.76,
                    false,
                ),
            ],
        ),
    ]);
    assert_eq!(got, want);
}

/// EPS has its year only: the 10-K tags no fourth quarter.
#[tokio::test]
async fn an_annual_report_has_its_year_and_its_fourth_quarter() {
    let got = built(NVDA_FY, &nvda()).await;
    let want = rows(&[
        row(
            "revenue",
            "Revenues",
            &[
                (
                    "quarter",
                    "current",
                    "2025-10-27",
                    "2026-01-25",
                    68_127_000_000.0,
                    true,
                ),
                (
                    "quarter",
                    "previous",
                    "2025-07-28",
                    "2025-10-26",
                    57_006_000_000.0,
                    false,
                ),
                (
                    "quarter",
                    "year_ago",
                    "2024-10-28",
                    "2025-01-26",
                    39_331_000_000.0,
                    true,
                ),
                (
                    "year",
                    "current",
                    "2025-01-27",
                    "2026-01-25",
                    215_938_000_000.0,
                    false,
                ),
                (
                    "year",
                    "previous",
                    "2024-01-29",
                    "2025-01-26",
                    130_497_000_000.0,
                    false,
                ),
            ],
        ),
        row(
            "gross_profit",
            "GrossProfit",
            &[
                (
                    "quarter",
                    "current",
                    "2025-10-27",
                    "2026-01-25",
                    51_093_000_000.0,
                    true,
                ),
                (
                    "quarter",
                    "previous",
                    "2025-07-28",
                    "2025-10-26",
                    41_849_000_000.0,
                    false,
                ),
                (
                    "quarter",
                    "year_ago",
                    "2024-10-28",
                    "2025-01-26",
                    28_723_000_000.0,
                    true,
                ),
                (
                    "year",
                    "current",
                    "2025-01-27",
                    "2026-01-25",
                    153_463_000_000.0,
                    false,
                ),
                (
                    "year",
                    "previous",
                    "2024-01-29",
                    "2025-01-26",
                    97_858_000_000.0,
                    false,
                ),
            ],
        ),
        row(
            "operating_income",
            "OperatingIncomeLoss",
            &[
                (
                    "quarter",
                    "current",
                    "2025-10-27",
                    "2026-01-25",
                    44_299_000_000.0,
                    true,
                ),
                (
                    "quarter",
                    "previous",
                    "2025-07-28",
                    "2025-10-26",
                    36_010_000_000.0,
                    false,
                ),
                (
                    "quarter",
                    "year_ago",
                    "2024-10-28",
                    "2025-01-26",
                    24_034_000_000.0,
                    true,
                ),
                (
                    "year",
                    "current",
                    "2025-01-27",
                    "2026-01-25",
                    130_387_000_000.0,
                    false,
                ),
                (
                    "year",
                    "previous",
                    "2024-01-29",
                    "2025-01-26",
                    81_453_000_000.0,
                    false,
                ),
            ],
        ),
        row(
            "net_income",
            "NetIncomeLoss",
            &[
                (
                    "quarter",
                    "current",
                    "2025-10-27",
                    "2026-01-25",
                    42_960_000_000.0,
                    true,
                ),
                (
                    "quarter",
                    "previous",
                    "2025-07-28",
                    "2025-10-26",
                    31_910_000_000.0,
                    false,
                ),
                (
                    "quarter",
                    "year_ago",
                    "2024-10-28",
                    "2025-01-26",
                    22_091_000_000.0,
                    true,
                ),
                (
                    "year",
                    "current",
                    "2025-01-27",
                    "2026-01-25",
                    120_067_000_000.0,
                    false,
                ),
                (
                    "year",
                    "previous",
                    "2024-01-29",
                    "2025-01-26",
                    72_880_000_000.0,
                    false,
                ),
            ],
        ),
        row(
            "eps_diluted",
            "EarningsPerShareDiluted",
            &[
                ("year", "current", "2025-01-27", "2026-01-25", 4.9, false),
                ("year", "previous", "2024-01-29", "2025-01-26", 2.94, false),
            ],
        ),
    ]);
    assert_eq!(got, want);
}

/// No gross profit is tagged, and a loss stays negative.
#[tokio::test]
async fn a_companys_first_report_has_no_previous_quarter() {
    let got = built(SPCX_Q2, &spcx()).await;
    let want = rows(&[
        row(
            "revenue",
            "RevenueFromContractWithCustomerExcludingAssessedTax",
            &[
                (
                    "quarter",
                    "current",
                    "2026-04-01",
                    "2026-06-30",
                    7_814_000_000.0,
                    false,
                ),
                (
                    "quarter",
                    "year_ago",
                    "2025-04-01",
                    "2025-06-30",
                    4_071_000_000.0,
                    false,
                ),
            ],
        ),
        row(
            "operating_income",
            "OperatingIncomeLoss",
            &[
                (
                    "quarter",
                    "current",
                    "2026-04-01",
                    "2026-06-30",
                    -143_000_000.0,
                    false,
                ),
                (
                    "quarter",
                    "year_ago",
                    "2025-04-01",
                    "2025-06-30",
                    -970_000_000.0,
                    false,
                ),
            ],
        ),
        row(
            "net_income",
            "NetIncomeLoss",
            &[
                (
                    "quarter",
                    "current",
                    "2026-04-01",
                    "2026-06-30",
                    -541_000_000.0,
                    false,
                ),
                (
                    "quarter",
                    "year_ago",
                    "2025-04-01",
                    "2025-06-30",
                    -1_008_000_000.0,
                    false,
                ),
            ],
        ),
        row(
            "eps_diluted",
            "EarningsPerShareDiluted",
            &[
                (
                    "quarter",
                    "current",
                    "2026-04-01",
                    "2026-06-30",
                    -0.09,
                    false,
                ),
                (
                    "quarter",
                    "year_ago",
                    "2025-04-01",
                    "2025-06-30",
                    -0.34,
                    false,
                ),
            ],
        ),
    ]);
    assert_eq!(got, want);
}

/// `Revenues` still exists for Meta but has no fact of this report.
#[tokio::test]
async fn revenue_comes_from_the_first_tag_with_a_fact_of_the_report() {
    let got = built(META_Q3, &meta()).await;
    let want = rows(&[row(
        "revenue",
        "RevenueFromContractWithCustomerExcludingAssessedTax",
        &[
            (
                "quarter",
                "current",
                "2026-07-01",
                "2026-09-30",
                64_601_000_000.0,
                false,
            ),
            (
                "quarter",
                "previous",
                "2026-04-01",
                "2026-06-30",
                60_801_000_000.0,
                false,
            ),
            (
                "quarter",
                "year_ago",
                "2025-07-01",
                "2025-09-30",
                51_242_000_000.0,
                false,
            ),
        ],
    )]);
    assert_eq!(got, want);
}

/// The shape the site reads: whole dollars without a decimal point, no
/// `null` for an absent column.
#[tokio::test]
async fn the_json_is_the_contracts() {
    let got = fetch(&edgar(&nvda()[..1]), NVDA, &filed(NVDA_FY)).await;
    let mut t = table(&filed(NVDA_FY), &got.unwrap().concepts);
    t.rows[0].quarter = None;
    assert_eq!(
        serde_json::to_string(&t).unwrap(),
        r#"{"v":1,"rows":[{"metric":"revenue","tag":"Revenues","unit":"USD","year":{"current":{"start":"2025-01-27","end":"2026-01-25","value":215938000000,"derived":false},"previous":{"start":"2024-01-29","end":"2025-01-26","value":130497000000,"derived":false}}}]}"#
    );
}

/// The site's tests read the very text this step writes: each of these
/// reports' tables, as stored, is word for word in the seed the site's
/// parser and page are tested on (`apps/web/tests/trackedseed.ts`). A change
/// to the JSON on either side fails here.
#[tokio::test]
async fn the_sites_tests_read_the_stored_json() {
    const SEED: &str = include_str!("../../../../../apps/web/tests/trackedseed.ts");
    const SPCX_Q3: Real = (
        SPCX,
        "10-Q",
        "0001628280-26-066880",
        "2026-09-30",
        "2026-10-22",
    );
    for (r, docs) in [
        (NVDA_Q3, nvda()),
        (NVDA_Q1, nvda()),
        (NVDA_FY, nvda()),
        (SPCX_Q3, spcx()),
        (SPCX_Q2, spcx()),
    ] {
        let got = fetch(&edgar(&docs), r.0, &filed(r)).await.unwrap();
        let json = serde_json::to_string(&table(&filed(r), &got.concepts)).unwrap();
        assert!(json.len() > 500, "{}: {json}", r.2);
        assert!(
            SEED.contains(&format!("\"{}\":\n    '{json}',", r.2)),
            "{}: the site's seed does not hold {json}",
            r.2
        );
    }
}

/// The derived figure's method where the answer is known: nine months less
/// six months is the third quarter the company tagged, in every period of
/// Nvidia's history that has all three. Not to the dollar: a filing rounds
/// each of the three to the million by itself, so they may differ by one
/// (gross profit of the quarter ended 2026-10-25 does).
#[test]
fn nine_months_less_six_is_the_tagged_third_quarter_to_its_rounding() {
    const ROUNDING: f64 = 1_000_000.0;
    for (_, tag, _, body) in &nvda()[..4] {
        let c: Concept = serde_json::from_str(body).unwrap();
        let of = |days: std::ops::RangeInclusive<i64>| {
            // (start, end) -> the latest filed value.
            let mut m = std::collections::BTreeMap::new();
            for e in &c.units.usd {
                let (start, end) = (day(e.start.as_deref().unwrap()), day(&e.end));
                if days.contains(&(end - start).num_days()) {
                    let v = m.entry((start, end)).or_insert((&e.filed, e.val));
                    if e.filed >= *v.0 {
                        *v = (&e.filed, e.val);
                    }
                }
            }
            m
        };
        let (nine, six, quarters) = (of(260..=285), of(170..=195), of(80..=100));
        let mut checked = 0;
        for ((start, end), (_, nine)) in &nine {
            let six = six.iter().find(|((s, _), _)| s == start);
            let quarter = quarters.iter().find(|((_, e), _)| e == end);
            let (Some((_, (_, six))), Some((_, (_, quarter)))) = (six, quarter) else {
                continue;
            };
            let off = (nine - six - quarter).abs();
            assert!(off <= ROUNDING, "{tag} {end}: off by {off}");
            checked += 1;
        }
        assert!(checked >= 10, "{tag}: {checked} periods");
    }
}

fn fact(start: &str, end: &str, val: f64, accn: &str, filed: &str) -> FactEntry {
    FactEntry {
        start: Some(start.into()),
        end: end.into(),
        val,
        form: "10-Q".into(),
        filed: filed.into(),
        accn: accn.into(),
    }
}
fn revenue(usd: Vec<FactEntry>) -> Tagged {
    Tagged {
        metric: Metric::Revenue,
        tag: "Revenues",
        concept: Concept {
            units: Units {
                usd,
                usd_per_share: vec![],
            },
        },
    }
}
fn synthetic(form: Report, accession: &'static str, period: &str) -> Filed<'static> {
    Filed {
        report: form,
        accession,
        period: day(period),
        filing_date: "2026-08-01",
    }
}

#[test]
fn a_later_restatement_is_not_used() {
    let r = synthetic(Report::Quarterly, "q2", "2026-06-30");
    let previous = |facts: Vec<FactEntry>| {
        let t = table(&r, &[revenue(facts)]);
        let q = t.rows[0].quarter.clone().unwrap();
        (q.current.value, q.previous.map(|f| f.value))
    };
    let current = fact("2026-04-01", "2026-06-30", 20.0, "q2", "2026-08-01");
    let first = fact("2026-01-01", "2026-03-31", 10.0, "q1", "2026-05-01");
    let restated = fact("2026-01-01", "2026-03-31", 11.0, "q1a", "2026-07-15");
    let later = fact("2026-01-01", "2026-03-31", 12.0, "q3", "2026-11-01");
    // The latest one known when the report was filed, in any order.
    assert_eq!(
        previous(vec![
            later.clone(),
            restated.clone(),
            current.clone(),
            first.clone()
        ]),
        (20.0, Some(11.0))
    );
    assert_eq!(
        previous(vec![first, later.clone(), current.clone()]),
        (20.0, Some(10.0))
    );
    // Only a later one: the column is absent, never the restated figure.
    assert_eq!(previous(vec![current.clone(), later]), (20.0, None));
    // The report's own figure on a day two filings share.
    let own = fact("2026-01-01", "2026-03-31", 13.0, "q2", "2026-08-01");
    let other = fact("2026-01-01", "2026-03-31", 14.0, "x", "2026-08-01");
    assert_eq!(previous(vec![own, current, other]), (20.0, Some(13.0)));
}

/// A fourth quarter the company does tag is used as tagged, for EPS too.
#[test]
fn a_tagged_fourth_quarter_is_not_derived() {
    let r = synthetic(Report::Annual, "fy", "2025-12-31");
    let facts = vec![
        fact("2025-01-01", "2025-12-31", 100.0, "fy", "2026-02-01"),
        fact("2025-01-01", "2025-09-30", 70.0, "q3", "2025-11-01"),
        fact("2025-10-01", "2025-12-31", 29.0, "fy", "2026-02-01"),
    ];
    let q = |t: Table| t.rows[0].quarter.clone().map(|s| s.current);
    let tagged = q(table(&r, &[revenue(facts.clone())])).unwrap();
    assert_eq!((tagged.value, tagged.derived), (29.0, false));
    let derived = q(table(&r, &[revenue(facts[..2].to_vec())])).unwrap();
    assert_eq!((derived.value, derived.derived), (30.0, true));
    assert_eq!(derived.start, day("2025-10-01"));
    let eps = |facts: &[FactEntry]| Tagged {
        metric: Metric::EpsDiluted,
        tag: EPS_TAG,
        concept: Concept {
            units: Units {
                usd: vec![],
                usd_per_share: facts.to_vec(),
            },
        },
    };
    assert_eq!(q(table(&r, &[eps(&facts)])).unwrap().value, 29.0);
    assert_eq!(q(table(&r, &[eps(&facts[..2])])), None);
}

fn eps(usd_per_share: Vec<FactEntry>) -> Tagged {
    Tagged {
        metric: Metric::EpsDiluted,
        tag: EPS_TAG,
        concept: Concept {
            units: Units {
                usd: vec![],
                usd_per_share,
            },
        },
    }
}
/// (current, previous, year ago) of a table's quarter in the row `i`.
fn quarter(t: &Table, i: usize) -> (f64, Option<f64>, Option<f64>) {
    let q = t.rows[i].quarter.clone().unwrap();
    (
        q.current.value,
        q.previous.map(|f| f.value),
        q.year_ago.map(|f| f.value),
    )
}
async fn nvidia(r: Real) -> Table {
    let got = fetch(&edgar(&nvda()), NVDA, &filed(r)).await.unwrap();
    let t = table(&filed(r), &got.concepts);
    assert_eq!(got.missing(&t), vec![]);
    assert_eq!(t.rows[4].metric, Metric::EpsDiluted);
    t
}

/// Nvidia split its shares ten for one in June 2024.
#[tokio::test]
async fn after_a_split_eps_has_no_previous_quarter_and_dollars_keep_theirs() {
    let t = nvidia((
        NVDA,
        "10-Q",
        "0001045810-24-000264",
        "2024-07-28",
        "2024-08-28",
    ))
    .await;
    // 5.98 before the split; the year-ago 0.25 was first filed as 2.48.
    assert_eq!(quarter(&t, 4), (0.67, None, Some(0.25)));
    assert_eq!(quarter(&t, 0), (30_040e6, Some(26_044e6), Some(13_507e6)));
    assert!(t.rows[..4]
        .iter()
        .all(|r| r.quarter.as_ref().unwrap().previous.is_some()));
}

/// The previous quarter (0.67) is on the new share count, but the year-ago
/// 0.37 was first filed as 3.71: the cell stays empty until the comparative
/// was itself first filed after the split.
#[tokio::test]
async fn the_quarter_after_a_split_still_has_no_previous_eps_and_a_year_on_it_does() {
    let t = nvidia((
        NVDA,
        "10-Q",
        "0001045810-24-000316",
        "2024-10-27",
        "2024-11-20",
    ))
    .await;
    assert_eq!(quarter(&t, 4), (0.78, None, Some(0.37)));
    let t = nvidia((
        NVDA,
        "10-Q",
        "0001045810-25-000209",
        "2025-07-27",
        "2025-08-27",
    ))
    .await;
    assert_eq!(quarter(&t, 4), (1.08, Some(0.76), Some(0.67)));
    let t = nvidia(NVDA_Q3).await;
    assert_eq!(quarter(&t, 4), (2.7, Some(2.46), Some(1.3)));
}

#[test]
fn a_previous_eps_needs_its_comparative_as_first_filed() {
    let r = synthetic(Report::Quarterly, "q2", "2026-06-30");
    let year_ago = |val, accn, filed| fact("2025-04-01", "2025-06-30", val, accn, filed);
    // Previous quarter 1.00; the year-ago one first filed as `first`, and
    // stated as `now` by this report.
    let kept = |first: Option<f64>, now: Option<f64>| {
        let mut f = vec![
            fact("2026-04-01", "2026-06-30", 1.2, "q2", "2026-08-01"),
            fact("2026-01-01", "2026-03-31", 1.0, "q1", "2026-05-01"),
        ];
        f.extend(now.map(|v| year_ago(v, "q2", "2026-08-01")));
        // Only the first filing of the figure counts, not a later one.
        f.extend(now.map(|v| year_ago(v, "10-K", "2026-02-01")));
        f.extend(first.map(|v| year_ago(v, "old", "2025-08-01")));
        let mut facts = vec![f.clone()];
        f.reverse();
        facts.push(f);
        let got: Vec<bool> = facts
            .into_iter()
            .map(|f| quarter(&table(&r, &[eps(f)]), 0).1.is_some())
            .collect();
        assert_eq!(got[0], got[1], "the order of the facts changes nothing");
        got[0]
    };
    assert!(kept(Some(1.0), Some(1.0)));
    // Within 10% either way, the edge included.
    assert!(kept(Some(1.0), Some(1.1)) && kept(Some(1.0), Some(0.9)));
    assert!(!kept(Some(1.0), Some(1.11)) && !kept(Some(1.0), Some(0.89)));
    assert!(kept(Some(-1.0), Some(-1.05)));
    // A sign change, however small.
    assert!(!kept(Some(0.01), Some(-0.01)));
    assert!(!kept(Some(0.0), Some(0.01)) && kept(Some(0.0), Some(0.0)));
    // No comparative, or none filed before: nothing to test, kept.
    assert!(kept(None, None) && kept(Some(5.0), None));
    let own_only = vec![
        fact("2026-04-01", "2026-06-30", 1.2, "q2", "2026-08-01"),
        fact("2026-01-01", "2026-03-31", 1.0, "q1", "2026-05-01"),
        year_ago(0.5, "q2", "2026-08-01"),
    ];
    assert_eq!(
        quarter(&table(&r, &[eps(own_only)]), 0),
        (1.2, Some(1.0), Some(0.5))
    );
}

/// The same rule where a 10-K tags its fourth quarter's EPS: the comparative
/// is the previous year.
#[test]
fn an_annual_reports_previous_eps_is_dropped_after_a_split_too() {
    let r = synthetic(Report::Annual, "fy", "2025-12-31");
    let previous = |first_filed: f64| {
        let t = table(
            &r,
            &[eps(vec![
                fact("2025-01-01", "2025-12-31", 4.0, "fy", "2026-02-01"),
                fact("2025-10-01", "2025-12-31", 1.1, "fy", "2026-02-01"),
                fact("2025-07-01", "2025-09-30", 1.0, "q3", "2025-11-01"),
                fact("2024-01-01", "2024-12-31", 3.0, "fy", "2026-02-01"),
                fact("2024-01-01", "2024-12-31", first_filed, "old", "2025-02-01"),
            ])],
        );
        // The year's own columns both come from this report.
        assert_eq!(t.rows[0].year.clone().unwrap().previous.unwrap().value, 3.0);
        quarter(&t, 0).1
    };
    assert_eq!(previous(3.0), Some(1.0));
    assert_eq!(previous(30.0), None);
}

#[tokio::test]
async fn a_report_costs_at_most_seven_requests() {
    // Nvidia: the first revenue tag has the report's fact.
    let e = edgar(&nvda());
    fetch(&e, NVDA, &filed(NVDA_Q3)).await.unwrap();
    let others = [
        "GrossProfit",
        "OperatingIncomeLoss",
        "NetIncomeLoss",
        "EarningsPerShareDiluted",
    ];
    assert_eq!(asked(&e), [&["Revenues"], &others[..]].concat());
    // Meta: the second does.
    let e = edgar(&meta());
    let got = fetch(&e, META, &filed(META_Q3)).await.unwrap();
    assert_eq!(got.concepts.len(), 1);
    assert_eq!(asked(&e)[..2], ["Revenues", CONTRACT_REVENUE]);
    assert_eq!(asked(&e).len(), 6);
    // None does: all three, then the others.
    let e = edgar(&[]);
    assert_eq!(
        fetch(&e, NVDA, &filed(NVDA_Q3)).await,
        Ok(Fetched::default())
    );
    assert_eq!(asked(&e), [&REVENUE_TAGS[..], &others[..]].concat());
    assert_eq!(MAX_REQUESTS, 7);
}

/// Friday 2026-12-11, 10:00 ET.
const NOW: &str = "2026-12-11T15:00:00Z";
const MARK: &str = "2026-12-11T14:59:00Z";

struct World {
    ts: MemTrackStore,
    base: Rc<MemStore>,
    es: MemEarningsStore,
}

fn filing(r: Real) -> FilingRow {
    FilingRow {
        accession: r.2.into(),
        ticker: "NVDA".into(),
        cik: r.0 as i64,
        form: r.1.into(),
        filing_date: r.4.into(),
        accepted_at: format!("{}T21:00:00Z", r.4),
        period: Some(r.3.into()),
        ..Default::default()
    }
}
/// The stored `filings`, and a figures message queued a minute ago.
fn world(filings: &[FilingRow]) -> World {
    let base = Rc::new(MemStore::default());
    let w = World {
        ts: MemTrackStore::default(),
        es: MemEarningsStore::new(base.clone()),
        base,
    };
    w.ts.state.borrow_mut().filings = filings.to_vec();
    w.es.kv.borrow_mut().insert(KV_QUEUED.into(), MARK.into());
    w
}
impl World {
    async fn run(&self, src: &dyn Filings) -> String {
        figures_tick(utc(NOW), &self.ts, &self.es, &*self.base, src)
            .await
            .unwrap()
    }
    /// The report's state and tries; `None` when it was never tried.
    fn state(&self, r: Real) -> Option<(String, i64)> {
        self.ts
            .figures
            .borrow()
            .iter()
            .find(|f| f.accession == r.2)
            .map(|f| (f.state.clone(), f.attempts))
    }
    fn set(&self, r: Real, state: &str, attempts: i64) {
        let mut rows = self.ts.figures.borrow_mut();
        rows.retain(|f| f.accession != r.2);
        rows.push(FiguresRow {
            accession: r.2.into(),
            ticker: "NVDA".into(),
            state: state.into(),
            attempts,
            figures: (state == "done").then(|| "{}".into()),
            updated_at: MARK.into(),
        });
    }
    fn mark(&self) -> String {
        self.es.kv.borrow()[KV_QUEUED].clone()
    }
    fn alerts(&self) -> Vec<(String, String)> {
        self.base
            .alerts
            .borrow()
            .iter()
            .map(|(k, l, _)| (k.clone(), l.clone()))
            .collect()
    }
}
fn is(state: &str, attempts: i64) -> Option<(String, i64)> {
    Some((state.into(), attempts))
}

#[tokio::test]
async fn never_tried_reports_go_newest_first_one_a_message() {
    let w = world(&[filing(NVDA_FY), filing(NVDA_Q3), filing(NVDA_Q1)]);
    let e = edgar(&nvda());
    let line = w.run(&e).await;
    assert_eq!(
        line,
        "track:figures 0001045810-26-000101 (NVDA 10-Q of 2026-12-09): done, 5 rows; another report waits for the next check"
    );
    assert_eq!(asked(&e).len(), 5);
    assert_eq!(w.state(NVDA_Q3), is("done", 1));
    assert_eq!((w.state(NVDA_Q1), w.state(NVDA_FY)), (None, None));
    // The candidates, the try and the table; the mark is one more.
    assert_eq!((w.ts.calls.get(), w.es.calls.get()), (3, 1));
    let stored = w.ts.figures.borrow()[0].clone();
    let figures: Value = serde_json::from_str(stored.figures.as_deref().unwrap()).unwrap();
    assert_eq!(figures, built(NVDA_Q3, &nvda()).await);
    assert_eq!(
        (stored.ticker.as_str(), stored.updated_at.as_str()),
        ("NVDA", NOW)
    );
    // The mark is cleared while one waits, so the next check queues it.
    assert_eq!(w.mark(), "");
    assert!(queue_due(false, &w.es, utc(NOW)).await.unwrap());
    w.run(&edgar(&nvda())).await;
    assert_eq!(w.state(NVDA_Q1), is("done", 1));
    // The last one leaves the mark alone.
    w.es.kv.borrow_mut().insert(KV_QUEUED.into(), MARK.into());
    let line = w.run(&edgar(&nvda())).await;
    assert!(line.ends_with("done, 5 rows"), "{line}");
    assert_eq!(w.state(NVDA_FY), is("done", 1));
    assert_eq!(w.mark(), MARK);
    // Nothing left: one read, no request.
    let (e, calls) = (edgar(&nvda()), w.ts.calls.get());
    assert_eq!(w.run(&e).await, "track:figures: no report waits");
    assert!(asked(&e).is_empty());
    assert_eq!(w.ts.calls.get(), calls + 1);
    assert_eq!(w.alerts(), vec![]);
}

#[tokio::test]
async fn a_pending_report_waits_for_the_never_tried_and_done_or_failed_ones_stay() {
    let w = world(&[filing(NVDA_FY), filing(NVDA_Q3), filing(NVDA_Q1)]);
    w.set(NVDA_Q3, "pending", 2);
    w.run(&edgar(&nvda())).await;
    assert_eq!(w.state(NVDA_Q1), is("done", 1));
    assert_eq!(w.state(NVDA_Q3), is("pending", 2));
    w.set(NVDA_FY, "failed", MAX_TRIES);
    w.run(&edgar(&nvda())).await;
    assert_eq!(w.state(NVDA_Q3), is("done", 3));
    assert_eq!(
        w.run(&edgar(&nvda())).await,
        "track:figures: no report waits"
    );
    assert_eq!(w.state(NVDA_FY), is("failed", MAX_TRIES));
    // Two pending: the newest.
    w.set(NVDA_Q1, "pending", 1);
    w.set(NVDA_FY, "pending", 1);
    w.run(&edgar(&nvda())).await;
    assert_eq!(w.state(NVDA_Q1), is("done", 2));
    assert_eq!(w.state(NVDA_FY), is("pending", 1));
}

/// Listed before its structured data: the concepts have no fact of it.
#[tokio::test]
async fn a_report_whose_figures_are_not_out_yet_stays_pending() {
    let new: Real = (
        NVDA,
        "10-Q",
        "0001045810-26-000999",
        "2026-10-25",
        "2026-12-10",
    );
    let w = world(&[filing(new)]);
    let line = w.run(&edgar(&nvda())).await;
    assert_eq!(
        line,
        "track:figures 0001045810-26-000999 (NVDA 10-Q of 2026-12-10): EDGAR's structured data has no figure of this report yet; try 1 of 24"
    );
    assert_eq!(w.state(new), is("pending", 1));
    // The candidates and the try's write, no other.
    assert_eq!((w.ts.calls.get(), w.es.calls.get()), (2, 0));
    // A pending report never clears the mark: the next try waits the hour.
    assert_eq!(w.mark(), MARK);
    assert!(!queue_due(false, &w.es, utc(NOW)).await.unwrap());
    for n in 2..MAX_TRIES {
        w.run(&edgar(&nvda())).await;
        assert_eq!(w.state(new), is("pending", n));
    }
    assert_eq!(w.alerts(), vec![]);
    let line = w.run(&edgar(&nvda())).await;
    assert!(line.ends_with("failed after 24 tries"), "{line}");
    assert_eq!(w.state(new), is("failed", 24));
    let alert = (
        "track-figures-failed:0001045810-26-000999".to_string(),
        "warn".to_string(),
    );
    assert_eq!(w.alerts(), [alert]);
    // Failed is final: no further request and no second alert.
    let e = edgar(&nvda());
    w.run(&e).await;
    assert!(asked(&e).is_empty());
    assert_eq!(w.alerts().len(), 1);
}

fn nvda_without(tag: &str, r: Real) -> Vec<Doc> {
    without(nvda(), tag, r)
}
/// The documents, `tag`'s without the facts of `r`: EDGAR has not published
/// that part of the report yet.
fn without(mut all: Vec<Doc>, tag: &str, r: Real) -> Vec<Doc> {
    let doc = all.iter_mut().find(|d| d.1 == tag).unwrap();
    let mut v: Value = serde_json::from_str(&doc.3).unwrap();
    for facts in v["units"].as_object_mut().unwrap().values_mut() {
        facts.as_array_mut().unwrap().retain(|f| f["accn"] != r.2);
    }
    doc.3 = v.to_string();
    all
}

#[tokio::test]
async fn a_table_missing_a_tag_in_use_waits_for_it() {
    // Revenue too, though no revenue document has the report's fact.
    for (tag, name) in [
        ("Revenues", "revenue"),
        ("GrossProfit", "gross profit"),
        ("EarningsPerShareDiluted", "diluted EPS"),
    ] {
        let w = world(&[filing(NVDA_Q3)]);
        let line = w.run(&edgar(&nvda_without(tag, NVDA_Q3))).await;
        assert!(
            line.ends_with(&format!("has no {name} of this report yet; try 1 of 24")),
            "{line}"
        );
        assert_eq!(w.state(NVDA_Q3), is("pending", 1));
        assert_eq!(w.ts.figures.borrow()[0].figures, None);
        assert_eq!((w.alerts(), w.mark()), (vec![], MARK.to_string()));
        // Once it is out, the whole table is stored.
        let line = w.run(&edgar(&nvda())).await;
        assert!(line.ends_with("done, 5 rows"), "{line}");
        assert_eq!(w.state(NVDA_Q3), is("done", 2));
        assert_eq!(w.alerts(), vec![]);
    }
}

/// Meta's revenue comes from the second tag: the wait is for the metric, not
/// for `Revenues`, which Meta no longer uses.
#[tokio::test]
async fn revenue_in_use_by_a_later_tag_only_is_waited_for() {
    // One row of the report is out, so only the missing revenue holds it.
    let net_income = json!({"units": {"USD": [{
        "start": "2026-07-01", "end": "2026-09-30", "val": 9_860_000_000_i64,
        "accn": META_Q3.2, "form": "10-Q", "filed": META_Q3.4,
    }]}});
    let mut docs = meta();
    docs.push((META, "NetIncomeLoss", 200, net_income.to_string()));
    let w = world(&[filing(META_Q3)]);
    let line = w
        .run(&edgar(&without(docs.clone(), CONTRACT_REVENUE, META_Q3)))
        .await;
    assert!(
        line.ends_with("has no revenue of this report yet; try 1 of 24"),
        "{line}"
    );
    assert_eq!(w.state(META_Q3), is("pending", 1));
    assert_eq!(w.ts.figures.borrow()[0].figures, None);
    let line = w.run(&edgar(&docs)).await;
    assert!(line.ends_with("done, 2 rows"), "{line}");
}

/// SpaceX's real 10-Qs and a made-up first 10-K: with no 10-K before it, it
/// waits for the tags the 10-Qs use.
#[tokio::test]
async fn a_first_annual_report_waits_for_the_tags_of_the_quarterly_ones() {
    const FY: Real = (SPCX, "10-K", "first-10-k", "2026-12-31", "2027-03-31");
    // The 10-K's facts are out for the first `n` of the four tags.
    let docs = |n: usize| {
        let mut docs = spcx();
        for doc in docs.iter_mut().take(n) {
            let mut v: Value = serde_json::from_str(&doc.3).unwrap();
            for facts in v["units"].as_object_mut().unwrap().values_mut() {
                facts.as_array_mut().unwrap().push(json!({
                    "start": "2026-01-01", "end": "2026-12-31", "val": 1,
                    "accn": FY.2, "form": "10-K", "filed": FY.4,
                }));
            }
            doc.3 = v.to_string();
        }
        docs
    };
    let got = fetch(&edgar(&docs(1)), SPCX, &filed(FY)).await.unwrap();
    assert_eq!(
        got.in_use,
        [
            Metric::Revenue,
            Metric::OperatingIncome,
            Metric::NetIncome,
            Metric::EpsDiluted
        ]
    );
    let w = world(&[filing(FY)]);
    for (n, missing) in [
        (1, "operating income, net income, diluted EPS"),
        (3, "diluted EPS"),
    ] {
        let line = w.run(&edgar(&docs(n))).await;
        assert!(
            line.contains(&format!("has no {missing} of this")),
            "{line}"
        );
        assert_eq!(w.state(FY).unwrap().0, "pending");
        assert_eq!(w.ts.figures.borrow()[0].figures, None);
    }
    let line = w.run(&edgar(&docs(4))).await;
    assert!(line.ends_with("done, 4 rows"), "{line}");
    assert_eq!(w.state(FY), is("done", 3));
    assert_eq!(w.alerts(), vec![]);
}

#[tokio::test]
async fn the_last_try_stores_an_incomplete_table_with_one_alert() {
    let w = world(&[filing(NVDA_Q3)]);
    w.set(NVDA_Q3, "pending", MAX_TRIES - 1);
    let docs = nvda_without("GrossProfit", NVDA_Q3);
    let line = w.run(&edgar(&docs)).await;
    assert!(
        line.ends_with("done, 4 rows, without gross profit"),
        "{line}"
    );
    assert_eq!(w.state(NVDA_Q3), is("done", MAX_TRIES));
    // The most a message reads and writes: these 3 and the alert's 2.
    assert_eq!(w.ts.calls.get(), 3);
    let stored = w.ts.figures.borrow()[0].figures.clone().unwrap();
    let stored: Value = serde_json::from_str(&stored).unwrap();
    assert_eq!(stored, built(NVDA_Q3, &docs).await);
    assert_eq!(stored["rows"].as_array().unwrap().len(), 4);
    {
        let alerts = w.base.alerts.borrow();
        assert_eq!(alerts.len(), 1);
        let (key, level, msg) = &alerts[0];
        assert_eq!(key, "track-figures-partial:0001045810-26-000101");
        assert_eq!(level, "warn");
        assert_eq!(
            msg,
            "Watchlist: the figures of the 10-Q that NVDA filed on 2026-12-09 still lack gross profit after 24 tries; EDGAR's structured data has none, and the table is to be stored as found"
        );
    }
    // Final: nothing more is asked.
    let e = edgar(&nvda());
    assert_eq!(w.run(&e).await, "track:figures: no report waits");
    assert_eq!(w.alerts().len(), 1);
}

/// The runbook's retry: the row and its alerts deleted, the report is
/// never-tried again, before a pending one, and a second failure alerts.
#[tokio::test]
async fn a_deleted_row_is_never_tried_again_from_the_start() {
    let w = world(&[filing(NVDA_FY), filing(NVDA_Q3)]);
    w.set(NVDA_FY, "failed", MAX_TRIES);
    w.set(NVDA_Q3, "pending", 3);
    w.ts.figures
        .borrow_mut()
        .retain(|f| f.accession != NVDA_FY.2);
    w.run(&edgar(&[])).await;
    assert_eq!(w.state(NVDA_FY), is("pending", 1));
    assert_eq!(w.state(NVDA_Q3), is("pending", 3));
    w.set(NVDA_Q3, "done", 4);
    for _ in 1..MAX_TRIES {
        w.run(&edgar(&[])).await;
    }
    assert_eq!(w.state(NVDA_FY), is("failed", MAX_TRIES));
    assert_eq!(w.alerts().len(), 1);
}

#[tokio::test]
async fn a_companys_first_report_is_complete_with_the_rows_it_has() {
    let got = fetch(&edgar(&spcx()), SPCX, &filed(SPCX_Q2)).await.unwrap();
    assert_eq!(got.in_use, vec![]);
    let w = world(&[filing(SPCX_Q2)]);
    let line = w.run(&edgar(&spcx())).await;
    assert!(line.ends_with("done, 4 rows"), "{line}");
    assert_eq!(w.state(SPCX_Q2), is("done", 1));
    assert_eq!(w.alerts(), vec![]);
}

#[tokio::test]
async fn a_tag_is_in_use_for_400_days_after_another_report() {
    // Meta left `Revenues` years ago: its document is there, not in use.
    let c: Concept = serde_json::from_str(fixture!("META_Revenues")).unwrap();
    assert!(!c.units.usd.is_empty());
    assert!(!in_use(&c.units.usd, &filed(META_Q3), Report::Quarterly));

    // Filed 2026-08-01; 400 days before it is 2025-06-27.
    let r = synthetic(Report::Quarterly, "q2", "2026-06-30");
    let used = |form: &str, accn: &str, filed: &str| {
        let mut f = fact("2025-01-01", "2025-03-31", 1.0, accn, filed);
        f.form = form.into();
        in_use(&[f], &r, Report::Quarterly)
    };
    assert!(used("10-Q", "old", "2025-06-27") && used("10-Q", "old", "2026-07-31"));
    assert!(!used("10-Q", "old", "2025-06-26"));
    // This report itself, one filed after it, another form.
    assert!(!used("10-Q", "q2", "2026-08-01"));
    assert!(!used("10-Q", "later", "2026-11-01"));
    assert!(!used("8-K", "old", "2026-05-01") && !used("10-Q/A", "old", "2026-05-01"));

    // A gross profit last tagged that long ago holds no table back.
    let mut docs = nvda_without("GrossProfit", NVDA_Q3);
    let mut v: Value = serde_json::from_str(&docs[1].3).unwrap();
    v["units"]["USD"]
        .as_array_mut()
        .unwrap()
        .retain(|f| f["filed"].as_str().unwrap() < "2025-11-04");
    docs[1].3 = v.to_string();
    let w = world(&[filing(NVDA_Q3)]);
    let line = w.run(&edgar(&docs)).await;
    assert!(line.ends_with("done, 4 rows"), "{line}");
    assert_eq!(w.alerts(), vec![]);
}

/// A tag with facts from reports of the other form only holds nothing back.
#[tokio::test]
async fn a_tag_used_only_in_the_other_form_is_not_waited_for() {
    for (r, own, other) in [(NVDA_Q3, "10-Q", "10-K"), (NVDA_FY, "10-K", "10-Q")] {
        let with_gross_profit_from = |form: &str| {
            let mut docs = nvda_without("GrossProfit", r);
            let mut v: Value = serde_json::from_str(&docs[1].3).unwrap();
            let facts = v["units"]["USD"].as_array_mut().unwrap();
            facts.retain(|f| f["form"] == form);
            // Recent ones: only their form keeps them from counting.
            let from = (day(r.4) - Duration::days(IN_USE_DAYS)).to_string();
            assert!(facts.iter().any(|f| {
                let filed = f["filed"].as_str().unwrap();
                filed >= from.as_str() && filed < r.4
            }));
            docs[1].3 = v.to_string();
            docs
        };
        let w = world(&[filing(r)]);
        let line = w.run(&edgar(&with_gross_profit_from(other))).await;
        assert!(line.ends_with("done, 4 rows"), "{line}");
        assert_eq!((w.state(r), w.alerts()), (is("done", 1), vec![]));
        // The same facts from its own form do hold it back.
        let w = world(&[filing(r)]);
        let line = w.run(&edgar(&with_gross_profit_from(own))).await;
        assert!(
            line.contains("has no gross profit of this report yet"),
            "{line}"
        );
        assert_eq!(w.state(r), is("pending", 1));
    }
}

#[tokio::test]
async fn a_refusal_by_edgar_is_not_a_try() {
    for status in [403, 429] {
        let w = world(&[filing(NVDA_FY), filing(NVDA_Q3)]);
        let mut d = nvda();
        d[1].2 = status;
        let e = edgar(&d);
        let line = w.run(&e).await;
        assert!(line.ends_with("try not counted"), "{line}");
        // The message ends at the refusal.
        assert_eq!(asked(&e), ["Revenues", "GrossProfit"]);
        assert_eq!(w.state(NVDA_Q3), is("pending", 0));
        assert_eq!(
            w.alerts(),
            [("sec-throttled:2026-12-11".to_string(), "error".to_string())]
        );
        // The next message waits for the hour, and takes the other report.
        assert_eq!(w.mark(), MARK);
        w.run(&edgar(&nvda())).await;
        assert_eq!(w.state(NVDA_FY), is("done", 1));
        assert_eq!(w.state(NVDA_Q3), is("pending", 0));
    }
    // The last try refused is not the end either.
    let w = world(&[filing(NVDA_Q3)]);
    w.set(NVDA_Q3, "pending", MAX_TRIES - 1);
    let refused = [(NVDA, "Revenues", 429, String::new())];
    w.run(&edgar(&refused)).await;
    assert_eq!(w.state(NVDA_Q3), is("pending", MAX_TRIES - 1));
}

#[tokio::test]
async fn any_other_failed_request_counts_and_stores_no_part_of_a_table() {
    let w = world(&[filing(NVDA_FY), filing(NVDA_Q3)]);
    let mut d = nvda();
    d[4].2 = 500;
    let line = w.run(&edgar(&d)).await;
    assert!(line.contains("try 1 of 24"), "{line}");
    assert_eq!(w.state(NVDA_Q3), is("pending", 1));
    // The other one was never tried: the next check queues it.
    assert_eq!(w.mark(), "");
    w.set(NVDA_FY, "done", 1);
    w.set(NVDA_Q3, "pending", MAX_TRIES - 1);
    // A body that is not a concept document.
    d[4] = (NVDA, "EarningsPerShareDiluted", 200, "<html>".into());
    w.run(&edgar(&d)).await;
    assert_eq!(w.state(NVDA_Q3), is("failed", MAX_TRIES));
    assert_eq!(w.alerts().len(), 1);
}

/// EDGAR that never answers: the message is killed during its first request.
#[derive(Default)]
struct Hang {
    asked: Cell<usize>,
}
#[async_trait(?Send)]
impl Filings for Hang {
    async fn current_filings(&self, _: usize) -> Result<Vec<FeedEntry>, ProviderError> {
        unreachable!()
    }
    async fn filing_docs(&self, _: u64, _: &str) -> Result<Vec<FilingDoc>, ProviderError> {
        unreachable!()
    }
    async fn document_text(&self, _: &str) -> Result<String, ProviderError> {
        unreachable!()
    }
    async fn company_concept(&self, _: u64, _: &str) -> Result<Option<Concept>, ProviderError> {
        self.asked.set(self.asked.get() + 1);
        std::future::pending().await
    }
}

#[tokio::test]
async fn the_try_is_stored_before_the_first_request() {
    let w = world(&[filing(NVDA_Q3)]);
    for n in 1..=MAX_TRIES {
        let e = Hang::default();
        assert!(w.run(&e).now_or_never().is_none());
        assert_eq!(e.asked.get(), 1);
        assert_eq!(w.state(NVDA_Q3), is("pending", n));
    }
    // Every try was killed: given up without another request.
    let e = Hang::default();
    let line = w.run(&e).await;
    assert!(line.ends_with("failed after 24 tries"), "{line}");
    assert_eq!(e.asked.get(), 0);
    assert_eq!(w.state(NVDA_Q3), is("failed", MAX_TRIES));
    assert_eq!(w.alerts().len(), 1);
}

#[tokio::test]
async fn an_alert_that_fails_does_not_undo_the_giving_up() {
    let w = world(&[filing(NVDA_Q3)]);
    w.set(NVDA_Q3, "pending", MAX_TRIES - 1);
    w.base.fail_alerts.set(true);
    let line = w.run(&edgar(&[])).await;
    assert!(line.contains("alert track-figures-failed:"), "{line}");
    assert_eq!(w.state(NVDA_Q3), is("failed", MAX_TRIES));
}

#[tokio::test]
async fn amendments_transition_reports_old_and_undated_ones_are_never_picked() {
    let mut all: Vec<FilingRow> = ["10-Q/A", "10-K/A", "10-QT", "10-KT", "NT 10-Q", "8-K"]
        .iter()
        .map(|form| FilingRow {
            form: form.to_string(),
            accession: form.to_string(),
            ..filing(NVDA_Q3)
        })
        .collect();
    for (accession, period) in [("none", None), ("bad", Some("soon"))] {
        all.push(FilingRow {
            accession: accession.into(),
            period: period.map(String::from),
            ..filing(NVDA_Q3)
        });
    }
    // 401 days before 2026-12-11.
    all.push(FilingRow {
        accession: "old".into(),
        filing_date: "2025-11-05".into(),
        ..filing(NVDA_Q3)
    });
    let w = world(&all);
    let e = edgar(&nvda());
    assert_eq!(w.run(&e).await, "track:figures: no report waits");
    assert!(asked(&e).is_empty());
    assert!(w.ts.figures.borrow().is_empty());
    assert_eq!(w.mark(), MARK);
    // Beside a real one they do not count as waiting.
    w.ts.state.borrow_mut().filings.push(filing(NVDA_Q3));
    w.run(&edgar(&nvda())).await;
    assert_eq!(w.state(NVDA_Q3), is("done", 1));
    assert_eq!(w.mark(), MARK);
}

#[tokio::test]
async fn before_migration_0012_nothing_runs() {
    let mut w = world(&[filing(NVDA_Q3)]);
    w.ts.figures_fail =
        Some("SELECT f.accession: D1_ERROR: no such table: tracked_figures: SQLITE_ERROR".into());
    let e = edgar(&nvda());
    assert_eq!(
        w.run(&e).await,
        "track:figures: tables missing (apply migration 0012); skipped"
    );
    assert!(asked(&e).is_empty());
    assert_eq!(w.alerts(), vec![]);
    assert_eq!(w.mark(), MARK);
    // The check's own read does not touch the table.
    use crate::track::store::TrackStore;
    assert!(w.ts.track_state().await.is_ok());
    // Any other store error is returned.
    w.ts.figures_fail = Some("D1_ERROR: network".into());
    let r = figures_tick(utc(NOW), &w.ts, &w.es, &*w.base, &e).await;
    assert_eq!(r, Err("D1_ERROR: network".to_string()));
}

#[tokio::test]
async fn a_check_queues_a_message_after_a_new_report_or_once_an_hour() {
    let es = MemEarningsStore::new(Rc::new(MemStore::default()));
    let t = utc(NOW);
    // A new report always; nothing is read for it.
    assert!(queue_due(true, &es, t).await.unwrap());
    assert_eq!(es.calls.get(), 0);
    // Never queued; a cleared, unreadable or future mark; 60 minutes: due.
    assert!(queue_due(false, &es, t).await.unwrap());
    for (mark, due) in [
        ("", true),
        ("soon", true),
        ("2026-12-11T15:05:00Z", true),
        ("2026-12-11T14:00:00Z", true),
        ("2026-12-11T14:01:00Z", false),
        (NOW, false),
    ] {
        es.kv.borrow_mut().insert(KV_QUEUED.into(), mark.into());
        assert_eq!(queue_due(false, &es, t).await, Ok(due), "{mark:?}");
    }
    *es.fail_kv.borrow_mut() = Some(KV_QUEUED.into());
    assert!(queue_due(false, &es, t).await.is_err());
}

#[test]
fn on_only_when_both_switches_are_exactly_true() {
    assert!(enabled(Some("true"), Some("true")));
    for (raw, track) in [
        (None, Some("true")),
        (Some("true"), None),
        (Some("false"), Some("true")),
        (Some(" true"), Some("true")),
        (Some("TRUE"), Some("true")),
        (Some("true"), Some("on")),
        (None, None),
    ] {
        assert!(!enabled(raw, track), "{raw:?} {track:?}");
    }
}
