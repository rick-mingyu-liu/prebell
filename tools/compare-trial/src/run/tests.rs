use std::cell::Cell;
use std::collections::VecDeque;
use std::fs;
use std::path::PathBuf;

use async_trait::async_trait;
use prebell_core::providers::{HttpResp, ProviderError};
use prebell_core::track::compare::brief::Kind;
use serde_json::{json, Value};

use super::*;
use crate::brief::compare_all;
use crate::brief::tests::{entry, html, ADDED, KEPT};
use crate::docs::tests::temp;
use crate::http::read_ledger;
use crate::report::report;

/// The model's endpoint: gives each reply once, and keeps what it was sent.
/// Every reply says 10,000 tokens in and 1,000 out: $0.03 at Sonnet's rates.
#[derive(Default)]
struct Endpoint {
    replies: RefCell<VecDeque<Result<Value, u16>>>,
    sent: RefCell<Vec<Value>>,
    key: Cell<bool>,
    /// What the list of models answers instead of 200.
    list: Cell<Option<u16>>,
    lists: Cell<usize>,
}

const CALL_USD: f64 = 0.03;

impl Endpoint {
    fn new(replies: Vec<Result<Value, u16>>) -> Rc<Endpoint> {
        Rc::new(Endpoint {
            replies: RefCell::new(replies.into()),
            ..Default::default()
        })
    }
}

#[async_trait(?Send)]
impl Http for Endpoint {
    async fn get(&self, url: &str, headers: &[(&str, &str)]) -> Result<HttpResp, ProviderError> {
        assert_eq!(url, "https://api.anthropic.com/v1/models");
        assert!(headers.contains(&("x-api-key", "test-key")));
        assert!(self.sent.borrow().is_empty(), "asked before any model call");
        self.lists.set(self.lists.get() + 1);
        Ok(HttpResp {
            status: self.list.get().unwrap_or(200),
            body: "about test-key".into(),
            set_cookie: None,
            content_type: None,
        })
    }
    async fn post_json(
        &self,
        _: &str,
        headers: &[(&str, &str)],
        body: &Value,
    ) -> Result<HttpResp, ProviderError> {
        self.sent.borrow_mut().push(body.clone());
        self.key.set(headers.contains(&("x-api-key", "test-key")));
        let reply = self.replies.borrow_mut().pop_front();
        let (status, body) = match reply.expect("no model call expected") {
            Ok(v) => (
                200,
                json!({"content": [{"type": "text", "text": v.to_string()}],
                    "stop_reason": "end_turn",
                    "usage": {"input_tokens": 10_000, "output_tokens": 1_000}}),
            ),
            Err(status) => (status, json!({"error": {"type": "overloaded_error"}})),
        };
        Ok(HttpResp {
            status,
            body: body.to_string(),
            set_cookie: None,
            content_type: None,
        })
    }
}

fn keys() -> HashMap<String, String> {
    HashMap::from([("ANTHROPIC_API_KEY".to_string(), "test-key".to_string())])
}

/// Three quarters; each of the later two adds one risk factor.
fn world(name: &str) -> (PathBuf, Vec<Entry>) {
    let d = temp(name);
    let entries = vec![
        entry("2026-10-25", "2026-12-09"),
        entry("2026-07-26", "2026-08-26"),
        entry("2026-04-26", "2026-05-20"),
    ];
    let more = "A fire at the plant in Orvane could stop our production for a year.";
    let risks = [vec![KEPT, ADDED, more], vec![KEPT, ADDED], vec![KEPT]];
    for (e, r) in entries.iter().zip(&risks) {
        fs::write(d.join(&e.file), html(r)).unwrap();
    }
    (d, entries)
}

/// A point the code checks pass over the unit that adds `ADDED`.
fn written() -> Value {
    json!({"points": [{"unit": 1,
        "quote": "A strike at the port of Tarrow could delay our shipments for a month",
        "en": "Nvidia says a strike at the port of Tarrow could delay its shipments for a month.",
        "zh": "英伟达称，Tarrow港口的罢工可能使其发货推迟一个月。"}]})
}

