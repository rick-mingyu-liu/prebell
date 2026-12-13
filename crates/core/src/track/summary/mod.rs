//! Watchlist summaries (`track:summary`): a short model-written summary, in
//! English and Chinese, of each 8-K and late-filing notice the watchlist
//! stored, every point tied to a quote that code checks against the stored
//! text. Shadow only: rows go to `tracked_summaries` and nothing reaches a
//! reader. Design: `docs/superpowers/specs/2026-12-12-watchlist-summaries-design.md`.
//!
//! One message summarises one filing (a late notice before an 8-K, then the
//! newest first, filed in the last `SUMMARY_DAYS`): the try is recorded,
//! then the writer is called, the code checks run (`check`), and the judge
//! is called over the points that passed (`judge`), with one retry when its
//! reply cannot be read. At most 3 model calls a try and `MAX_ATTEMPTS`
//! tries a filing, each call claimed under the monthly cap before it is
//! made.

pub mod check;
pub mod judge;
pub mod write;

use async_trait::async_trait;
use chrono::{DateTime, Duration, Utc};
use serde::{Deserialize, Serialize};
use serde_json::Value;

use super::store::{SummaryCandidate, SummaryRow, SummarySource, SummaryStore};
use super::{is_notice, iso};
use crate::clock::et;
use crate::earnings::store::EarningsStore;
use crate::insight::step::{provider, Config, Mode, Tick};
use crate::providers::LlmProvider;
use crate::store::Store;
use judge::{Verdict, JUDGE_VERSION};
use write::{Written, WRITER_VERSION};

/// Filings filed this many days back are summarised; older ones are not.
pub const SUMMARY_DAYS: i64 = 45;
/// Points a summary has at most; the writer's extras are refused.
pub const MAX_POINTS: usize = 4;
/// Tries a filing gets before it is `failed`.
pub const MAX_ATTEMPTS: i64 = 3;
/// `TRACK_SUMMARY_MONTHLY_CALLS` when unset.
pub const MONTHLY_CALLS_DEFAULT: u32 = 60;
/// A filing is started only with this many calls left under the cap (the
/// writer's and the judge's).
pub const CALLS_TO_START: u32 = 2;
pub const RECORD_VERSION: &str = "summary-record/v1";
/// kv: RFC 3339, when the last `track:summary` message was queued.
pub const KV_QUEUED: &str = "track_summary_queued";
/// A `track:check` that read no document queues a summary message only
/// when none was queued this long ago.
pub const QUEUE_EVERY_MINUTES: i64 = 60;

/// `TRACK_SUMMARY_MODE`: unset or `off` is `Off`, `shadow` is `Shadow`,
/// anything else a config error.
pub fn mode(raw: Option<&str>) -> Result<Mode, String> {
    match raw {
        None | Some("off") => Ok(Mode::Off),
        Some("shadow") => Ok(Mode::Shadow),
        Some(other) => Err(format!(
            "unknown TRACK_SUMMARY_MODE: {other} (use off or shadow)"
        )),
    }
}

/// `TRACK_SUMMARY_WRITER_PROVIDER`, `TRACK_SUMMARY_JUDGE_PROVIDER` (both
/// default `claude`) and `TRACK_SUMMARY_MONTHLY_CALLS` (default
/// `MONTHLY_CALLS_DEFAULT`).
pub fn config(
    writer: Option<&str>,
    judge: Option<&str>,
    monthly_calls: Option<&str>,
) -> Result<Config, String> {
    let (writer, writer_model) = provider("TRACK_SUMMARY_WRITER_PROVIDER", writer)?;
    let (judge, judge_model) = provider("TRACK_SUMMARY_JUDGE_PROVIDER", judge)?;
    let cap = match monthly_calls {
        None => MONTHLY_CALLS_DEFAULT,
        Some(raw) => raw.trim().parse().map_err(|_| {
            format!("TRACK_SUMMARY_MONTHLY_CALLS is not a whole number of calls: {raw}")
        })?,
    };
    Ok(Config {
        writer,
        judge,
        writer_model,
        judge_model,
        cap,
    })
}

