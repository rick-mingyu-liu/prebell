use super::*;
use crate::providers::ProviderError;
use crate::store::MemStore;
use crate::track::compare::write::tests::{brief as brief_of, facts, unit};
use crate::track::fiscal::Report;
use futures::FutureExt;
use serde_json::json;
use std::collections::VecDeque;

/// Tuesday 2026-11-10, 10:00 ET.
fn now() -> DateTime<Utc> {
    "2026-11-10T15:00:00Z".parse().unwrap()
}
fn cfg() -> Config {
    config(None, None, None).unwrap()
}

const Q3: &str = "tsla-q3";
const Q2: &str = "tsla-q2";
const RISK: &str = "We rely on a single plant for our new battery cells, and a stoppage there could delay deliveries.";
const PLAN: &str =
    "We expect to begin production at our second cell plant in the first half of 2027.";
const PLAN_WAS: &str = "We expect to begin production at our second cell plant in 2026.";
const SUIT: &str = "A former dealer filed a complaint against us seeking $12 million in damages.";

fn candidate(acc: &str, filed: &str) -> CompareCandidate {
    CompareCandidate {
        accession: acc.into(),
        ticker: "TSLA".into(),
        form: "10-Q".into(),
        filing_date: filed.into(),
        accepted_at: format!("{filed}T21:00:00Z"),
        ..Default::default()
    }
}
fn brief() -> Brief {
    let mut b = brief_of(vec![
        unit(1, Kind::New, &[RISK], &[], &[]),
        unit(2, Kind::Changed, &[PLAN], &[PLAN_WAS], &[]),
        unit(3, Kind::Removed, &[], &[], &[SUIT]),
    ]);
    b.previous = facts(Q2, Report::Quarterly, "2026-06-30", "2026-07-23");
    b.chars = 300;
    b.missing = vec![Section::Market];
    b
}
fn now_point() -> Value {
    json!({"unit": 1,
        "quote": "We rely on a single plant for our new battery cells",
        "en": "Tesla says it relies on a single plant for its new battery cells.",
        "zh": "特斯拉称，其新电池单体依赖单一工厂。"})
}
fn reworded_point() -> Value {
    json!({"unit": 2,
        "quote": "We expect to begin production at our second cell plant in the first half of 2027",
        "was": "We expect to begin production at our second cell plant in 2026",
        "en": "Tesla says it expects to begin production at its second cell plant in the first half of 2027.",
        "zh": "特斯拉称，公司预计于2027年上半年在其第二座电池单体工厂投产。"})
}
fn was_point() -> Value {
    json!({"unit": 3,
        "was": "A former dealer filed a complaint against us seeking $12 million in damages",
        "en": "In the previous report, Tesla said a former dealer had filed a complaint against it seeking $12 million in damages.",
        "zh": "特斯拉在上一份报告中称，一家前经销商对其提起诉讼，索赔1200万美元。"})
}

fn file(store: &MemCompareStore, acc: &str, filed: &str) {
    store.filings.borrow_mut().push(FilingRow {
        accession: acc.into(),
        ticker: "TSLA".into(),
        form: "10-Q".into(),
        filing_date: filed.into(),
        accepted_at: format!("{filed}T21:00:00Z"),
        period: Some("2026-09-30".into()),
        ..Default::default()
    });
}
/// Files a report whose brief is stored, as the brief stage leaves it.
async fn with_brief(store: &MemCompareStore, acc: &str, filed: &str) {
    file(store, acc, filed);
    let b = brief();
    let rec = Record {
        brief_tries: 1,
        ..Record::new(&candidate(acc, filed), Some(&b), &cfg())
    };
    let row = CompareRow {
        brief: Some(serde_json::to_string(&b).unwrap()),
        ..rec.row(now()).unwrap()
    };
    store.compare_write(&row).await.unwrap();
    store.calls.set(0);
}
async fn world() -> MemCompareStore {
    let s = MemCompareStore::default();
    with_brief(&s, Q3, "2026-10-22").await;
    s
}

enum Answer {
    Value(Value),
    Fail(ProviderError),
    /// Never answers: the message is killed during the call.
    Hang,
}

/// A model double. `strict` is the method it expects: the judge's.
struct Llm {
    strict: bool,
    answers: RefCell<VecDeque<Answer>>,
    calls: Cell<usize>,
    /// The last user message.
    user: RefCell<String>,
}

impl Llm {
    fn new(strict: bool, answers: Vec<Answer>) -> Llm {
        Llm {
            strict,
            answers: RefCell::new(answers.into()),
            calls: Cell::new(0),
            user: RefCell::default(),
        }
    }
    fn writer(answers: Vec<Answer>) -> Llm {
        Llm::new(false, answers)
    }
    fn judge(answers: Vec<Answer>) -> Llm {
        Llm::new(true, answers)
    }
    async fn answer(&self, strict: bool, user: &str) -> Result<Value, ProviderError> {
        assert_eq!(
            strict, self.strict,
            "the writer is lenient, the judge strict"
        );
        self.calls.set(self.calls.get() + 1);
        *self.user.borrow_mut() = user.to_string();
        let a = self
            .answers
            .borrow_mut()
            .pop_front()
            .expect("no model call expected");
        match a {
            Answer::Value(v) => Ok(v),
            Answer::Fail(e) => Err(e),
            Answer::Hang => std::future::pending().await,
        }
    }
}

