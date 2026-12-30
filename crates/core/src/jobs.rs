//! Runs one queue message. A content or earnings job whose providers cannot
//! be built (a bad `LLM_PROVIDER` or `LLM_EFFORT`, a placeholder
//! `SEC_CONTACT`) never reaches its tick, so no run row exists and `skip`
//! never alerts: the config error alerts instead, once per job per ET date.

use async_trait::async_trait;
use chrono::{DateTime, Utc};

use crate::clock::et;
use crate::cover::card::wants_card;
use crate::earnings::store::EarningsStore;
use crate::insight::step::{self, Mode, Tick};
use crate::run::TickOutcome;
use crate::schedule::{ContentJob, EarningsStep, JobKind};
use crate::store::Store;
use crate::track::{figures, summary};

/// What the Worker supplies to run a job.
#[async_trait(?Send)]
pub trait JobRunner {
    /// Builds the providers for `job` (per call, so one bad config fails
    /// only the jobs that need it) and ticks it. `Err` is a config error
    /// whose text must already be free of secret values (see `redact`).
    async fn content(&self, job: ContentJob) -> Result<TickOutcome, String>;
    /// One earnings step. `Ok` is a log line and whether the step put a
    /// post live; `Err` is a config error, as for `content`.
    async fn earnings(&self, step: EarningsStep) -> Result<(String, bool), String>;
    /// One `cards` job (`cover::card::cards_tick`). `Ok` is a log line; `Err`
    /// a store or render error, logged and left for the next firing.
    async fn cards(&self) -> Result<String, String>;
    /// Sends a `cards` message now, so a post that just went live gets its
    /// share card within seconds instead of at the next firing.
    async fn queue_cards(&self) -> Result<(), String>;
    /// The raw `INSIGHTS_MODE` setting (`None` when unset). No I/O: with the
    /// mode off nothing else of the insight step runs.
    fn insights_mode(&self) -> Option<String>;
    /// One `insight` message in shadow mode (`insight::step::insight_tick`).
    async fn insight(&self) -> Result<Tick, InsightError>;
    /// Sends an `insight` message now.
    async fn queue_insight(&self) -> Result<(), String>;
    /// The raw `TRACK_SUMMARY_MODE` setting (`None` when unset). No I/O:
    /// with the mode off nothing else of the summary step runs.
    fn track_summary_mode(&self) -> Option<String>;
    /// One `track:summary` message in shadow mode
    /// (`track::summary::summary_tick`).
    async fn track_summary(&self) -> Result<Tick, InsightError>;
    /// Sends a `track:summary` message now.
    async fn queue_track_summary(&self) -> Result<(), String>;
    /// Whether report figures are on (`track::figures::enabled` over the raw
    /// settings). No I/O: off, nothing else of the figures step runs.
    fn track_figures_on(&self) -> bool;
    /// Sends a `track:figures` message now.
    async fn queue_track_figures(&self) -> Result<(), String>;
}

/// Why an `insight` message did nothing.
#[derive(Debug, Clone, PartialEq)]
pub enum InsightError {
    /// A bad setting (`INSIGHT_*_PROVIDER`, `INSIGHT_MONTHLY_CALLS`):
    /// alerted once per ET day under `config:insight:<date>`.
    Config(String),
    /// A store error: logged, never alerted; a later message tries again.
    Failed(String),
}

/// `line`, after queueing a `cards` message when `published`.
async fn queue_card_if(runner: &dyn JobRunner, published: bool, line: String) -> String {
    if !published {
        return line;
    }
    match runner.queue_cards().await {
        Ok(()) => format!("{line}; card queued"),
        Err(e) => format!("{line}; card queue failed: {e}"),
    }
}

/// `line`, after queueing an `insight` message when a brief, update or
/// recap was `published` and `INSIGHTS_MODE` is shadow. Off sends nothing;
/// a bad mode is alerted (once per ET day) and sends nothing.
async fn queue_insight_if(
    now: DateTime<Utc>,
    runner: &dyn JobRunner,
    store: &dyn Store,
    published: bool,
    line: String,
) -> String {
    if !published {
        return line;
    }
    match step::mode(runner.insights_mode().as_deref()) {
        Ok(Mode::Off) => line,
        Ok(Mode::Shadow) => match runner.queue_insight().await {
            Ok(()) => format!("{line}; insight queued"),
            Err(e) => format!("{line}; insight queue failed: {e}"),
        },
        Err(e) => format!("{line}; {}", config_error(now, "insight", &e, store).await),
    }
}

/// One `insight` message: nothing at all while the mode is off.
async fn insight_job(
    now: DateTime<Utc>,
    job: &str,
    store: &dyn Store,
    runner: &dyn JobRunner,
) -> Result<String, String> {
    match step::mode(runner.insights_mode().as_deref()) {
        Ok(Mode::Off) => Ok(format!("job {job}: INSIGHTS_MODE is off; skipped")),
        Err(e) => Err(config_error(now, "insight", &e, store).await),
        Ok(Mode::Shadow) => match runner.insight().await {
            Ok(t) if t.follow_up => Ok(match runner.queue_insight().await {
                Ok(()) => format!("job {job}: {}; queued", t.line),
                Err(e) => format!("job {job}: {}; queue failed: {e}", t.line),
            }),
            Ok(t) => Ok(format!("job {job}: {}", t.line)),
            Err(InsightError::Config(e)) => Err(config_error(now, "insight", &e, store).await),
            Err(InsightError::Failed(e)) => Err(format!("job {job}: {e}")),
        },
    }
}

