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
use crate::track::compare::read::{Next, TextOutcome};
use crate::track::compare::step as compare;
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
    /// Whether the watchlist is on (`track::enabled` over the raw
    /// `TRACK_ENABLED`). No I/O.
    fn track_on(&self) -> bool;
    /// The raw `TRACK_COMPARE_MODE` setting (`None` when unset). No I/O:
    /// with the mode or the watchlist off nothing of the report comparison
    /// runs.
    fn track_compare_mode(&self) -> Option<String>;
    /// One `track:text` message in shadow mode
    /// (`track::compare::read::text_tick`).
    async fn track_text(&self) -> Result<TextOutcome, InsightError>;
    /// One `track:compare` message in shadow mode
    /// (`track::compare::step::compare_tick`).
    async fn track_compare(&self) -> Result<Tick, InsightError>;
    /// Sends a `track:text` message now.
    async fn queue_track_text(&self) -> Result<(), String>;
    /// Sends a `track:compare` message now.
    async fn queue_track_compare(&self) -> Result<(), String>;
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

/// The report comparison's mode: off while the watchlist is, whatever
/// `TRACK_COMPARE_MODE` says.
fn compare_mode(runner: &dyn JobRunner) -> Result<Mode, String> {
    if !runner.track_on() {
        return Ok(Mode::Off);
    }
    compare::mode(runner.track_compare_mode().as_deref())
}

fn compare_is_off(job: &str) -> String {
    format!("job {job}: TRACK_COMPARE_MODE is off or TRACK_ENABLED is not true; skipped")
}

/// One `track:text` message: nothing at all while the comparison is off.
/// Queues the next document's message, or the comparison's when no document
/// waits.
async fn track_text_job(
    now: DateTime<Utc>,
    job: &str,
    store: &dyn Store,
    runner: &dyn JobRunner,
) -> Result<String, String> {
    match compare_mode(runner) {
        Ok(Mode::Off) => Ok(compare_is_off(job)),
        Err(e) => Err(config_error(now, "track-compare", &e, store).await),
        Ok(Mode::Shadow) => match runner.track_text().await {
            Ok(o) => {
                let line = format!("job {job}: {}", o.line);
                Ok(match o.next {
                    Next::Text => format!("{line}; {}", queue_text(now, runner, store).await),
                    Next::Compare => format!("{line}; {}", queue_compare(runner).await),
                    Next::Nothing => line,
                })
            }
            Err(InsightError::Config(e)) => {
                Err(config_error(now, "track-compare", &e, store).await)
            }
            Err(InsightError::Failed(e)) => Err(format!("job {job}: {e}")),
        },
    }
}

/// One `track:compare` message: nothing at all while the comparison is off.
/// Queues one more while a comparison can move.
async fn track_compare_job(
    now: DateTime<Utc>,
    job: &str,
    store: &dyn Store,
    runner: &dyn JobRunner,
) -> Result<String, String> {
    match compare_mode(runner) {
        Ok(Mode::Off) => Ok(compare_is_off(job)),
        Err(e) => Err(config_error(now, "track-compare", &e, store).await),
        Ok(Mode::Shadow) => match runner.track_compare().await {
            Ok(t) if t.follow_up => Ok(format!(
                "job {job}: {}; {}",
                t.line,
                queue_compare(runner).await
            )),
            Ok(t) => Ok(format!("job {job}: {}", t.line)),
            Err(InsightError::Config(e)) => {
                Err(config_error(now, "track-compare", &e, store).await)
            }
            Err(InsightError::Failed(e)) => Err(format!("job {job}: {e}")),
        },
    }
}

/// Sends a `track:text` message and marks when; the log note.
async fn queue_text(now: DateTime<Utc>, runner: &dyn JobRunner, store: &dyn Store) -> String {
    if let Err(e) = runner.queue_track_text().await {
        return format!("track:text queue failed: {e}");
    }
    let at = crate::track::iso(now);
    match store.kv_set(compare::KV_QUEUED, &at, &at).await {
        Ok(()) => "track:text queued".into(),
        Err(e) => format!("track:text queued; mark failed: {e}"),
    }
}