#[async_trait(?Send)]
impl LlmProvider for Llm {
    async fn complete_json(&self, _: &str, user: &str) -> Result<Value, ProviderError> {
        self.answer(false, user).await
    }
    async fn complete_json_strict(&self, _: &str, user: &str) -> Result<Value, ProviderError> {
        self.answer(true, user).await
    }
}

fn points(p: &[Value]) -> Answer {
    Answer::Value(json!({ "points": p }))
}
fn ok_verdict(id: u64) -> Value {
    json!({"id": id, "supported": true, "faithful": true, "was_fits": true,
        "no_change_claim": true, "no_advice": true, "no_prediction": true,
        "person_attributed": true, "note": "ok"})
}
fn verdicts(ids: &[u64]) -> Answer {
    Answer::Value(json!({"verdicts": ids.iter().map(|i| ok_verdict(*i)).collect::<Vec<_>>()}))
}
fn text_after_json() -> Answer {
    Answer::Fail(ProviderError::Parse(
        "text after the JSON object: On reflection, point 1 is not supported.".into(),
    ))
}

async fn run_with(
    s: &MemCompareStore,
    alerts: &MemStore,
    w: &Llm,
    j: &Llm,
    cfg: &Config,
    at: DateTime<Utc>,
) -> Tick {
    let models = Models {
        writer: w,
        judge: j,
    };
    compare_tick(at, Mode::Shadow, s, alerts, Ok(models), cfg)
        .await
        .unwrap()
}
async fn run(s: &MemCompareStore, alerts: &MemStore, w: &Llm, j: &Llm) -> Tick {
    run_with(s, alerts, w, j, &cfg(), now()).await
}
/// One message that never returns (killed): true when it was killed.
fn killed(s: &MemCompareStore, alerts: &MemStore, w: &Llm, j: &Llm) -> bool {
    Box::pin(run(s, alerts, w, j)).now_or_never().is_none()
}
fn record(s: &MemCompareStore, acc: &str) -> Record {
    serde_json::from_str(&s.row(acc).unwrap().record).unwrap()
}
fn calls_used(s: &MemCompareStore) -> u32 {
    s.kv.borrow()
        .get("track_compare_calls:2026-11")
        .map_or(0, |v| v.parse().unwrap())
}
/// The row's state, tries and calls.
fn row(s: &MemCompareStore) -> (String, i64, i64) {
    let r = s.row(Q3).unwrap();
    (r.state, r.attempts, r.calls)
}
fn is(state: &str, attempts: i64, calls: i64) -> (String, i64, i64) {
    (state.into(), attempts, calls)
}
const LABEL: &str = "track:compare tsla-q3 (TSLA 10-Q of 2026-10-22)";

#[test]
fn mode_and_config() {
    assert_eq!(mode(None), Ok(Mode::Off));
    assert_eq!(mode(Some("off")), Ok(Mode::Off));
    assert_eq!(mode(Some("shadow")), Ok(Mode::Shadow));
    for bad in ["on", "Shadow", " shadow", ""] {
        assert_eq!(
            mode(Some(bad)).unwrap_err(),
            format!("unknown TRACK_COMPARE_MODE: {bad} (use off or shadow)")
        );
    }
    let c = cfg();
    assert_eq!((c.writer, c.judge, c.cap), ("claude", "claude", 20));
    assert_eq!(c.writer_model, crate::claude::DEFAULT_MODEL);
    let c = config(Some("deepseek"), None, Some(" 12 ")).unwrap();
    assert_eq!((c.writer, c.judge, c.cap), ("deepseek", "claude", 12));
    for (r, var) in [
        (
            config(Some("gpt"), None, None),
            "TRACK_COMPARE_WRITER_PROVIDER",
        ),
        (
            config(None, Some("x"), None),
            "TRACK_COMPARE_JUDGE_PROVIDER",
        ),
        (
            config(None, None, Some("lots")),
            "TRACK_COMPARE_MONTHLY_CALLS",
        ),
    ] {
        assert!(r.unwrap_err().contains(var), "{var}");
    }
}

/// Off, or without its API key, the step reads, calls and alerts nothing.
#[tokio::test]
async fn off_or_without_its_key_nothing_happens() {
    let s = world().await;
    let alerts = MemStore::default();
    let (w, j) = (Llm::writer(vec![]), Llm::judge(vec![]));
    let models = Models {
        writer: &w,
        judge: &j,
    };
    let before = s.row(Q3);
    let t = compare_tick(now(), Mode::Off, &s, &alerts, Ok(models), &cfg())
        .await
        .unwrap();
    assert_eq!(t, tick("track:compare: off; skipped".into()));
    let t = compare_tick(
        now(),
        Mode::Shadow,
        &s,
        &alerts,
        Err("ANTHROPIC_API_KEY"),
        &cfg(),
    )
    .await
    .unwrap();
    assert_eq!(
        t,
        tick("track:compare: secret ANTHROPIC_API_KEY is not set; skipped".into())
    );
    assert_eq!((s.calls.get(), w.calls.get(), j.calls.get()), (0, 0, 0));
    assert_eq!(s.row(Q3), before);
    assert!(alerts.alerts.borrow().is_empty() && s.kv.borrow().is_empty());
}