fn verdict(supported: bool) -> Value {
    json!({"verdicts": [{"id": 1, "supported": supported, "faithful": true, "was_fits": true,
        "no_change_claim": true, "no_advice": true, "no_prediction": true,
        "person_attributed": true, "note": "As the passage says."}]})
}

fn trial(at: &Rc<Endpoint>, d: &Path, cap: f64) -> Trial {
    let budget = Budget::new(cap, d.join("spend.jsonl")).unwrap();
    Trial::new(at.clone(), &keys(), Rc::new(budget)).unwrap()
}

const Q2: &str = "acc-2026-07-26";

#[tokio::test]
async fn a_comparison_goes_through_the_worker_s_stages_and_its_cost_is_measured() {
    let (d, entries) = world("run-passes");
    let at = Endpoint::new(vec![Ok(written()), Ok(verdict(true))]);
    let t = trial(&at, &d, 1.0);
    let seen = Cell::new(0);
    let after = |_: &Ran| {
        seen.set(seen.get() + 1);
        Ok(())
    };
    let (all, not_begun) = t.run(&d, &entries, &[Q2.into()], after).await.unwrap();
    assert_eq!((all.len(), not_begun.len(), seen.get()), (1, 0, 1));
    let r = &all[0];
    assert_eq!(r.record.state, State::Passed, "{:?}", r.record);
    assert_eq!(r.record.points[0].kind, Some(Kind::New));
    assert_eq!((r.writer_calls.len(), r.judge_calls.len()), (1, 1));
    assert!((r.usd() - 2.0 * CALL_USD).abs() < 1e-9);
    assert!((read_ledger(&d.join("spend.jsonl")).unwrap() - 2.0 * CALL_USD).abs() < 1e-9);
    // Its brief, the writer's call, then the checks and the judge.
    assert_eq!(r.messages.len(), 3, "{:?}", r.messages);
    assert!(at.key.get());

    // What was sent is what `--dry-run` shows.
    let shown = prompts(&compare_all(&d, &entries, &[Q2.into()]).await.unwrap());
    let sent = at.sent.borrow();
    for part in [
        &sent[0]["system"],
        &sent[0]["messages"][0]["content"],
        &sent[1]["system"],
    ] {
        assert!(shown.contains(part.as_str().unwrap()), "{part}");
    }
    assert!(shown.ends_with("no model call made, no key read\n"));
    assert!(!shown.contains("test-key"));

    let md = report(&all, &not_begun, t.budget.spent.get(), t.budget.cap);
    for line in [
        "### Point 1: passed",
        "- label: a paragraph not in the earlier reports PreBell read",
        "| risks | 1 | 0 |",
        "| ledger, all runs | $0.0600 of $1.00 |",
        "1 writer and 1 judge calls, $0.0600 measured.",
    ] {
        assert!(md.contains(line), "{line}\n{md}");
    }
    fs::remove_dir_all(d).unwrap();
}

