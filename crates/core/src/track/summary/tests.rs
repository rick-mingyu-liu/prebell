use super::*;
use crate::providers::ProviderError;
use crate::store::MemStore;
use crate::track::notice;
use crate::track::store::{FilingRow, MemTrackStore, NoticeRow, TextRow};
use async_trait::async_trait;
use futures::FutureExt;
use serde_json::json;
use std::cell::{Cell, RefCell};
use std::collections::VecDeque;

/// Friday 2026-12-11, 10:00 ET.
fn now() -> DateTime<Utc> {
    "2026-12-11T15:00:00Z".parse().unwrap()
}
fn cfg() -> Config {
    config(None, None, None).unwrap()
}

/// Nvidia's late notice of 2026-12-04 as the tracker stored it.
const NT: &str = "0001045810-26-000095";
const K8: &str = "0001045810-26-000090";
const QUOTE: &str = "the Board of Directors of NVIDIA, or the Board, commenced an independent investigation of Jen-Hsun Huang, its President and Chief Executive Officer’s relationship with a former executive of Megaspeed International Pte. Ltd.";
const EN: &str = "Nvidia says its board commenced an independent investigation of Jen-Hsun Huang's relationship with a former executive of Megaspeed International.";
const ZH: &str =
    "英伟达称，其董事会已就黄仁勋与Megaspeed International一名前高管的关系展开独立调查。";
const K8_TEXT: &str = "Item 5.02 Departure of Directors or Certain Officers.\n\
    On November 30, 2026, the company appointed a new Chief Financial Officer, effective January 5, 2027.";

fn filing(acc: &str, form: &str, date: &str, accepted: &str) -> FilingRow {
    FilingRow {
        accession: acc.into(),
        ticker: "NVDA".into(),
        cik: 1045810,
        form: form.into(),
        filing_date: date.into(),
        accepted_at: accepted.into(),
        read_state: "read".into(),
        ..Default::default()
    }
}

fn nvda_reason() -> String {
    notice::read(&notice::text(notice::tests::NVDA))
        .reason
        .unwrap()
}

/// Nvidia's notice and one 8-K, both with their text.
fn world() -> MemTrackStore {
    let ts = MemTrackStore::default();
    {
        let mut st = ts.state.borrow_mut();
        st.filings
            .push(filing(NT, "NT 10-Q", "2026-12-04", "2026-12-04T21:30:00Z"));
        st.filings
            .push(filing(K8, "8-K", "2026-12-01", "2026-12-01T21:00:00Z"));
        st.notices.push(NoticeRow {
            accession: NT.into(),
            ticker: "NVDA".into(),
            late_form: Some("10-Q".into()),
            period_end: Some("2026-10-25".into()),
            seeks_extension: Some(true),
            change_expected: Some(true),
            reason: Some(nvda_reason()),
            reason_cut: false,
        });
    }
    ts.texts.borrow_mut().push(TextRow {
        accession: K8.into(),
        ticker: "NVDA".into(),
        body: K8_TEXT.into(),
        body_cut: false,
    });
    ts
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
}