/// A now-point, a now-point with its earlier wording and a was-point, end
/// to end in two messages.
#[tokio::test]
async fn a_point_of_each_shape_passes() {
    let s = world().await;
    let alerts = MemStore::default();
    let brief_json = s.row(Q3).unwrap().brief;
    let w = Llm::writer(vec![points(&[now_point(), reworded_point(), was_point()])]);
    let j = Llm::judge(vec![verdicts(&[1, 2, 3])]);
    let t = run(&s, &alerts, &w, &j).await;
    assert_eq!(
        t.line,
        format!("{LABEL}: writer replied; checks queued; try 1 of 2")
    );
    assert!(t.follow_up);
    assert_eq!(row(&s), is("pending", 1, 1));
    let rec = record(&s, Q3);
    assert_eq!(rec.stage, Stage::Replied);
    assert!(rec.writer_reply.is_some() && rec.points.is_empty());
    // The candidates, the comparison, the month's count, the claim, the
    // try's write, the reply's write.
    assert_eq!((s.calls.get(), j.calls.get()), (6, 0));
    assert!(w.user.borrow().contains(RISK) && w.user.borrow().contains("\"company\":\"Tesla\""));

    let t = run(&s, &alerts, &w, &j).await;
    assert_eq!(
        t.line,
        format!("{LABEL}: passed, 3 of 3 points passed, 2 model calls; try 1 of 2")
    );
    assert!(!t.follow_up);
    // The candidates, the comparison, the check try's write, the claim, the
    // judge try's write, the reply's write, the final write.
    assert_eq!(s.calls.get(), 13);
    assert_eq!(row(&s), is("passed", 1, 2));
    assert_eq!(calls_used(&s), 2);
    let stored = s.row(Q3).unwrap();
    assert_eq!(stored.brief, brief_json, "the brief is kept");
    assert_eq!(stored.previous.as_deref(), Some(Q2));
    let mut want = vec![now_point(), reworded_point(), was_point()];
    let labels = [("new", "now"), ("changed", "now"), ("removed", "was")];
    for (p, (kind, shape)) in want.iter_mut().zip(labels) {
        p["kind"] = json!(kind);
        p["shape"] = json!(shape);
        p["section"] = json!("risks");
    }
    let got: Value = serde_json::from_str(stored.points.as_deref().unwrap()).unwrap();
    assert_eq!(got, json!(want));
    let rec = record(&s, Q3);
    assert_eq!((rec.state, rec.stage), (State::Passed, Stage::Done));
    assert_eq!((rec.check_tries, rec.judge_tries), (1, 1));
    assert_eq!(
        (rec.writer_version.as_str(), rec.judge_version.as_str()),
        ("compare-writer/v1", "compare-judge/v1")
    );
    assert_eq!(rec.brief.units, 3);
    assert_eq!(rec.brief.baseline, [Q2, "fy"]);
    assert_eq!(rec.brief.missing, [Section::Market]);
    assert!(alerts.alerts.borrow().is_empty());
}

/// The record says why each point was refused, and the judge gets only the
/// points and units code passed.
#[tokio::test]
async fn the_record_says_why_a_point_was_refused() {
    let s = world().await;
    let mut wrong_unit = reworded_point();
    wrong_unit["unit"] = json!(1);
    wrong_unit.as_object_mut().unwrap().remove("was");
    let unusable = json!({"unit": 2, "quote": "x"});
    let w = Llm::writer(vec![points(&[wrong_unit, unusable, was_point()])]);
    let mut no = ok_verdict(1);
    no["supported"] = json!(false);
    no["note"] = json!("The amount is not the company's.");
    let j = Llm::judge(vec![Answer::Value(json!({ "verdicts": [no] }))]);
    let alerts = MemStore::default();
    run(&s, &alerts, &w, &j).await;
    let t = run(&s, &alerts, &w, &j).await;
    assert!(
        t.line
            .contains(": refused, 0 of 2 points passed, 2 model calls"),
        "{}",
        t.line
    );
    let rec = record(&s, Q3);
    assert_eq!(
        rec.points[0].refusals,
        ["quote: not in one \"now\" passage of unit 1 word for word"]
    );
    assert_eq!(
        (rec.points[0].kind, rec.points[0].section),
        (Some(Kind::New), Some(Section::Risks))
    );
    assert_eq!(
        rec.points[1].error.as_deref(),
        Some("an item without \"en\"")
    );
    assert!(rec.points[2].refusals.is_empty() && !rec.points[2].passed);
    assert_eq!(
        rec.points[2].verdict.as_ref().unwrap().note,
        "The amount is not the company's."
    );
    let seen = j.user.borrow();
    assert!(seen.contains(SUIT) && !seen.contains(RISK) && !seen.contains(PLAN));
    assert_eq!(s.row(Q3).unwrap().points, None);
}

