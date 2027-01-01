use super::*;
use crate::providers::ProviderError;
use crate::store::MemStore;
use crate::track::compare::brief::{Run, Unit};
use crate::track::compare::read::{
    text_tick, MemTextStore, Next, ReadRow, ReportDocs, SectionText,
};
use crate::track::compare::text::TEXT_VERSION;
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
    json!({"id": id, "reason": "ok", "faults": [], "supported": true, "faithful": true,
        "was_fits": true, "no_change_claim": true, "no_advice": true, "no_prediction": true,
        "person_attributed": true})
}
fn verdicts(ids: &[u64]) -> Answer {
    Answer::Value(json!({"verdicts": ids.iter().map(|i| ok_verdict(*i)).collect::<Vec<_>>()}))
}
fn text_after_json() -> Answer {
    Answer::Fail(ProviderError::Parse(
        "text after the JSON object: On reflection, point 1 is not supported.".into(),
    ))
}

/// A stored section of the report `Q3`.
fn new_text(section: Section, body: &str) -> SectionText {
    SectionText {
        accession: Q3.into(),
        section,
        ticker: "TSLA".into(),
        body: body.into(),
    }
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
    let texts = MemTextStore::default();
    *texts.texts.borrow_mut() = vec![new_text(Section::Risks, RISK)];
    compare_tick(at, Mode::Shadow, s, &texts, alerts, Ok(models), cfg)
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
    let texts = MemTextStore::default();
    let before = s.row(Q3);
    let t = compare_tick(now(), Mode::Off, &s, &texts, &alerts, Ok(models), &cfg())
        .await
        .unwrap();
    assert_eq!(t, tick("track:compare: off; skipped".into()));
    let t = compare_tick(
        now(),
        Mode::Shadow,
        &s,
        &texts,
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
    assert_eq!((s.calls.get(), texts.calls.get()), (0, 0));
    assert_eq!((w.calls.get(), j.calls.get()), (0, 0));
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
        ("compare-writer/v3", "compare-judge/v3")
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
    no["faults"] = json!([{"flag": "supported", "words": "$12 million"}]);
    no["reason"] = json!("The amount is not the company's.");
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
    no["faults"] = json!([{"flag": "was_fits", "words": "in 2026"}]);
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

/// A stored reply comes before a first writer call, then the newest report.
/// One at the brief stage that the report rows do not list, one that is
/// final and one too old with no row are not taken up.
#[tokio::test]
async fn a_stored_reply_first_then_the_newest() {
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
    for (acc, stage) in [("day-46", "write"), ("no-brief", "brief")] {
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
        r.record = r
            .record
            .replace(r#""stage":"write""#, r#""stage":"replied""#);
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
            let texts = MemTextStore::default();
            let t =
                compare_tick(now(), Mode::Shadow, &s, &texts, &alerts, Ok(models), &cfg()).await;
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

/// One filing's row in `texts`, as `tracked_filings` and the reads have it.
fn tracked(form: &str, period: &str, filed: &str) -> ReportRow {
    ReportRow {
        accession: format!("NVDA {form} {period}"),
        ticker: "NVDA".into(),
        form: form.into(),
        filing_date: filed.into(),
        accepted_at: format!("{filed}T21:00:00Z"),
        period: Some(period.into()),
        doc_url: Some("https://sec.test/x.htm".into()),
        ..Default::default()
    }
}
const NEW: &str = "NVDA 10-Q 2026-10-25";
const PREVIOUS: &str = "NVDA 10-Q 2026-07-26";
const FIRST: &str = "NVDA 10-Q 2026-04-26";
const ANNUAL: &str = "NVDA 10-K 2026-01-25";
/// 2026-12-29, 10:00 ET: 20 days after Nvidia's third quarter was filed.
fn later() -> DateTime<Utc> {
    "2026-12-29T15:00:00Z".parse().unwrap()
}

/// The two stores as the text step leaves them, over the same filings.
struct Desk {
    s: MemCompareStore,
    texts: MemTextStore,
    alerts: MemStore,
}

impl Desk {
    fn new(reports: Vec<ReportRow>) -> Desk {
        let s = MemCompareStore::default();
        for r in &reports {
            s.filings.borrow_mut().push(FilingRow {
                accession: r.accession.clone(),
                ticker: r.ticker.clone(),
                form: r.form.clone(),
                filing_date: r.filing_date.clone(),
                accepted_at: r.accepted_at.clone(),
                period: r.period.clone(),
                ..Default::default()
            });
        }
        let texts = MemTextStore::default();
        *texts.reports.borrow_mut() = reports;
        Desk {
            s,
            texts,
            alerts: MemStore::default(),
        }
    }
    fn state(&self, accession: &str, state: &str) {
        let mut reads = self.texts.reads.borrow_mut();
        reads.retain(|r| r.accession != accession);
        reads.push(ReadRow {
            accession: accession.into(),
            ticker: "NVDA".into(),
            state: state.into(),
            attempts: 1,
            rule_version: TEXT_VERSION.into(),
            ..Default::default()
        });
    }
    /// Stores `body` as the read text of `accession`: sections under
    /// `## key` lines, a paragraph a line.
    fn read(&self, accession: &str, body: &str) {
        self.state(accession, "read");
        let mut texts = self.texts.texts.borrow_mut();
        for l in body.lines() {
            if let Some(key) = l.strip_prefix("## ") {
                texts.push(SectionText {
                    accession: accession.into(),
                    section: Section::of_key(key).unwrap(),
                    ticker: "NVDA".into(),
                    body: String::new(),
                });
            } else {
                let body = &mut texts.last_mut().unwrap().body;
                if !body.is_empty() {
                    body.push('\n');
                }
                body.push_str(l);
            }
        }
    }
    async fn run_at(&self, w: &Llm, j: &Llm, at: DateTime<Utc>) -> Tick {
        let models = Models {
            writer: w,
            judge: j,
        };
        compare_tick(
            at,
            Mode::Shadow,
            &self.s,
            &self.texts,
            &self.alerts,
            Ok(models),
            &cfg(),
        )
        .await
        .unwrap()
    }
    /// One message that makes no model call.
    async fn run(&self) -> Tick {
        let (w, j) = (Llm::writer(vec![]), Llm::judge(vec![]));
        self.run_at(&w, &j, later()).await
    }
    fn killed(&self) -> bool {
        Box::pin(self.run()).now_or_never().is_none()
    }
    fn calls(&self) -> usize {
        self.s.calls.take() + self.texts.calls.take()
    }
}

/// Nvidia's reports, the newest filed on 2026-12-09.
fn nvidia() -> Vec<ReportRow> {
    vec![
        tracked("10-Q", "2026-10-25", "2026-12-09"),
        tracked("10-Q", "2026-07-26", "2026-08-27"),
        tracked("10-Q", "2026-04-26", "2026-05-28"),
        tracked("10-K", "2026-01-25", "2026-02-26"),
    ]
}
const OLD_TEXT: &str =
    "## legal\nWe are party to no material lawsuit at this time.\n## risks\nOur supply is limited.";
const NEW_TEXT: &str = "## legal\nWe are party to no material lawsuit at this time.\nOn December 4, 2026, a shareholder filed a complaint against us in Delaware seeking damages.\n## risks\nOur supply is limited.";

/// Every text read: the brief is stored with its try, and the writer's
/// message follows.
#[tokio::test]
async fn the_brief_stage_builds_and_stores_the_brief() {
    let d = Desk::new(nvidia());
    d.read(NEW, NEW_TEXT);
    for a in [PREVIOUS, FIRST] {
        d.read(a, OLD_TEXT);
    }
    // A baseline report that was given up is left out and named.
    d.state(ANNUAL, "failed");
    let t = d.run().await;
    assert!(
        t.line.starts_with(&format!(
            "track:compare {NEW} (NVDA 10-Q of 2026-12-09): brief stored against {PREVIOUS}, "
        )),
        "{}",
        t.line
    );
    assert!(t.follow_up);
    // The candidates, the report rows, the try's write, the texts, the
    // brief's write.
    assert_eq!(d.calls(), 5);
    let row = d.s.row(NEW).unwrap();
    assert_eq!((row.state.as_str(), row.calls), ("pending", 0));
    assert_eq!(row.previous.as_deref(), Some(PREVIOUS));
    let b: Brief = serde_json::from_str(row.brief.as_deref().unwrap()).unwrap();
    assert!(b.units[0].now[0].text.contains("filed a complaint"));
    let rec = record(&d.s, NEW);
    assert_eq!((rec.stage, rec.brief_tries), (Stage::Write, 1));
    assert_eq!(rec.brief.baseline, [PREVIOUS, FIRST]);
    assert_eq!(rec.brief.baseline_missing, [ANNUAL]);
    assert!(rec.brief.like_for_like);
    assert!(d.alerts.alerts.borrow().is_empty());
}

/// Nothing changed: `empty` with no call. A baseline report the table never
/// held is named in words.
#[tokio::test]
async fn a_report_that_changed_nothing_is_empty() {
    let mut reports = nvidia();
    reports.truncate(3);
    let d = Desk::new(reports);
    for a in [NEW, PREVIOUS, FIRST] {
        d.read(a, OLD_TEXT);
    }
    let t = d.run().await;
    assert!(
        t.line.contains(": empty: nothing changed against "),
        "{}",
        t.line
    );
    assert!(!t.follow_up);
    assert_eq!(d.s.row(NEW).unwrap().state, "empty");
    assert_eq!(
        record(&d.s, NEW).brief.baseline_missing,
        ["10-K for the fiscal year before 2026-04-26"]
    );
    assert_eq!(
        d.run().await,
        tick("track:compare: nothing to compare".into())
    );
}

#[tokio::test]
async fn a_report_with_none_before_it_is_no_previous() {
    let d = Desk::new(vec![tracked("10-Q", "2026-10-25", "2026-12-09")]);
    let t = d.run().await;
    let note = "no report to compare it with; looked for: 10-Q or 10-K for a period ended 80 to 100 days before 2026-10-25";
    assert!(
        t.line.ends_with(&format!(": no_previous: {note}")),
        "{}",
        t.line
    );
    assert!(!t.follow_up);
    let rec = record(&d.s, NEW);
    assert_eq!((rec.state, rec.stage), (State::NoPrevious, Stage::Done));
    assert_eq!((rec.note.as_deref(), rec.brief_tries), (Some(note), 0));
    assert_eq!(d.s.row(NEW).unwrap().state, "no_previous");
    assert!(d.alerts.alerts.borrow().is_empty());
}

/// The new or the previous report given up ends it at once, whatever the
/// other texts are, and the text step has already alerted.
#[tokio::test]
async fn a_report_that_cannot_be_read_is_unreadable() {
    for (failed, which) in [(NEW, "new"), (PREVIOUS, "previous")] {
        let d = Desk::new(nvidia());
        d.state(failed, "failed");
        let t = d.run().await;
        let note = format!("the text of the {which} report {failed} could not be read");
        assert!(
            t.line.ends_with(&format!(": unreadable: {note}")),
            "{}",
            t.line
        );
        let row = d.s.row(NEW).unwrap();
        assert_eq!(row.state, "unreadable");
        assert_eq!(row.previous.as_deref(), Some(PREVIOUS));
        assert_eq!(record(&d.s, NEW).note.unwrap(), note);
        assert!(d.alerts.alerts.borrow().is_empty());
    }
}

/// A text not read yet: the message ends and no try is counted; after 45
/// days the comparison is `failed`.
#[tokio::test]
async fn a_comparison_waits_for_its_texts_until_its_deadline() {
    let d = Desk::new(nvidia());
    d.read(NEW, NEW_TEXT);
    d.read(PREVIOUS, OLD_TEXT);
    d.state(FIRST, "pending");
    d.state(ANNUAL, "failed");
    let waits = tick(format!(
        "track:compare {NEW} (NVDA 10-Q of 2026-12-09): waits for a report's text"
    ));
    d.run().await;
    d.calls();
    assert_eq!(d.run().await, waits);
    assert_eq!(d.calls(), 2);
    let rec = record(&d.s, NEW);
    assert_eq!((rec.state, rec.stage), (State::Pending, Stage::Brief));
    assert_eq!(rec.brief_tries, 0);
    // 45 days after 2026-12-09 it may still move; the day after it may not.
    let (w, j) = (Llm::writer(vec![]), Llm::judge(vec![]));
    let day_45 = "2027-01-23T15:00:00Z".parse().unwrap();
    assert_eq!(d.run_at(&w, &j, day_45).await, waits);
    let day_46 = "2027-01-24T15:00:00Z".parse().unwrap();
    let t = d.run_at(&w, &j, day_46).await;
    assert!(
        t.line
            .ends_with(&format!("alerted track-compare-failed:{NEW}")),
        "{}",
        t.line
    );
    assert_eq!(
        record(&d.s, NEW).note.unwrap(),
        "it was not finished 45 days after the report was filed (it stood at the stage \"brief\")"
    );
    // Read in time, it goes on from its row.
    let d = Desk::new(nvidia());
    d.run().await;
    d.read(NEW, NEW_TEXT);
    for a in [PREVIOUS, FIRST, ANNUAL] {
        d.read(a, OLD_TEXT);
    }
    d.calls();
    assert!(d.run().await.follow_up);
    // The candidates, the report rows, the comparison, the try's write, the
    // texts, the brief's write.
    assert_eq!(d.calls(), 6);
    assert_eq!(record(&d.s, NEW).brief_tries, 1);
}

/// EDGAR refusing every request.
#[derive(Default)]
struct Refusing(Cell<usize>);

#[async_trait(?Send)]
impl ReportDocs for Refusing {
    async fn report_html(&self, _: &str) -> Result<(String, bool), ProviderError> {
        self.0.set(self.0.get() + 1);
        Err(ProviderError::Http(403))
    }
}

/// Both steps, hour after hour, while EDGAR refuses every document: the
/// report has its row from the first hour, no try is counted, and on day 46
/// it ends as `failed` with one alert.
#[tokio::test]
async fn a_report_edgar_always_refuses_ends_through_both_steps() {
    let d = Desk::new(nvidia());
    let edgar = Refusing::default();
    let (w, j) = (Llm::writer(vec![]), Llm::judge(vec![]));
    let first: DateTime<Utc> = "2026-12-09T22:00:00Z".parse().unwrap();
    let key = format!("track-compare-failed:{NEW}");
    let alerts = || {
        let all = d.alerts.alerts.borrow();
        all.iter().filter(|a| a.0 == key).count()
    };
    let mut ended = None;
    for hour in 0..24 * 48 {
        let at = first + chrono::Duration::hours(hour);
        // The column the text step's query joins from the comparisons.
        for r in d.texts.reports.borrow_mut().iter_mut() {
            r.comparison = d.s.row(&r.accession).map(|c| c.state);
        }
        let t = text_tick(at, &d.texts, &d.alerts, &edgar).await.unwrap();
        if ended.is_some() {
            assert_eq!(t.next, Next::Nothing, "{at}: {}", t.line);
            continue;
        }
        assert_eq!(t.next, Next::Compare, "{at}: {}", t.line);
        let c = d.run_at(&w, &j, at).await;
        assert!(!c.follow_up, "{at}: {}", c.line);
        let row = d.s.row(NEW).unwrap();
        assert_eq!((row.attempts, row.calls), (0, 0));
        if row.state == "failed" {
            ended = Some(at);
        } else {
            assert_eq!((row.state.as_str(), alerts()), ("pending", 0), "{at}");
        }
    }
    // The first hour of 2027-01-24 in New York, 46 days after the filing.
    assert_eq!(ended, Some("2027-01-24T05:00:00Z".parse().unwrap()));
    assert_eq!(alerts(), 1);
    assert_eq!(edgar.0.get(), 46 * 24 - 17);
    assert!(d.texts.reads.borrow().iter().all(|r| r.attempts == 0));
    let row = d.s.row(NEW).unwrap();
    assert_eq!(row.created_at, iso(first));
    assert_eq!(d.s.comparisons.borrow().len(), 1);
}

/// A report whose text is never read: its row is written at first sight,
/// whether the message goes on with another comparison or not, and the
/// compare step alone ends it as `failed` with its alert after 45 days.
#[tokio::test]
async fn a_report_never_read_has_its_row_and_ends_with_its_alert() {
    let mut reports = nvidia();
    let of = |ticker: &str, name: &str, period: Option<&str>, filed: &str| ReportRow {
        accession: name.into(),
        ticker: ticker.into(),
        period: period.map(String::from),
        ..tracked("10-Q", "", filed)
    };
    // Two of other companies, never read; one names no period.
    for (ticker, name, filed) in [
        ("TSLA", "tsla", "2026-12-10"),
        ("META", "meta", "2026-12-11"),
    ] {
        reports.push(of(ticker, name, Some("2026-09-30"), filed));
        let before = format!("{name}-before");
        reports.push(of(ticker, &before, Some("2026-06-30"), "2026-08-01"));
    }
    reports.push(of("TSLA", "no-period", None, "2026-12-21"));
    let d = Desk::new(reports);
    d.read(NEW, NEW_TEXT);
    for a in [PREVIOUS, FIRST, ANNUAL] {
        d.read(a, OLD_TEXT);
    }
    assert!(d
        .run()
        .await
        .line
        .starts_with(&format!("track:compare {NEW} ")));
    // The candidates, the report rows, two rows seen first, the try's write,
    // the texts, the brief's write.
    assert_eq!(d.calls(), 7);
    let at_sight = [d.s.row("tsla"), d.s.row("meta")];
    for name in ["tsla", "meta"] {
        let rec = record(&d.s, name);
        assert_eq!((rec.state, rec.stage), (State::Pending, Stage::Brief));
        assert_eq!(rec.brief_tries, 0);
    }
    assert!(d.s.row("no-period").is_none());

    // Nvidia's done; hour after hour the two wait, and are written no more.
    d.s.comparisons.borrow_mut().retain(|r| r.accession != NEW);
    d.s.filings.borrow_mut().retain(|f| f.accession != NEW);
    d.calls();
    let t = d.run().await;
    assert!(t.line.contains("waits for a report's text") && !t.follow_up);
    assert_eq!(d.calls(), 2);
    assert_eq!([d.s.row("tsla"), d.s.row("meta")], at_sight);
    let (w, j) = (Llm::writer(vec![]), Llm::judge(vec![]));
    // 45 days after 2026-12-10 and 2026-12-11 both still wait.
    let t = d
        .run_at(&w, &j, "2027-01-24T15:00:00Z".parse().unwrap())
        .await;
    assert!(t.line.contains("waits for a report's text"), "{}", t.line);
    assert!(d.alerts.alerts.borrow().is_empty());
    for (day, name) in [("2027-01-25", "tsla"), ("2027-01-26", "meta")] {
        let at = format!("{day}T15:00:00Z").parse().unwrap();
        d.run_at(&w, &j, at).await;
        assert_eq!(d.s.row(name).unwrap().state, "failed");
        assert_eq!(
            d.alerts.alerts.borrow().last().unwrap().0,
            format!("track-compare-failed:{name}")
        );
    }
    assert_eq!(d.alerts.alerts.borrow().len(), 2);
}

/// A pending row whose record names no stage the code knows, or is no JSON,
/// ends at once with its alert, whether its texts are read or not.
#[tokio::test]
async fn a_row_at_an_unknown_stage_is_failed() {
    for record_json in [r#"{"stage":"drafted"}"#, r#"{"stage":3}"#, "{}", "not json"] {
        let d = Desk::new(nvidia());
        d.run().await;
        d.s.comparisons.borrow_mut()[0].record = record_json.into();
        let t = d.run().await;
        assert!(
            t.line
                .ends_with(&format!("alerted track-compare-failed:{NEW}")),
            "{record_json}: {}",
            t.line
        );
        assert_eq!(d.s.row(NEW).unwrap().state, "failed");
    }
}

/// An alert that cannot be written is noted in the line, and the row ends
/// all the same.
#[tokio::test]
async fn a_failed_alert_does_not_hold_up_the_failed_row() {
    let d = Desk::new(nvidia());
    d.run().await;
    d.s.comparisons.borrow_mut()[0].record = "{}".into();
    d.alerts.fail_alerts.set(true);
    let t = d.run().await;
    let note = format!("; alert track-compare-failed:{NEW} failed: ");
    assert!(t.line.contains(&note), "{}", t.line);
    assert_eq!(d.s.row(NEW).unwrap().state, "failed");
}

/// Killed right after the final row is stored, a failed comparison has its
/// alert already.
#[tokio::test]
async fn a_failed_row_never_stands_without_its_alert() {
    let s = world().await;
    let alerts = MemStore::default();
    let (w, j) = (Llm::writer(vec![]), Llm::judge(vec![]));
    *s.kill_after.borrow_mut() = Some(r#""state":"failed""#.into());
    let models = Models {
        writer: &w,
        judge: &j,
    };
    let texts = MemTextStore::default();
    let day_46 = "2026-12-07T15:00:00Z".parse().unwrap();
    let config = cfg();
    let run = compare_tick(
        day_46,
        Mode::Shadow,
        &s,
        &texts,
        &alerts,
        Ok(models),
        &config,
    );
    assert!(run.now_or_never().is_none());
    assert_eq!(s.row(Q3).unwrap().state, "failed");
    let keys: Vec<String> = alerts.alerts.borrow().iter().map(|a| a.0.clone()).collect();
    assert_eq!(keys, [format!("track-compare-failed:{Q3}")]);
}

/// The try's reason is its last judge call's, whichever of the two was
/// killed and whichever answered with an error.
#[tokio::test]
async fn the_judges_second_failure_has_its_own_reason() {
    let never = "the judge call never returned";
    let bad = || Answer::Value(json!({"ok": true}));
    let unread = "the reply has no \"verdicts\" list";
    for (answers, want) in [
        (vec![bad(), Answer::Hang], [unread, never]),
        (vec![Answer::Hang, bad()], [never, unread]),
    ] {
        let s = world().await;
        let alerts = MemStore::default();
        let w = Llm::writer(vec![points(&[now_point()]), Answer::Hang]);
        let j = Llm::judge(answers);
        // The writer, its checks with the judge, the judge's retry.
        for _ in 0..3 {
            let _ = killed(&s, &alerts, &w, &j);
        }
        if want[1] == never {
            run(&s, &alerts, &w, &j).await;
        }
        let rec = record(&s, Q3);
        assert_eq!(rec.judge_errors, want);
        assert_eq!((rec.stage, rec.judge_tries), (Stage::Write, 2));
        // The next writer try keeps that reason.
        assert!(killed(&s, &alerts, &w, &j));
        assert_eq!(record(&s, Q3).earlier, [format!("try 1: {}", want[1])]);
    }
}

/// A brief that cannot be built is tried three times, killed or not, then
/// `failed` with one alert.
#[tokio::test]
async fn a_brief_gets_three_tries() {
    let ready = || {
        let d = Desk::new(nvidia());
        d.read(NEW, NEW_TEXT);
        for a in [PREVIOUS, FIRST, ANNUAL] {
            d.read(a, OLD_TEXT);
        }
        d
    };
    let d = ready();
    for n in 1..=3 {
        *d.s.kill_after.borrow_mut() = Some(format!("\"brief_tries\":{n}"));
        assert!(d.killed(), "{n}");
        assert_eq!(record(&d.s, NEW).brief_tries, n);
    }
    let t = d.run().await;
    assert!(
        t.line
            .ends_with(&format!("alerted track-compare-failed:{NEW}")),
        "{}",
        t.line
    );
    assert_eq!(d.s.row(NEW).unwrap().state, "failed");
    let rec = record(&d.s, NEW);
    let why = Some("building the brief never finished");
    assert_eq!(
        (rec.brief_error.as_deref(), rec.note.as_deref()),
        (why, why)
    );

    // Marked read with no text stored.
    let d = ready();
    d.texts
        .texts
        .borrow_mut()
        .retain(|t| t.accession != PREVIOUS);
    let why = format!("the brief could not be built: no text is stored for {PREVIOUS}");
    for n in 1..=2 {
        let t = d.run().await;
        assert!(
            t.line.ends_with(&format!(
                ": {why}; try {n} of 3; a new try waits for a later message"
            )),
            "{}",
            t.line
        );
        assert!(!t.follow_up);
        assert_eq!(record(&d.s, NEW).brief_error.as_ref(), Some(&why));
    }
    d.calls();
    d.run().await;
    // The candidates, the report rows, the comparison, the try's write, the
    // texts, the final write.
    assert_eq!(d.calls(), 6);
    assert_eq!(d.s.row(NEW).unwrap().state, "failed");
    assert_eq!(d.alerts.alerts.borrow().len(), 1);

    // A baseline report's missing text is left out and named instead.
    let d = ready();
    d.texts.texts.borrow_mut().retain(|t| t.accession != FIRST);
    assert!(d.run().await.follow_up);
    assert_eq!(record(&d.s, NEW).brief.baseline_missing, [FIRST]);

    // So is a section one lacks, after the reports that were not read.
    let d = ready();
    d.state(ANNUAL, "failed");
    d.texts
        .texts
        .borrow_mut()
        .retain(|t| t.accession != FIRST || t.section != Section::Risks);
    assert!(d.run().await.follow_up);
    let missing = [ANNUAL.to_string(), format!("{FIRST}: risks")];
    let rec = record(&d.s, NEW);
    assert_eq!(rec.brief.baseline, [PREVIOUS, FIRST]);
    assert_eq!(rec.brief.baseline_missing, missing);
    let row = d.s.row(NEW).unwrap();
    let b: Brief = serde_json::from_str(row.brief.as_deref().unwrap()).unwrap();
    assert_eq!(b.baseline_missing, missing);
}

/// A comparison that waits, or a report with no period, holds up no other;
/// a new writer try is not queued behind one that moves, but waits for the
/// hour.
#[tokio::test]
async fn a_chain_ends_and_skips_what_must_wait() {
    let mut reports = nvidia();
    let mut other = |form: &str, period: Option<&str>, filed: &str, name: &str| {
        reports.push(ReportRow {
            accession: name.into(),
            ticker: "TSLA".into(),
            period: period.map(String::from),
            ..tracked(form, "", filed)
        });
    };
    // Newer than Nvidia's: one waits for its texts, one has no period.
    other("10-Q", Some("2026-11-30"), "2026-12-20", "waits");
    other("10-Q", Some("2026-08-31"), "2026-09-20", "waits-previous");
    other("10-Q", None, "2026-12-21", "no-period");
    let d = Desk::new(reports);
    d.read(NEW, NEW_TEXT);
    for a in [PREVIOUS, FIRST, ANNUAL] {
        d.read(a, OLD_TEXT);
    }
    // One whose first writer try failed.
    with_brief(&d.s, "retry", "2026-12-22").await;
    {
        let mut rows = d.s.comparisons.borrow_mut();
        rows[0].attempts = 1;
        rows[0].calls = 1;
        let mut rec: Record = serde_json::from_str(&rows[0].record).unwrap();
        (rec.attempts, rec.calls) = (1, 1);
        rows[0].record = serde_json::to_string(&rec).unwrap();
    }
    let nothing = || Answer::Value(json!({"nothing": "x"}));
    let w = Llm::writer(vec![nothing(), nothing()]);
    let j = Llm::judge(vec![]);
    let chain = |lines: &mut Vec<String>, t: Tick| {
        let name = t.line.split(" (").next().unwrap().to_string();
        lines.push(name);
        t.follow_up
    };
    let mut lines = vec![];
    while {
        let t = d.run_at(&w, &j, later()).await;
        chain(&mut lines, t)
    } {
        assert!(lines.len() < 10, "the chain never ends: {lines:?}");
    }
    assert_eq!(lines, vec![format!("track:compare {NEW}"); 3]);
    assert_eq!(d.s.row(NEW).unwrap().state, "empty");
    assert_eq!(d.s.row("retry").unwrap().attempts, 1);
    // The next hourly message makes the new try, and its checks follow.
    let mut lines = vec![];
    while {
        let t = d.run_at(&w, &j, later()).await;
        chain(&mut lines, t)
    } {
        assert!(lines.len() < 10, "the chain never ends: {lines:?}");
    }
    assert_eq!(lines, vec!["track:compare retry"; 2]);
    let r = d.s.row("retry").unwrap();
    assert_eq!((r.state.as_str(), r.attempts), ("empty", 2));
    assert!(d.s.row("no-period").is_none());
}

/// Both halves on Nvidia's real third quarter, from its stored texts to
/// `passed`: the brief the diff makes goes through the prompts and the
/// checks.
#[tokio::test]
async fn stored_report_texts_become_passed_points() {
    let d = Desk::new(nvidia());
    d.read(
        NEW,
        include_str!("../../../../tests/fixtures/compare_nvda_10q_20261025.txt"),
    );
    d.read(
        PREVIOUS,
        include_str!("../../../../tests/fixtures/compare_nvda_10q_20260726.txt"),
    );
    d.read(
        FIRST,
        include_str!("../../../../tests/fixtures/compare_nvda_10q_20260426.txt"),
    );
    d.read(
        ANNUAL,
        include_str!("../../../../tests/fixtures/compare_nvda_10k_20260125.txt"),
    );
    assert!(d.run().await.follow_up);
    let b: Brief = serde_json::from_str(d.s.row(NEW).unwrap().brief.as_deref().unwrap()).unwrap();
    // Found by their text: the diff's rules decide the units' numbers.
    type Side = fn(&Unit) -> &Vec<Run>;
    let id = |of: Side, part: &str| {
        let has = |u: &&Unit| of(u).iter().any(|r| r.text.contains(part));
        let u = b.units.iter().find(has);
        u.unwrap_or_else(|| panic!("no unit with: {part}")).id
    };
    let (now, gone): (Side, Side) = (|u| &u.now, |u| &u.gone);
    let suit = "a purported shareholder derivative lawsuit, captioned Jennis v. Huang, et al. (Case No. 2026-1621-KSJM), was filed in the Court of Chancery of the State of Delaware";
    let controls = "our disclosure controls and procedures (as defined in Rule 13a-15(e) under the Exchange Act) were not effective to provide reasonable assurance";
    let accrued = "there are no accrued contingent liabilities associated with the legal proceedings described above";
    let written = [
        json!({"unit": id(now, suit), "quote": suit,
            "en": "Nvidia says a purported shareholder derivative lawsuit was filed in the Court of Chancery of the State of Delaware on December 4, 2026.",
            "zh": "英伟达称，2026年12月4日，有股东在特拉华州衡平法院提起一宗股东派生诉讼。"}),
        json!({"unit": id(now, controls), "quote": controls,
            "was": controls.replace("were not effective", "were effective"),
            "en": "Nvidia says its disclosure controls and procedures were not effective as of October 25, 2026.",
            "zh": "英伟达称，截至2026年10月25日，其披露控制和程序无效。"}),
        json!({"unit": id(gone, accrued), "was": accrued,
            "en": "In the previous report, Nvidia said it had no accrued contingent liabilities for its legal proceedings as of July 26, 2026.",
            "zh": "英伟达在上一份报告中称，截至2026年7月26日，没有与法律诉讼相关的应计或有负债。"}),
    ];
    let w = Llm::writer(vec![points(&written)]);
    let j = Llm::judge(vec![verdicts(&[1, 2, 3])]);
    assert!(d.run_at(&w, &j, later()).await.follow_up);
    let t = d.run_at(&w, &j, later()).await;
    let rec = record(&d.s, NEW);
    for p in &rec.points {
        assert_eq!((&p.error, &p.refusals), (&None, &vec![]));
    }
    assert_eq!(
        t.line,
        format!("track:compare {NEW} (NVDA 10-Q of 2026-12-09): passed, 3 of 3 points passed, 2 model calls; try 1 of 2")
    );
    assert!(!t.follow_up);
    assert_eq!(d.s.row(NEW).unwrap().state, "passed");
    let sections: Vec<_> = rec.passed().iter().map(|p| p.section).collect();
    assert_eq!(
        sections,
        [Section::Notes, Section::Controls, Section::Notes]
    );
    // Every unit reached the writer, and only the points' three the judge.
    let asked = w.user.borrow();
    assert!(b
        .units
        .iter()
        .flat_map(|u| &u.now)
        .all(|r| { asked.contains(serde_json::to_string(&r.text).unwrap().trim_matches('"')) }));
    assert!(j.user.borrow().contains("Jennis v. Huang"));
    assert!(!j.user.borrow().contains("Lynn v. NVIDIA"));
    assert_eq!(rec.brief.baseline, [PREVIOUS, FIRST, ANNUAL]);
    assert!(d.alerts.alerts.borrow().is_empty());
}

/// A `was` from the unit's "gone" beside a quote is left out of the point,
/// which goes on to the judge without it; the record keeps the words.
#[tokio::test]
async fn a_was_with_no_successor_is_left_out_of_a_point() {
    let r = crate::track::compare::check::tests::trial();
    let r = r.into_iter().find(|r| r.ticker == "TSLA").unwrap();
    let s = world().await;
    s.comparisons.borrow_mut()[0].brief = Some(serde_json::to_string(&r.brief).unwrap());
    let given = r.points.iter().find(|p| p.n == 5).unwrap().point.clone();
    let w = Llm::writer(vec![points(&[json!(given)])]);
    let j = Llm::judge(vec![verdicts(&[1])]);
    let alerts = MemStore::default();
    run(&s, &alerts, &w, &j).await;
    run(&s, &alerts, &w, &j).await;
    let rec = record(&s, Q3);
    assert_eq!((rec.state, rec.points[0].passed), (State::Passed, true));
    assert_eq!(rec.points[0].was_left_out, given.was);
    assert_eq!(rec.passed()[0].point.was, None);
    assert!(!j
        .user
        .borrow()
        .contains("will not recognize any receivable"));
}

/// Nvidia's 10-K for the year to 2025-01-26, in its discussion of results.
const EXPORTS_WAS: &str = "In the event of such change, we may be unable to sell our inventory of such products and may be unable to develop replacement products not subject to the licensing requirements, effectively excluding us from all or part of the China market, as well as other impacted markets, including the Middle East and countries designated “Tier 2” by the AI Diffusion IFR.";
/// The 10-K for the year to 2026-01-25, in its risk factors.
const EXPORTS_NOW: &str = "Given the increasing strategic importance of AI and rising geopolitical tensions, the USG has changed and may again change the export control rules at any time and further subject a wider range of our products to export restrictions and licensing requirements, negatively impacting our business and financial results. In the event of such change, we may be unable to sell our inventory of such products and may be unable to develop replacement products not subject to the licensing requirements.";

/// The check stage over `written`, with the new report's text as `texts` has
/// it: its record and the D1 queries of the message. `n` points are judged.
async fn checked(texts: &MemTextStore, written: &[Value], n: u64) -> (Record, usize) {
    let s = MemCompareStore::default();
    with_brief(&s, Q3, "2026-10-22").await;
    let mut b = brief();
    let mut u = unit(4, Kind::Removed, &[], &[], &[EXPORTS_WAS]);
    u.section = Section::Mda;
    b.units.push(u);
    s.comparisons.borrow_mut()[0].brief = Some(serde_json::to_string(&b).unwrap());
    let alerts = MemStore::default();
    let w = Llm::writer(vec![points(written)]);
    let judged: Vec<u64> = (1..=n).collect();
    let j = Llm::judge(if n == 0 {
        vec![]
    } else {
        vec![verdicts(&judged)]
    });
    for _ in 0..2 {
        s.calls.set(0);
        texts.calls.set(0);
        let models = Models {
            writer: &w,
            judge: &j,
        };
        compare_tick(now(), Mode::Shadow, &s, texts, &alerts, Ok(models), &cfg())
            .await
            .unwrap();
    }
    assert_eq!(j.calls.get(), usize::from(n > 0));
    (record(&s, Q3), s.calls.get() + texts.calls.get())
}

/// A was-point on `EXPORTS_WAS` that copies it up to and with `end`.
fn exports_point(end: &str) -> Value {
    let (words, _) = EXPORTS_WAS.split_once(end).unwrap();
    json!({"unit": 4, "was": format!("{words}{end}"),
        "en": "In the previous report, Tesla said it may be unable to sell its inventory of such products.",
        "zh": "特斯拉在上一份报告中称，公司可能无法出售此类产品的库存。"})
}

/// Words the discussion dropped and the risk factors still have, which no
/// passage of the brief shows, make no was-point; with the words that did go
/// they make one. Only a was-point costs the query.
#[tokio::test]
async fn a_was_point_whose_words_the_new_report_still_has_is_refused() {
    let texts = MemTextStore::default();
    *texts.texts.borrow_mut() = vec![
        new_text(Section::Mda, "Our revenue rose."),
        new_text(Section::Risks, &format!("{RISK}\n{EXPORTS_NOW}")),
        // Another report's is not looked at.
        SectionText {
            accession: Q2.into(),
            ..new_text(Section::Mda, EXPORTS_WAS)
        },
    ];
    let kept = exports_point("licensing requirements");
    let why = "was: still stands in the new report, in its section \"risks\"; copy words it no longer has";
    let (rec, calls) = checked(&texts, &[now_point(), kept.clone()], 1).await;
    assert_eq!(rec.points[0].refusals, [] as [&str; 0]);
    assert_eq!(rec.points[1].refusals, [why]);
    assert_eq!((rec.state, calls), (State::Passed, 8));

    let (rec, calls) = checked(&texts, &[kept], 0).await;
    assert_eq!(rec.points[0].refusals, [why]);
    assert_eq!((rec.state, calls), (State::Refused, 5));

    let dropped = exports_point("all or part of the China market");
    let (rec, calls) = checked(&texts, &[dropped], 1).await;
    assert_eq!(rec.points[0].refusals, [] as [&str; 0]);
    assert_eq!((rec.state, calls), (State::Passed, 8));

    // A `was` beside a quote is not a was-point; nor is one refused before.
    let mut bad = exports_point("licensing requirements");
    bad["unit"] = json!(1);
    let (rec, calls) = checked(&texts, &[reworded_point(), bad], 1).await;
    assert_eq!(rec.points[0].refusals, [] as [&str; 0]);
    assert_eq!((rec.state, calls), (State::Passed, 7));
}

/// Without the new report's text no was-point passes, and its record says
/// why; the other points go on to the judge.
#[tokio::test]
async fn a_was_point_is_refused_when_the_new_reports_text_cannot_be_read() {
    let fails = MemTextStore {
        fail: Some("D1_ERROR: network".into()),
        ..Default::default()
    };
    let blank = MemTextStore::default();
    *blank.texts.borrow_mut() = vec![new_text(Section::Risks, "")];
    for (texts, why) in [
        (fails, "D1_ERROR: network"),
        (MemTextStore::default(), "no text is stored for it"),
        (blank, "no text is stored for it"),
    ] {
        let (rec, calls) = checked(&texts, &[was_point(), now_point()], 1).await;
        let why = format!("was: not looked for in the new report's text: {why}");
        assert_eq!(rec.points[0].refusals, [why]);
        assert_eq!(rec.points[1].refusals, [] as [&str; 0]);
        assert_eq!((rec.state, calls), (State::Passed, 8));
    }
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
    let v = judge::parse(&json!({"verdicts": [ok_verdict(1)]}), &sent).unwrap();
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