/// One point of a summary.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
pub struct Point {
    pub quote: String,
    pub en: String,
    pub zh: String,
}

/// `tracked_summaries.state`.
#[derive(Serialize, Deserialize, Clone, Copy, Debug, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum State {
    /// A try was started and did not finish.
    Pending,
    /// At least one point passed the checks and the judge.
    Passed,
    /// The writer said there is nothing to summarise.
    Empty,
    /// Points were written and none passed.
    Refused,
    /// Given up after `MAX_ATTEMPTS` tries that did not finish.
    Failed,
}

impl State {
    pub fn code(self) -> &'static str {
        match self {
            State::Pending => "pending",
            State::Passed => "passed",
            State::Empty => "empty",
            State::Refused => "refused",
            State::Failed => "failed",
        }
    }
}

/// One item of the writer's points list and what became of it.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Default)]
pub struct PointRecord {
    /// `None` when the item was unusable (`error`).
    pub point: Option<Point>,
    pub error: Option<String>,
    /// The code checks' refusals; empty when it went to the judge.
    pub refusals: Vec<String>,
    pub verdict: Option<Verdict>,
    pub passed: bool,
}

/// The audit record of one try (`tracked_summaries.record`): what Rick
/// reads in shadow.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
pub struct Record {
    pub version: String,
    pub state: State,
    pub accession: String,
    pub ticker: String,
    pub form: String,
    pub filing_date: String,
    pub text_cut: bool,
    /// Which try this is (1-based).
    pub attempt: i64,
    pub writer_version: String,
    pub judge_version: String,
    pub writer_model: String,
    pub judge_model: String,
    /// Model calls this try made.
    pub calls: u32,
    /// The writer's reply as it came.
    pub writer_reply: Option<Value>,
    /// Why the writer gave no usable reply (the try did not finish).
    pub writer_error: Option<String>,
    /// The writer's reason when it found nothing to summarise.
    pub nothing: Option<String>,
    pub points: Vec<PointRecord>,
    /// The judge's replies as they came (two when the first was retried).
    pub judge_replies: Vec<Value>,
    pub judge_errors: Vec<String>,
    pub note: Option<String>,
}

impl Record {
    pub fn new(src: &SummarySource, cfg: &Config) -> Record {
        Record {
            version: RECORD_VERSION.into(),
            state: State::Pending,
            accession: src.accession.clone(),
            ticker: src.ticker.clone(),
            form: src.form.clone(),
            filing_date: src.filing_date.clone(),
            text_cut: src.cut,
            attempt: 0,
            writer_version: WRITER_VERSION.into(),
            judge_version: JUDGE_VERSION.into(),
            writer_model: cfg.writer_model.into(),
            judge_model: cfg.judge_model.into(),
            calls: 0,
            writer_reply: None,
            writer_error: None,
            nothing: None,
            points: vec![],
            judge_replies: vec![],
            judge_errors: vec![],
            note: None,
        }
    }

    /// The points that passed the checks and the judge.
    pub fn passed(&self) -> Vec<Point> {
        self.points
            .iter()
            .filter(|p| p.passed)
            .filter_map(|p| p.point.clone())
            .collect()
    }
}

/// Counts one model call before it is made.
#[async_trait(?Send)]
pub trait Claim {
    /// `false` when no call may be made.
    async fn claim(&self) -> Result<bool, String>;
}

/// The company's display name (`earnings::watchlist`), else its ticker.
pub fn company_name(ticker: &str) -> String {
    crate::earnings::watchlist::find(ticker)
        .map(|w| w.name.to_string())
        .unwrap_or_else(|| ticker.to_string())
}