#[tokio::test]
async fn the_judge_removes_one_point_and_a_point_without_a_verdict() {
    let s = world().await;
    let w = Llm::writer(vec![points(&[now_point(), reworded_point(), was_point()])]);
    let mut no = ok_verdict(2);
    no["was_fits"] = json!(false);
    let j = Llm::judge(vec![Answer::Value(
        json!({ "verdicts": [ok_verdict(1), no] }),
    )]);
    let alerts = MemStore::default();
    run(&s, &alerts, &w, &j).await;
    let t = run(&s, &alerts, &w, &j).await;
    assert!(
        t.line
            .contains(": passed, 1 of 3 points passed, 2 model calls"),
        "{}",
        t.line
    );
    let rec = record(&s, Q3);
    let passed: Vec<bool> = rec.points.iter().map(|p| p.passed).collect();
    assert_eq!(passed, [true, false, false]);
    assert_eq!(
        rec.points[1].verdict.as_ref().unwrap().was_fits,
        Some(false)
    );
    assert_eq!(
        rec.points[2].refusals,
        ["judge: the reply has no verdict for this point"]
    );
    let stored: Vec<StoredPoint> =
        serde_json::from_str(s.row(Q3).unwrap().points.as_deref().unwrap()).unwrap();
    assert_eq!(stored.len(), 1);
    assert_eq!((stored[0].point.unit, stored[0].kind), (1, Kind::New));
}

#[tokio::test]
async fn nothing_worth_a_point_costs_one_call_and_no_judge() {
    let s = world().await;
    let w = Llm::writer(vec![Answer::Value(json!({"nothing": "only routine text"}))]);
    let j = Llm::judge(vec![]);
    let alerts = MemStore::default();
    run(&s, &alerts, &w, &j).await;
    let t = run(&s, &alerts, &w, &j).await;
    assert!(
        t.line
            .contains(": empty, 0 of 0 points passed, 1 model calls"),
        "{}",
        t.line
    );
    assert_eq!(row(&s), is("empty", 1, 1));
    assert_eq!(record(&s, Q3).nothing.as_deref(), Some("only routine text"));
    assert_eq!((calls_used(&s), j.calls.get()), (1, 0));
    let t = run(&s, &alerts, &w, &j).await;
    assert_eq!(t, tick("track:compare: nothing to compare".into()));
}

#[tokio::test]
async fn points_all_refused_by_code_cost_one_call() {
    let s = world().await;
    let mut bad = now_point();
    bad["quote"] = json!("We rely on two plants for our new battery cells");
    let w = Llm::writer(vec![points(&[bad])]);
    let j = Llm::judge(vec![]);
    let alerts = MemStore::default();
    run(&s, &alerts, &w, &j).await;
    run(&s, &alerts, &w, &j).await;
    assert_eq!(row(&s), is("refused", 1, 1));
    assert_eq!(
        record(&s, Q3).note.as_deref(),
        Some("no point passed the code checks; the judge was not called")
    );
    assert_eq!(calls_used(&s), 1);
}

#[tokio::test]
async fn more_than_eight_points_have_their_extras_refused() {
    let s = world().await;
    let mut items: Vec<Value> = (0..8)
        .map(|k| {
            let mut p = now_point();
            p["quote"] = json!(format!("unused quote number {k} that is long enough"));
            p
        })
        .collect();
    items.push(now_point());
    let w = Llm::writer(vec![points(&items)]);
    let alerts = MemStore::default();
    let j = Llm::judge(vec![]);
    run(&s, &alerts, &w, &j).await;
    run(&s, &alerts, &w, &j).await;
    let rec = record(&s, Q3);
    assert_eq!(
        rec.points[8].refusals,
        ["point 9: more than 8 points; the extras are refused"]
    );
    assert_eq!(rec.state, State::Refused);
}

/// A reply in neither shape ends its try; the new try is made by a later
/// message, and after the second the comparison is `failed` with one alert.
#[tokio::test]
async fn two_unreadable_writer_replies_fail_the_comparison() {
    let s = world().await;
    let alerts = MemStore::default();
    let w = Llm::writer(vec![
        Answer::Value(json!({"summary": "x"})),
        Answer::Value(json!({"points": []})),
    ]);
    let j = Llm::judge(vec![]);
    let why = "the reply has neither a \"points\" list nor \"nothing\"";
    run(&s, &alerts, &w, &j).await;
    let t = run(&s, &alerts, &w, &j).await;
    assert_eq!(
        t.line,
        format!("{LABEL}: try 1 of 2 did not finish: {why}; a new try waits for a later message")
    );
    assert!(!t.follow_up);
    let rec = record(&s, Q3);
    assert_eq!(
        (rec.stage, rec.writer_reply.is_some()),
        (Stage::Write, true)
    );
    run(&s, &alerts, &w, &j).await;
    let rec = record(&s, Q3);
    assert_eq!(rec.earlier, [format!("try 1: {why}")]);
    assert_eq!((rec.check_tries, &rec.writer_error), (0, &None));
    assert_eq!(
        (rec.brief.units, rec.brief_tries),
        (3, 1),
        "what the brief stage stored is carried over"
    );
    let t = run(&s, &alerts, &w, &j).await;
    assert_eq!(
        t.line,
        format!("{LABEL}: failed, 0 of 0 points passed, 2 model calls; try 2 of 2; alerted track-compare-failed:tsla-q3")
    );
    assert_eq!(row(&s), is("failed", 2, 2));
    let a = alerts.alerts.borrow();
    assert_eq!(a.len(), 1);
}

