//! The summary writer: one model call over one filing's stored text, and
//! the parse of its reply.

use serde_json::{json, Value};

use super::check::{EN_MAX_CHARS, QUOTE_MAX_CHARS, QUOTE_MIN_CHARS, ZH_MAX_CHARS};
use super::{Point, MAX_POINTS};
use crate::track::is_notice;
use crate::track::store::SummarySource;

pub const WRITER_VERSION: &str = "summary-writer/v1";

/// The invented example the prompt shows (a test runs it through the code
/// checks, so the prompt never teaches what the checks refuse).
pub(crate) const EXAMPLE_TEXT: &str = "Halvorsen Mills, Inc. could not file its Quarterly Report on Form 10-Q within the prescribed period because it needs additional time to complete its review of inventory reserves at its Tarrow facility.";
pub(crate) const EXAMPLE_QUOTE: &str =
    "it needs additional time to complete its review of inventory reserves at its Tarrow facility";
pub(crate) const EXAMPLE_EN: &str = "Halvorsen Mills says it needs more time to complete its review of inventory reserves at its Tarrow facility.";
pub(crate) const EXAMPLE_ZH: &str =
    "Halvorsen Mills称，公司需要更多时间完成对其Tarrow工厂存货准备金的审查。";

fn system() -> String {
    format!(
        r#"You summarise one SEC filing for PreBell, a US market site, in English and in Chinese. You get the filing's stored text ("text": an 8-K's item sections, or the reason a late-filing notice gives in its Part III) and what code read from it ("facts"). "text_incomplete": true means the stored text was cut; summarise what is there and claim nothing about what is missing.

Write 1 to {MAX_POINTS} points, the most important first. Each point has:
- "quote": words copied exactly from "text", character for character, {QUOTE_MIN_CHARS} to {QUOTE_MAX_CHARS} characters: one passage that by itself says everything the point says.
- "en": one English sentence of at most {EN_MAX_CHARS} characters that says only what its quote says, as the company's statement: "<company> says ...", "The filing states ...", "According to the filing, ...".
- "zh": the same statement in natural simplified Chinese, one sentence of at most {ZH_MAX_CHARS} characters, attributed the same way ("<公司>称……", "<公司>表示……", "<公司>披露……", "文件显示……").

Rules:
1. Use only "text" and "facts". Never use what you remember about the company, its people or the market.
2. Every number in "en" and "zh" must appear in that point's quote as the same figure: never round, convert or add one. Write figures in digits. In Chinese use 万 and 亿, never 百万 or 千万 ("$4.2 billion" is "42亿美元"). A date or a year may come from anywhere in "text" or "facts". Name no item, rule or section number ("Item 5.02", "Rule 12b-25") unless the quote has it.
3. Every point is the company's statement and says so; PreBell asserts nothing itself. A point about a named person (a departure, an appointment, an investigation, an allegation) states only what the filing says, attributed to the company or the filing.
4. No advice of any kind (buy, sell, hold, should, recommend, 建议, 买入), no rating, no price target, no prediction of the share price or of what will happen beyond what the company itself states, and no analysts' estimates or consensus.
5. One sentence each, no semicolons, no line breaks, no Markdown or links.
6. No two points use the same quote.
7. If the text has nothing to summarise (it only refers to an exhibit or another document), reply {{"nothing":"<one short reason>"}} instead.

An example about an invented company (do not copy its wording): from the text "{EXAMPLE_TEXT}", a point is
{{"quote":"{EXAMPLE_QUOTE}","en":"{EXAMPLE_EN}","zh":"{EXAMPLE_ZH}"}}

Reply with JSON only, in this shape:
{{"points":[{{"quote":"...","en":"...","zh":"..."}}]}}"#
    )
}

/// The filing as the models read it: no URL, no accession.
pub(crate) fn filing_json(src: &SummarySource, name: &str) -> Value {
    let mut facts = json!({
        "form": src.form,
        "company": name,
        "ticker": src.ticker,
        "filing_date": src.filing_date,
    });
    if is_notice(&src.form) {
        facts["late_report"] = json!(src.late_form);
        facts["period_end"] = json!(src.period_end);
        facts["part_ii_box_checked_will_file_within_extension"] = json!(src.seeks_extension);
        facts["part_iv_3_expects_significant_change_in_results"] = json!(src.change_expected);
    } else {
        facts["items"] = json!(src.items);
    }
    json!({
        "facts": facts,
        "text_incomplete": src.cut,
        "text": src.text,
    })
}

/// (system, user) for the one writer call over `src`.
pub fn prompt(src: &SummarySource, name: &str) -> (String, String) {
    (
        system(),
        json!({ "filing": filing_json(src, name) }).to_string(),
    )
}

/// What the writer answered.
#[derive(Debug, Clone, PartialEq)]
pub enum Written {
    /// Each item of its points list, in order: a usable point, or why the
    /// item is not one. Items past `MAX_POINTS` are refused by the step.
    Points(Vec<Result<Point, String>>),
    /// The text has nothing to summarise, and why.
    Nothing(String),
}

