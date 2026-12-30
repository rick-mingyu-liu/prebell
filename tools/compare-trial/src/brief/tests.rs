use std::fs;

use serde_json::json;

use super::*;
use crate::docs::tests::temp;
use crate::http::{Budget, RecordingHttp};

/// One discussion paragraph; `n` has two digits. 24 of them pass the 2,000
/// characters a discussion needs to be one.
fn paragraph(n: usize) -> String {
    format!(
        "In the period we sold more of our product number {n} than before, and demand for it was strong all year."
    )
}

/// A 10-Q with 24 paragraphs of discussion and these risk factors.
pub fn html(risks: &[&str]) -> String {
    let mda: String = (10..34)
        .map(|n| format!("<p>{}</p>", paragraph(n)))
        .collect();
    let risks: String = risks.iter().map(|r| format!("<p>{r}</p>")).collect();
    format!(
        "<html><p>PART I</p><p>Item 2. Discussion</p>{mda}<p>PART II</p>\
         <p>Item 1A. Risk Factors</p>{risks}<p>Item 6. Exhibits</p></html>"
    )
}

pub fn entry(period: &str, filed: &str) -> Entry {
    Entry {
        ticker: "NVDA".into(),
        company: "Nvidia".into(),
        accession: format!("acc-{period}"),
        form: "10-Q".into(),
        period: period.into(),
        filed: filed.into(),
        url: format!("https://sec.test/{period}.htm"),
        file: format!("NVDA-10-Q-{period}.htm"),
    }
}

pub const KEPT: &str = "We depend on a few suppliers for most of our parts.";
/// 69 characters.
pub const ADDED: &str = "A strike at the port of Tarrow could delay our shipments for a month.";

#[tokio::test]
async fn a_report_is_compared_with_the_one_before_and_its_call_is_priced() {
    let d = temp("brief");
    // The newest first, as the manifest has them.
    let entries = [
        entry("2026-07-26", "2026-08-26"),
        entry("2026-04-26", "2026-05-20"),
    ];
    fs::write(d.join(&entries[0].file), html(&[KEPT, ADDED])).unwrap();
    fs::write(d.join(&entries[1].file), html(&[KEPT])).unwrap();
    let all = compare_all(&d, &entries, &[]).await.unwrap();
    let Outcome::Compared(c) = &all[0].1 else {
        panic!("the second quarter has a previous report");
    };
    assert_eq!(c.brief.units.len(), 1);
    let u = &c.brief.units[0];
    assert_eq!((u.section, u.kind), (Section::Risks, Kind::New));
    assert_eq!(u.now[0].text, ADDED);
    // 50 for the unit, 12 and 29 around its run.
    assert_eq!((c.brief.chars, u.sent_chars()), (160, 160));
    // Set by the plan, not by the rules.
    assert_eq!(
        c.brief.baseline_missing,
        ["10-K for the fiscal year before 2026-04-26"]
    );

    // $2 a million tokens read and $10 a million written.
    let k = &c.cost;
    assert_eq!(k.tokens, (k.prompt_chars as u64).div_ceil(3));
    assert!(k.body_bytes > k.prompt_chars);
    let expected = k.tokens as f64 * 2e-6 + 0.04;
    assert!((k.expected_usd - expected).abs() < 1e-12);
    let reserved = k.body_bytes as f64 / 3.0 * 2e-6 + 0.16;
    assert!((k.reserved_usd - reserved).abs() < 1e-12);

    let Outcome::NoPrevious(looked_for) = &all[1].1 else {
        panic!("nothing is before the first quarter");
    };
    assert_eq!(
        looked_for,
        "10-Q or 10-K for a period ended 80 to 100 days before 2026-04-26"
    );
    // The first quarter alone: no comparison, and nothing in the total.
    let one = compare_all(&d, &entries, &["acc-2026-04-26".into()])
        .await
        .unwrap();
    assert_eq!(one.len(), 1);
    assert!(render(&one).contains("TOTAL: 0 writer calls"));
    assert!(compare_all(&d, &entries, &["other".into()]).await.is_err());
    let shown = render(&all);
    assert!(shown.contains("against 10-Q 2026-04-26 (acc-2026-04-26), like for like"));
    assert!(
        shown.contains("risks          120       51  1 (160)"),
        "{shown}"
    );
    assert!(shown.contains("controls   missing  missing  0 (0)"));
    assert!(shown.contains("TOTAL: 1 writer calls with claude-sonnet-5-5"));
    fs::remove_dir_all(d).unwrap();
}