/// One `track:summary` message: nothing at all while the mode is off. A
/// message that finished a filing while another waits queues one more and
/// marks it (kv `track_summary_queued`).
async fn track_summary_job(
    now: DateTime<Utc>,
    job: &str,
    store: &dyn Store,
    runner: &dyn JobRunner,
) -> Result<String, String> {
    match summary::mode(runner.track_summary_mode().as_deref()) {
        Ok(Mode::Off) => Ok(format!("job {job}: TRACK_SUMMARY_MODE is off; skipped")),
        Err(e) => Err(config_error(now, "track-summary", &e, store).await),
        Ok(Mode::Shadow) => match runner.track_summary().await {
            Ok(t) if t.follow_up => Ok(format!(
                "job {job}: {}; {}",
                t.line,
                queue_summary(now, runner, store).await
            )),
            Ok(t) => Ok(format!("job {job}: {}", t.line)),
            Err(InsightError::Config(e)) => {
                Err(config_error(now, "track-summary", &e, store).await)
            }
            Err(InsightError::Failed(e)) => Err(format!("job {job}: {e}")),
        },
    }
}

/// Sends a `track:summary` message and marks when; the log note.
async fn queue_summary(now: DateTime<Utc>, runner: &dyn JobRunner, store: &dyn Store) -> String {
    if let Err(e) = runner.queue_track_summary().await {
        return format!("track:summary queue failed: {e}");
    }
    let at = now.to_rfc3339_opts(chrono::SecondsFormat::Secs, true);
    match store.kv_set(summary::KV_QUEUED, &at, &at).await {
        Ok(()) => "track:summary queued".into(),
        Err(e) => format!("track:summary queued; mark failed: {e}"),
    }
}

/// After a `track:check` that ran (`read_doc`: it read a document), the
/// note for its log line: a `track:summary` message queued in shadow mode
/// when `summary::queue_due`. Off is `None`, with no read and no send; a bad
/// mode is alerted once a day (`config:track-summary`) and sends nothing.
pub async fn track_summary_after_check(
    now: DateTime<Utc>,
    runner: &dyn JobRunner,
    store: &dyn Store,
    es: &dyn EarningsStore,
    read_doc: bool,
) -> Option<String> {
    match summary::mode(runner.track_summary_mode().as_deref()) {
        Ok(Mode::Off) => None,
        Err(e) => Some(config_error(now, "track-summary", &e, store).await),
        Ok(Mode::Shadow) => Some(match summary::queue_due(read_doc, es, now).await {
            Ok(true) => queue_summary(now, runner, store).await,
            Ok(false) => "track:summary queued within the hour; not queued".into(),
            Err(e) => format!("track:summary: {e}"),
        }),
    }
}

/// After a `track:check` that ran (`new_report`: it stored a new 10-Q or
/// 10-K), the note for its log line: a `track:figures` message queued and
/// marked (kv `track_figures_queued`) when `figures::queue_due`. Off is
/// `None`, with no read and no send.
pub async fn track_figures_after_check(
    now: DateTime<Utc>,
    runner: &dyn JobRunner,
    es: &dyn EarningsStore,
    new_report: bool,
) -> Option<String> {
    if !runner.track_figures_on() {
        return None;
    }
    match figures::queue_due(new_report, es, now).await {
        Ok(true) => {}
        Ok(false) => return Some("track:figures queued within the hour; not queued".into()),
        Err(e) => return Some(format!("track:figures: {e}")),
    }
    if let Err(e) = runner.queue_track_figures().await {
        return Some(format!("track:figures queue failed: {e}"));
    }
    let at = crate::track::iso(now);
    Some(match es.kv_set(figures::KV_QUEUED, &at, &at).await {
        Ok(()) => "track:figures queued".into(),
        Err(e) => format!("track:figures queued; mark failed: {e}"),
    })
}

/// Alert text is at most this many characters.
const MAX_ALERT_CHARS: usize = 300;

/// One queue message. `Ok` is a log line, `Err` an error log line.
pub async fn run_job(
    now: DateTime<Utc>,
    job: &str,
    store: &dyn Store,
    runner: &dyn JobRunner,
) -> Result<String, String> {
    match JobKind::parse(job) {
        Some(JobKind::Content(c)) => match runner.content(c).await {
            Ok(o) => {
                let published = wants_card(&o);
                let line = queue_card_if(runner, published, format!("job {job}: {o:?}")).await;
                Ok(queue_insight_if(now, runner, store, published, line).await)
            }
            Err(e) => Err(config_error(now, job, &e, store).await),
        },
        Some(JobKind::Earnings(EarningsStep::TrackFigures)) if !runner.track_figures_on() => {
            Ok(format!(
                "job {job}: disabled (TRACK_FIGURES_ENABLED or TRACK_ENABLED is not true); skipped"
            ))
        }
        Some(JobKind::Earnings(step)) => match runner.earnings(step).await {
            Ok((line, published)) => {
                Ok(queue_card_if(runner, published, format!("job {job}: {line}")).await)
            }
            // The events check shares the queue, not the config: its own
            // alert, so it never uses up the earnings one.
            Err(e) if step == EarningsStep::Events => {
                Err(config_error(now, "events", &e, store).await)
            }
            // The digest too: a bad DIGEST_MODE is not an earnings problem.
            Err(e) if step == EarningsStep::Digest => {
                Err(config_error(now, "digest", &e, store).await)
            }
            // IPO watch too: its own key, so the earnings alert stays free.
            Err(e)
                if matches!(
                    step,
                    EarningsStep::IpoCheck | EarningsStep::IpoSweep | EarningsStep::IpoArticle
                ) =>
            {
                Err(config_error(now, "ipo", &e, store).await)
            }
            // The watchlist too.
            Err(e) if step == EarningsStep::TrackCheck => {
                Err(config_error(now, "track", &e, store).await)
            }
            // And its report figures.
            Err(e) if step == EarningsStep::TrackFigures => {
                Err(config_error(now, "track-figures", &e, store).await)
            }
            // One alert per day for every earnings step: they share the config.
            Err(e) => Err(config_error(now, "earnings", &e, store).await),
        },
        Some(JobKind::Cards) => runner
            .cards()
            .await
            .map(|line| format!("job {job}: {line}"))
            .map_err(|e| format!("job {job}: {e}")),
        Some(JobKind::Insight) => insight_job(now, job, store, runner).await,
        Some(JobKind::TrackSummary) => track_summary_job(now, job, store, runner).await,
        None => Err(format!("job {job}: unknown job, dropped")),
    }
}