impl Llm {
    fn new(strict: bool, answers: Vec<Answer>) -> Llm {
        Llm {
            strict,
            answers: RefCell::new(answers.into()),
            calls: Cell::new(0),
        }
    }
    fn writer(answers: Vec<Answer>) -> Llm {
        Llm::new(false, answers)
    }
    fn judge(answers: Vec<Answer>) -> Llm {
        Llm::new(true, answers)
    }
    async fn answer(&self, strict: bool) -> Result<Value, ProviderError> {
        assert_eq!(
            strict, self.strict,
            "the writer is lenient, the judge strict"
        );
        self.calls.set(self.calls.get() + 1);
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
    async fn complete_json(&self, _: &str, _: &str) -> Result<Value, ProviderError> {
        self.answer(false).await
    }
    async fn complete_json_strict(&self, _: &str, _: &str) -> Result<Value, ProviderError> {
        self.answer(true).await
    }
}

fn nvda_point() -> Value {
    json!({"quote": QUOTE, "en": EN, "zh": ZH})
}
fn ok_verdict(id: u64) -> Value {
    json!({"id": id, "supported": true, "faithful": true, "no_advice": true,
        "no_prediction": true, "person_attributed": true, "note": "ok"})
}
fn verdicts(ids: &[u64]) -> Answer {
    Answer::Value(json!({"verdicts": ids.iter().map(|i| ok_verdict(*i)).collect::<Vec<_>>()}))
}
fn text_after_json() -> Answer {
    Answer::Fail(ProviderError::Parse(
        "text after the JSON object: On reflection, point 1 is not supported.".into(),
    ))
}

async fn run(ts: &MemTrackStore, alerts: &MemStore, w: &Llm, j: &Llm) -> Tick {
    summary_tick(now(), ts, alerts, w, j, &cfg()).await.unwrap()
}
/// One message that never returns (killed): true when it was killed.
fn killed(ts: &MemTrackStore, alerts: &MemStore, w: &Llm, j: &Llm) -> bool {
    let c = cfg();
    Box::pin(summary_tick(now(), ts, alerts, w, j, &c))
        .now_or_never()
        .is_none()
}
/// Messages until `acc`'s row is final or one queues no other: every tick.
async fn finish(ts: &MemTrackStore, alerts: &MemStore, w: &Llm, j: &Llm, acc: &str) -> Vec<Tick> {
    let mut out = vec![];
    for _ in 0..12 {
        let t = run(ts, alerts, w, j).await;
        let stop = !t.follow_up || ts.summary(acc).is_some_and(|r| r.state != "pending");
        out.push(t);
        if stop {
            break;
        }
    }
    out
}
fn record(ts: &MemTrackStore, acc: &str) -> Record {
    serde_json::from_str(&ts.summary(acc).unwrap().record).unwrap()
}
fn calls_used(ts: &MemTrackStore) -> Option<String> {
    ts.kv.borrow().get("track_summary_calls:2026-12").cloned()
}
fn label() -> String {
    format!("track:summary {NT} (NVDA NT 10-Q of 2026-12-04)")
}

#[test]
fn mode_and_config() {
    assert_eq!(mode(None), Ok(Mode::Off));
    assert_eq!(mode(Some("off")), Ok(Mode::Off));
    assert_eq!(mode(Some("shadow")), Ok(Mode::Shadow));
    for bad in ["on", "Shadow", " shadow", ""] {
        assert!(mode(Some(bad)).is_err(), "{bad:?}");
    }
    assert_eq!(
        mode(Some("on")).unwrap_err(),
        "unknown TRACK_SUMMARY_MODE: on (use off or shadow)"
    );
    let c = cfg();
    assert_eq!((c.writer, c.judge, c.cap), ("claude", "claude", 60));
    assert_eq!(c.writer_model, crate::claude::DEFAULT_MODEL);
    let c = config(Some("deepseek"), None, Some(" 12 ")).unwrap();
    assert_eq!((c.writer, c.judge, c.cap), ("deepseek", "claude", 12));
    assert!(config(Some("gpt"), None, None)
        .unwrap_err()
        .contains("TRACK_SUMMARY_WRITER_PROVIDER"));
    assert!(config(None, Some("x"), None)
        .unwrap_err()
        .contains("TRACK_SUMMARY_JUDGE_PROVIDER"));
    assert!(config(None, None, Some("lots"))
        .unwrap_err()
        .contains("TRACK_SUMMARY_MONTHLY_CALLS"));
}

/// The real notice, a fake writer reply quoting it: the point naming the
/// investigation passes only when it is attributed. Two messages: the
/// writer's reply is stored first, then checked and judged.
#[tokio::test]
async fn nvidias_notice_is_summarised_with_its_attributed_point() {
    let ts = world();
    let alerts = MemStore::default();
    let unattributed = json!({"quote": QUOTE,
        "en": "Nvidia's board commenced an independent investigation of Jen-Hsun Huang's relationship with a former executive of Megaspeed International.",
        "zh": "英伟达董事会已就黄仁勋与Megaspeed International一名前高管的关系展开独立调查。"});
    let w = Llm::writer(vec![Answer::Value(
        json!({"points": [nvda_point(), unattributed]}),
    )]);
    let j = Llm::judge(vec![verdicts(&[1])]);
    let t = run(&ts, &alerts, &w, &j).await;
    assert_eq!(
        t.line,
        format!("{}: writer replied; checks queued; try 1 of 3", label())
    );
    assert!(t.follow_up);
    let row = ts.summary(NT).unwrap();
    assert_eq!(
        (row.state.as_str(), row.attempts, row.calls),
        ("pending", 1, 1)
    );
    let rec = record(&ts, NT);
    assert_eq!(rec.stage, Stage::Replied);
    assert!(rec.writer_reply.is_some() && rec.points.is_empty());
    // The candidates, the month's count, the text, the claim, the try's
    // write, the reply's write.
    assert_eq!(ts.calls.get(), 6);
    assert_eq!(j.calls.get(), 0);

    let t = run(&ts, &alerts, &w, &j).await;
    assert_eq!(
        t.line,
        format!(
            "{}: passed, 1 of 2 points passed, 2 model calls; try 1 of 3",
            label()
        )
    );
    // The 8-K waits.
    assert!(t.follow_up);
    let row = ts.summary(NT).unwrap();
    assert_eq!(
        (row.state.as_str(), row.attempts, row.calls),
        ("passed", 1, 2)
    );
    let points: Vec<Point> = serde_json::from_str(row.points.as_deref().unwrap()).unwrap();
    assert_eq!(
        points,
        vec![serde_json::from_value::<Point>(nvda_point()).unwrap()]
    );
    let rec = record(&ts, NT);
    assert_eq!((rec.state, rec.stage), (State::Passed, Stage::Done));
    assert_eq!((rec.check_tries, rec.judge_tries), (1, 1));
    assert_eq!(
        (rec.writer_version.as_str(), rec.judge_version.as_str()),
        ("summary-writer/v2", "summary-judge/v2")
    );
    assert_eq!(rec.writer_model, crate::claude::DEFAULT_MODEL);
    assert_eq!(rec.calls, 2);
    assert!(rec.writer_reply.is_some() && rec.judge_replies.len() == 1);
    assert!(rec.points[0].passed && rec.points[0].refusals.is_empty());
    assert!(
        rec.points[1]
            .refusals
            .iter()
            .any(|r| r.starts_with("en: not attributed")),
        "{:?}",
        rec.points[1].refusals
    );
    assert!(rec.points[1]
        .refusals
        .iter()
        .any(|r| r.starts_with("zh: not attributed")));
    assert!(rec.points[1].verdict.is_none() && !rec.points[1].passed);
    assert_eq!(calls_used(&ts).as_deref(), Some("2"));
    // The candidates, the text, the check try's write, the claim, the judge
    // try's write, the reply's write, the final write: 7 more.
    assert_eq!(ts.calls.get(), 13);
    assert!(alerts.alerts.borrow().is_empty());
}

#[tokio::test]
async fn nothing_to_summarise_costs_one_call_and_no_judge() {
    let ts = world();
    let w = Llm::writer(vec![Answer::Value(json!({"nothing": "only an exhibit"}))]);
    let j = Llm::judge(vec![]);
    let ticks = finish(&ts, &MemStore::default(), &w, &j, NT).await;
    let t = ticks.last().unwrap();
    assert!(
        t.line
            .contains(": empty, 0 of 0 points passed, 1 model calls"),
        "{}",
        t.line
    );
    let row = ts.summary(NT).unwrap();
    assert_eq!(
        (row.state.as_str(), row.calls, row.points),
        ("empty", 1, None)
    );
    assert_eq!(record(&ts, NT).nothing.as_deref(), Some("only an exhibit"));
    assert_eq!((w.calls.get(), j.calls.get()), (1, 0));
    assert_eq!(calls_used(&ts).as_deref(), Some("1"));
}

#[tokio::test]
async fn points_all_refused_by_code_cost_one_call() {
    let ts = world();
    let mut bad = nvda_point();
    bad["quote"] = json!("the Board commenced an investigation of the whole industry");
    let w = Llm::writer(vec![Answer::Value(json!({"points": [bad]}))]);
    let j = Llm::judge(vec![]);
    let ticks = finish(&ts, &MemStore::default(), &w, &j, NT).await;
    let t = ticks.last().unwrap();
    assert!(
        t.line
            .contains(": refused, 0 of 1 points passed, 1 model calls"),
        "{}",
        t.line
    );
    let rec = record(&ts, NT);
    assert_eq!(
        rec.points[0].refusals,
        ["quote: not in the filing's text word for word"]
    );
    assert_eq!(ts.summary(NT).unwrap().state, "refused");
    assert_eq!(calls_used(&ts).as_deref(), Some("1"));
    assert!(t.follow_up);
}

#[tokio::test]
async fn more_than_four_points_have_their_extras_refused() {
    let ts = world();
    let mut items = vec![nvda_point()];
    for k in 0..4 {
        let mut p = nvda_point();
        p["quote"] = json!(format!("unused quote number {k} that is long enough"));
        items.push(p);
    }
    let w = Llm::writer(vec![Answer::Value(json!({ "points": items }))]);
    let j = Llm::judge(vec![verdicts(&[1])]);
    finish(&ts, &MemStore::default(), &w, &j, NT).await;
    let rec = record(&ts, NT);
    assert_eq!(rec.points.len(), 5);
    assert_eq!(
        rec.points[4].refusals,
        ["point 5: more than 4 points; the extras are refused"]
    );
    assert!(rec.points[0].passed);
}

/// A reply in neither shape ends its try (the checks read it, the writer
/// is not paid again for it within the try); the next try is a new writer
/// call made by a later message, and the record keeps why the first did not
/// finish.
#[tokio::test]
async fn a_malformed_writer_reply_ends_its_try() {
    let ts = world();
    let alerts = MemStore::default();
    let w = Llm::writer(vec![
        Answer::Value(json!({"summary": "x"})),
        Answer::Value(json!({"nothing": "only an exhibit"})),
    ]);
    let j = Llm::judge(vec![]);
    run(&ts, &alerts, &w, &j).await;
    let t = run(&ts, &alerts, &w, &j).await;
    assert_eq!(
        t.line,
        format!(
            "{}: try 1 of 3 did not finish: the reply has neither a \"points\" list nor \"nothing\"; a new try waits for a later message",
            label()
        )
    );
    assert!(!t.follow_up);
    let row = ts.summary(NT).unwrap();
    assert_eq!(
        (row.state.as_str(), row.attempts, row.calls),
        ("pending", 1, 1)
    );
    let rec = record(&ts, NT);
    assert_eq!(rec.stage, Stage::Write);
    assert!(rec.writer_reply.is_some());
    // The new try.
    finish(&ts, &alerts, &w, &j, NT).await;
    let row = ts.summary(NT).unwrap();
    assert_eq!(
        (row.state.as_str(), row.attempts, row.calls),
        ("empty", 2, 2)
    );
    assert_eq!(
        record(&ts, NT).earlier,
        ["try 1: the reply has neither a \"points\" list nor \"nothing\""]
    );
}

#[tokio::test]
async fn a_judge_reply_with_text_after_its_json_is_retried_once() {
    let ts = world();
    let alerts = MemStore::default();
    let w = Llm::writer(vec![Answer::Value(json!({"points": [nvda_point()]}))]);
    let j = Llm::judge(vec![text_after_json(), verdicts(&[1])]);
    run(&ts, &alerts, &w, &j).await;
    let t = run(&ts, &alerts, &w, &j).await;
    assert!(
        t.line.contains("text after the JSON object")
            && t.line.ends_with("; judge retry queued; try 1 of 3"),
        "{}",
        t.line
    );
    assert!(t.follow_up);
    let rec = record(&ts, NT);
    assert_eq!((rec.stage, rec.judge_tries), (Stage::Checked, 1));
    assert_eq!(ts.summary(NT).unwrap().calls, 2);
    // The retry: the checks are not run again.
    let t = run(&ts, &alerts, &w, &j).await;
    assert!(
        t.line
            .contains(": passed, 1 of 1 points passed, 3 model calls"),
        "{}",
        t.line
    );
    let rec = record(&ts, NT);
    assert_eq!((rec.check_tries, rec.judge_tries), (1, 2));
    assert_eq!(rec.judge_errors.len(), 1);
    assert_eq!(calls_used(&ts).as_deref(), Some("3"));

    // Twice unreadable: the try is over, nothing passed.
    let ts = world();
    let w = Llm::writer(vec![Answer::Value(json!({"points": [nvda_point()]}))]);
    let j = Llm::judge(vec![text_after_json(), Answer::Value(json!({"ok": true}))]);
    for _ in 0..2 {
        run(&ts, &alerts, &w, &j).await;
    }
    let t = run(&ts, &alerts, &w, &j).await;
    assert!(
        t.line.ends_with(
            "try 1 of 3 did not finish: the reply has no \"verdicts\" list; a new try waits for a later message"
        ),
        "{}",
        t.line
    );
    let row = ts.summary(NT).unwrap();
    assert_eq!(
        (row.state.as_str(), row.points, row.calls),
        ("pending", None, 3)
    );
    let rec = record(&ts, NT);
    assert_eq!((rec.judge_errors.len(), rec.judge_replies.len()), (2, 1));
    assert_eq!(j.calls.get(), 2);
}

#[tokio::test]
async fn the_judge_only_removes_points() {
    let ts = world();
    let mut second = nvda_point();
    second["quote"] = json!("This investigation, which is ongoing, also includes matters related to violations of NVIDIA’s policies by Mr. Huang related to relationships with NVIDIA employees");
    second["en"] = json!("Nvidia says the ongoing investigation also covers matters related to violations of its policies by Mr. Huang related to relationships with employees.");
    second["zh"] = json!("英伟达称，正在进行的调查还涉及黄仁勋与员工关系方面违反公司政策的事项。");
    let w = Llm::writer(vec![Answer::Value(
        json!({"points": [nvda_point(), second]}),
    )]);
    // It fails point 2, "rewrites" point 1 and adds a point 3: only its
    // flags are read.
    let mut edited = ok_verdict(1);
    edited["en"] = json!("Nvidia's chief executive is under investigation.");
    let mut no = ok_verdict(2);
    no["supported"] = json!(false);
    let j = Llm::judge(vec![Answer::Value(
        json!({"verdicts": [edited, no, ok_verdict(3)],
        "points": [{"quote": "x", "en": "An added point.", "zh": "新增"}]}),
    )]);
    finish(&ts, &MemStore::default(), &w, &j, NT).await;
    let row = ts.summary(NT).unwrap();
    let points: Vec<Point> = serde_json::from_str(row.points.as_deref().unwrap()).unwrap();
    assert_eq!(points.len(), 1);
    assert_eq!(points[0].en, EN);
    let rec = record(&ts, NT);
    assert!(rec.points[0].passed && !rec.points[1].passed);
    assert_eq!(rec.points.len(), 2);
}

#[tokio::test]
async fn with_one_call_left_nothing_starts_and_the_cap_is_alerted_once() {
    let ts = world();
    ts.kv
        .borrow_mut()
        .insert("track_summary_calls:2026-12".into(), "59".into());
    let alerts = MemStore::default();
    let w = Llm::writer(vec![]);
    let j = Llm::judge(vec![]);
    for _ in 0..2 {
        let t = run(&ts, &alerts, &w, &j).await;
        assert!(
            t.line.starts_with(
                "track:summary: fewer than 2 calls left (monthly cap of 60 calls); skipped"
            ),
            "{}",
            t.line
        );
        assert!(!t.follow_up);
    }
    assert!(ts.summary(NT).is_none());
    assert_eq!(calls_used(&ts).as_deref(), Some("59"));
    {
        let a = alerts.alerts.borrow();
        assert_eq!(a.len(), 1);
        assert_eq!(a[0].0, "track-summary-cap:2026-12");
        assert_eq!(a[0].1, "warn");
    }
    // An unreadable count reads as the cap reached.
    ts.kv
        .borrow_mut()
        .insert("track_summary_calls:2026-12".into(), "many".into());
    assert!(run(&ts, &alerts, &w, &j).await.line.contains("skipped"));
}

/// A judge retry the cap refuses waits for next month with its checked
/// points kept; it counts no try (review nit 14).
#[tokio::test]
async fn a_try_stopped_by_the_cap_counts_no_attempt() {
    let ts = world();
    ts.kv
        .borrow_mut()
        .insert("track_summary_calls:2026-12".into(), "58".into());
    let alerts = MemStore::default();
    let w = Llm::writer(vec![Answer::Value(json!({"points": [nvda_point()]}))]);
    let j = Llm::judge(vec![text_after_json(), verdicts(&[1])]);
    run(&ts, &alerts, &w, &j).await;
    run(&ts, &alerts, &w, &j).await;
    for k in 0..2 {
        let t = run(&ts, &alerts, &w, &j).await;
        let want = format!(
            "{}: the judge waits (monthly cap of 60 calls); skipped",
            label()
        );
        assert!(t.line.starts_with(&want), "{}", t.line);
        assert_eq!(
            t.line.ends_with("; alerted track-summary-cap:2026-12"),
            k == 0
        );
        assert!(!t.follow_up);
    }
    let row = ts.summary(NT).unwrap();
    assert_eq!((row.attempts, row.calls), (1, 2));
    let rec = record(&ts, NT);
    assert_eq!((rec.stage, rec.judge_tries), (Stage::Checked, 1));
    assert_eq!(calls_used(&ts).as_deref(), Some("60"));
    // Next month the judge is called on the same checked points.
    let jan: DateTime<Utc> = "2027-01-04T15:00:00Z".parse().unwrap();
    let t = summary_tick(jan, &ts, &alerts, &w, &j, &cfg())
        .await
        .unwrap();
    assert!(
        t.line
            .contains(": passed, 1 of 1 points passed, 3 model calls; try 1 of 3"),
        "{}",
        t.line
    );
    assert_eq!(j.calls.get(), 2);
}

#[tokio::test]
async fn a_try_is_counted_before_the_writer_call_and_given_up_after_three() {
    let ts = world();
    let alerts = MemStore::default();
    let j = Llm::judge(vec![]);
    // Two tries killed during the writer call: each counted, with its call.
    for k in 1..=2 {
        assert!(killed(&ts, &alerts, &Llm::writer(vec![Answer::Hang]), &j));
        let row = ts.summary(NT).unwrap();
        assert_eq!(
            (row.state.as_str(), row.attempts, row.calls),
            ("pending", k, k)
        );
        let rec = record(&ts, NT);
        assert_eq!((rec.stage, rec.calls, rec.attempt), (Stage::Write, 1, k));
    }
    // The third fails: given up, one alert.
    let w = Llm::writer(vec![Answer::Fail(ProviderError::Http(529))]);
    let t = run(&ts, &alerts, &w, &j).await;
    assert!(t.line.contains(": failed, 0 of 0 points passed, 1 model calls; try 3 of 3; alerted track-summary-failed:0001045810-26-000095"), "{}", t.line);
    assert!(t.follow_up, "the 8-K waits");
    let row = ts.summary(NT).unwrap();
    assert_eq!(
        (row.state.as_str(), row.attempts, row.calls),
        ("failed", 3, 3)
    );
    let rec = record(&ts, NT);
    assert!(rec.writer_error.unwrap().contains("http status 529"));
    assert_eq!(
        rec.earlier,
        [
            "try 1: the writer call never returned",
            "try 2: the writer call never returned"
        ]
    );
    {
        let a = alerts.alerts.borrow();
        assert_eq!(a.len(), 1);
        assert_eq!(a[0].0, format!("track-summary-failed:{NT}"));
    }
    // The next message goes on to the 8-K.
    let w = Llm::writer(vec![Answer::Value(json!({"nothing": "x"}))]);
    assert!(run(&ts, &alerts, &w, &j).await.line.contains(K8));

    // Three tries all killed: the next message gives up without a call.
    let ts = world();
    let alerts = MemStore::default();
    for _ in 0..3 {
        assert!(killed(&ts, &alerts, &Llm::writer(vec![Answer::Hang]), &j));
    }
    let t = run(&ts, &alerts, &Llm::writer(vec![]), &j).await;
    assert!(
        t.line.ends_with(&format!(
            "given up after 3 tries; alerted track-summary-failed:{NT}"
        )),
        "{}",
        t.line
    );
    assert_eq!(ts.summary(NT).unwrap().state, "failed");
    assert_eq!(record(&ts, NT).attempt, 3);
    assert_eq!(alerts.alerts.borrow().len(), 1);
}

/// The CPU ruling: a message killed right after the writer's reply is
/// stored is redelivered and goes on from the stored reply; the writer is
/// never paid twice.
#[tokio::test]
async fn a_kill_after_the_writer_reply_is_stored_never_repays_it() {
    let ts = world();
    let alerts = MemStore::default();
    *ts.summary_kill_after.borrow_mut() = Some(r#""stage":"replied""#.into());
    let w = Llm::writer(vec![Answer::Value(json!({"points": [nvda_point()]}))]);
    assert!(killed(&ts, &alerts, &w, &Llm::judge(vec![])));
    let row = ts.summary(NT).unwrap();
    assert_eq!((row.attempts, row.calls), (1, 1));
    assert_eq!(record(&ts, NT).stage, Stage::Replied);
    // Redelivered: checked and judged from the stored reply.
    let t = run(
        &ts,
        &alerts,
        &Llm::writer(vec![]),
        &Llm::judge(vec![verdicts(&[1])]),
    )
    .await;
    assert!(
        t.line
            .contains(": passed, 1 of 1 points passed, 2 model calls"),
        "{}",
        t.line
    );
    assert_eq!(w.calls.get(), 1);
    assert_eq!(calls_used(&ts).as_deref(), Some("2"));
}

/// The same for the judge: killed right after its reply is stored, the next
/// message reads the stored verdicts; the judge is never paid twice.
#[tokio::test]
async fn a_kill_after_the_judge_reply_is_stored_never_repays_it() {
    let ts = world();
    let alerts = MemStore::default();
    let w = Llm::writer(vec![Answer::Value(json!({"points": [nvda_point()]}))]);
    let j = Llm::judge(vec![verdicts(&[1])]);
    run(&ts, &alerts, &w, &j).await;
    *ts.summary_kill_after.borrow_mut() = Some(r#""stage":"judged""#.into());
    assert!(killed(&ts, &alerts, &w, &j));
    let rec = record(&ts, NT);
    assert_eq!((rec.stage, rec.judge_replies.len()), (Stage::Judged, 1));
    let calls_before = ts.calls.get();
    let t = run(&ts, &alerts, &Llm::writer(vec![]), &Llm::judge(vec![])).await;
    assert!(
        t.line
            .contains(": passed, 1 of 1 points passed, 2 model calls"),
        "{}",
        t.line
    );
    // The verdicts alone: the candidates and the final write.
    assert_eq!(ts.calls.get() - calls_before, 2);
    assert_eq!(j.calls.get(), 1);
    assert_eq!(calls_used(&ts).as_deref(), Some("2"));
}

/// Checks killed three times on a stored reply: the filing fails with no
/// other call (a code-only step cannot run forever).
#[tokio::test]
async fn checks_killed_three_times_fail_the_filing_with_no_call() {
    let ts = world();
    let alerts = MemStore::default();
    let w = Llm::writer(vec![Answer::Value(json!({"points": [nvda_point()]}))]);
    let j = Llm::judge(vec![]);
    run(&ts, &alerts, &w, &j).await;
    for k in 1..=3 {
        *ts.summary_kill_after.borrow_mut() = Some(format!("\"check_tries\":{k}"));
        assert!(killed(&ts, &alerts, &w, &j), "{k}");
    }
    let t = run(&ts, &alerts, &w, &j).await;
    assert!(t.line.contains(": failed, 0 of 0 points passed, 1 model calls; try 1 of 3; alerted track-summary-failed:"), "{}", t.line);
    assert_eq!(
        record(&ts, NT).note.as_deref(),
        Some("the code checks never finished on the stored reply")
    );
    assert_eq!(calls_used(&ts).as_deref(), Some("1"));
}

/// The worst case: every judge call killed. 3 writer tries of 1 writer and
/// 2 judge calls each, then `failed`: 9 calls, one a message at most.
#[tokio::test]
async fn a_filing_spends_at_most_nine_calls() {
    let ts = world();
    let alerts = MemStore::default();
    let w = Llm::writer(
        (0..3)
            .map(|_| Answer::Value(json!({"points": [nvda_point()]})))
            .collect(),
    );
    let j = Llm::judge((0..6).map(|_| Answer::Hang).collect());
    let mut messages = 0;
    while ts.summary(NT).is_none_or(|r| r.state == "pending") {
        messages += 1;
        assert!(messages < 30, "the filing never ended");
        let used = calls_used(&ts)
            .unwrap_or_default()
            .parse::<u32>()
            .unwrap_or(0);
        let c = cfg();
        let _ = Box::pin(summary_tick(now(), &ts, &alerts, &w, &j, &c)).now_or_never();
        let after = calls_used(&ts)
            .unwrap_or_default()
            .parse::<u32>()
            .unwrap_or(0);
        assert!(after - used <= 1, "one call a message at most");
    }
    let row = ts.summary(NT).unwrap();
    assert_eq!(
        (row.state.as_str(), row.attempts, row.calls),
        ("failed", 3, 9)
    );
    assert_eq!((w.calls.get(), j.calls.get()), (3, 6));
    assert_eq!(calls_used(&ts).as_deref(), Some("9"));
    assert_eq!(alerts.alerts.borrow().len(), 1);
}

#[tokio::test]
async fn a_notice_first_then_the_newest_within_45_days() {
    let ts = world();
    {
        let mut st = ts.state.borrow_mut();
        // A newer 8-K, one filed 46 days ago, and one with no stored text.
        st.filings
            .push(filing("k-new", "8-K", "2026-12-08", "2026-12-08T21:00:00Z"));
        st.filings
            .push(filing("k-old", "8-K", "2026-10-26", "2026-10-26T21:00:00Z"));
        st.filings.push(filing(
            "k-none",
            "8-K",
            "2026-12-10",
            "2026-12-10T21:00:00Z",
        ));
        st.filings
            .push(filing("q", "10-Q", "2026-12-09", "2026-12-09T21:00:00Z"));
    }
    for acc in ["k-new", "k-old"] {
        ts.texts.borrow_mut().push(TextRow {
            accession: acc.into(),
            ticker: "NVDA".into(),
            body: K8_TEXT.into(),
            body_cut: false,
        });
    }
    let alerts = MemStore::default();
    let j = Llm::judge(vec![]);
    let mut order = vec![];
    for _ in 0..10 {
        let w = Llm::writer(vec![Answer::Value(json!({"nothing": "x"}))]);
        let t = run(&ts, &alerts, &w, &j).await;
        if t.line == "track:summary: nothing to summarise" {
            assert!(!t.follow_up);
            break;
        }
        let acc = t.line.split_whitespace().nth(1).unwrap().to_string();
        if t.line.contains(": writer replied") {
            // Its checks come next, before any other filing.
            assert!(t.follow_up);
            order.push(acc);
        } else {
            assert_eq!(order.last(), Some(&acc), "{}", t.line);
            assert!(t.line.contains(": empty"), "{}", t.line);
            assert_eq!(t.follow_up, order.len() < 3, "{}", t.line);
        }
    }
    assert_eq!(order, [NT, "k-new", K8]);
    // 44 days ago is in, 46 is out: on 2026-12-11 the window starts 2026-10-27.
    assert!(ts.summary("k-old").is_none() && ts.summary("k-none").is_none());
}

/// The second review's 30 realistic points over the nine saved documents
/// (2026-12-12): each passes the code checks but the two the checks refuse
/// on purpose ("may buy": the shared advice list, a known limit; a quote
/// after "including whether": the condition backstop) and the one whose
/// Chinese adds a count the English does not state.
#[test]
fn realistic_points_over_the_nine_documents() {
    fn load(file: &str, ticker: &str, form: &str, date: &str) -> SummarySource {
        let html = std::fs::read_to_string(format!(
            "{}/tests/fixtures/{file}",
            env!("CARGO_MANIFEST_DIR")
        ))
        .unwrap();
        let t = notice::text(&html);
        let mut s = SummarySource {
            accession: file.into(),
            ticker: ticker.into(),
            form: form.into(),
            filing_date: date.into(),
            ..Default::default()
        };
        if form.starts_with("NT") {
            let n = notice::read(&t);
            s.text = n.reason.unwrap();
            s.period_end = n.period_end.map(|d| d.to_string());
        } else {
            s.text = crate::track::body::read(&t).text.unwrap();
        }
        s
    }
    fn go(
        out: &mut Vec<(String, Vec<String>)>,
        tag: &str,
        s: &SummarySource,
        name: &str,
        q: &str,
        en: &str,
        zh: &str,
    ) {
        let p = Point {
            quote: q.into(),
            en: en.into(),
            zh: zh.into(),
        };
        out.push((tag.to_string(), check::check(&p, s, name, &[])));
    }
    let mut out = vec![];

    let nt = load(
        "edgar_track_nt10q_nvda.htm",
        "NVDA",
        "NT 10-Q",
        "2026-12-04",
    );
    go(&mut out, "nv1", &nt, "Nvidia", "the Board of Directors of NVIDIA, or the Board, commenced an independent investigation of Jen-Hsun Huang",
       "Nvidia says its board commenced an independent investigation of Jen-Hsun Huang.", "英伟达称，其董事会已对黄仁勋展开独立调查。");
    go(&mut out, "nv2", &nt, "Nvidia", "NVIDIA identified material weaknesses in its internal control over financial reporting",
       "Nvidia says it identified material weaknesses in its internal control over financial reporting.", "英伟达称，公司发现其财务报告内部控制存在重大缺陷。");
    go(&mut out, "nv3", &nt, "Nvidia", "These material weaknesses did not result in a misstatement of NVIDIA’s previously issued historical consolidated financial statements",
       "Nvidia says the material weaknesses did not result in a misstatement of its previously issued financial statements.", "英伟达表示，这些重大缺陷并未导致其此前发布的财务报表出现错报。");
    go(
        &mut out,
        "nv4",
        &nt,
        "Nvidia",
        "intends to file its Form 10-Q within the extension period",
        "Nvidia says it intends to file its Form 10-Q within the extension period.",
        "英伟达表示，公司计划在延期内提交10-Q表格。",
    );
    go(
        &mut out,
        "nv5-whether",
        &nt,
        "Nvidia",
        "related party disclosures may be required",
        "According to the filing, related party disclosures may be required.",
        "文件显示，可能需要披露关联方信息。",
    );
    go(&mut out, "nv6-according", &nt, "Nvidia", "NVIDIA is also re-evaluating and reviewing its disclosures following recent hearings before U.S. Congressional committees",
       "According to the filing, Nvidia is re-evaluating its disclosures following recent hearings before U.S. Congressional committees.", "文件显示，英伟达正在根据近期美国国会委员会听证会重新评估其披露。");
    go(&mut out, "nv7-in-notice", &nt, "Nvidia", "NVIDIA identified material weaknesses in its internal control over financial reporting",
       "In its notice, Nvidia says it identified material weaknesses in its internal control over financial reporting.", "英伟达在通知中称，公司发现其财务报告内部控制存在重大缺陷。");
    go(&mut out, "nv8-said-that", &nt, "Nvidia", "NVIDIA identified material weaknesses in its internal control over financial reporting",
       "Nvidia has disclosed that it identified material weaknesses in its internal control over financial reporting.", "英伟达披露，公司发现其财务报告内部控制存在重大缺陷。");

    let cm = load(
        "edgar_track_nt10q_carmart.htm",
        "CARMART",
        "NT 10-Q",
        "2026-12-11",
    );
    go(&mut out, "cm1", &cm, "America's Car-Mart", "the Company and certain of its subsidiaries filed voluntary petitions for relief under chapter 11 of title 11 of the United States Code",
       "America's Car-Mart says the company and certain of its subsidiaries filed voluntary petitions for relief under chapter 11 of title 11 of the United States Code.", "America's Car-Mart称，公司及其部分子公司已根据美国法典第11篇第11章申请破产保护。");
    go(&mut out, "cm2", &cm, "America's Car-Mart", "the Company can provide no assurance as to when the Form 10-Q will be filed",
       "America's Car-Mart says it can provide no assurance as to when the Form 10-Q will be filed.", "America's Car-Mart表示，公司无法保证何时提交10-Q表格。");
    go(&mut out, "cm3", &cm, "America's Car-Mart", "the Company has not completed certain accounting analyses for the quarter ended October 31, 2026",
       "The company says it has not completed certain accounting analyses for the quarter ended October 31, 2026.", "America's Car-Mart称，公司尚未完成截至2026年10月31日季度的部分会计分析。");

    let hk = load(
        "edgar_track_nt10q_huckleberry.htm",
        "HUCKLEBERRY",
        "NT 10-Q",
        "2026-12-10",
    );
    go(&mut out, "hk1", &hk, "Huckleberry.ai", "The Company currently expects to file the Quarterly Report within the extension period of five calendar days",
       "Huckleberry.ai says it expects to file the Quarterly Report within the extension period of five calendar days.", "Huckleberry.ai表示，公司预计将在五个日历日的延期内提交季度报告。");
    go(&mut out, "hk2", &hk, "Huckleberry.ai", "accounting for the Company’s sale of assets to Progress Software Corporation that closed on September 22, 2026",
       "Huckleberry.ai says it needs time for accounting for its sale of assets to Progress Software Corporation that closed on September 22, 2026.", "Huckleberry.ai称，公司需要时间完成其于2026年9月22日完成的向Progress Software出售资产的会计处理。");

    let op = load(
        "edgar_track_nt10q_oceanpower.htm",
        "OCEANPOWER",
        "NT 10-Q",
        "2026-12-11",
    );
    go(&mut out, "op1", &op, "Ocean Power Technologies", "The 10-Q will be filed no later than the fifth calendar day following the prescribed due date",
       "Ocean Power Technologies says its 10-Q will be filed no later than the fifth calendar day following the prescribed due date.", "Ocean Power Technologies表示，10-Q将不迟于规定截止日期后的第五个日历日提交。");
    let mm = load(
        "edgar_track_nt10q_magmagna.htm",
        "MAGMAGNA",
        "NT 10-Q",
        "2026-12-11",
    );
    go(&mut out, "mm1", &mm, "Mag Magna", "due to difficulties finalizing the materials required to complete the preparation of the financial statements",
       "Mag Magna says the report was late due to difficulties finalizing the materials required to complete the preparation of the financial statements.", "Mag Magna称，由于在最终确定编制财务报表所需材料方面存在困难，报告未能按时提交。");

    let k8 = load("edgar_track_8k_nvda_502.htm", "NVDA", "8-K", "2026-12-09");
    go(&mut out, "k1", &k8, "Nvidia", "Jen-Hsun Huang, the Company’s President and Chief Executive Officer, resigned on November 11, 2026 due to his violations of the Company’s Code of Conduct",
       "Nvidia says Jen-Hsun Huang resigned on November 11, 2026 due to his violations of the company's Code of Conduct.", "英伟达称，黄仁勋因违反公司行为准则于2026年11月11日辞职。");
    go(&mut out, "k2", &k8, "Nvidia", "Mr. Huang forfeited all equity awards that were unvested, valued at approximately $189 million",
       "Nvidia says Mr. Huang forfeited all unvested equity awards, valued at approximately $189 million.", "英伟达称，黄仁勋放弃了价值约1.89亿美元的全部未归属股权奖励。");
    go(
        &mut out,
        "k3",
        &k8,
        "Nvidia",
        "reduce his annual base salary to $1",
        "Nvidia says the committee and Mr. Huang agreed to reduce his annual base salary to $1.",
        "英伟达称，薪酬委员会与黄仁勋同意将其年度基本工资降至1美元。",
    );
    go(
        &mut out,
        "k4",
        &k8,
        "Nvidia",
        "Ms. Kress would also receive (i) a cash stipend of $250,000",
        "Nvidia says Ms. Kress will receive a cash stipend of $250,000.",
        "英伟达称，Kress将获得25万美元的现金津贴。",
    );
    go(&mut out, "k5-two-year", &k8, "Nvidia", "vesting quarterly over a two-year period, subject to the executive officer’s continuous service",
       "Nvidia says the retention awards vest quarterly over a two-year period.", "英伟达称，留任奖励在两年内按季度归属。");
    let sp = load("edgar_track_8k_spcx_203.htm", "SPCX", "8-K", "2026-12-04");
    go(&mut out, "sp1", &sp, "SpaceX", "the Lessor will purchase for an aggregate purchase price of up to approximately $51.3 billion",
       "SpaceX says the lessor will purchase the equipment for an aggregate purchase price of up to approximately $51.3 billion.", "SpaceX称，出租方将以最高约513亿美元的总价购买设备。");
    go(&mut out, "sp2", &sp, "SpaceX", "an interest component accruing at a weighted-average rate of approximately 8.28% over the term of the Leases",
       "SpaceX says rent includes an interest component accruing at a weighted-average rate of approximately 8.28%.", "SpaceX称，租金包含按约8.28%加权平均利率计提的利息部分。");
    go(
        &mut out,
        "sp3",
        &sp,
        "SpaceX",
        "a separate schedule under the applicable Lease with a term of approximately five years",
        "SpaceX says each tranche has a lease term of approximately five years.",
        "SpaceX称，每批设备的租期约为五年。",
    );
    go(&mut out, "sp4-may", &sp, "SpaceX", "the Company may buy the related Equipment for nominal consideration",
       "SpaceX says that at the end of each lease the company may buy the related equipment for nominal consideration.", "SpaceX称，每份租约到期时公司可以象征性对价购买相关设备。");
    go(&mut out, "sp5-name-paren", &sp, "SpaceX", "Space Exploration Technologies Corp. (the \"Company\") entered into a binding commitment letter",
       "SpaceX says it entered into a binding commitment letter.", "SpaceX称，公司签订了一份具有约束力的承诺函。");
    go(&mut out, "sp6-one-nineteenth", &sp, "SpaceX", "an amount equal to one-nineteenth of the financed cost of the applicable tranche",
       "SpaceX says rent generally consists of an amount equal to one-nineteenth of the financed cost of the applicable tranche.", "SpaceX称，租金一般为适用批次融资成本的十九分之一。");
    let ts = load("edgar_track_8k_tsla_801.htm", "TSLA", "8-K", "2026-12-07");
    go(&mut out, "ts1-liangjia", &ts, "Tesla", "the companies have terminated discussions regarding a potential business combination",
       "Tesla says the companies have terminated discussions regarding a potential business combination.", "特斯拉称，两家公司已终止有关潜在业务合并的讨论。");
    go(
        &mut out,
        "ts2",
        &ts,
        "Tesla",
        "the Tesla Special Committee has been dissolved",
        "According to the filing, the Tesla Special Committee has been dissolved.",
        "文件显示，特斯拉特别委员会已解散。",
    );
    go(
        &mut out,
        "ts3-inc-says",
        &ts,
        "Tesla",
        "the Tesla Special Committee has been dissolved",
        "Tesla, Inc. says its special committee has been dissolved.",
        "特斯拉表示，其特别委员会已解散。",
    );
    go(
        &mut out,
        "ts4-close-quote",
        &ts,
        "Tesla",
        "had formed a special committee (the “Tesla Special Committee”)",
        "Tesla says its board had formed a special committee.",
        "特斯拉称，其董事会此前成立了一个特别委员会。",
    );
    let ts = load("edgar_track_8k_tsla_801.htm", "TSLA", "8-K", "2026-12-07");
    go(&mut out, "ts1-both", &ts, "Tesla", "the companies have terminated discussions regarding a potential business combination",
       "Tesla says both companies have terminated discussions regarding a potential business combination.", "特斯拉称，两家公司已终止有关潜在业务合并的讨论。");
    go(
        &mut out,
        "ts5-closing",
        &ts,
        "Tesla",
        "the Tesla Special Committee has been dissolved",
        "The Tesla Special Committee has been dissolved, the company says.",
        "特斯拉表示，其特别委员会已解散。",
    );
    go(
        &mut out,
        "ts6-closing-according",
        &ts,
        "Tesla",
        "the Tesla Special Committee has been dissolved",
        "The Tesla Special Committee has been dissolved, according to the filing.",
        "文件显示，特斯拉特别委员会已解散。",
    );
    let refused: Vec<&str> = out
        .iter()
        .filter(|(_, r)| !r.is_empty())
        .map(|(t, _)| t.as_str())
        .collect();
    assert_eq!(
        refused,
        ["nv5-whether", "sp4-may", "ts1-liangjia"],
        "{:#?}",
        out.iter()
            .filter(|(_, r)| !r.is_empty())
            .collect::<Vec<_>>()
    );
    let why = |tag: &str| out.iter().find(|(t, _)| t == tag).unwrap().1.join(" | ");
    assert!(
        why("nv5-whether").contains("\"whether\" just before it"),
        "{}",
        why("nv5-whether")
    );
    assert!(
        why("sp4-may").contains("refused wording"),
        "{}",
        why("sp4-may")
    );
    assert!(
        why("ts1-liangjia").contains("zh: counts the English sentence does not state: 两家"),
        "{}",
        why("ts1-liangjia")
    );
    assert!(out.len() >= 33);
}

/// Runs in a child process (`each_stage_compiles_only_what_it_warmed`),
/// where no other test has compiled anything yet.
#[test]
fn warm_probe() {
    let Ok(stage) = std::env::var("SUMMARY_WARM_PROBE") else {
        return;
    };
    let compiled = crate::insight::compiled;
    let k8 = SummarySource {
        ticker: "NVDA".into(),
        form: "8-K".into(),
        items: "5.02".into(),
        filing_date: "2026-12-01".into(),
        text: K8_TEXT.into(),
        ..Default::default()
    };
    let point = serde_json::from_value::<Point>(nvda_point()).unwrap();
    match stage.as_str() {
        "write" | "judge" => {
            // Prompts, the stored replies' JSON reads and the verdicts: no
            // pattern at all.
            write::prompt(&k8, "Nvidia");
            write::parse(&json!({"points": [nvda_point()]})).unwrap();
            judge::prompt(&k8, "Nvidia", &[point]);
            let mut rec = Record::new(&k8, &cfg());
            rec.points.push(PointRecord {
                point: Some(serde_json::from_value(nvda_point()).unwrap()),
                ..Default::default()
            });
            let v = judge::parse(&json!({"verdicts": [ok_verdict(1)]}), 1).unwrap();
            apply_verdicts(&mut rec, &[0], v);
            assert_eq!(compiled(), 0, "the {stage} stage compiled a pattern");
        }
        "check" => {
            let nt = SummarySource {
                ticker: "NVDA".into(),
                form: "NT 10-Q".into(),
                filing_date: "2026-12-04".into(),
                period_end: Some("2026-10-25".into()),
                text: nvda_reason(),
                ..Default::default()
            };
            warm_check();
            let c0 = compiled();
            let lines = [
                (EN, ZH),
                (
                    "Nvidia says it expects to file by December 9, 2026, for fiscal 2027 Q3.",
                    "英伟达表示，预计于2026年12月9日前提交2027财年第三季度报告，涉及两名高管。",
                ),
                (
                    "NVDA reported revenue of $57.0 billion, up 62%, and will buy back shares.",
                    "文件显示，营收为570亿美元，增长62%，建议买入，股价将上涨。",
                ),
                (
                    "According to the filing, three directors left last month.",
                    "英伟达称，三名董事上月离职，金额为5百万美元。",
                ),
            ];
            let mut n = 0;
            for src in [&nt, &k8] {
                for (en, zh) in lines {
                    let p = Point {
                        quote: QUOTE.into(),
                        en: en.into(),
                        zh: zh.into(),
                    };
                    check::check(&p, src, "Nvidia", &[]);
                    let p = Point {
                        quote: "the company appointed a new Chief Financial Officer".into(),
                        en: en.into(),
                        zh: zh.into(),
                    };
                    check::check(&p, src, "Nvidia", &[QUOTE]);
                    n += 2;
                }
            }
            assert!(n >= 16);
            assert_eq!(
                compiled(),
                c0,
                "the check stage compiled a pattern its warm missed"
            );
        }
        other => panic!("unknown stage {other}"),
    }
}

/// Each stage, in a fresh process: the check stage's `warm_check` compiles
/// every pattern its checks use (none after it, so the judge call it pays
/// for comes after all compiling), and the write, judge and verdict stages
/// compile none.
#[test]
fn each_stage_compiles_only_what_it_warmed() {
    let exe = std::env::current_exe().unwrap();
    for s in ["write", "check", "judge"] {
        let out = std::process::Command::new(&exe)
            .args([
                "--exact",
                "track::summary::tests::warm_probe",
                "--test-threads=1",
            ])
            .env("SUMMARY_WARM_PROBE", s)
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

#[tokio::test]
async fn before_migration_0011_nothing_runs() {
    let ts = MemTrackStore {
        summary_fail: Some(
            "summary_candidates: D1_ERROR: no such table: tracked_summaries: SQLITE_ERROR".into(),
        ),
        ..world()
    };
    let w = Llm::writer(vec![]);
    let t = run(&ts, &MemStore::default(), &w, &Llm::judge(vec![])).await;
    assert_eq!(
        t.line,
        "track:summary: tables missing (apply migration 0011); skipped"
    );
    assert!(!t.follow_up);
    assert_eq!(ts.calls.get(), 1);
    // Any other store error is returned.
    let ts = MemTrackStore {
        summary_fail: Some("D1_ERROR: network".into()),
        ..world()
    };
    assert!(summary_tick(
        now(),
        &ts,
        &MemStore::default(),
        &w,
        &Llm::judge(vec![]),
        &cfg()
    )
    .await
    .is_err());
}

#[tokio::test]
async fn a_check_queues_a_message_after_a_read_or_once_an_hour() {
    let es = crate::earnings::store::MemEarningsStore::new(std::rc::Rc::new(MemStore::default()));
    let t = now();
    // A read document always; nothing is read for it.
    assert!(queue_due(true, &es, t).await.unwrap());
    assert_eq!(es.calls.get(), 0);
    // Never queued, an unreadable mark or one from the future: due.
    assert!(queue_due(false, &es, t).await.unwrap());
    for v in ["soon".to_string(), iso(t + Duration::minutes(5))] {
        es.kv.borrow_mut().insert(KV_QUEUED.into(), v);
        assert!(queue_due(false, &es, t).await.unwrap());
    }
    es.kv
        .borrow_mut()
        .insert(KV_QUEUED.into(), iso(t - Duration::minutes(59)));
    assert!(!queue_due(false, &es, t).await.unwrap());
    es.kv
        .borrow_mut()
        .insert(KV_QUEUED.into(), iso(t - Duration::minutes(60)));
    assert!(queue_due(false, &es, t).await.unwrap());
}

/// TRACK_SUMMARY_MODE is "shadow" (Rick, 2026-12-14) or off, never another
/// value: nothing here shows a summary to a reader. The cap is written out.
#[test]
fn the_worker_runs_summaries_in_shadow_at_most() {
    let toml = include_str!("../../../../generator/wrangler.toml");
    let set = |name: &str| -> Vec<&str> {
        toml.lines()
            .map(str::trim)
            .filter(|l| l.starts_with(name))
            .collect()
    };
    for l in set("TRACK_SUMMARY_MODE") {
        assert!(
            l == r#"TRACK_SUMMARY_MODE = "shadow""# || l == r#"TRACK_SUMMARY_MODE = "off""#,
            "{l}"
        );
    }
    if !set("TRACK_SUMMARY_MODE").is_empty() {
        let caps = set("TRACK_SUMMARY_MONTHLY_CALLS");
        assert_eq!(caps.len(), 1, "set the cap with the mode");
        let value = caps[0].split('"').nth(1).unwrap_or_default();
        assert!(value.parse::<u32>().is_ok_and(|n| n > 0), "{}", caps[0]);
    }
}