#[tokio::test]
async fn a_failed_writer_call_waits_for_a_later_message() {
    let s = world().await;
    let alerts = MemStore::default();
    let w = Llm::writer(vec![
        Answer::Fail(ProviderError::Parse("bad gateway".into())),
        points(&[now_point()]),
    ]);
    let j = Llm::judge(vec![verdicts(&[1])]);
    let t = run(&s, &alerts, &w, &j).await;
    assert!(
        t.line
            .contains("try 1 of 2 did not finish: writer call failed: "),
        "{}",
        t.line
    );
    assert!(!t.follow_up);
    assert_eq!(row(&s), is("pending", 1, 1));
    run(&s, &alerts, &w, &j).await;
    run(&s, &alerts, &w, &j).await;
    assert_eq!(row(&s), is("passed", 2, 3));
    assert_eq!(calls_used(&s), 3);
}

/// The judge gets one retry, made by a later message without running the
/// checks again.
#[tokio::test]
async fn an_unreadable_judge_reply_is_retried_once() {
    for first in [text_after_json(), Answer::Value(json!({"ok": true}))] {
        let s = world().await;
        let alerts = MemStore::default();
        let w = Llm::writer(vec![points(&[now_point()])]);
        let j = Llm::judge(vec![first, verdicts(&[1])]);
        run(&s, &alerts, &w, &j).await;
        let t = run(&s, &alerts, &w, &j).await;
        assert!(
            t.line
                .ends_with("; the judge's retry waits for a later message"),
            "{}",
            t.line
        );
        assert!(!t.follow_up);
        let rec = record(&s, Q3);
        assert_eq!((rec.stage, rec.judge_tries), (Stage::Checked, 1));
        run(&s, &alerts, &w, &j).await;
        let rec = record(&s, Q3);
        assert_eq!((rec.check_tries, rec.judge_tries), (1, 2));
        assert_eq!(rec.judge_errors.len(), 1);
        assert_eq!(row(&s), is("passed", 1, 3));
    }
    // Twice: the writer try is over.
    let s = world().await;
    let alerts = MemStore::default();
    let w = Llm::writer(vec![points(&[now_point()])]);
    let j = Llm::judge(vec![text_after_json(), Answer::Value(json!({"ok": true}))]);
    for _ in 0..2 {
        run(&s, &alerts, &w, &j).await;
    }
    let t = run(&s, &alerts, &w, &j).await;
    assert_eq!(
        t.line,
        format!("{LABEL}: try 1 of 2 did not finish: the reply has no \"verdicts\" list; a new try waits for a later message")
    );
    let rec = record(&s, Q3);
    assert_eq!((rec.judge_errors.len(), rec.judge_replies.len()), (2, 1));
    assert_eq!(row(&s), is("pending", 1, 3));
}

/// The worst case, every judge call killed: 2 writer tries of 1 writer and
/// 2 judge calls each, then `failed`. Six calls, never a seventh, one a
/// message at most, and the counts never below the calls made.
#[tokio::test]
async fn a_comparison_spends_at_most_six_calls() {
    let s = world().await;
    let alerts = MemStore::default();
    let w = Llm::writer((0..2).map(|_| points(&[now_point()])).collect());
    let j = Llm::judge((0..4).map(|_| Answer::Hang).collect());
    let made = || w.calls.get() + j.calls.get();
    let mut messages = 0;
    while s.row(Q3).unwrap().state == "pending" {
        messages += 1;
        assert!(messages < 20, "the comparison never ended");
        let before = made();
        let _ = killed(&s, &alerts, &w, &j);
        assert!(made() - before <= 1, "one call a message at most");
        assert_eq!(calls_used(&s) as usize, made());
        assert_eq!(s.row(Q3).unwrap().calls as usize, made());
    }
    assert_eq!(row(&s), is("failed", 2, 6));
    assert_eq!((w.calls.get(), j.calls.get()), (2, 4));
    let rec = record(&s, Q3);
    assert_eq!(rec.earlier, ["try 1: the judge call never returned"]);
    assert_eq!(rec.note.as_deref(), Some("the judge call never returned"));
    assert_eq!(alerts.alerts.borrow().len(), 1);
    // Final: another message does nothing.
    let t = run(&s, &alerts, &w, &j).await;
    assert_eq!(t, tick("track:compare: nothing to compare".into()));
}

