//! Generator Worker: cron -> queue -> `tick`, backed by D1 + R2.

mod alerts;
mod earnings_store;
mod events_store;
mod http;
mod insight_store;
mod ipo_store;
mod store;
mod track_store;
mod week_store;

use async_trait::async_trait;
use chrono::{DateTime, Utc};
use prebell_core::cover::card::{cards_tick, wants_card};
use prebell_core::digest::buttondown::Buttondown;
use prebell_core::digest::{digest_tick, gate, parse_mode, run_kind, RunKind, Sender};
use prebell_core::earnings::calendar::{refresh_tick, yahoo_seeding, CalendarSource};
use prebell_core::earnings::foreign::foreign_read;
use prebell_core::earnings::run::{build_tick_with_shares, poll_job};
use prebell_core::earnings::share::Shares;
use prebell_core::edgar::{Edgar, BUILD_GAP_MS};
use prebell_core::events::check::{check_tick, mark_checked, missing_table};
use prebell_core::events::watch::StoreWatch;
use prebell_core::insight::step::{self as insight_step, Tick};
use prebell_core::ipo;
use prebell_core::ipo::store::IpoStore;
use prebell_core::jobs::{
    redact, run_job, track_compare_after_check, track_figures_after_check,
    track_summary_after_check, InsightError, JobRunner,
};
use prebell_core::llm::{api_key_var, llm_from_env, unknown_provider};
use prebell_core::providers::CountingHttp;
use prebell_core::providers::LlmProvider;
use prebell_core::recap;
use prebell_core::run::{tick_with_watch, update, Hooks, TickOutcome};
use prebell_core::schedule::{jobs_for_cron, queue_for, ContentJob, EarningsStep, JOBS};
use prebell_core::tavily::Tavily;
use prebell_core::track;
use prebell_core::track::compare::read::{text_tick, TextOutcome};
use prebell_core::track::compare::step as compare_step;
use prebell_core::week;
use prebell_core::yahoo::Yahoo;
use prebell_core::yahoo_calendar::YahooCalendar;
use serde::{Deserialize, Serialize};
use worker::*;

use crate::http::{WorkerHttp, WorkerTimer};
use crate::store::D1Store;

const PLACEHOLDER_CONTACT: &str = "placeholder@example.com";

/// Queue message body. A struct (not `serde_json::Value`) so it crosses the
/// queue as a plain JS object rather than a JS `Map`.
#[derive(Serialize, Deserialize, Debug)]
struct Job {
    job: String,
    /// When the cron fired (RFC 3339): an earnings poll older than one
    /// firing interval is dropped.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    at: Option<String>,
}

fn text(env: &Env, name: &str) -> Option<String> {
    env.var(name)
        .ok()
        .map(|v| v.to_string())
        .filter(|v| !v.is_empty())
}

fn secret_or_empty(env: &Env, name: &str) -> String {
    let v = env
        .secret(name)
        .ok()
        .map(|v| v.to_string())
        .unwrap_or_default();
    if v.is_empty() {
        console_warn!("secret {name} is not set; provider calls will fail");
    }
    v
}

/// Wall clock from the JS runtime; `FORCE_NOW_UTC` (RFC 3339) overrides it for local testing.
fn now(env: &Env) -> DateTime<Utc> {
    if let Some(forced) = text(env, "FORCE_NOW_UTC") {
        match DateTime::parse_from_rfc3339(&forced) {
            Ok(t) => {
                console_warn!("FORCE_NOW_UTC is set: using {forced} instead of the wall clock");
                return t.with_timezone(&Utc);
            }
            Err(e) => console_warn!("ignoring FORCE_NOW_UTC={forced}: {e}"),
        }
    }
    DateTime::from_timestamp_millis(Date::now().as_millis() as i64).unwrap_or_default()
}

#[event(fetch)]
async fn fetch(req: Request, _env: Env, _ctx: Context) -> Result<Response> {
    if req.method() == Method::Get && req.path() == "/health" {
        Response::ok("ok")
    } else {
        Response::error("not found", 404)
    }
}