/// One try over `src`, whose company is called `name` (`company_name`):
/// the writer, the code checks and the judge, each call claimed first. The record's state is `Pending` when the try did not
/// finish (a call failed or was not made, the writer's reply was neither
/// shape, the judge's could not be read twice). `Err` only for a store
/// error from `claim`.
pub async fn summarise(
    src: &SummarySource,
    name: &str,
    writer: &dyn LlmProvider,
    judge_llm: &dyn LlmProvider,
    cfg: &Config,
    claim: &dyn Claim,
) -> Result<Record, String> {
    let mut rec = Record::new(src, cfg);
    let cap_note = "not made: the monthly cap of model calls was reached".to_string();
    if !claim.claim().await? {
        rec.writer_error = Some(cap_note);
        return Ok(rec);
    }
    rec.calls += 1;
    let (system, user) = write::prompt(src, name);
    let reply = match writer.complete_json(&system, &user).await {
        Ok(v) => v,
        Err(e) => {
            rec.writer_error = Some(format!("writer call failed: {e}"));
            return Ok(rec);
        }
    };
    let written = write::parse(&reply);
    rec.writer_reply = Some(reply);
    let items = match written {
        Err(e) => {
            rec.writer_error = Some(e);
            return Ok(rec);
        }
        Ok(Written::Nothing(why)) => {
            rec.nothing = Some(why);
            rec.state = State::Empty;
            return Ok(rec);
        }
        Ok(Written::Points(items)) => items,
    };
    let mut kept: Vec<String> = Vec::new();
    for (i, item) in items.into_iter().enumerate() {
        let mut pr = PointRecord::default();
        match item {
            Err(e) => pr.error = Some(e),
            Ok(p) => {
                pr.refusals = if i >= MAX_POINTS {
                    vec![format!(
                        "point {}: more than {MAX_POINTS} points; the extras are refused",
                        i + 1
                    )]
                } else {
                    let earlier: Vec<&str> = kept.iter().map(String::as_str).collect();
                    check::check(&p, src, name, &earlier)
                };
                if pr.refusals.is_empty() {
                    kept.push(p.quote.clone());
                }
                pr.point = Some(p);
            }
        }
        rec.points.push(pr);
    }
    let sent: Vec<usize> = (0..rec.points.len())
        .filter(|&i| rec.points[i].point.is_some() && rec.points[i].refusals.is_empty())
        .collect();
    if sent.is_empty() {
        rec.state = State::Refused;
        rec.note = Some("no point passed the code checks; the judge was not called".into());
        return Ok(rec);
    }
    let points: Vec<Point> = sent
        .iter()
        .filter_map(|&i| rec.points[i].point.clone())
        .collect();
    let (system, user) = judge::prompt(src, name, &points);
    let mut verdicts = None;
    // One call, and one retry when its reply cannot be read.
    for _ in 0..2 {
        if !claim.claim().await? {
            rec.judge_errors.push(cap_note.clone());
            break;
        }
        rec.calls += 1;
        match judge_llm.complete_json_strict(&system, &user).await {
            Ok(reply) => {
                let parsed = judge::parse(&reply, points.len());
                rec.judge_replies.push(reply);
                match parsed {
                    Ok(v) => {
                        verdicts = Some(v);
                        break;
                    }
                    Err(e) => rec.judge_errors.push(e),
                }
            }
            Err(e) => rec.judge_errors.push(format!("judge call failed: {e}")),
        }
    }
    let Some(verdicts) = verdicts else {
        return Ok(rec);
    };
    for (k, &i) in sent.iter().enumerate() {
        let v = verdicts[k].clone();
        let p = &mut rec.points[i];
        p.passed = v.as_ref().is_some_and(Verdict::passed);
        if v.is_none() {
            p.refusals
                .push("judge: the reply has no verdict for this point".into());
        }
        p.verdict = v;
    }
    rec.state = if rec.points.iter().any(|p| p.passed) {
        State::Passed
    } else {
        State::Refused
    };
    Ok(rec)
}

/// The kv row counting this ET month's model calls.
pub fn calls_key(now: DateTime<Utc>) -> String {
    format!("track_summary_calls:{}", et(now).format("%Y-%m"))
}

struct KvClaim<'a> {
    store: &'a dyn SummaryStore,
    key: String,
    cap: u32,
    now: String,
}

#[async_trait(?Send)]
impl Claim for KvClaim<'_> {
    async fn claim(&self) -> Result<bool, String> {
        if self.cap == 0 {
            return Ok(false);
        }
        Ok(self
            .store
            .kv_claim(&self.key, self.cap, &self.now)
            .await?
            .is_some())
    }
}