/// Both points are about sentences the new report dropped from its MD&A. The
/// words of the second still stand in its risk factors, unchanged and so not
/// in the brief: only the stored text of the new report shows them.
#[tokio::test]
async fn a_was_point_is_held_against_the_new_report_s_stored_text() {
    let d = temp("run-was");
    let entries = [
        entry("2026-07-26", "2026-08-26"),
        entry("2026-04-26", "2026-05-20"),
    ];
    let gone = "We expect to open a second plant in Orvane before the end of the year.";
    let half_gone = "Costs rose when a strike at the port of Tarrow delayed our shipments.";
    let risk = "We lost sales after a strike at the port of Tarrow delayed our shipments.";
    let new = html(&[KEPT, risk]);
    let dropped = format!("<p>{gone}</p><p>{half_gone}</p><p>PART II</p>");
    let old = new.replace("<p>PART II</p>", &dropped);
    fs::write(d.join(&entries[0].file), new).unwrap();
    fs::write(d.join(&entries[1].file), old).unwrap();

    let was = |unit: u32, was: &str, en: &str, zh: &str| json!({"unit": unit, "was": was, "en": en, "zh": zh});
    let points = json!({"points": [
        was(1, "We expect to open a second plant in Orvane before the end of the year",
            "In the previous report, Nvidia said it expected to open a second plant in Orvane before the end of the year.",
            "英伟达在上一份报告中称，预计在年底前于Orvane开设第二家工厂。"),
        was(2, "a strike at the port of Tarrow delayed our shipments",
            "In the previous report, Nvidia said a strike at the port of Tarrow delayed its shipments.",
            "英伟达在上一份报告中称，Tarrow港口的罢工使其发货推迟。"),
    ]});
    let at = Endpoint::new(vec![Ok(points), Ok(verdict(true))]);
    let t = trial(&at, &d, 1.0);
    let (all, _) = t.run(&d, &entries, &[Q2.into()], |_| Ok(())).await.unwrap();
    let rec = &all[0].record;
    assert_eq!(rec.state, State::Passed, "{rec:?}");
    let [truly, still] = &rec.points[..] else {
        panic!("two points: {:?}", rec.points);
    };
    assert!(truly.passed && truly.refusals.is_empty(), "{truly:?}");
    assert!(!still.passed);
    assert_eq!(
        still.refusals,
        ["was: still stands in the new report, in its section \"risks\"; copy words it no longer has"]
    );
    // The judge was asked about the first only.
    let sent = at.sent.borrow();
    assert_eq!(sent.len(), 2);
    let asked = sent[1]["messages"][0]["content"].as_str().unwrap();
    assert!(asked.contains("a second plant in Orvane"));
    assert!(!asked.contains("Nvidia said a strike"), "{asked}");
    fs::remove_dir_all(d).unwrap();
}

/// The writer's call fits and the judge's does not: it is refused before it
/// is sent, the comparison stays where it stands and the next is not begun.
#[tokio::test]
async fn a_call_that_would_pass_the_budget_is_never_sent() {
    let (d, entries) = world("run-budget");
    // A call's reservation is $0.16 for the reply and under $0.02 for these
    // prompts. The first fits in 0.19; after its $0.03 the second does not.
    let at = Endpoint::new(vec![Ok(json!({"points": [
        {"unit": 1, "quote": "A fire at the plant in Orvane could stop our production for a year",
         "en": "Nvidia says a fire at the plant in Orvane could stop its production for a year.",
         "zh": "英伟达称，Orvane工厂的火灾可能使其停产一年。"}]}))]);
    let t = trial(&at, &d, 0.19);
    let (all, not_begun) = t.run(&d, &entries, &[], |_| Ok(())).await.unwrap();
    assert_eq!(at.sent.borrow().len(), 1);
    assert!((read_ledger(&d.join("spend.jsonl")).unwrap() - CALL_USD).abs() < 1e-9);
    assert_eq!(all.len(), 1);
    let rec = &all[0].record;
    assert_eq!(rec.state, State::Pending);
    assert_eq!(rec.judge_errors.len(), 1);
    assert!(rec.judge_errors[0].contains("trial budget cap reached"));
    assert_eq!(
        (all[0].writer_calls.len(), all[0].judge_calls.len()),
        (1, 0)
    );
    let left: Vec<&str> = not_begun.iter().map(|e| e.accession.as_str()).collect();
    assert_eq!(left, [Q2, "acc-2026-04-26"]);
    let md = report(&all, &not_begun, t.budget.spent.get(), t.budget.cap);
    assert!(md.contains("Not begun, the budget was reached:\n\n- NVDA 10-Q 2026-07-26"));
    assert!(md.contains("| not judged | 1 |"), "{md}");

    // A later run with the same ledger has only what is left.
    let at = Endpoint::new(vec![]);
    let again = trial(&at, &d, 0.19);
    let (all, _) = again
        .run(&d, &entries, &[Q2.into()], |_| Ok(()))
        .await
        .unwrap();
    assert_eq!(all[0].record.state, State::Pending);
    assert_eq!(at.sent.borrow().len(), 0);
    fs::remove_dir_all(d).unwrap();
}