/// Sends a `track:compare` message; the log note.
async fn queue_compare(runner: &dyn JobRunner) -> String {
    match runner.queue_track_compare().await {
        Ok(()) => "track:compare queued".into(),
        Err(e) => format!("track:compare queue failed: {e}"),
    }
}

/// After a `track:check` that ran (`new_report`: it stored a new 10-Q or
/// 10-K), the note for its log line: a `track:text` message queued in shadow
/// mode when `compare::queue_due`. Off is `None`, with no read and no send; a
/// bad mode is alerted once a day (`config:track-compare`) and sends nothing.
pub async fn track_compare_after_check(
    now: DateTime<Utc>,
    runner: &dyn JobRunner,
    store: &dyn Store,
    es: &dyn EarningsStore,
    new_report: bool,
) -> Option<String> {
    match compare_mode(runner) {
        Ok(Mode::Off) => None,
        Err(e) => Some(config_error(now, "track-compare", &e, store).await),
        Ok(Mode::Shadow) => Some(match compare::queue_due(new_report, es, now).await {
            Ok(true) => queue_text(now, runner, store).await,
            Ok(false) => "track:text queued within the hour; not queued".into(),
            Err(e) => format!("track:text: {e}"),
        }),
    }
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
        Some(JobKind::TrackText) => track_text_job(now, job, store, runner).await,
        Some(JobKind::TrackCompare) => track_compare_job(now, job, store, runner).await,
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
    use crate::facts::NewsReason;
    use crate::store::{MemStore, PostRow, RunRow, TranslationRow};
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
        /// Whether the watchlist is on, `TRACK_COMPARE_MODE`, what the next
        /// `track_text` and `track_compare` return (`None`: it must not
        /// run), what sending their messages returns, and the messages sent.
        static TRACK_ON: RefCell<bool> = const { RefCell::new(true) };
        static COMPARE_MODE: RefCell<Option<String>> = const { RefCell::new(None) };
        static TEXT: RefCell<Option<Result<TextOutcome, InsightError>>> = const { RefCell::new(None) };
        static COMPARE: RefCell<Option<Result<Tick, InsightError>>> = const { RefCell::new(None) };
        static COMPARE_SEND: RefCell<Result<(), String>> = const { RefCell::new(Ok(())) };
        static COMPARE_SENT: RefCell<Vec<&'static str>> = const { RefCell::new(Vec::new()) };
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
        fn track_on(&self) -> bool {
            TRACK_ON.with(|t| *t.borrow())
        }
        fn track_compare_mode(&self) -> Option<String> {
            COMPARE_MODE.with(|m| m.borrow().clone())
        }
        async fn track_text(&self) -> Result<TextOutcome, InsightError> {
            TEXT.with(|t| t.borrow().clone())
                .expect("the text step must not run")
        }
        async fn track_compare(&self) -> Result<Tick, InsightError> {
            COMPARE
                .with(|t| t.borrow().clone())
                .expect("the comparison step must not run")
        }
        async fn queue_track_text(&self) -> Result<(), String> {
            send_compare("track:text")
        }
        async fn queue_track_compare(&self) -> Result<(), String> {
            send_compare("track:compare")
        }
    }
    fn send_compare(job: &'static str) -> Result<(), String> {
        COMPARE_SEND.with(|s| s.borrow().clone())?;
        COMPARE_SENT.with(|s| s.borrow_mut().push(job));
        Ok(())
    }
    /// The watchlist on, this mode, neither step expected, nothing sent.
    fn set_compare(mode: Option<&str>) {
        TRACK_ON.with(|t| *t.borrow_mut() = true);
        COMPARE_MODE.with(|m| *m.borrow_mut() = mode.map(String::from));
        TEXT.with(|t| *t.borrow_mut() = None);
        COMPARE.with(|t| *t.borrow_mut() = None);
        COMPARE_SEND.with(|s| *s.borrow_mut() = Ok(()));
        COMPARE_SENT.with(|s| s.borrow_mut().clear());
    }
    fn compare_sent() -> Vec<&'static str> {
        COMPARE_SENT.with(|s| s.borrow().clone())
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

    /// `TRACK_COMPARE_MODE` unset (as shipped) or `off`, or the watchlist
    /// off whatever the mode: neither message reaches its step, a check
    /// queues none, and nothing is read, marked or alerted.
    #[tokio::test]
    async fn with_the_comparison_off_nothing_of_it_runs() {
        let now = utc("2026-12-11T15:00:00Z");
        for (track, mode) in [
            (true, None),
            (true, Some("off")),
            (false, Some("shadow")),
            (false, Some("on")),
        ] {
            set_compare(mode);
            TRACK_ON.with(|t| *t.borrow_mut() = track);
            let base = std::rc::Rc::new(MemStore::default());
            let e = es(&base);
            let r = ok_runner();
            for job in ["track:text", "track:compare"] {
                // The steps would panic if they ran.
                assert_eq!(run_job(now, job, &*base, &r).await, Ok(compare_is_off(job)));
            }
            for new_report in [true, false] {
                assert_eq!(
                    track_compare_after_check(now, &r, &*base, &e, new_report).await,
                    None
                );
            }
            assert!(compare_sent().is_empty());
            assert_eq!(e.calls.get(), 0);
            assert!(e.kv.borrow().is_empty() && base.kv.borrow().is_empty());
            assert!(base.alerts.borrow().is_empty());
        }
        set_compare(None);
    }

    #[tokio::test]
    async fn a_bad_comparison_mode_is_alerted_once_a_day_and_queues_nothing() {
        let now = utc("2026-12-11T15:00:00Z");
        set_compare(Some("on"));
        let base = std::rc::Rc::new(MemStore::default());
        let e = es(&base);
        let r = ok_runner();
        let note = track_compare_after_check(now, &r, &*base, &e, true)
            .await
            .unwrap();
        assert_eq!(
            note,
            "job track-compare: config error (alerted): unknown TRACK_COMPARE_MODE: on (use off or shadow)"
        );
        for job in ["track:text", "track:compare"] {
            let line = run_job(now, job, &*base, &r).await.unwrap_err();
            assert!(line.contains("already alerted today"), "{line}");
        }
        let keys: Vec<String> = base.alerts.borrow().iter().map(|a| a.0.clone()).collect();
        assert_eq!(keys, ["config:track-compare:2026-12-11"]);
        assert!(compare_sent().is_empty());
        assert_eq!(e.calls.get(), 0);
        set_compare(None);
    }

    #[tokio::test]
    async fn in_shadow_a_check_queues_a_text_after_a_new_report_or_hourly() {
        set_compare(Some("shadow"));
        let base = std::rc::Rc::new(MemStore::default());
        let e = es(&base);
        let r = ok_runner();
        let after = |at: &'static str, new_report: bool| {
            let (r, e, base) = (&r, &e, &base);
            async move {
                // Both stores are one kv table in the Worker.
                let mark = base.kv.borrow().get(compare::KV_QUEUED).cloned();
                if let Some(m) = mark {
                    e.kv.borrow_mut().insert(compare::KV_QUEUED.into(), m);
                }
                track_compare_after_check(utc(at), r, &**base, e, new_report)
                    .await
                    .unwrap()
            }
        };
        let mark = || base.kv.borrow()[compare::KV_QUEUED].clone();
        const QUEUED: &str = "track:text queued";
        const NOT: &str = "track:text queued within the hour; not queued";
        assert_eq!(after("2026-12-11T15:00:00Z", false).await, QUEUED);
        assert_eq!(mark(), "2026-12-11T15:00:00Z");
        assert_eq!(after("2026-12-11T15:59:59Z", false).await, NOT);
        // A new report queues one whatever the mark, and moves it.
        assert_eq!(after("2026-12-11T15:30:00Z", true).await, QUEUED);
        assert_eq!(after("2026-12-11T16:29:00Z", false).await, NOT);
        assert_eq!(after("2026-12-11T16:30:00Z", false).await, QUEUED);
        assert_eq!(compare_sent(), ["track:text"; 3]);
        // A send that fails leaves the mark, so the next check tries again.
        COMPARE_SEND.with(|s| *s.borrow_mut() = Err("queue down".into()));
        assert_eq!(
            after("2026-12-11T18:00:00Z", false).await,
            "track:text queue failed: queue down"
        );
        assert_eq!(mark(), "2026-12-11T16:30:00Z");
        // A store error is a note, never the check's failure.
        *e.fail_kv.borrow_mut() = Some(compare::KV_QUEUED.into());
        let note = after("2026-12-11T18:05:00Z", false).await;
        assert!(note.starts_with("track:text: d1: kv"), "{note}");
        set_compare(None);
    }

    /// The chain: a text message queues the next document's, or the
    /// comparison's, or nothing; a comparison message the next one or none.
    #[tokio::test]
    async fn the_comparison_chain_queues_what_comes_next() {
        let now = utc("2026-12-11T15:00:00Z");
        let s = MemStore::default();
        let r = ok_runner();
        for (next, note, sent) in [
            (Next::Text, "; track:text queued", vec!["track:text"]),
            (
                Next::Compare,
                "; track:compare queued",
                vec!["track:compare"],
            ),
            (Next::Nothing, "", vec![]),
        ] {
            set_compare(Some("shadow"));
            s.kv.borrow_mut().clear();
            let line = "a: read".to_string();
            TEXT.with(|t| *t.borrow_mut() = Some(Ok(TextOutcome { line, next })));
            assert_eq!(
                run_job(now, "track:text", &s, &r).await,
                Ok(format!("job track:text: a: read{note}"))
            );
            assert_eq!(compare_sent(), sent);
            // Only a text message is marked.
            assert_eq!(
                s.kv.borrow().contains_key(compare::KV_QUEUED),
                next == Next::Text
            );
        }
        for (follow_up, note, sent) in [
            (true, "; track:compare queued", vec!["track:compare"]),
            (false, "", vec![]),
        ] {
            set_compare(Some("shadow"));
            let line = "b: brief stored".to_string();
            COMPARE.with(|t| *t.borrow_mut() = Some(Ok(Tick { line, follow_up })));
            assert_eq!(
                run_job(now, "track:compare", &s, &r).await,
                Ok(format!("job track:compare: b: brief stored{note}"))
            );
            assert_eq!(compare_sent(), sent);
        }
        assert!(s.alerts.borrow().is_empty());
        set_compare(None);
    }

    /// A send that fails is in the line; a config error is alerted under the
    /// comparison's key; a store error is logged and not alerted.
    #[tokio::test]
    async fn the_comparison_jobs_report_their_failures() {
        let now = utc("2026-12-11T15:00:00Z");
        let s = MemStore::default();
        let r = ok_runner();
        set_compare(Some("shadow"));
        COMPARE_SEND.with(|x| *x.borrow_mut() = Err("queue down".into()));
        for (next, job) in [(Next::Text, "track:text"), (Next::Compare, "track:compare")] {
            let line = "a".to_string();
            TEXT.with(|t| *t.borrow_mut() = Some(Ok(TextOutcome { line, next })));
            assert_eq!(
                run_job(now, "track:text", &s, &r).await,
                Ok(format!("job track:text: a; {job} queue failed: queue down"))
            );
        }
        assert!(s.kv.borrow().is_empty());
        for job in ["track:text", "track:compare"] {
            let set = |e: InsightError| {
                TEXT.with(|t| *t.borrow_mut() = Some(Err(e.clone())));
                COMPARE.with(|t| *t.borrow_mut() = Some(Err(e)));
            };
            set(InsightError::Failed("d1 down".into()));
            assert_eq!(
                run_job(now, job, &s, &r).await,
                Err(format!("job {job}: d1 down"))
            );
            set(InsightError::Config("bad setting".into()));
            let line = run_job(now, job, &s, &r).await.unwrap_err();
            assert!(
                line.starts_with("job track-compare: config error"),
                "{line}"
            );
        }
        let keys: Vec<String> = s.alerts.borrow().iter().map(|a| a.0.clone()).collect();
        assert_eq!(keys, ["config:track-compare:2026-12-11"]);
        set_compare(None);
    }

    /// A store whose kv cannot be written; nothing else of it is used.
    struct NoMark;
    #[async_trait(?Send)]
    impl Store for NoMark {
        async fn kv_set(&self, _: &str, _: &str, _: &str) -> Result<(), String> {
            Err("d1: kv".into())
        }
        async fn get_run(&self, _: &str) -> Result<Option<RunRow>, String> {
            unreachable!()
        }
        async fn upsert_run(&self, _: &RunRow) -> Result<(), String> {
            unreachable!()
        }
        async fn get_post_by_run(&self, _: &str) -> Result<Option<PostRow>, String> {
            unreachable!()
        }
        async fn posts_on(&self, _: &str, _: &str) -> Result<Vec<PostRow>, String> {
            unreachable!()
        }
        async fn upsert_post(&self, _: &PostRow) -> Result<i64, String> {
            unreachable!()
        }
        async fn revise_post(
            &self,
            _: &PostRow,
            _: &[TranslationRow],
            _: &[NewsReason],
        ) -> Result<(), String> {
            unreachable!()
        }
        async fn get_translation(&self, _: i64, _: &str) -> Result<Option<TranslationRow>, String> {
            unreachable!()
        }
        async fn upsert_translation(&self, _: &TranslationRow) -> Result<(), String> {
            unreachable!()
        }
        async fn upsert_translation_at_revision(
            &self,
            _: &TranslationRow,
            _: Option<&str>,
        ) -> Result<bool, String> {
            unreachable!()
        }
        async fn add_sources(&self, _: i64, _: &[NewsReason]) -> Result<(), String> {
            unreachable!()
        }
        async fn add_alert(&self, _: &str, _: &str, _: &str) -> Result<(), String> {
            unreachable!()
        }
        async fn has_alert(&self, _: &str) -> Result<bool, String> {
            unreachable!()
        }
        async fn put_facts(&self, _: &str, _: &str) -> Result<(), String> {
            unreachable!()
        }
        async fn get_facts(&self, _: &str) -> Result<Option<String>, String> {
            unreachable!()
        }
        async fn put_bytes(&self, _: &str, _: &[u8], _: &str) -> Result<(), String> {
            unreachable!()
        }
    }

    /// A mark that cannot be written is in the line; the message was sent.
    #[tokio::test]
    async fn a_failed_mark_does_not_lose_the_text_message() {
        let now = utc("2026-12-11T15:00:00Z");
        set_compare(Some("shadow"));
        let e = es(&std::rc::Rc::new(MemStore::default()));
        let r = ok_runner();
        const NOTE: &str = "track:text queued; mark failed: d1: kv";
        assert_eq!(
            track_compare_after_check(now, &r, &NoMark, &e, true)
                .await
                .as_deref(),
            Some(NOTE)
        );
        let (line, next) = ("a".to_string(), Next::Text);
        TEXT.with(|t| *t.borrow_mut() = Some(Ok(TextOutcome { line, next })));
        assert_eq!(
            run_job(now, "track:text", &NoMark, &r).await,
            Ok(format!("job track:text: a; {NOTE}"))
        );
        assert_eq!(compare_sent(), ["track:text"; 2]);
        set_compare(None);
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