#[event(scheduled)]
async fn scheduled(event: ScheduledEvent, env: Env, _ctx: ScheduleContext) {
    let cron = event.cron();
    let jobs = jobs_for_cron(&cron).unwrap_or_else(|| {
        console_error!("cron {cron}: not in schedule.rs; queueing every job");
        JOBS
    });
    let fired = now(&env);
    let at = fired.to_rfc3339_opts(chrono::SecondsFormat::Secs, true);
    for job in jobs {
        // Earnings go to their own queues (one consumer, one message at a
        // time each) so a build never delays the premarket brief.
        let binding = queue_for(job);
        let queue = match env.queue(binding) {
            Ok(q) => q,
            Err(e) => {
                console_error!("cron {cron}: queue binding {binding} failed: {e}");
                continue;
            }
        };
        match queue
            .send(Job {
                job: job.to_string(),
                at: Some(at.clone()),
            })
            .await
        {
            Ok(()) => console_log!("cron {cron}: queued {job} job"),
            Err(e) => console_error!("cron {cron}: queue send for {job} failed: {e}"),
        }
    }
    // Mover insights: one sweep message per firing in the windows, only
    // while INSIGHTS_MODE is not off (off: nothing is queued or read).
    if insight_step::sweep_wanted(text(&env, "INSIGHTS_MODE").as_deref(), fired) {
        let sent = match env.queue(queue_for("insight")) {
            Ok(q) => q
                .send(Job {
                    job: "insight".into(),
                    at: Some(at),
                })
                .await
                .map_err(|e| e.to_string()),
            Err(e) => Err(e.to_string()),
        };
        match sent {
            Ok(()) => console_log!("cron {cron}: queued insight job"),
            Err(e) => console_error!("cron {cron}: queue send for insight failed: {e}"),
        }
    }
}

/// The Worker side of `jobs::run_job`, for one queue message.
struct Runner<'a> {
    env: &'a Env,
    store: &'a D1Store,
    /// Every outgoing fetch goes through this, so `http.count()` is the
    /// invocation's fetch subrequests (D1 and R2 binding calls not included).
    http: CountingHttp<WorkerHttp>,
    /// When the message's cron fired.
    fired: Option<DateTime<Utc>>,
}

impl Runner<'_> {
    /// The LLM, built per message so a bad config fails only the jobs that
    /// need it. The error names the variable and its value, never a secret.
    fn llm(&self, other_secrets: &[&str]) -> std::result::Result<Box<dyn LlmProvider>, String> {
        let env = self.env;
        let provider = text(env, "LLM_PROVIDER").unwrap_or_else(|| "claude".into());
        let key_var =
            api_key_var(&provider).ok_or_else(|| unknown_provider(&provider).to_string())?;
        let llm_key = secret_or_empty(env, key_var);
        llm_from_env(
            &provider,
            self.http.clone(),
            llm_key.clone(),
            text(env, "LLM_MODEL"),
            text(env, "LLM_EFFORT"),
            |m| console_warn!("{m}"),
        )
        .map_err(|e| {
            let mut secrets = vec![llm_key.as_str()];
            secrets.extend_from_slice(other_secrets);
            redact(&e.to_string(), &secrets)
        })
    }

    /// The writer and judge of a model step (`cfg`'s providers and models,
    /// effort low) and their keys, for redaction. `Ok(Err(var))` when a key
    /// is not set: the step skips, never falling back to another provider.
    #[allow(clippy::type_complexity)]
    fn models(
        &self,
        cfg: &insight_step::Config,
    ) -> std::result::Result<
        std::result::Result<
            (Box<dyn LlmProvider>, Box<dyn LlmProvider>, [String; 2]),
            &'static str,
        >,
        InsightError,
    > {
        let env = self.env;
        let key = |provider: &str| -> (&'static str, String) {
            let var = api_key_var(provider).unwrap_or("ANTHROPIC_API_KEY");
            let v = env.secret(var).map(|v| v.to_string()).unwrap_or_default();
            (var, v)
        };
        let (writer_var, writer_key) = key(cfg.writer);
        let (judge_var, judge_key) = key(cfg.judge);
        for (var, k) in [(writer_var, &writer_key), (judge_var, &judge_key)] {
            if k.is_empty() {
                return Ok(Err(var));
            }
        }
        let build = |provider: &str, model: &str, k: String| {
            llm_from_env(
                provider,
                self.http.clone(),
                k,
                Some(model.to_string()),
                Some(insight_step::EFFORT.to_string()),
                |m| console_warn!("{m}"),
            )
            .map_err(|e| InsightError::Config(redact(&e.to_string(), &[&writer_key, &judge_key])))
        };
        let writer = build(cfg.writer, cfg.writer_model, writer_key.clone())?;
        let judge = build(cfg.judge, cfg.judge_model, judge_key.clone())?;
        Ok(Ok((writer, judge, [writer_key, judge_key])))
    }

    /// EDGAR as `SEC_CONTACT`; SEC blocks anonymous clients, so the
    /// placeholder is a config error.
    fn edgar(&self) -> std::result::Result<Edgar<CountingHttp<WorkerHttp>, WorkerTimer>, String> {
        let contact = text(self.env, "SEC_CONTACT").unwrap_or_default();
        if contact == PLACEHOLDER_CONTACT {
            return Err(
                "SEC_CONTACT is the placeholder; set a real contact email to turn earnings on"
                    .into(),
            );
        }
        Edgar::new(self.http.clone(), WorkerTimer, &contact).map_err(|e| e.to_string())
    }
}