/// The calls left under this month's cap; an unreadable count reads as the
/// cap reached.
async fn calls_left(now: DateTime<Utc>, store: &dyn SummaryStore, cap: u32) -> Result<u32, String> {
    let used: u32 = match store.kv_get(&calls_key(now)).await? {
        Some(v) => v.trim().parse().unwrap_or(cap),
        None => 0,
    };
    Ok(cap.saturating_sub(used))
}

fn tick(line: String) -> Tick {
    Tick {
        line,
        follow_up: false,
    }
}

/// Adds the alert `key` unless one exists; the line's note.
async fn alert_once(alerts: &dyn Store, key: &str, level: &str, msg: &str) -> String {
    match alerts.has_alert(key).await {
        Ok(true) => String::new(),
        Ok(false) => match alerts.add_alert(key, level, msg).await {
            Ok(()) => format!("; alerted {key}"),
            Err(e) => format!("; alert {key} failed: {e}"),
        },
        Err(e) => format!("; alert {key} failed: {e}"),
    }
}

async fn given_up_alert(alerts: &dyn Store, c: &SummaryCandidate, why: &str) -> String {
    let msg = format!(
        "Watchlist summaries: gave up summarising the {} that {} filed on {} after {MAX_ATTEMPTS} tries: {why}",
        c.form, c.ticker, c.filing_date
    );
    alert_once(
        alerts,
        &format!("track-summary-failed:{}", c.accession),
        "warn",
        &msg,
    )
    .await
}

/// Why a try did not finish, from its record.
fn unfinished(rec: &Record) -> String {
    rec.writer_error
        .clone()
        .or_else(|| rec.judge_errors.last().cloned())
        .unwrap_or_else(|| "the try did not finish".into())
}