/// A failed call is tried again as the Worker would an hour later, and is
/// settled at its worst case.
#[tokio::test]
async fn a_failed_writer_call_is_tried_again_once() {
    let (d, entries) = world("run-retry");
    let at = Endpoint::new(vec![Err(529), Ok(json!({"nothing": "No change matters."}))]);
    let t = trial(&at, &d, 1.0);
    let (all, _) = t.run(&d, &entries, &[Q2.into()], |_| Ok(())).await.unwrap();
    let r = &all[0];
    assert_eq!(r.record.state, State::Empty, "{:?}", r.record);
    assert_eq!((r.record.attempts, r.writer_calls.len()), (2, 2));
    assert!(r.writer_calls[0].cost_usd > 0.16);
    assert!((r.writer_calls[1].cost_usd - CALL_USD).abs() < 1e-9);
    fs::remove_dir_all(d).unwrap();
}

#[tokio::test]
async fn a_report_with_nothing_before_it_ends_without_a_call() {
    let (d, entries) = world("run-first");
    let at = Endpoint::new(vec![]);
    let t = trial(&at, &d, 1.0);
    let first = "acc-2026-04-26".to_string();
    let (all, _) = t.run(&d, &entries, &[first], |_| Ok(())).await.unwrap();
    assert_eq!(all[0].record.state, State::NoPrevious);
    assert!(t
        .run(&d, &entries, &["other".into()], |_| Ok(()))
        .await
        .is_err());
    fs::remove_dir_all(d).unwrap();
}

/// The writer's reply comes from a file, with a fence as a model may put
/// round it; the checks and the judge are the Worker's.
#[tokio::test]
async fn a_canned_writer_s_reply_reaches_the_checks_and_the_judge() {
    let (d, entries) = world("run-canned");
    let from = d.join("replies");
    fs::create_dir_all(&from).unwrap();
    let mut two = written();
    let mut refused = two["points"][0].clone();
    refused["quote"] = json!("words that stand in no report of this company");
    two["points"].as_array_mut().unwrap().push(refused);
    fs::write(
        from.join(format!("{Q2}.json")),
        format!("```json\n{two}\n```"),
    )
    .unwrap();
    let at = Endpoint::new(vec![Ok(verdict(true))]);
    let t = trial(&at, &d, 1.0).with_writer_from(&from).unwrap();
    let (all, _) = t.run(&d, &entries, &[Q2.into()], |_| Ok(())).await.unwrap();
    let r = &all[0];
    assert_eq!(r.record.state, State::Passed, "{:?}", r.record);
    assert!(r.record.points[0].passed);
    assert!(!r.record.points[1].refusals.is_empty());
    assert_eq!((r.writer_calls.len(), r.judge_calls.len()), (0, 1));
    // The one call is the judge's, in the ledger too.
    let sent = at.sent.borrow();
    assert_eq!(sent.len(), 1);
    let asked = sent[0]["messages"][0]["content"].as_str().unwrap();
    assert!(asked.contains("a strike at the port of Tarrow could delay its shipments"));
    let ledger = fs::read_to_string(d.join("spend.jsonl")).unwrap();
    assert_eq!(ledger.lines().count(), 1);
    let line: Value = serde_json::from_str(ledger.trim()).unwrap();
    assert_eq!(line["role"], "judge");
    assert!((t.budget.spent.get() - CALL_USD).abs() < 1e-9);
    let md = report(&all, &[], t.budget.spent.get(), t.budget.cap);
    let top = format!(
        "**The writer was canned**: its replies were read from `{}`",
        from.display()
    );
    assert!(md.lines().nth(2).unwrap().starts_with(&top), "{md}");
    fs::remove_dir_all(d).unwrap();
}