#[async_trait(?Send)]
impl JobRunner for Runner<'_> {
    /// A premarket, premarket update or recap tick.
    async fn content(&self, job: ContentJob) -> std::result::Result<TickOutcome, String> {
        let env = self.env;
        let md = Yahoo::new(self.http.clone());
        let news_key = secret_or_empty(env, "TAVILY_API_KEY");
        let ns = Tavily::new(self.http.clone(), news_key.clone());
        let llm = self.llm(&[&news_key])?;
        let log = |m: &str| console_log!("{m}");
        // Read when the facts are built, so a retrying run's last_error says
        // how close the build came to the Free plan's 50.
        let extra = || vec![format!("subrequests={}", self.http.count())];
        let hooks = Hooks {
            log: &log,
            extra: &extra,
            budget: &|| self.http.count(),
        };
        let at = now(env);
        let store = self.store;
        // "What to watch": today's macro events (and their released check)
        // and the write-up earnings after the close.
        let watch = StoreWatch {
            events: store,
            earnings: store,
            http: &self.http,
        };
        Ok(match job {
            ContentJob::Premarket => {
                tick_with_watch(at, store, &md, &ns, llm.as_ref(), Some(&watch), &hooks).await
            }
            ContentJob::PremarketUpdate => {
                update::tick_with_watch(at, store, &md, &ns, llm.as_ref(), Some(&watch), &hooks)
                    .await
            }
            ContentJob::Recap => {
                // IPO watch: tracked IPOs' closes ride the movers' batch.
                let ipo: Option<&dyn IpoStore> =
                    ipo::enabled(text(env, "IPO_WATCH_ENABLED").as_deref()).then_some(store);
                recap::tick_with_ipo(at, store, &md, &ns, llm.as_ref(), ipo, &hooks).await
            }
        })
    }

    /// One earnings step, each its own message and so its own subrequest
    /// budget: a poll (no LLM) queues the builds and the calendar refresh.
    async fn earnings(&self, step: EarningsStep) -> std::result::Result<(String, bool), String> {
        let env = self.env;
        let store = self.store;
        let t = now(env);
        match step {
            EarningsStep::Events => {
                // The macro events check needs neither EDGAR nor an LLM.
                match check_tick(t, store, store, &self.http).await {
                    Ok(o) => {
                        for e in &o.errors {
                            console_warn!("events: {e}");
                        }
                        Ok((format!("{o:?}"), false))
                    }
                    // Before migration 0008: nothing to alert, the site and the
                    // brief run on the snapshot. Marked done for the day, so
                    // polls stop queuing it until tomorrow.
                    Err(e) if missing_table(&e) => {
                        mark_checked(store, t).await?;
                        Ok((
                            "events: macro_events missing (apply migration 0008); skipped".into(),
                            false,
                        ))
                    }
                    Err(e) => Err(e),
                }
            }
            EarningsStep::Poll => {
                let edgar = self.edgar()?;
                let mut o = poll_job(t, self.fired, store, store, &edgar).await?;
                if o.stale {
                    return Ok(("stale message, dropped".into(), false));
                }
                for e in &o.errors {
                    console_warn!("earnings poll: {e}");
                }
                // The digest only while DIGEST_ENABLED is exactly "true".
                gate(&mut o.follow_ups, text(env, "DIGEST_ENABLED").as_deref());
                // IPO watch only while IPO_WATCH_ENABLED is exactly "true"
                // (off: nothing is read or queued).
                match ipo::follow_ups(text(env, "IPO_WATCH_ENABLED").as_deref(), store, t).await {
                    Ok(steps) => o.follow_ups.extend(steps),
                    Err(e) => console_warn!("ipo: {e}"),
                }
                // IPO write-ups only while IPO_ARTICLES_ENABLED is exactly
                // "true" too.
                match ipo::article::follow_up(
                    text(env, "IPO_ARTICLES_ENABLED").as_deref(),
                    text(env, "IPO_WATCH_ENABLED").as_deref(),
                    ipo::tracked(),
                    store,
                    t,
                )
                .await
                {
                    Ok(step) => o.follow_ups.extend(step),
                    Err(e) => console_warn!("ipo article: {e}"),
                }
                // The earnings week post only while WEEK_POST_ENABLED is
                // exactly "true" (off: nothing is read or queued).
                match week::job::follow_up(
                    text(env, "WEEK_POST_ENABLED").as_deref(),
                    t,
                    store,
                    store,
                    store,
                )
                .await
                {
                    Ok(step) => o.follow_ups.extend(step),
                    Err(e) => console_warn!("week: {e}"),
                }
                // Rick's watchlist only while TRACK_ENABLED is exactly "true"
                // (off: nothing is read or queued).
                match track::follow_up(text(env, "TRACK_ENABLED").as_deref(), store, t).await {
                    Ok(step) => o.follow_ups.extend(step),
                    Err(e) => console_warn!("track: {e}"),
                }
                for next in &o.follow_ups {
                    // Builds go to their own queue, the calendar to this one.
                    let sent = match env.queue(queue_for(next.job())) {
                        Ok(q) => q
                            .send(Job {
                                job: next.job().into(),
                                at: None,
                            })
                            .await
                            .map_err(|e| e.to_string()),
                        Err(e) => Err(e.to_string()),
                    };
                    if let Err(e) = sent {
                        console_error!("earnings: queue send for {} failed: {e}", next.job());
                    }
                }
                Ok((
                    format!(
                        "pages {}, entries {}, new {:?}, queued {:?}; 6-K pages {}, found {}, pending {}",
                        o.pages,
                        o.checked,
                        o.detected,
                        o.follow_ups.iter().map(|s| s.job()).collect::<Vec<_>>(),
                        o.foreign.pages,
                        o.foreign.found,
                        o.foreign.pending
                    ),
                    false,
                ))
            }
            EarningsStep::Foreign => {
                // One pending 6-K, on the poll's serial queue (EDGAR is
                // never read by two of them at once).
                let edgar = self.edgar()?;
                let o = foreign_read(t, store, store, &edgar).await?;
                for e in &o.errors {
                    console_warn!("earnings 6-K: {e}");
                }
                Ok((format!("6-K {o:?}"), false))
            }
            EarningsStep::Build => {
                let edgar = self.edgar()?;
                let llm = self.llm(&[])?;
                let log = |m: &str| console_log!("{m}");
                // Beside a poll on the other queue: slower, to stay under 10/s.
                let edgar = edgar.paced(BUILD_GAP_MS);
                // The share move at build time: one Yahoo quote (cookie,
                // crumb, quote), only while it fits the subrequest budget.
                let yahoo = Yahoo::new(self.http.clone());
                let shares = Shares {
                    quotes: &yahoo,
                    budget: &|| self.http.count(),
                };
                let o = build_tick_with_shares(
                    t,
                    store,
                    store,
                    &edgar,
                    llm.as_ref(),
                    Some(&shares),
                    &log,
                )
                .await?;
                let published = o.iter().any(|(_, outcome)| wants_card(outcome));
                Ok((format!("{o:?}"), published))
            }
            EarningsStep::Calendar => {
                // SEC_CONTACT gates every earnings step, as before.
                self.edgar()?;
                let news_key = secret_or_empty(env, "TAVILY_API_KEY");
                let ns = Tavily::new(self.http.clone(), news_key.clone());
                let llm = self.llm(&[&news_key])?;
                let yahoo = yahoo_seeding(text(env, "EARNINGS_CALENDAR_SEED").as_deref())?;
                let cal = YahooCalendar::new(self.http.clone());
                let src: Option<&dyn CalendarSource> = if yahoo { Some(&cal) } else { None };
                let o = refresh_tick(t, store, store, src, &ns, llm.as_ref()).await?;
                Ok((format!("{o:?}"), false))
            }
            EarningsStep::IpoCheck => {
                if !ipo::enabled(text(env, "IPO_WATCH_ENABLED").as_deref()) {
                    return Ok((
                        "disabled (IPO_WATCH_ENABLED is not true); skipped".into(),
                        false,
                    ));
                }
                // A config error marks the hour first, so polls do not
                // queue the check again every 5 minutes.
                let edgar = match self.edgar() {
                    Ok(e) => e,
                    Err(e) => {
                        ipo::check::mark_checked(store, t).await?;
                        return Err(e);
                    }
                };
                match ipo::check::check_tick(t, ipo::tracked(), store, store, store, &edgar).await {
                    Ok(o) => {
                        for e in &o.errors {
                            console_warn!("ipo check: {e}");
                        }
                        Ok((format!("{o:?}"), false))
                    }
                    // Before migration 0009: no alert, marked for the hour.
                    Err(e) if ipo::missing_table(&e) => {
                        ipo::check::mark_checked(store, t).await?;
                        Ok((
                            "ipo: tables missing (apply migration 0009); skipped".into(),
                            false,
                        ))
                    }
                    Err(e) => Err(e),
                }
            }
            EarningsStep::IpoSweep => {
                if !ipo::enabled(text(env, "IPO_WATCH_ENABLED").as_deref()) {
                    return Ok((
                        "disabled (IPO_WATCH_ENABLED is not true); skipped".into(),
                        false,
                    ));
                }
                let news_key = secret_or_empty(env, "TAVILY_API_KEY");
                let ns = Tavily::new(self.http.clone(), news_key.clone());
                // A config error takes the slot first, so polls do not
                // queue the sweep again every 5 minutes.
                let llm = match self.llm(&[&news_key]) {
                    Ok(l) => l,
                    Err(e) => {
                        ipo::news::claim(store, ipo::tracked(), t).await?;
                        return Err(e);
                    }
                };
                match ipo::news::sweep_tick(
                    t,
                    ipo::tracked(),
                    store,
                    store,
                    store,
                    &ns,
                    llm.as_ref(),
                )
                .await
                {
                    Ok(o) => {
                        for e in &o.errors {
                            console_warn!("ipo sweep: {e}");
                        }
                        Ok((format!("{o:?}"), false))
                    }
                    // Before migration 0009: the slot is already marked.
                    Err(e) if ipo::missing_table(&e) => Ok((
                        "ipo: tables missing (apply migration 0009); skipped".into(),
                        false,
                    )),
                    Err(e) => Err(e),
                }
            }
            EarningsStep::IpoArticle => {
                let on = ipo::article::enabled(text(env, "IPO_ARTICLES_ENABLED").as_deref())
                    && ipo::enabled(text(env, "IPO_WATCH_ENABLED").as_deref());
                if !on {
                    return Ok((
                        "disabled (IPO_ARTICLES_ENABLED or IPO_WATCH_ENABLED is not true); skipped"
                            .into(),
                        false,
                    ));
                }
                // Written by code: no model, no provider config.
                match ipo::article::article_tick(t, ipo::tracked(), store, store, store).await {
                    // A write-up that got its cover (built or backfilled)
                    // queues its share card, rendered in a message of its own.
                    Ok(o) => Ok((format!("{o:?}"), o.card)),
                    // Before migration 0009: the hour is already marked.
                    Err(e) if ipo::missing_table(&e) => Ok((
                        "ipo: tables missing (apply migration 0009); skipped".into(),
                        false,
                    )),
                    Err(e) => Err(e),
                }
            }
            EarningsStep::TrackCheck => {
                if !track::enabled(text(env, "TRACK_ENABLED").as_deref()) {
                    return Ok((
                        "disabled (TRACK_ENABLED is not true); skipped".into(),
                        false,
                    ));
                }
                // A config error marks every company first, so polls do not
                // queue the check again every 5 minutes.
                let edgar = match self.edgar() {
                    Ok(e) => e,
                    Err(e) => {
                        track::check::mark_all_checked(store, track::tracked(), t).await?;
                        return Err(e);
                    }
                };
                // Written by code: no model, no provider config.
                match track::check::check_tick(t, track::tracked(), store, store, store, &edgar)
                    .await
                {
                    Ok(o) => {
                        for e in &o.errors {
                            console_warn!("track check: {e}");
                        }
                        // Watchlist summaries, only while TRACK_SUMMARY_MODE
                        // is shadow (off: nothing is read or queued).
                        let mut line = format!("{o:?}");
                        if let Some(note) =
                            track_summary_after_check(t, self, store, store, o.read_document).await
                        {
                            line = format!("{line}; {note}");
                        }
                        // Report figures, only while TRACK_FIGURES_ENABLED is
                        // "true" (off: nothing is read or queued).
                        if let Some(note) =
                            track_figures_after_check(t, self, store, o.new_report).await
                        {
                            line = format!("{line}; {note}");
                        }
                        // Report comparison, only while TRACK_COMPARE_MODE is
                        // shadow (off: nothing is read or queued).
                        if let Some(note) =
                            track_compare_after_check(t, self, store, store, o.new_report).await
                        {
                            line = format!("{line}; {note}");
                        }
                        Ok((line, false))
                    }
                    // Before migration 0010: no alert, marked for 15 minutes.
                    Err(e) if track::missing_table(&e) => {
                        track::check::mark_all_checked(store, track::tracked(), t).await?;
                        Ok((
                            "track: tables missing (apply migration 0010); skipped".into(),
                            false,
                        ))
                    }
                    Err(e) => Err(e),
                }
            }
            EarningsStep::TrackFigures => {
                // The switch is checked in `run_job`. Written by code: no
                // model, no provider config but EDGAR's.
                let edgar = self.edgar()?;
                let line = track::figures::figures_tick(t, store, store, store, &edgar).await?;
                Ok((line, false))
            }
            EarningsStep::Week => {
                if !week::enabled(text(env, "WEEK_POST_ENABLED").as_deref()) {
                    return Ok((
                        "disabled (WEEK_POST_ENABLED is not true); skipped".into(),
                        false,
                    ));
                }
                // Written by code: no model, no provider config. No card is
                // queued: a week post has no cover until the card task.
                let line = week::job::week_tick(t, store, store, store, store).await?;
                Ok((line, false))
            }
            EarningsStep::Digest => {
                // Read quietly: no key is the normal state until the owner
                // sets it, and it means a dry run, not a failure.
                let key = env.secret("BUTTONDOWN_API_KEY").ok().map(|v| v.to_string());
                let kind = run_kind(text(env, "DIGEST_ENABLED").as_deref(), key.as_deref());
                if kind == RunKind::Off {
                    return Ok((
                        "disabled (DIGEST_ENABLED is not true); skipped".into(),
                        false,
                    ));
                }
                let mode = parse_mode(text(env, "DIGEST_MODE").as_deref())?;
                let log = |m: &str| console_log!("{m}");
                let bd = key
                    .as_deref()
                    .filter(|_| kind == RunKind::Send)
                    .map(|k| Buttondown::new(&self.http, k, &log));
                let sender = bd.as_ref().map(|b| b as &dyn Sender);
                let line = digest_tick(t, store, store, store, store, sender, mode).await?;
                Ok(match kind {
                    RunKind::Send => (line, false),
                    _ => (format!("{line}; BUTTONDOWN_API_KEY is not set"), false),
                })
            }
        }
    }

    /// Renders at most one missing share card; no providers, only D1 and R2.
    async fn cards(&self) -> std::result::Result<String, String> {
        cards_tick(now(self.env), self.store).await
    }

    async fn queue_cards(&self) -> std::result::Result<(), String> {
        self.env
            .queue(queue_for("cards"))
            .map_err(|e| e.to_string())?
            .send(Job {
                job: "cards".into(),
                at: None,
            })
            .await
            .map_err(|e| e.to_string())
    }

    fn insights_mode(&self) -> Option<String> {
        text(self.env, "INSIGHTS_MODE")
    }

    /// One insight stage. Writer and judge have their own settings and key,
    /// never `LLM_PROVIDER`; a missing key skips before anything is read or
    /// counted, and never falls back to another provider.
    async fn insight(&self) -> std::result::Result<Tick, InsightError> {
        let env = self.env;
        let cfg = insight_step::config(
            text(env, "INSIGHT_WRITER_PROVIDER").as_deref(),
            text(env, "INSIGHT_JUDGE_PROVIDER").as_deref(),
            text(env, "INSIGHT_MONTHLY_CALLS").as_deref(),
        )
        .map_err(InsightError::Config)?;
        let (writer, judge, keys) = match self.models(&cfg)? {
            Ok(m) => m,
            Err(var) => {
                return Ok(Tick {
                    line: format!("insight: secret {var} is not set; skipped"),
                    follow_up: false,
                })
            }
        };
        // A cron sweep (it carries the firing time) leaves a record another
        // message touched within the lease to that message.
        insight_step::insight_tick(
            now(env),
            self.store,
            writer.as_ref(),
            judge.as_ref(),
            &cfg,
            self.fired.is_some(),
        )
        .await
        .map_err(|e| InsightError::Failed(redact(&e, &[&keys[0], &keys[1]])))
    }

    async fn queue_insight(&self) -> std::result::Result<(), String> {
        self.store.insight_op();
        self.env
            .queue(queue_for("insight"))
            .map_err(|e| e.to_string())?
            .send(Job {
                job: "insight".into(),
                at: None,
            })
            .await
            .map_err(|e| e.to_string())
    }

    fn track_summary_mode(&self) -> Option<String> {
        text(self.env, "TRACK_SUMMARY_MODE")
    }

    /// One watchlist summary, as the insight step builds its models: own
    /// settings and key, a missing key skips before anything is read.
    async fn track_summary(&self) -> std::result::Result<Tick, InsightError> {
        let env = self.env;
        let cfg = track::summary::config(
            text(env, "TRACK_SUMMARY_WRITER_PROVIDER").as_deref(),
            text(env, "TRACK_SUMMARY_JUDGE_PROVIDER").as_deref(),
            text(env, "TRACK_SUMMARY_MONTHLY_CALLS").as_deref(),
        )
        .map_err(InsightError::Config)?;
        let (writer, judge, keys) = match self.models(&cfg)? {
            Ok(m) => m,
            Err(var) => {
                return Ok(Tick {
                    line: format!("track:summary: secret {var} is not set; skipped"),
                    follow_up: false,
                })
            }
        };
        track::summary::summary_tick(
            now(env),
            self.store,
            self.store,
            writer.as_ref(),
            judge.as_ref(),
            &cfg,
        )
        .await
        .map_err(|e| InsightError::Failed(redact(&e, &[&keys[0], &keys[1]])))
    }

    async fn queue_track_summary(&self) -> std::result::Result<(), String> {
        self.store.insight_op();
        self.env
            .queue(queue_for("track:summary"))
            .map_err(|e| e.to_string())?
            .send(Job {
                job: "track:summary".into(),
                at: None,
            })
            .await
            .map_err(|e| e.to_string())
    }

    fn track_figures_on(&self) -> bool {
        track::figures::enabled(
            text(self.env, "TRACK_FIGURES_ENABLED").as_deref(),
            text(self.env, "TRACK_ENABLED").as_deref(),
        )
    }

    async fn queue_track_figures(&self) -> std::result::Result<(), String> {
        self.store.insight_op();
        self.env
            .queue(queue_for("track:figures"))
            .map_err(|e| e.to_string())?
            .send(Job {
                job: "track:figures".into(),
                at: None,
            })
            .await
            .map_err(|e| e.to_string())
    }

    fn track_on(&self) -> bool {
        track::enabled(text(self.env, "TRACK_ENABLED").as_deref())
    }

    fn track_compare_mode(&self) -> Option<String> {
        text(self.env, "TRACK_COMPARE_MODE")
    }

    /// One report's document, read by code: no model, no provider config but
    /// EDGAR's.
    async fn track_text(&self) -> std::result::Result<TextOutcome, InsightError> {
        let edgar = self.edgar().map_err(InsightError::Config)?;
        text_tick(now(self.env), self.store, self.store, &edgar)
            .await
            .map_err(InsightError::Failed)
    }

    /// One comparison stage, as the insight step builds its models: own
    /// settings and key, a missing key skips before anything is read. The
    /// mode was checked in `run_job`.
    async fn track_compare(&self) -> std::result::Result<Tick, InsightError> {
        let env = self.env;
        let cfg = compare_step::config(
            text(env, "TRACK_COMPARE_WRITER_PROVIDER").as_deref(),
            text(env, "TRACK_COMPARE_JUDGE_PROVIDER").as_deref(),
            text(env, "TRACK_COMPARE_MONTHLY_CALLS").as_deref(),
        )
        .map_err(InsightError::Config)?;
        let built = self.models(&cfg)?;
        let (models, keys) = match &built {
            Ok((writer, judge, keys)) => (
                Ok(compare_step::Models {
                    writer: writer.as_ref(),
                    judge: judge.as_ref(),
                }),
                keys.each_ref().map(String::as_str),
            ),
            Err(var) => (Err(*var), ["", ""]),
        };
        compare_step::compare_tick(
            now(env),
            insight_step::Mode::Shadow,
            self.store,
            self.store,
            self.store,
            models,
            &cfg,
        )
        .await
        .map_err(|e| InsightError::Failed(redact(&e, &keys)))
    }

    async fn queue_track_text(&self) -> std::result::Result<(), String> {
        self.store.insight_op();
        self.env
            .queue(queue_for("track:text"))
            .map_err(|e| e.to_string())?
            .send(Job {
                job: "track:text".into(),
                at: None,
            })
            .await
            .map_err(|e| e.to_string())
    }

    async fn queue_track_compare(&self) -> std::result::Result<(), String> {
        self.store.insight_op();
        self.env
            .queue(queue_for("track:compare"))
            .map_err(|e| e.to_string())?
            .send(Job {
                job: "track:compare".into(),
                at: None,
            })
            .await
            .map_err(|e| e.to_string())
    }
}