/// One `track:summary` message, in shadow mode. `Ok` is a log line and
/// whether another filing waits (queue one more message); `Err` a store
/// error, logged.
///
/// D1 queries: the candidates, the month's count, the filing's text, the
/// try's write, one claim per model call (at most 3) and the final write:
/// at most 8, plus 2 for an alert and 1 for the queue mark when the job
/// queues the next message. Model calls: at most 3 a try, so at most 9 for
/// a filing whose 3 tries never finish.
pub async fn summary_tick(
    now: DateTime<Utc>,
    store: &dyn SummaryStore,
    alerts: &dyn Store,
    writer: &dyn LlmProvider,
    judge_llm: &dyn LlmProvider,
    cfg: &Config,
) -> Result<Tick, String> {
    let since = (et(now).date_naive() - Duration::days(SUMMARY_DAYS))
        .format("%Y-%m-%d")
        .to_string();
    let cands = match store.summary_candidates(&since).await {
        Ok(c) => c,
        Err(e) if super::missing_table(&e) => {
            return Ok(tick(
                "track:summary: tables missing (apply migration 0011); skipped".into(),
            ))
        }
        Err(e) => return Err(e),
    };
    let mut open: Vec<SummaryCandidate> = cands
        .into_iter()
        .filter(|c| c.has_text && matches!(c.state.as_deref(), None | Some("pending")))
        .collect();
    // A late notice before an 8-K, then the newest first.
    open.sort_by(|a, b| {
        (is_notice(&b.form), &b.accepted_at).cmp(&(is_notice(&a.form), &a.accepted_at))
    });
    let Some(c) = open.first().cloned() else {
        return Ok(tick("track:summary: nothing to summarise".into()));
    };
    let others = open.len() > 1;
    let label = format!(
        "track:summary {} ({} {} of {})",
        c.accession, c.ticker, c.form, c.filing_date
    );
    let mut row = SummaryRow {
        accession: c.accession.clone(),
        ticker: c.ticker.clone(),
        state: State::Pending.code().into(),
        attempts: c.attempts,
        calls: c.calls,
        points: None,
        record: c.record.clone().unwrap_or_else(|| "{}".into()),
        writer_version: WRITER_VERSION.into(),
        judge_version: JUDGE_VERSION.into(),
        created_at: c.created_at.clone().unwrap_or_else(|| iso(now)),
        updated_at: iso(now),
    };
    if c.attempts >= MAX_ATTEMPTS {
        // Every try began and none finished (killed mid-call): no more.
        row.state = State::Failed.code().into();
        store.summary_write(&row).await?;
        let note = given_up_alert(alerts, &c, "none of its tries finished").await;
        return Ok(Tick {
            line: format!("{label}: given up after {MAX_ATTEMPTS} tries{note}"),
            follow_up: others,
        });
    }
    if calls_left(now, store, cfg.cap).await? < CALLS_TO_START {
        let month = et(now).format("%Y-%m").to_string();
        let msg = format!(
            "Watchlist summaries: the monthly cap of {} model calls is reached for {month}; summaries wait until next month",
            cfg.cap
        );
        let key = format!("track-summary-cap:{month}");
        let note = alert_once(alerts, &key, "warn", &msg).await;
        return Ok(tick(format!(
            "track:summary: fewer than {CALLS_TO_START} of the monthly cap of {} calls left; skipped{note}",
            cfg.cap
        )));
    }
    let Some(src) = store.summary_source(&c.accession).await? else {
        return Ok(tick(format!("{label}: no stored text; skipped")));
    };
    // Counted before the writer call, so a killed try still counts.
    row.attempts += 1;
    let mut started = Record::new(&src, cfg);
    started.attempt = row.attempts;
    started.note = Some("try started".into());
    row.record = serde_json::to_string(&started).map_err(|e| e.to_string())?;
    store.summary_write(&row).await?;

    let claim = KvClaim {
        store,
        key: calls_key(now),
        cap: cfg.cap,
        now: iso(now),
    };
    let name = company_name(&src.ticker);
    let mut rec = summarise(&src, &name, writer, judge_llm, cfg, &claim).await?;
    rec.attempt = row.attempts;
    let given_up = rec.state == State::Pending && row.attempts >= MAX_ATTEMPTS;
    if given_up {
        rec.state = State::Failed;
    }
    let passed = rec.passed();
    row.state = rec.state.code().into();
    row.calls += i64::from(rec.calls);
    row.points = if rec.state == State::Passed {
        Some(serde_json::to_string(&passed).map_err(|e| e.to_string())?)
    } else {
        None
    };
    row.record = serde_json::to_string(&rec).map_err(|e| e.to_string())?;
    row.updated_at = iso(now);
    store.summary_write(&row).await?;
    let note = if given_up {
        given_up_alert(alerts, &c, &unfinished(&rec)).await
    } else if rec.state == State::Pending {
        format!("; {}", unfinished(&rec))
    } else {
        String::new()
    };
    let written = rec.points.iter().filter(|p| p.point.is_some()).count();
    Ok(Tick {
        line: format!(
            "{label}: {}, {} of {written} points passed, {} model calls; try {} of {MAX_ATTEMPTS}{note}",
            rec.state.code(),
            passed.len(),
            rec.calls,
            row.attempts
        ),
        // A try that did not finish is tried again by a later message, not
        // at once.
        follow_up: others && rec.state != State::Pending,
    })
}

/// Whether a `track:check` (in shadow mode) queues a `track:summary`
/// message: when it read a document, or when none was queued in the last
/// `QUEUE_EVERY_MINUTES` (an unreadable or future mark reads as none).
pub async fn queue_due(
    read_doc: bool,
    es: &dyn EarningsStore,
    now: DateTime<Utc>,
) -> Result<bool, String> {
    if read_doc {
        return Ok(true);
    }
    let last = es
        .kv_get(KV_QUEUED)
        .await?
        .and_then(|v| DateTime::parse_from_rfc3339(&v).ok())
        .map(|v| v.with_timezone(&Utc))
        .filter(|v| *v <= now);
    Ok(last.is_none_or(|t| now - t >= Duration::minutes(QUEUE_EVERY_MINUTES)))
}

#[cfg(test)]
mod tests;