/// Killed anywhere between a claim and the reply's write, the count is
/// never lower than the calls made, and the try counts once its call may
/// have been made.
#[tokio::test]
async fn a_message_killed_around_a_call_still_counts_it() {
    // Right after the claim: no call was made, so no try is counted.
    let s = world().await;
    let alerts = MemStore::default();
    let w = Llm::writer(vec![points(&[now_point()])]);
    let j = Llm::judge(vec![verdicts(&[1])]);
    *s.kill_after.borrow_mut() = Some("track_compare_calls".into());
    assert!(killed(&s, &alerts, &w, &j));
    assert_eq!((calls_used(&s), w.calls.get()), (1, 0));
    assert_eq!(row(&s), is("pending", 0, 0));
    // The same before the judge.
    run(&s, &alerts, &w, &j).await;
    *s.kill_after.borrow_mut() = Some("track_compare_calls".into());
    assert!(killed(&s, &alerts, &w, &j));
    assert_eq!((calls_used(&s), j.calls.get()), (3, 0));
    assert_eq!(record(&s, Q3).judge_tries, 0);
    run(&s, &alerts, &w, &j).await;
    assert_eq!(row(&s), is("passed", 1, 2));

    // During the writer's call, twice: given up with no third call.
    let s = world().await;
    let w = Llm::writer(vec![Answer::Hang, Answer::Hang]);
    for n in 1..=2 {
        assert!(killed(&s, &alerts, &w, &j));
        assert_eq!(row(&s), is("pending", n, n));
        assert_eq!(i64::from(calls_used(&s)), n);
    }
    let t = run(&s, &alerts, &w, &j).await;
    assert!(t.line.contains(": failed, "), "{}", t.line);
    let rec = record(&s, Q3);
    assert_eq!(rec.earlier, ["try 1: the writer call never returned"]);
    assert_eq!(rec.note.as_deref(), Some("the writer call never returned"));
    assert_eq!((rec.state, w.calls.get()), (State::Failed, 2));
}