/// The writer's reply read; `Err` when it is neither shape (the try did not
/// finish).
pub fn parse(reply: &Value) -> Result<Written, String> {
    let nothing = reply
        .get("nothing")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty());
    let points = reply.get("points").and_then(Value::as_array);
    match (points, nothing) {
        (Some(p), None) if !p.is_empty() => Ok(Written::Points(
            p.iter()
                .map(|it| {
                    let f = |k: &str| {
                        it.get(k)
                            .and_then(Value::as_str)
                            .map(str::to_string)
                            .ok_or(format!("an item without \"{k}\""))
                    };
                    Ok(Point {
                        quote: f("quote")?,
                        en: f("en")?,
                        zh: f("zh")?,
                    })
                })
                .collect(),
        )),
        (None, Some(why)) => Ok(Written::Nothing(why.to_string())),
        (Some(p), Some(why)) if p.is_empty() => Ok(Written::Nothing(why.to_string())),
        (Some(_), Some(_)) => Err("the reply has both points and \"nothing\"".into()),
        _ => Err("the reply has neither a \"points\" list nor \"nothing\"".into()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn notice() -> SummarySource {
        SummarySource {
            accession: "0000000000-26-000002".into(),
            ticker: "HALV".into(),
            form: "NT 10-Q".into(),
            filing_date: "2026-11-10".into(),
            text: EXAMPLE_TEXT.into(),
            cut: true,
            late_form: Some("10-Q".into()),
            period_end: Some("2026-09-30".into()),
            seeks_extension: Some(true),
            change_expected: Some(false),
            ..Default::default()
        }
    }

    #[test]
    fn the_prompt_carries_the_text_facts_and_limits() {
        let (system, user) = prompt(&notice(), "Halvorsen Mills");
        for want in [
            "1 to 4 points",
            "20 to 400 characters",
            "at most 240 characters",
            "at most 120 characters",
            "万 and 亿",
            "JSON only",
            "\"nothing\"",
        ] {
            assert!(system.contains(want), "{want}");
        }
        let v: Value = serde_json::from_str(&user).unwrap();
        let f = &v["filing"];
        assert_eq!(f["text"], EXAMPLE_TEXT);
        assert_eq!(f["text_incomplete"], true);
        assert_eq!(f["facts"]["late_report"], "10-Q");
        assert_eq!(f["facts"]["period_end"], "2026-09-30");
        assert_eq!(
            f["facts"]["part_ii_box_checked_will_file_within_extension"],
            true
        );
        assert!(!user.contains("http") && !user.contains("0000000000"));
        let mut k = notice();
        k.form = "8-K".into();
        k.items = "5.02,9.01".into();
        let (_, user) = prompt(&k, "Halvorsen Mills");
        let v: Value = serde_json::from_str(&user).unwrap();
        assert_eq!(v["filing"]["facts"]["items"], "5.02,9.01");
        assert!(v["filing"]["facts"].get("late_report").is_none());
    }

    #[test]
    fn the_prompts_name_no_tracked_company() {
        let (system, _) = prompt(&notice(), "x");
        let (judge, _) = super::super::judge::prompt(&notice(), "x", &[]);
        for p in [system, judge] {
            for t in crate::track::tracked() {
                let w = crate::earnings::watchlist::find(&t.ticker).unwrap();
                assert!(!p.contains(&t.ticker), "{}", t.ticker);
                assert!(
                    !p.to_lowercase().contains(&w.name.to_lowercase()),
                    "{}",
                    w.name
                );
            }
        }
    }

    #[test]
    fn the_prompts_example_passes_the_code_checks() {
        let p = Point {
            quote: EXAMPLE_QUOTE.into(),
            en: EXAMPLE_EN.into(),
            zh: EXAMPLE_ZH.into(),
        };
        let r = super::super::check::check(&p, &notice(), "Halvorsen Mills", &[]);
        assert_eq!(r, Vec::<String>::new());
    }

    #[test]
    fn replies_are_read_in_their_shapes() {
        let item = |n: u32| json!({"quote": format!("q{n}"), "en": "e", "zh": "z"});
        // One to four points.
        for n in 1..=4 {
            let reply = json!({"points": (1..=n).map(item).collect::<Vec<_>>()});
            let Ok(Written::Points(p)) = parse(&reply) else {
                panic!("{n}")
            };
            assert_eq!(p.len(), n as usize);
            assert!(p.iter().all(Result::is_ok));
        }
        // More than four: every item is read; the step refuses the extras.
        let reply = json!({"points": (1..=6).map(item).collect::<Vec<_>>()});
        assert!(matches!(parse(&reply), Ok(Written::Points(p)) if p.len() == 6));
        // An item with a missing field is unusable, the others stand.
        let reply = json!({"points": [item(1), {"quote": "q", "en": "e"}]});
        let Ok(Written::Points(p)) = parse(&reply) else {
            panic!()
        };
        assert!(p[0].is_ok());
        assert_eq!(p[1], Err("an item without \"zh\"".into()));
        // Nothing to summarise.
        assert_eq!(
            parse(&json!({"nothing": " only an exhibit "})),
            Ok(Written::Nothing("only an exhibit".into()))
        );
        assert_eq!(
            parse(&json!({"points": [], "nothing": "only an exhibit"})),
            Ok(Written::Nothing("only an exhibit".into()))
        );
        // Malformed.
        for bad in [
            json!({}),
            json!({"points": []}),
            json!({"points": "x"}),
            json!({"nothing": ""}),
            json!({"points": [item(1)], "nothing": "x"}),
            json!([1, 2]),
        ] {
            assert!(parse(&bad).is_err(), "{bad}");
        }
    }
}