#[event(queue)]
async fn queue(batch: MessageBatch<Job>, env: Env, _ctx: Context) -> Result<()> {
    let store = D1Store::new(env.d1("DB")?, env.bucket("FACTS")?);
    let http = CountingHttp::new(WorkerHttp);
    // Fetch subrequests and D1 queries this invocation has used (Free plan:
    // 50 each).
    let (mut used, mut used_d1) = (0, 0);

    for msg in batch.messages()? {
        let body = msg.body();
        let job = body.job.as_str();
        http.reset();
        store.reset_queries();
        let runner = Runner {
            env: &env,
            store: &store,
            http: http.clone(),
            fired: body
                .at
                .as_deref()
                .and_then(|a| DateTime::parse_from_rfc3339(a).ok())
                .map(|a| a.with_timezone(&Utc)),
        };
        // A config error is alerted (once per job per ET day) and acked, not
        // retried: a retry would fail the same way, and the other messages
        // and the alert delivery below must still run.
        match run_job(now(&env), job, &store, &runner).await {
            Ok(line) => console_log!("{line}"),
            Err(line) => console_error!("{line}"),
        }
        // Free plan: fetch subrequests and D1 queries this job used (50 each
        // per invocation).
        let d1 = store.reset_queries();
        // The insight step's R2 calls and queue sends, which count toward
        // the Free plan's 50 like its fetch.
        let insight = store.reset_insight_ops();
        // Every other job's line stays as it was.
        if matches!(
            job,
            "insight" | "track:summary" | "track:text" | "track:compare"
        ) {
            console_log!(
                "subrequests={} d1={d1} insight_ops={insight} job={job}",
                http.count()
            );
        } else {
            console_log!("subrequests={} d1={d1} job={job}", http.count());
        }
        used += http.count() + insight;
        used_d1 += d1;
        msg.ack();
    }

    http.reset();
    // Whatever the jobs left of the budget; the rest wait for the next invocation.
    let budget = alerts::delivery_budget(used, used_d1);
    alerts::deliver(
        &store,
        &http,
        text(&env, "ALERT_WEBHOOK_URL").as_deref(),
        budget,
    )
    .await;
    console_log!(
        "subrequests={} d1={} job=alerts",
        http.count(),
        store.reset_queries()
    );
    Ok(())
}