/// Alerts a config error once per ET day; the error log line.
async fn config_error(now: DateTime<Utc>, job: &str, e: &str, store: &dyn Store) -> String {
    let msg = format!("{job}: config error: {e}");
    let note = match alert_once_today(now, &format!("config:{job}"), "error", &msg, store).await {
        Ok(true) => "alerted",
        Ok(false) => "already alerted today",
        Err(se) => return format!("job {job}: config error: {e}; alert failed: {se}"),
    };
    format!("job {job}: config error ({note}): {e}")
}

/// Adds the `<key>:<ET date>` alert unless it exists, as one line of at most
/// `MAX_ALERT_CHARS` characters. Returns whether it added one.
pub async fn alert_once_today(
    now: DateTime<Utc>,
    key: &str,
    level: &str,
    msg: &str,
    store: &dyn Store,
) -> Result<bool, String> {
    let key = format!("{key}:{}", et(now).format("%Y-%m-%d"));
    if store.has_alert(&key).await? {
        return Ok(false);
    }
    let msg: String = msg
        .chars()
        .map(|c| if c.is_control() { ' ' } else { c })
        .take(MAX_ALERT_CHARS)
        .collect();
    store.add_alert(&key, level, &msg).await?;
    Ok(true)
}

/// `msg` with every non-empty `secrets` value replaced by `[redacted]`.
pub fn redact(msg: &str, secrets: &[&str]) -> String {
    secrets
        .iter()
        .filter(|s| !s.is_empty())
        .fold(msg.to_string(), |m, s| m.replace(s, "[redacted]"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::store::MemStore;
    use std::cell::RefCell;

    const KEY: &str = "sk-ant-api03-SECRETVALUE";

    /// Content jobs fail with `content_err`; counts each call.
    struct FakeRunner {
        content_err: Option<String>,
        content_calls: RefCell<Vec<ContentJob>>,
        earnings_calls: RefCell<Vec<EarningsStep>>,
    }
    thread_local! {
        /// What the next `content` and earnings build return, and the `cards` messages sent.
        static OUTCOME: RefCell<TickOutcome> = const { RefCell::new(TickOutcome::Nothing) };
        static QUEUED: RefCell<usize> = const { RefCell::new(0) };
        /// `INSIGHTS_MODE`, what the next `insight` returns (`None`: it must
        /// not run), and the `insight` messages sent.
        static MODE: RefCell<Option<String>> = const { RefCell::new(None) };
        static INSIGHT: RefCell<Option<Result<Tick, InsightError>>> = const { RefCell::new(None) };
        static QUEUED_INSIGHT: RefCell<usize> = const { RefCell::new(0) };
        /// `TRACK_SUMMARY_MODE`, what the next `track_summary` returns
        /// (`None`: it must not run), and the `track:summary` messages sent.
        static SUMMARY_MODE: RefCell<Option<String>> = const { RefCell::new(None) };
        static SUMMARY: RefCell<Option<Result<Tick, InsightError>>> = const { RefCell::new(None) };
        static QUEUED_SUMMARY: RefCell<usize> = const { RefCell::new(0) };
        /// Whether report figures are on, what sending a `track:figures`
        /// message returns, and the messages sent.
        static FIGURES_ON: RefCell<bool> = const { RefCell::new(false) };
        static FIGURES_SEND: RefCell<Result<(), String>> = const { RefCell::new(Ok(())) };
        static QUEUED_FIGURES: RefCell<usize> = const { RefCell::new(0) };
    }
    #[async_trait(?Send)]
    impl JobRunner for FakeRunner {
        async fn content(&self, job: ContentJob) -> Result<TickOutcome, String> {
            self.content_calls.borrow_mut().push(job);
            match &self.content_err {
                Some(e) => Err(e.clone()),
                None => Ok(OUTCOME.with(|o| o.borrow().clone())),
            }
        }
        async fn earnings(&self, step: EarningsStep) -> Result<(String, bool), String> {
            self.earnings_calls.borrow_mut().push(step);
            let built = step == EarningsStep::Build && OUTCOME.with(|o| wants_card(&o.borrow()));
            match &self.content_err {
                Some(e) => Err(e.clone()),
                None => Ok(("polled".into(), built)),
            }
        }
        async fn cards(&self) -> Result<String, String> {
            match &self.content_err {
                Some(e) => Err(e.clone()),
                None => Ok("no card missing".into()),
            }
        }
        async fn queue_cards(&self) -> Result<(), String> {
            QUEUED.with(|q| *q.borrow_mut() += 1);
            Ok(())
        }
        fn insights_mode(&self) -> Option<String> {
            MODE.with(|m| m.borrow().clone())
        }
        async fn insight(&self) -> Result<Tick, InsightError> {
            INSIGHT
                .with(|i| i.borrow().clone())
                .expect("the insight step must not run")
        }
        async fn queue_insight(&self) -> Result<(), String> {
            QUEUED_INSIGHT.with(|q| *q.borrow_mut() += 1);
            Ok(())
        }
        fn track_summary_mode(&self) -> Option<String> {
            SUMMARY_MODE.with(|m| m.borrow().clone())
        }
        async fn track_summary(&self) -> Result<Tick, InsightError> {
            SUMMARY
                .with(|i| i.borrow().clone())
                .expect("the summary step must not run")
        }
        async fn queue_track_summary(&self) -> Result<(), String> {
            QUEUED_SUMMARY.with(|q| *q.borrow_mut() += 1);
            Ok(())
        }
        fn track_figures_on(&self) -> bool {
            FIGURES_ON.with(|f| *f.borrow())
        }
        async fn queue_track_figures(&self) -> Result<(), String> {
            FIGURES_SEND.with(|f| f.borrow().clone())?;
            QUEUED_FIGURES.with(|q| *q.borrow_mut() += 1);
            Ok(())
        }
    }
    fn set_figures(on: bool) {
        FIGURES_ON.with(|f| *f.borrow_mut() = on);
        FIGURES_SEND.with(|f| *f.borrow_mut() = Ok(()));
        QUEUED_FIGURES.with(|q| *q.borrow_mut() = 0);
    }
    fn queued_figures() -> usize {
        QUEUED_FIGURES.with(|q| *q.borrow())
    }
    fn set_summary(mode: Option<&str>, tick: Option<Result<Tick, InsightError>>) {
        SUMMARY_MODE.with(|x| *x.borrow_mut() = mode.map(String::from));
        SUMMARY.with(|x| *x.borrow_mut() = tick);
        QUEUED_SUMMARY.with(|q| *q.borrow_mut() = 0);
    }
    fn queued_summary() -> usize {
        QUEUED_SUMMARY.with(|q| *q.borrow())
    }
    fn es(base: &std::rc::Rc<MemStore>) -> crate::earnings::store::MemEarningsStore {
        crate::earnings::store::MemEarningsStore::new(base.clone())
    }

    /// `TRACK_SUMMARY_MODE` unset (as shipped) or `off`: a `track:summary`
    /// message runs nothing and reads nothing, and a check queues none and
    /// reads nothing for it, whether it read a document or not.
    #[tokio::test]
    async fn with_summaries_off_nothing_of_them_runs() {
        let now = utc("2026-12-11T15:00:00Z");
        for mode in [None, Some("off")] {
            set_summary(mode, None);
            let base = std::rc::Rc::new(MemStore::default());
            let e = es(&base);
            let r = ok_runner();
            // `track_summary` would panic if the step ran.
            assert_eq!(
                run_job(now, "track:summary", &*base, &r).await,
                Ok("job track:summary: TRACK_SUMMARY_MODE is off; skipped".to_string())
            );
            for read in [true, false] {
                assert_eq!(
                    track_summary_after_check(now, &r, &*base, &e, read).await,
                    None
                );
            }
            assert_eq!(queued_summary(), 0);
            assert_eq!(e.calls.get(), 0);
            assert!(e.kv.borrow().is_empty() && base.kv.borrow().is_empty());
            assert!(base.alerts.borrow().is_empty());
        }
    }

    #[tokio::test]
    async fn a_bad_summary_mode_is_alerted_once_a_day_and_queues_nothing() {
        let now = utc("2026-12-11T15:00:00Z");
        set_summary(Some("on"), None);
        let base = std::rc::Rc::new(MemStore::default());
        let e = es(&base);
        let r = ok_runner();
        let line = run_job(now, "track:summary", &*base, &r).await.unwrap_err();
        assert!(
            line.contains("config error (alerted): unknown TRACK_SUMMARY_MODE: on"),
            "{line}"
        );
        let note = track_summary_after_check(now, &r, &*base, &e, true)
            .await
            .unwrap();
        assert!(note.contains("already alerted today"), "{note}");
        let a = base.alerts.borrow();
        assert_eq!(a.len(), 1);
        assert_eq!(a[0].0, "config:track-summary:2026-12-11");
        assert_eq!(queued_summary(), 0);
        assert_eq!(e.calls.get(), 0);
    }

    #[tokio::test]
    async fn in_shadow_a_check_queues_a_summary_after_a_read_or_hourly() {
        let now = utc("2026-12-11T15:00:00Z");
        set_summary(Some("shadow"), None);
        let base = std::rc::Rc::new(MemStore::default());
        let e = es(&base);
        let r = ok_runner();
        // Never queued: due.
        let note = track_summary_after_check(now, &r, &*base, &e, false).await;
        assert_eq!(note.as_deref(), Some("track:summary queued"));
        assert_eq!(base.kv.borrow()[summary::KV_QUEUED], "2026-12-11T15:00:00Z");
        // The mark is the shared kv row: the earnings store reads it.
        e.kv.borrow_mut()
            .insert(summary::KV_QUEUED.into(), "2026-12-11T15:00:00Z".into());
        let later = utc("2026-12-11T15:30:00Z");
        let note = track_summary_after_check(later, &r, &*base, &e, false).await;
        assert_eq!(
            note.as_deref(),
            Some("track:summary queued within the hour; not queued")
        );
        // A read document queues one whatever the mark.
        let note = track_summary_after_check(later, &r, &*base, &e, true).await;
        assert_eq!(note.as_deref(), Some("track:summary queued"));
        assert_eq!(queued_summary(), 2);
    }

    #[tokio::test]
    async fn in_shadow_a_summary_message_runs_and_queues_the_next_when_one_waits() {
        let now = utc("2026-12-11T15:00:00Z");
        let s = MemStore::default();
        let r = ok_runner();
        set_summary(
            Some("shadow"),
            Some(Ok(Tick {
                line: "a: passed".into(),
                follow_up: true,
            })),
        );
        assert_eq!(
            run_job(now, "track:summary", &s, &r).await,
            Ok("job track:summary: a: passed; track:summary queued".to_string())
        );
        assert_eq!(queued_summary(), 1);
        assert_eq!(s.kv.borrow()[summary::KV_QUEUED], "2026-12-11T15:00:00Z");
        set_summary(
            Some("shadow"),
            Some(Ok(Tick {
                line: "b: pending".into(),
                follow_up: false,
            })),
        );
        assert_eq!(
            run_job(now, "track:summary", &s, &r).await,
            Ok("job track:summary: b: pending".to_string())
        );
        assert_eq!(queued_summary(), 0);
        set_summary(
            Some("shadow"),
            Some(Err(InsightError::Config(
                "unknown TRACK_SUMMARY_JUDGE_PROVIDER: x".into(),
            ))),
        );
        let line = run_job(now, "track:summary", &s, &r).await.unwrap_err();
        assert!(
            line.starts_with("job track-summary: config error (alerted)"),
            "{line}"
        );
        set_summary(
            Some("shadow"),
            Some(Err(InsightError::Failed("d1 down".into()))),
        );
        assert_eq!(
            run_job(now, "track:summary", &s, &r).await,
            Err("job track:summary: d1 down".to_string())
        );
    }

    /// Off: a `track:figures` message never reaches the step, and a check
    /// queues none and reads nothing for it, whether it stored a report or not.
    #[tokio::test]
    async fn with_figures_off_nothing_of_them_runs() {
        let now = utc("2026-12-11T15:00:00Z");
        set_figures(false);
        let base = std::rc::Rc::new(MemStore::default());
        let e = es(&base);
        let r = ok_runner();
        assert_eq!(
            run_job(now, "track:figures", &*base, &r).await,
            Ok(
                "job track:figures: disabled (TRACK_FIGURES_ENABLED or TRACK_ENABLED is not true); skipped"
                    .to_string()
            )
        );
        assert!(r.earnings_calls.borrow().is_empty());
        for new_report in [true, false] {
            assert_eq!(
                track_figures_after_check(now, &r, &e, new_report).await,
                None
            );
        }
        assert_eq!(queued_figures(), 0);
        assert_eq!(e.calls.get(), 0);
        assert!(e.kv.borrow().is_empty() && base.kv.borrow().is_empty());
        assert!(base.alerts.borrow().is_empty());
    }

    #[tokio::test]
    async fn a_check_queues_figures_after_a_new_report_or_hourly() {
        set_figures(true);
        let base = std::rc::Rc::new(MemStore::default());
        let e = es(&base);
        let r = ok_runner();
        let after = |at: &'static str, new_report: bool| {
            let (r, e) = (&r, &e);
            async move {
                track_figures_after_check(utc(at), r, e, new_report)
                    .await
                    .unwrap()
            }
        };
        const QUEUED: &str = "track:figures queued";
        const NOT: &str = "track:figures queued within the hour; not queued";
        // Never queued: due. The mark is written where the next check reads it.
        assert_eq!(after("2026-12-11T15:00:00Z", false).await, QUEUED);
        assert_eq!(e.kv.borrow()[figures::KV_QUEUED], "2026-12-11T15:00:00Z");
        assert_eq!(after("2026-12-11T15:59:59Z", false).await, NOT);
        // A new report queues one whatever the mark, and moves it.
        assert_eq!(after("2026-12-11T15:30:00Z", true).await, QUEUED);
        assert_eq!(after("2026-12-11T16:29:00Z", false).await, NOT);
        assert_eq!(after("2026-12-11T16:30:00Z", false).await, QUEUED);
        assert_eq!(queued_figures(), 3);
        // A send that fails leaves the mark, so the next check tries again.
        FIGURES_SEND.with(|f| *f.borrow_mut() = Err("queue down".into()));
        assert_eq!(
            after("2026-12-11T18:00:00Z", false).await,
            "track:figures queue failed: queue down"
        );
        assert_eq!(e.kv.borrow()[figures::KV_QUEUED], "2026-12-11T16:30:00Z");
        // A store error is a note, never the check's failure.
        *e.fail_kv.borrow_mut() = Some(figures::KV_QUEUED.into());
        let note = after("2026-12-11T18:05:00Z", false).await;
        assert!(note.starts_with("track:figures: d1: kv"), "{note}");
        set_figures(false);
    }

    #[tokio::test]
    async fn a_figures_error_alerts_under_its_own_key() {
        set_figures(true);
        let s = MemStore::default();
        let r = FakeRunner {
            content_err: Some("figure_candidates: D1 down".into()),
            content_calls: RefCell::new(vec![]),
            earnings_calls: RefCell::new(vec![]),
        };
        let now = utc("2026-12-11T15:00:00Z");
        let line = run_job(now, "track:figures", &s, &r).await.unwrap_err();
        assert!(line.contains("track-figures: config error"), "{line}");
        assert_eq!(*r.earnings_calls.borrow(), [EarningsStep::TrackFigures]);
        let keys: Vec<String> = s.alerts.borrow().iter().map(|a| a.0.clone()).collect();
        assert_eq!(keys, ["config:track-figures:2026-12-11"]);
        assert_eq!(
            run_job(now, "track:figures", &s, &ok_runner()).await,
            Ok("job track:figures: polled".to_string())
        );
        set_figures(false);
    }

    fn set_mode(m: Option<&str>) {
        MODE.with(|x| *x.borrow_mut() = m.map(String::from));
    }
    fn queued_insight() -> usize {
        QUEUED_INSIGHT.with(|q| *q.borrow())
    }
    fn ok_runner() -> FakeRunner {
        FakeRunner {
            content_err: None,
            content_calls: RefCell::new(vec![]),
            earnings_calls: RefCell::new(vec![]),
        }
    }

    /// `INSIGHTS_MODE = "off"` (the shipped value) or unset: a publish sends
    /// exactly what it did before (its card), no insight message; an
    /// `insight` message that arrives anyway runs nothing and reads nothing.
    #[tokio::test]
    async fn with_insights_off_nothing_changes() {
        let now = utc("2026-11-17T13:05:00Z");
        for mode in [None, Some("off")] {
            set_mode(mode);
            let s = MemStore::default();
            let r = ok_runner();
            OUTCOME.with(|o| *o.borrow_mut() = TickOutcome::Published);
            QUEUED.with(|q| *q.borrow_mut() = 0);
            for job in ["premarket", "premarket-update", "recap"] {
                assert_eq!(
                    run_job(now, job, &s, &r).await,
                    Ok(format!("job {job}: Published; card queued"))
                );
            }
            assert_eq!(QUEUED.with(|q| *q.borrow()), 3);
            // `insight` would panic if the step ran.
            assert_eq!(
                run_job(now, "insight", &s, &r).await,
                Ok("job insight: INSIGHTS_MODE is off; skipped".to_string())
            );
            assert_eq!(queued_insight(), 0);
            assert!(s.alerts.borrow().is_empty());
            assert!(s.kv.borrow().is_empty() && s.facts.borrow().is_empty());
        }
    }

    #[tokio::test]
    async fn in_shadow_a_published_brief_update_or_recap_queues_its_insight() {
        set_mode(Some("shadow"));
        QUEUED_INSIGHT.with(|q| *q.borrow_mut() = 0);
        let s = MemStore::default();
        let r = ok_runner();
        let now = utc("2026-11-17T13:05:00Z");
        for o in [TickOutcome::Published, TickOutcome::PublishedEnOnly] {
            OUTCOME.with(|x| *x.borrow_mut() = o.clone());
            for job in ["premarket", "premarket-update", "recap"] {
                let line = run_job(now, job, &s, &r).await.unwrap();
                assert!(line.ends_with("; card queued; insight queued"), "{line}");
            }
        }
        assert_eq!(queued_insight(), 6);
        // Nothing published, or an earnings check published: no insight.
        OUTCOME.with(|x| *x.borrow_mut() = TickOutcome::Retrying("en: x".into()));
        run_job(now, "premarket", &s, &r).await.unwrap();
        OUTCOME.with(|x| *x.borrow_mut() = TickOutcome::Published);
        let line = run_job(now, "earnings:build", &s, &r).await.unwrap();
        assert_eq!(line, "job earnings:build: polled; card queued");
        assert_eq!(queued_insight(), 6);
        assert!(s.alerts.borrow().is_empty());
        set_mode(None);
    }

    #[tokio::test]
    async fn a_bad_insights_mode_is_alerted_once_a_day_and_runs_nothing() {
        set_mode(Some("on"));
        QUEUED_INSIGHT.with(|q| *q.borrow_mut() = 0);
        let s = MemStore::default();
        let r = ok_runner();
        let now = utc("2026-11-17T13:05:00Z");
        OUTCOME.with(|x| *x.borrow_mut() = TickOutcome::Published);
        let line = run_job(now, "premarket", &s, &r).await.unwrap();
        assert!(
            line.starts_with(
                "job premarket: Published; card queued; job insight: config error (alerted)"
            ),
            "{line}"
        );
        let err = run_job(now, "insight", &s, &r).await.unwrap_err();
        assert!(
            err.contains("config error (already alerted today)"),
            "{err}"
        );
        assert!(err.contains("unknown INSIGHTS_MODE: on"), "{err}");
        assert_eq!(queued_insight(), 0);
        let alerts = s.alerts.borrow();
        assert_eq!(alerts.len(), 1, "{alerts:?}");
        assert_eq!(alerts[0].0, "config:insight:2026-11-17");
        set_mode(None);
    }

    #[tokio::test]
    async fn an_insight_message_queues_its_judge_and_never_alerts_a_failure() {
        set_mode(Some("shadow"));
        QUEUED_INSIGHT.with(|q| *q.borrow_mut() = 0);
        let s = MemStore::default();
        let r = ok_runner();
        let now = utc("2026-11-17T13:05:00Z");
        let set = |t: Result<Tick, InsightError>| INSIGHT.with(|i| *i.borrow_mut() = Some(t));
        set(Ok(Tick {
            line: "written".into(),
            follow_up: true,
        }));
        assert_eq!(
            run_job(now, "insight", &s, &r).await,
            Ok("job insight: written; queued".to_string())
        );
        set(Ok(Tick {
            line: "judged".into(),
            follow_up: false,
        }));
        assert_eq!(
            run_job(now, "insight", &s, &r).await,
            Ok("job insight: judged".to_string())
        );
        assert_eq!(queued_insight(), 1);
        set(Err(InsightError::Failed("R2 get: down".into())));
        assert_eq!(
            run_job(now, "insight", &s, &r).await,
            Err("job insight: R2 get: down".to_string())
        );
        assert!(s.alerts.borrow().is_empty());
        set(Err(InsightError::Config(
            "unknown INSIGHT_JUDGE_PROVIDER: gpt".into(),
        )));
        let err = run_job(now, "insight", &s, &r).await.unwrap_err();
        assert!(err.contains("insight: config error (alerted)"), "{err}");
        assert!(s.has_alert("config:insight:2026-11-17").await.unwrap());
        INSIGHT.with(|i| *i.borrow_mut() = None);
        set_mode(None);
    }
    /// A runner whose LLM config has `LLM_EFFORT=hgih`, with the error text
    /// redacted the way the Worker does.
    fn bad_effort() -> FakeRunner {
        let raw = format!(
            "parse error: unknown LLM_EFFORT: hgih (use low, medium, high or none); key {KEY}"
        );
        FakeRunner {
            content_err: Some(redact(&raw, &[KEY, ""])),
            content_calls: RefCell::new(vec![]),
            earnings_calls: RefCell::new(vec![]),
        }
    }
    fn utc(s: &str) -> DateTime<Utc> {
        s.parse().unwrap()
    }

    #[tokio::test]
    async fn an_events_error_alerts_under_its_own_key() {
        let s = MemStore::default();
        let r = FakeRunner {
            content_err: Some("events_between: D1 down".into()),
            content_calls: RefCell::new(vec![]),
            earnings_calls: RefCell::new(vec![]),
        };
        let now = utc("2026-11-10T13:35:00Z");
        let line = run_job(now, "events:check", &s, &r).await.unwrap_err();
        assert!(line.contains("events: config error"), "{line}");
        assert!(s.has_alert("config:events:2026-11-10").await.unwrap());
        // The earnings alert is still free for a real earnings config error.
        assert!(!s.has_alert("config:earnings:2026-11-10").await.unwrap());
    }

    #[tokio::test]
    async fn a_digest_error_alerts_under_its_own_key() {
        let s = MemStore::default();
        let r = FakeRunner {
            content_err: Some("unknown DIGEST_MODE: sheduled (use draft or scheduled)".into()),
            content_calls: RefCell::new(vec![]),
            earnings_calls: RefCell::new(vec![]),
        };
        let now = utc("2026-11-13T23:00:00Z");
        let line = run_job(now, "digest", &s, &r).await.unwrap_err();
        assert!(line.contains("digest: config error"), "{line}");
        assert_eq!(*r.earnings_calls.borrow(), [EarningsStep::Digest]);
        assert!(s.has_alert("config:digest:2026-11-13").await.unwrap());
        assert!(!s.has_alert("config:earnings:2026-11-13").await.unwrap());
    }

    #[tokio::test]
    async fn an_ipo_error_alerts_under_its_own_key() {
        let s = MemStore::default();
        let r = FakeRunner {
            content_err: Some("ipo_state: D1 down".into()),
            content_calls: RefCell::new(vec![]),
            earnings_calls: RefCell::new(vec![]),
        };
        let now = utc("2026-11-11T15:00:00Z");
        for job in ["ipo:check", "ipo:sweep", "ipo:article"] {
            let line = run_job(now, job, &s, &r).await.unwrap_err();
            assert!(line.contains("ipo: config error"), "{line}");
        }
        assert_eq!(
            *r.earnings_calls.borrow(),
            [
                EarningsStep::IpoCheck,
                EarningsStep::IpoSweep,
                EarningsStep::IpoArticle
            ]
        );
        // One alert a day for both, apart from the earnings one.
        assert_eq!(s.alerts.borrow().len(), 1);
        assert!(s.has_alert("config:ipo:2026-11-11").await.unwrap());
        assert!(!s.has_alert("config:earnings:2026-11-11").await.unwrap());
    }

    #[tokio::test]
    async fn a_watchlist_error_alerts_under_its_own_key() {
        let s = MemStore::default();
        let r = FakeRunner {
            content_err: Some("track_state: D1 down".into()),
            content_calls: RefCell::new(vec![]),
            earnings_calls: RefCell::new(vec![]),
        };
        let now = utc("2026-12-11T15:00:00Z");
        let line = run_job(now, "track:check", &s, &r).await.unwrap_err();
        assert!(line.contains("track: config error"), "{line}");
        assert_eq!(*r.earnings_calls.borrow(), [EarningsStep::TrackCheck]);
        assert!(s.has_alert("config:track:2026-12-11").await.unwrap());
        assert!(!s.has_alert("config:earnings:2026-12-11").await.unwrap());
    }

    #[tokio::test]
    async fn bad_effort_alerts_once_per_job_per_et_day() {
        let s = MemStore::default();
        let r = bad_effort();
        // 08:30 and 08:35 ET on 2026-10-29.
        for t in ["2026-10-29T12:30:00Z", "2026-10-29T12:35:00Z"] {
            let out = run_job(utc(t), "premarket", &s, &r).await;
            assert!(
                matches!(&out, Err(e) if e.contains("config error")),
                "{out:?}"
            );
        }
        assert_eq!(r.content_calls.borrow().len(), 2);
        {
            let alerts = s.alerts.borrow();
            assert_eq!(alerts.len(), 1, "{alerts:?}");
            let (key, level, msg) = &alerts[0];
            assert_eq!(key, "config:premarket:2026-10-29");
            assert_eq!(level, "error");
            assert!(msg.starts_with("premarket: config error: "), "{msg}");
            assert!(msg.contains("LLM_EFFORT") && msg.contains("hgih"), "{msg}");
            assert!(!msg.contains(KEY) && !msg.contains("SECRET"), "{msg}");
        }
        // The recap job has its own alert; the next ET day alerts again.
        run_job(utc("2026-10-29T20:45:00Z"), "recap", &s, &r)
            .await
            .ok();
        run_job(utc("2026-10-30T12:30:00Z"), "premarket", &s, &r)
            .await
            .ok();
        let keys: Vec<String> = s.alerts.borrow().iter().map(|a| a.0.clone()).collect();
        assert_eq!(
            keys,
            [
                "config:premarket:2026-10-29",
                "config:recap:2026-10-29",
                "config:premarket:2026-10-30"
            ]
        );
    }

    #[tokio::test]
    async fn the_et_date_keys_the_dedupe() {
        // 23:30 ET on 10-29 is 03:30Z on 10-30: still the 10-29 alert.
        let s = MemStore::default();
        let r = bad_effort();
        run_job(utc("2026-10-29T20:00:00Z"), "recap", &s, &r)
            .await
            .ok();
        run_job(utc("2026-10-30T03:30:00Z"), "recap", &s, &r)
            .await
            .ok();
        assert_eq!(s.alerts.borrow().len(), 1);
    }

    #[tokio::test]
    async fn good_config_ticks_without_alerts_and_unknown_job_is_dropped() {
        let s = MemStore::default();
        let r = FakeRunner {
            content_err: None,
            content_calls: RefCell::new(vec![]),
            earnings_calls: RefCell::new(vec![]),
        };
        let now = utc("2026-10-29T12:30:00Z");
        assert_eq!(
            run_job(now, "recap", &s, &r).await,
            Ok("job recap: Nothing".to_string())
        );
        assert_eq!(*r.content_calls.borrow(), [ContentJob::Recap]);
        assert_eq!(
            run_job(now, "nope", &s, &r).await,
            Err("job nope: unknown job, dropped".to_string())
        );
        assert!(s.alerts.borrow().is_empty());
    }

    #[tokio::test]
    async fn earnings_steps_share_one_config_alert_per_day() {
        let s = MemStore::default();
        let r = FakeRunner {
            content_err: Some("SEC_CONTACT is the placeholder".into()),
            content_calls: RefCell::new(vec![]),
            earnings_calls: RefCell::new(vec![]),
        };
        for (t, job) in [
            ("2026-10-29T12:30:00Z", "earnings"),
            ("2026-10-29T12:35:00Z", "earnings:build"),
            ("2026-10-29T12:40:00Z", "earnings:calendar"),
        ] {
            let out = run_job(utc(t), job, &s, &r).await;
            assert!(
                matches!(&out, Err(e) if e.contains("config error")),
                "{out:?}"
            );
        }
        assert_eq!(
            *r.earnings_calls.borrow(),
            [
                EarningsStep::Poll,
                EarningsStep::Build,
                EarningsStep::Calendar
            ]
        );
        let alerts = s.alerts.borrow();
        assert_eq!(alerts.len(), 1, "{alerts:?}");
        assert_eq!(alerts[0].0, "config:earnings:2026-10-29");
        assert!(alerts[0].2.contains("SEC_CONTACT"), "{}", alerts[0].2);
    }

    #[tokio::test]
    async fn earnings_ok_is_a_log_line() {
        let s = MemStore::default();
        let r = FakeRunner {
            content_err: None,
            content_calls: RefCell::new(vec![]),
            earnings_calls: RefCell::new(vec![]),
        };
        let out = run_job(utc("2026-10-29T12:30:00Z"), "earnings", &s, &r).await;
        assert_eq!(out, Ok("job earnings: polled".to_string()));
        assert!(s.alerts.borrow().is_empty());
    }

    #[tokio::test]
    async fn a_publish_queues_its_card_at_once() {
        let s = MemStore::default();
        let r = FakeRunner {
            content_err: None,
            content_calls: RefCell::new(vec![]),
            earnings_calls: RefCell::new(vec![]),
        };
        let now = utc("2026-11-06T13:00:00Z");
        let queued = || QUEUED.with(|q| *q.borrow());
        OUTCOME.with(|o| *o.borrow_mut() = TickOutcome::Published);
        assert_eq!(
            run_job(now, "premarket", &s, &r).await,
            Ok("job premarket: Published; card queued".to_string())
        );
        assert_eq!(
            run_job(now, "earnings:build", &s, &r).await,
            Ok("job earnings:build: polled; card queued".to_string())
        );
        // A poll publishes nothing, whatever the outcome says.
        assert_eq!(
            run_job(now, "earnings", &s, &r).await,
            Ok("job earnings: polled".to_string())
        );
        assert_eq!(queued(), 2);
        OUTCOME.with(|o| *o.borrow_mut() = TickOutcome::Retrying("en: x".into()));
        run_job(now, "recap", &s, &r).await.unwrap();
        run_job(now, "earnings:build", &s, &r).await.unwrap();
        assert_eq!(queued(), 2);
    }

    #[tokio::test]
    async fn a_cards_error_is_logged_and_never_alerted() {
        let s = MemStore::default();
        let ok = FakeRunner {
            content_err: None,
            content_calls: RefCell::new(vec![]),
            earnings_calls: RefCell::new(vec![]),
        };
        let now = utc("2026-10-29T12:30:00Z");
        assert_eq!(
            run_job(now, "cards", &s, &ok).await,
            Ok("job cards: no card missing".to_string())
        );
        let failing = FakeRunner {
            content_err: Some("R2 put: down".into()),
            ..ok
        };
        assert_eq!(
            run_job(now, "cards", &s, &failing).await,
            Err("job cards: R2 put: down".to_string())
        );
        assert!(s.alerts.borrow().is_empty());
    }

    #[tokio::test]
    async fn alert_once_today_dedupes_by_key_and_et_date() {
        let s = MemStore::default();
        let t = utc("2026-10-29T20:00:00Z");
        assert_eq!(
            alert_once_today(t, "sec-throttled", "warn", "a\nb", &s).await,
            Ok(true)
        );
        assert_eq!(
            alert_once_today(t, "sec-throttled", "warn", "c", &s).await,
            Ok(false)
        );
        // 23:30 ET is still 10-29; the next ET day alerts again.
        let late = utc("2026-10-30T03:30:00Z");
        assert_eq!(
            alert_once_today(late, "sec-throttled", "warn", "c", &s).await,
            Ok(false)
        );
        let next = utc("2026-10-30T12:00:00Z");
        assert_eq!(
            alert_once_today(next, "sec-throttled", "warn", "c", &s).await,
            Ok(true)
        );
        let a = s.alerts.borrow();
        assert_eq!(a[0].0, "sec-throttled:2026-10-29");
        assert_eq!((a[0].1.as_str(), a[0].2.as_str()), ("warn", "a b"));
    }

    #[test]
    fn redact_replaces_every_secret_and_ignores_empty_ones() {
        assert_eq!(
            redact(&format!("bad {KEY} and {KEY}"), &[KEY, ""]),
            "bad [redacted] and [redacted]"
        );
        assert_eq!(redact("LLM_EFFORT='hgih'", &[""]), "LLM_EFFORT='hgih'");
    }

    #[tokio::test]
    async fn alert_text_is_one_short_line() {
        let s = MemStore::default();
        let r = FakeRunner {
            content_err: Some(format!("line one\nline two {}", "x".repeat(1000))),
            content_calls: RefCell::new(vec![]),
            earnings_calls: RefCell::new(vec![]),
        };
        run_job(utc("2026-10-29T12:30:00Z"), "premarket", &s, &r)
            .await
            .ok();
        let msg = s.alerts.borrow()[0].2.clone();
        assert!(!msg.contains('\n'), "{msg}");
        assert!(msg.chars().count() <= 300, "{}", msg.len());
    }
}