/// A network error after sending: the priced client settles the call at
/// what it had reserved.
struct Lost;
#[async_trait(?Send)]
impl Http for Lost {
    async fn get(&self, _: &str, _: &[(&str, &str)]) -> Result<HttpResp, ProviderError> {
        panic!("no GET")
    }
    async fn post_json(
        &self,
        _: &str,
        _: &[(&str, &str)],
        _: &Value,
    ) -> Result<HttpResp, ProviderError> {
        Err(ProviderError::Network("connection reset".into()))
    }
}

#[tokio::test]
async fn the_reserved_cost_is_what_the_priced_client_reserves() {
    let d = temp("reserve");
    let brief: Brief = serde_json::from_value(json!({
        "v": 1,
        "new": {"accession": "n", "form": "10-Q", "period": "2026-07-26", "filed": "2026-08-26"},
        "previous": {"accession": "p", "form": "10-Q", "period": "2026-04-26", "filed": "2026-05-20"},
        "like_for_like": true,
        // A curly apostrophe (3 bytes) and quotes the JSON escapes.
        "units": [{"id": 1, "section": "risks", "kind": "new",
                   "now": [{"text": "Our supplier\u{2019}s \"sole\" plant may close."}]}],
        "left_out": {"units": 0, "chars": 0},
        "missing": [], "baseline_missing": [], "chars": 40
    }))
    .unwrap();
    // The model priced is the Worker's writer.
    let cfg = prebell_core::track::compare::step::config(None, None, None).unwrap();
    assert_eq!(cfg.writer_model, DEFAULT_MODEL);
    let k = cost("NVDA", &brief).await.unwrap();
    let budget = Rc::new(Budget::new(1.0, d.join("spend.jsonl")).unwrap());
    let http = RecordingHttp::new(Rc::new(Lost), DEFAULT_MODEL, "writer", budget.clone());
    let (system, user) = write::prompt("NVDA", &company_name("NVDA"), &brief);
    let client = Claude::new(http, "test".into(), DEFAULT_MODEL.into());
    assert!(client.complete_json(&system, &user).await.is_err());
    assert!((budget.spent.get() - k.reserved_usd).abs() < 1e-12);
    fs::remove_dir_all(d).unwrap();
}

#[tokio::test]
async fn a_report_without_the_known_sections_is_unreadable() {
    let d = temp("unreadable");
    let entries = [
        entry("2026-07-26", "2026-08-26"),
        entry("2026-04-26", "2026-05-20"),
    ];
    fs::write(d.join(&entries[0].file), html(&[KEPT])).unwrap();
    fs::write(d.join(&entries[1].file), "<html><p>Moved.</p></html>").unwrap();
    let all = compare_all(&d, &entries, &[]).await.unwrap();
    let Outcome::Unreadable(which) = &all[0].1 else {
        panic!("the previous report has no sections");
    };
    assert_eq!(which, &["acc-2026-04-26"]);
    // A listed document that is gone stops the command by name.
    fs::remove_file(d.join(&entries[1].file)).unwrap();
    let err = compare_all(&d, &entries, &[]).await.err().unwrap();
    assert!(err.contains("NVDA-10-Q-2026-04-26.htm"), "{err}");
    fs::remove_dir_all(d).unwrap();
}