#[tokio::test]
async fn a_canned_writer_is_never_replaced_by_a_paid_one() {
    let (d, entries) = world("run-canned-bad");
    let at = Endpoint::new(vec![]);
    let t = trial(&at, &d, 1.0).with_writer_from(&d).unwrap();
    // A reply for one of the two: nothing is asked, not even about the key.
    fs::write(d.join(format!("{Q2}.json")), "I have no points.").unwrap();
    let both = [Q2.to_string(), "acc-2026-10-25".to_string()];
    let err = t.run(&d, &entries, &both, |_| Ok(())).await.err().unwrap();
    assert!(err.starts_with("no canned writer reply: "), "{err}");
    assert!(err.contains("acc-2026-10-25.json"), "{err}");
    assert_eq!(at.lists.get(), 0);

    // One that cannot be read: the Worker would ask again.
    let (all, _) = t.run(&d, &entries, &[Q2.into()], |_| Ok(())).await.unwrap();
    let r = &all[0];
    assert_eq!((r.record.state, r.record.attempts), (State::Pending, 1));
    assert!(r.is_asked_again);
    assert_eq!(r.messages.last().unwrap(), ASKED_AGAIN);
    assert_eq!(at.sent.borrow().len(), 0);
    assert!(!d.join("spend.jsonl").exists());
    let md = report(&all, &[], 0.0, 1.0);
    assert!(md.contains(ASKED_AGAIN), "{md}");
    fs::remove_dir_all(d).unwrap();
}

#[tokio::test]
async fn a_key_the_provider_does_not_take_ends_the_run_before_any_call() {
    for (status, says) in [
        (401, "the key was refused: http 401"),
        (403, "the key was refused: http 403"),
        (500, "the key could not be checked: http 500"),
    ] {
        let (d, entries) = world(&format!("run-dead-key-{status}"));
        let at = Endpoint::new(vec![]);
        at.list.set(Some(status));
        let t = trial(&at, &d, 1.0);
        let err = t.run(&d, &entries, &[], |_| panic!("nothing is run")).await;
        assert_eq!(err.err().unwrap(), says);
        assert_eq!((at.lists.get(), at.sent.borrow().len()), (1, 0));
        assert!(!d.join("spend.jsonl").exists());
        fs::remove_dir_all(d).unwrap();
    }
}

/// The writer's call is paid, then the key stops working at the judge's: no
/// second try, no next comparison, and nothing set aside is kept as spent.
#[tokio::test]
async fn a_key_refused_during_a_run_ends_it_at_no_cost() {
    for status in [401, 403] {
        let (d, entries) = world(&format!("run-refused-{status}"));
        let at = Endpoint::new(vec![Ok(written()), Err(status)]);
        let t = trial(&at, &d, 1.0);
        let only = [Q2.to_string(), "acc-2026-04-26".to_string()];
        let (all, not_begun) = t.run(&d, &entries, &only, |_| Ok(())).await.unwrap();
        assert_eq!((at.lists.get(), at.sent.borrow().len()), (1, 2));
        assert_eq!((all.len(), not_begun.len()), (1, 1));
        assert_eq!(all[0].judge_calls.len(), 1);
        assert_eq!(all[0].judge_calls[0].cost_usd, 0.0);
        assert_eq!(t.budget.refused.get(), Some(status));
        assert!(t.budget.is_over() && !t.budget.exceeded.get());
        assert!((t.budget.spent.get() - CALL_USD).abs() < 1e-9);
        assert_eq!(t.budget.reserved.get(), 0.0);

        let ledger = fs::read_to_string(d.join("spend.jsonl")).unwrap();
        let lines: Vec<Value> = ledger
            .lines()
            .map(|l| serde_json::from_str(l).unwrap())
            .collect();
        assert_eq!(lines.len(), 2);
        assert_eq!(lines[0].get("note"), None);
        assert_eq!(lines[1]["usd"], 0.0);
        assert_eq!(
            lines[1]["note"],
            format!("http {status}: the request was refused before any token was read")
        );
        let md = report(&all, &not_begun, t.budget.spent.get(), t.budget.cap);
        let why = format!("Not begun, the key was refused (http {status}):");
        assert!(md.contains(&why), "{md}");
        assert!(!(ledger + &md).contains("test-key"));
        fs::remove_dir_all(d).unwrap();
    }
}

#[test]
fn without_a_key_there_is_no_trial() {
    let d = temp("run-key");
    let budget = Rc::new(Budget::new(1.0, d.join("spend.jsonl")).unwrap());
    let none = Trial::new(Endpoint::new(vec![]), &HashMap::new(), budget);
    assert!(none.err().unwrap().contains("ANTHROPIC_API_KEY is not set"));
    fs::remove_dir_all(d).unwrap();
}