/// A reply once stored is never paid for again.
#[tokio::test]
async fn a_kill_after_a_reply_is_stored_never_repays_it() {
    let s = world().await;
    let alerts = MemStore::default();
    let w = Llm::writer(vec![points(&[now_point()])]);
    let j = Llm::judge(vec![verdicts(&[1])]);
    *s.kill_after.borrow_mut() = Some(r#""stage":"replied""#.into());
    assert!(killed(&s, &alerts, &w, &j));
    *s.kill_after.borrow_mut() = Some(r#""stage":"judged""#.into());
    assert!(killed(&s, &alerts, &w, &j));
    let before = s.calls.get();
    let t = run(&s, &alerts, &w, &j).await;
    assert!(
        t.line
            .contains(": passed, 1 of 1 points passed, 2 model calls"),
        "{}",
        t.line
    );
    // The verdicts alone: the candidates, the comparison, the final write.
    assert_eq!(s.calls.get() - before, 3);
    assert_eq!((w.calls.get(), j.calls.get(), calls_used(&s)), (1, 1, 2));
}

#[tokio::test]
async fn checks_killed_three_times_fail_the_comparison_with_no_call() {
    let s = world().await;
    let alerts = MemStore::default();
    let w = Llm::writer(vec![points(&[now_point()])]);
    let j = Llm::judge(vec![]);
    run(&s, &alerts, &w, &j).await;
    for k in 1..=3 {
        *s.kill_after.borrow_mut() = Some(format!("\"check_tries\":{k}"));
        assert!(killed(&s, &alerts, &w, &j), "{k}");
    }
    run(&s, &alerts, &w, &j).await;
    assert_eq!(row(&s), is("failed", 1, 1));
    assert_eq!(
        record(&s, Q3).note.as_deref(),
        Some("the code checks never finished on the stored reply")
    );
    assert_eq!(calls_used(&s), 1);
}

/// With one call left no writer try starts: no claim, no try, one alert a
/// month; the next month it starts.
#[tokio::test]
async fn a_writer_try_needs_two_calls_left() {
    let s = world().await;
    let alerts = MemStore::default();
    s.kv.borrow_mut()
        .insert("track_compare_calls:2026-11".into(), "19".into());
    let w = Llm::writer(vec![points(&[now_point()])]);
    let j = Llm::judge(vec![]);
    let t = run(&s, &alerts, &w, &j).await;
    assert_eq!(
        t.line,
        format!("{LABEL}: fewer than 2 calls left (monthly cap of 20 calls); skipped; alerted track-compare-cap:2026-11")
    );
    let t = run(&s, &alerts, &w, &j).await;
    assert!(t.line.ends_with("; skipped") && !t.follow_up, "{}", t.line);
    assert_eq!(alerts.alerts.borrow().len(), 1);
    assert_eq!((row(&s), calls_used(&s)), (is("pending", 0, 0), 19));
    let december = "2026-12-01T15:00:00Z".parse().unwrap();
    run_with(&s, &alerts, &w, &j, &cfg(), december).await;
    assert_eq!(row(&s), is("pending", 1, 1));
}

/// The cap reached between the writer and the judge: the checked points
/// wait with no try counted, and are judged next month without new checks.
#[tokio::test]
async fn the_cap_reached_mid_comparison_leaves_the_checked_points_waiting() {
    let s = world().await;
    let alerts = MemStore::default();
    let w = Llm::writer(vec![points(&[now_point()])]);
    let j = Llm::judge(vec![verdicts(&[1])]);
    run(&s, &alerts, &w, &j).await;
    s.kv.borrow_mut()
        .insert("track_compare_calls:2026-11".into(), "20".into());
    for _ in 0..2 {
        let t = run(&s, &alerts, &w, &j).await;
        assert!(
            t.line
                .contains(": the judge waits (monthly cap of 20 calls); skipped"),
            "{}",
            t.line
        );
        assert!(!t.follow_up);
    }
    let rec = record(&s, Q3);
    assert_eq!((rec.stage, rec.judge_tries), (Stage::Checked, 0));
    assert!(rec.points[0].refusals.is_empty());
    assert_eq!((row(&s), calls_used(&s)), (is("pending", 1, 1), 20));
    assert_eq!(alerts.alerts.borrow().len(), 1);
    let december = "2026-12-01T15:00:00Z".parse().unwrap();
    run_with(&s, &alerts, &w, &j, &cfg(), december).await;
    assert_eq!(row(&s), is("passed", 1, 2));
    assert_eq!(record(&s, Q3).check_tries, 1);
}

/// A cap of 0 makes no call and claims nothing.
#[tokio::test]
async fn a_cap_of_zero_starts_nothing() {
    let s = world().await;
    let none = config(None, None, Some("0")).unwrap();
    let (w, j) = (Llm::writer(vec![]), Llm::judge(vec![]));
    let t = run_with(&s, &MemStore::default(), &w, &j, &none, now()).await;
    assert!(t.line.contains("fewer than 2 calls left"), "{}", t.line);
    assert!(s.kv.borrow().is_empty());
}

/// Only a comparison whose brief is stored is taken up, the one under way
/// first, then the newest; one with no row, at the brief stage, final, or
/// too old with no row is not.
#[tokio::test]
async fn the_comparison_under_way_first_then_the_newest() {
    let s = world().await;
    with_brief(&s, "newer", "2026-11-05").await;
    file(&s, "old", "2026-09-25");
    file(&s, "no-row", "2026-11-09");
    file(&s, "no-brief", "2026-11-08");
    let rec = Record::new(&candidate("no-brief", "2026-11-08"), None, &cfg());
    assert_eq!((rec.state, rec.stage), (State::Pending, Stage::Brief));
    s.compare_write(&rec.row(now()).unwrap()).await.unwrap();
    let alerts = MemStore::default();
    let j = Llm::judge(vec![]);
    let nothing = || Answer::Value(json!({"nothing": "x"}));
    let w = Llm::writer(vec![nothing(), nothing()]);
    let mut order = vec![];
    for _ in 0..4 {
        let t = run(&s, &alerts, &w, &j).await;
        order.push((
            t.line.split_whitespace().nth(1).unwrap().to_string(),
            t.follow_up,
        ));
    }
    let want = [("newer", true), ("newer", true), (Q3, true), (Q3, false)];
    assert_eq!(order, want.map(|(a, f)| (a.to_string(), f)));
    let t = run(&s, &alerts, &w, &j).await;
    assert_eq!(t, tick("track:compare: nothing to compare".into()));
    assert!(s.row("old").is_none() && s.row("no-row").is_none());
    assert_eq!(s.row("no-brief").unwrap().state, "pending");
}

/// 45 days after filing a comparison may still move; a day later it is
/// `failed` with its alert and no call, whatever its stage.
#[tokio::test]
async fn a_comparison_not_final_after_45_days_is_failed() {
    let s = MemCompareStore::default();
    with_brief(&s, "day-45", "2026-09-26").await;
    with_brief(&s, "day-46", "2026-09-25").await;
    file(&s, "no-brief", "2026-09-24");
    let rec = Record::new(&candidate("no-brief", "2026-09-24"), None, &cfg());
    s.compare_write(&rec.row(now()).unwrap()).await.unwrap();
    let alerts = MemStore::default();
    let (w, j) = (Llm::writer(vec![]), Llm::judge(vec![]));
    for (acc, stage) in [("no-brief", "brief"), ("day-46", "write")] {
        s.calls.set(0);
        let t = run(&s, &alerts, &w, &j).await;
        assert!(
            t.line.starts_with(&format!("track:compare {acc} "))
                && t.line
                    .ends_with(&format!("; alerted track-compare-failed:{acc}")),
            "{}",
            t.line
        );
        assert!(t.follow_up);
        assert_eq!(s.calls.get(), 3);
        assert_eq!(s.row(acc).unwrap().state, "failed");
        assert_eq!(
            record(&s, acc).note.unwrap(),
            format!("it was not finished 45 days after the report was filed (it stood at the stage \"{stage}\")")
        );
    }
    let w = Llm::writer(vec![Answer::Value(json!({"nothing": "x"}))]);
    run(&s, &alerts, &w, &j).await;
    assert_eq!(record(&s, "day-45").stage, Stage::Replied);
    assert_eq!(alerts.alerts.borrow().len(), 2);
}

#[tokio::test]
async fn a_brief_with_no_unit_is_empty_with_no_call() {
    let rec = Record::new(
        &candidate(Q3, "2026-10-22"),
        Some(&brief_of(vec![])),
        &cfg(),
    );
    assert_eq!((rec.state, rec.stage), (State::Empty, Stage::Done));
    let r = rec.row(now()).unwrap();
    assert_eq!((r.state.as_str(), r.calls, r.points), ("empty", 0, None));
}

/// A stored comparison that cannot be read ends as `failed` with its alert
/// and its counts, and does not hold up the next one.
#[tokio::test]
async fn a_comparison_that_cannot_be_read_is_failed() {
    let s = world().await;
    with_brief(&s, "newer", "2026-11-05").await;
    {
        let mut rows = s.comparisons.borrow_mut();
        let r = rows.iter_mut().find(|r| r.accession == "newer").unwrap();
        r.brief = Some("{}".into());
        (r.attempts, r.calls) = (1, 2);
    }
    let alerts = MemStore::default();
    let (w, j) = (Llm::writer(vec![]), Llm::judge(vec![]));
    let t = run(&s, &alerts, &w, &j).await;
    assert!(
        t.line.contains(": failed, ") && t.line.ends_with("track-compare-failed:newer"),
        "{}",
        t.line
    );
    assert!(t.follow_up);
    let r = s.row("newer").unwrap();
    assert_eq!((r.state.as_str(), r.attempts, r.calls), ("failed", 1, 2));
    assert_eq!(r.previous.as_deref(), Some(Q2));
    let note = record(&s, "newer").note.unwrap();
    assert!(
        note.starts_with("the stored comparison cannot be read: its brief: "),
        "{note}"
    );
}

#[tokio::test]
async fn before_migration_0013_nothing_runs() {
    let go = |fail: &str| {
        let s = MemCompareStore {
            fail: Some(fail.into()),
            ..Default::default()
        };
        async move {
            let (w, j) = (Llm::writer(vec![]), Llm::judge(vec![]));
            let models = Models {
                writer: &w,
                judge: &j,
            };
            let alerts = MemStore::default();
            let t = compare_tick(now(), Mode::Shadow, &s, &alerts, Ok(models), &cfg()).await;
            assert_eq!(s.calls.get(), 1);
            assert!(alerts.alerts.borrow().is_empty());
            t
        }
    };
    assert_eq!(
        go("D1_ERROR: no such table: tracked_comparisons: SQLITE_ERROR").await,
        Ok(tick(
            "track:compare: tables missing (apply migration 0013); skipped".into()
        ))
    );
    assert_eq!(
        go("D1_ERROR: network").await,
        Err("D1_ERROR: network".into())
    );
}

/// Runs in a child process (`each_stage_compiles_only_what_it_warmed`),
/// where no other test has compiled anything yet.
#[test]
fn warm_probe() {
    let Ok(stage) = std::env::var("COMPARE_WARM_PROBE") else {
        return;
    };
    let compiled = crate::insight::compiled;
    let items =
        || match write::parse(&json!({"points": [now_point(), reworded_point(), was_point()]})) {
            Ok(Written::Points(p)) => p,
            other => panic!("{other:?}"),
        };
    if stage == "check" {
        warm_check();
        let c0 = compiled();
        assert!(c0 > 0);
        let mut rec = Record::new(&candidate(Q3, "2026-10-22"), Some(&brief()), &cfg());
        assert!(check_points(&mut rec, items(), &brief()));
        let mut bad = items();
        for p in bad.iter_mut().flatten() {
            p.en = "In the previous report, investors should buy by December 9, 2026, for fiscal 2027 Q3, up $5.0 million.".into();
            p.zh =
                "英伟达在上一份报告中称，2027财年第三季度三名董事离职，金额为5百万美元，建议买入。"
                    .into();
        }
        assert!(!check_points(&mut rec, bad, &brief()));
        assert_eq!(
            compiled(),
            c0,
            "the check stage compiled a pattern its warm missed"
        );
        return;
    }
    // The prompts, the replies' reads and the verdicts: no pattern at all.
    write::prompt("TSLA", "Tesla", &brief());
    let sent: Vec<Point> = items().into_iter().flatten().collect();
    judge::prompt("TSLA", "Tesla", &brief(), &sent);
    let v = judge::parse(&json!({"verdicts": [ok_verdict(1)]}), 1).unwrap();
    assert!(v[0].as_ref().unwrap().passed(&sent[0]));
    assert_eq!(compiled(), 0, "the models' stages compiled a pattern");
}

#[test]
fn each_stage_compiles_only_what_it_warmed() {
    let exe = std::env::current_exe().unwrap();
    for s in ["models", "check"] {
        let out = std::process::Command::new(&exe)
            .args([
                "--exact",
                "track::compare::step::tests::warm_probe",
                "--test-threads=1",
            ])
            .env("COMPARE_WARM_PROBE", s)
            .output()
            .unwrap();
        assert!(
            out.status.success() && String::from_utf8_lossy(&out.stdout).contains("1 passed"),
            "{s}: {}{}",
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr)
        );
    }
}
