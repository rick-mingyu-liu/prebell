use super::*;
use crate::providers::ProviderError;
use crate::store::MemStore;
use crate::track::notice;
use crate::track::store::{FilingRow, MemTrackStore, NoticeRow, TextRow};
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
fn record(ts: &MemTrackStore, acc: &str) -> Record {
    serde_json::from_str(&ts.summary(acc).unwrap().record).unwrap()
}
fn calls_used(ts: &MemTrackStore) -> Option<String> {
    ts.kv.borrow().get("track_summary_calls:2026-12").cloned()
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
/// investigation passes only when it is attributed.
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
    assert!(t.line.contains(&format!("track:summary {NT} (NVDA NT 10-Q of 2026-12-04): passed, 1 of 2 points passed, 2 model calls; try 1 of 3")), "{}", t.line);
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
    assert_eq!(rec.state, State::Passed);
    assert_eq!(
        (rec.writer_version.as_str(), rec.judge_version.as_str()),
        ("summary-writer/v1", "summary-judge/v1")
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
    // Candidates, the month's count, the text, the try, two claims, the
    // final write: 7 D1 queries.
    assert_eq!(ts.calls.get(), 7);
    assert!(alerts.alerts.borrow().is_empty());
}

#[tokio::test]
async fn nothing_to_summarise_costs_one_call_and_no_judge() {
    let ts = world();
    let w = Llm::writer(vec![Answer::Value(json!({"nothing": "only an exhibit"}))]);
    let j = Llm::judge(vec![]);
    let t = run(&ts, &MemStore::default(), &w, &j).await;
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
    let t = run(&ts, &MemStore::default(), &w, &j).await;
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
    run(&ts, &MemStore::default(), &w, &j).await;
    let rec = record(&ts, NT);
    assert_eq!(rec.points.len(), 5);
    assert_eq!(
        rec.points[4].refusals,
        ["point 5: more than 4 points; the extras are refused"]
    );
    assert!(rec.points[0].passed);
}

#[tokio::test]
async fn a_malformed_writer_reply_leaves_the_try_unfinished() {
    let ts = world();
    let w = Llm::writer(vec![Answer::Value(json!({"summary": "x"}))]);
    let t = run(&ts, &MemStore::default(), &w, &Llm::judge(vec![])).await;
    assert!(
        t.line.contains(
            ": pending, 0 of 0 points passed, 1 model calls; try 1 of 3; the reply has neither"
        ),
        "{}",
        t.line
    );
    // Tried again by a later message, not at once.
    assert!(!t.follow_up);
    let row = ts.summary(NT).unwrap();
    assert_eq!(
        (row.state.as_str(), row.attempts, row.calls),
        ("pending", 1, 1)
    );
    assert!(record(&ts, NT).writer_reply.is_some());
}

#[tokio::test]
async fn a_judge_reply_with_text_after_its_json_is_retried_once() {
    let ts = world();
    let w = Llm::writer(vec![Answer::Value(json!({"points": [nvda_point()]}))]);
    let j = Llm::judge(vec![text_after_json(), verdicts(&[1])]);
    let t = run(&ts, &MemStore::default(), &w, &j).await;
    assert!(
        t.line
            .contains(": passed, 1 of 1 points passed, 3 model calls"),
        "{}",
        t.line
    );
    let rec = record(&ts, NT);
    assert_eq!(rec.judge_errors.len(), 1);
    assert!(rec.judge_errors[0].contains("text after the JSON object"));
    assert_eq!(calls_used(&ts).as_deref(), Some("3"));

    // Twice unreadable: the try did not finish, nothing passed.
    let ts = world();
    let w = Llm::writer(vec![Answer::Value(json!({"points": [nvda_point()]}))]);
    let j = Llm::judge(vec![text_after_json(), Answer::Value(json!({"ok": true}))]);
    let t = run(&ts, &MemStore::default(), &w, &j).await;
    assert!(
        t.line
            .contains(": pending, 0 of 1 points passed, 3 model calls"),
        "{}",
        t.line
    );
    let row = ts.summary(NT).unwrap();
    assert_eq!((row.state.as_str(), row.points), ("pending", None));
    assert_eq!(record(&ts, NT).judge_errors.len(), 2);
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
    run(&ts, &MemStore::default(), &w, &j).await;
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
                "track:summary: fewer than 2 of the monthly cap of 60 calls left; skipped"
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

#[tokio::test]
async fn a_try_is_counted_before_the_writer_call_and_given_up_after_three() {
    let ts = world();
    let alerts = MemStore::default();
    let j = Llm::judge(vec![]);
    // Two tries killed during the writer call: each counted.
    for k in 1..=2 {
        let w = Llm::writer(vec![Answer::Hang]);
        let c = cfg();
        let f = summary_tick(now(), &ts, &alerts, &w, &j, &c);
        assert!(Box::pin(f).now_or_never().is_none());
        let row = ts.summary(NT).unwrap();
        assert_eq!((row.state.as_str(), row.attempts), ("pending", k));
        assert_eq!(record(&ts, NT).note.as_deref(), Some("try started"));
    }
    // The third fails: given up, one alert.
    let w = Llm::writer(vec![Answer::Fail(ProviderError::Http(529))]);
    let t = run(&ts, &alerts, &w, &j).await;
    assert!(t.line.contains(": failed, 0 of 0 points passed, 1 model calls; try 3 of 3; alerted track-summary-failed:0001045810-26-000095"), "{}", t.line);
    assert!(t.follow_up, "the 8-K waits");
    let row = ts.summary(NT).unwrap();
    assert_eq!((row.state.as_str(), row.attempts), ("failed", 3));
    assert!(record(&ts, NT)
        .writer_error
        .unwrap()
        .contains("http status 529"));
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
        let w = Llm::writer(vec![Answer::Hang]);
        let c = cfg();
        let f = summary_tick(now(), &ts, &alerts, &w, &j, &c);
        assert!(Box::pin(f).now_or_never().is_none());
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
    // Its record keeps the last try's.
    assert_eq!(record(&ts, NT).attempt, 3);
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
    loop {
        let w = Llm::writer(vec![Answer::Value(json!({"nothing": "x"}))]);
        let t = run(&ts, &alerts, &w, &j).await;
        if t.line == "track:summary: nothing to summarise" {
            assert!(!t.follow_up);
            break;
        }
        order.push(t.line.split_whitespace().nth(1).unwrap().to_string());
        assert_eq!(t.follow_up, order.len() < 3, "{}", t.line);
    }
    assert_eq!(order, [NT, "k-new", K8]);
    // 44 days ago is in, 46 is out: on 2026-12-11 the window starts 2026-10-27.
    assert!(ts.summary("k-old").is_none() && ts.summary("k-none").is_none());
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

/// TRACK_SUMMARY_MODE ships unset (off): turning it to shadow is Rick's call.
#[test]
fn the_worker_ships_with_summaries_off() {
    let toml = include_str!("../../../../generator/wrangler.toml");
    assert!(
        toml.lines()
            .all(|l| !l.trim_start().starts_with("TRACK_SUMMARY_MODE")),
        "TRACK_SUMMARY_MODE must not be set"
    );
    assert!(toml.contains("# TRACK_SUMMARY_MODE"));
}
