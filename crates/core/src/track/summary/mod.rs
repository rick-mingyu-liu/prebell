//! Watchlist summaries (`track:summary`): a short model-written summary, in
//! English and Chinese, of each 8-K and late-filing notice the watchlist
//! stored, every point tied to a quote that code checks against the stored
//! text. Shadow only: rows go to `tracked_summaries` and nothing reaches a
//! reader. Design: `docs/superpowers/specs/2026-12-12-watchlist-summaries-design.md`.
//!
//! The lead's CPU ruling of 2026-11-17 (`docs/decisions.md`) holds here as
//! in the insight step: a paid reply is stored before any heavy work, so a
//! message killed for CPU never makes a paid call be paid again, and the
//! patterns a message compiles are compiled before it claims and pays. A
//! filing's try goes through stages, recorded in `Record::stage` of its
//! pending row; each message does one filing's next stage:
//!
//! 1. write (`Stage::Write`): claim a call, count the try (`attempts`, and
//!    the call in `calls`), call the writer, store its reply as `Replied`.
//!    No parse and no check here; the stage compiles no pattern.
//! 2. check (`Replied`): count the check try, compile the checks' patterns
//!    (`warm_check`), read the stored reply and run the code checks. Nothing
//!    to summarise is `empty`, no point passing the checks is `refused`
//!    (final, no judge). Else, in the same message:
//! 3. judge (`Checked`): claim a call, count the judge try and the call,
//!    call the judge, store its reply as `Judged`, then in the same message:
//! 4. verdicts (`Judged`): read the stored verdicts (a JSON read, no
//!    pattern) and store the final state, `passed` or `refused`.
//!
//! Bounds: every call is claimed in kv before it is made, under the monthly
//! cap. At most `MAX_ATTEMPTS` writer tries a filing, `MAX_JUDGE_TRIES`
//! judge calls a writer reply and `MAX_ATTEMPTS` check tries a reply, each
//! counted before the work it guards (a killed message still counts); a
//! writer reply that cannot be read, or whose judge fails twice, ends the
//! try, and after `MAX_ATTEMPTS` writer tries the filing is `failed`. So at
//! most 9 model calls a filing and one a message. A claim the cap refuses
//! counts no try.

pub mod check;
pub mod judge;
pub mod write;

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
/// Writer tries a filing gets before it is `failed`, and check tries a
/// stored reply gets.
pub const MAX_ATTEMPTS: i64 = 3;
/// Judge calls one writer reply gets (one call and one retry).
pub const MAX_JUDGE_TRIES: i64 = 2;
/// `TRACK_SUMMARY_MONTHLY_CALLS` when unset.
pub const MONTHLY_CALLS_DEFAULT: u32 = 60;
/// A filing is started only with this many calls left under the cap (the
/// writer's and the judge's).
pub const CALLS_TO_START: u32 = 2;
pub const RECORD_VERSION: &str = "summary-record/v2";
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

/// Where a pending filing's try stands; see the module comment.
#[derive(Serialize, Deserialize, Clone, Copy, Debug, PartialEq, Eq, Default)]
#[serde(rename_all = "snake_case")]
pub enum Stage {
    /// The writer is next (or its call was made and no reply was stored).
    #[default]
    Write,
    /// The writer's reply is stored; the checks are next.
    Replied,
    /// The checks ran; the judge is next.
    Checked,
    /// The judge's reply is stored; its verdicts are next.
    Judged,
    /// The record is final.
    Done,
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
    /// Which writer try this is (1-based).
    pub attempt: i64,
    #[serde(default)]
    pub stage: Stage,
    /// Check runs started on this try's stored reply.
    #[serde(default)]
    pub check_tries: i64,
    /// Judge calls made on this try's stored reply.
    #[serde(default)]
    pub judge_tries: i64,
    /// Why each earlier try of this filing did not finish.
    #[serde(default)]
    pub earlier: Vec<String>,
    pub writer_version: String,
    pub judge_version: String,
    pub writer_model: String,
    pub judge_model: String,
    /// Model calls this try made, counted as each is claimed (never lower
    /// than the calls made).
    pub calls: u32,
    /// The writer's reply as it came.
    pub writer_reply: Option<Value>,
    /// Why the writer gave no usable reply (the try did not finish).
    pub writer_error: Option<String>,
    /// The writer's reason when it found nothing to summarise.
    pub nothing: Option<String>,
    pub points: Vec<PointRecord>,
    /// The judge's replies as they came, each stored before it is read.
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
            stage: Stage::Write,
            check_tries: 0,
            judge_tries: 0,
            earlier: vec![],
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

/// The company's display name (`earnings::watchlist`), else its ticker.
pub fn company_name(ticker: &str) -> String {
    crate::earnings::watchlist::find(ticker)
        .map(|w| w.name.to_string())
        .unwrap_or_else(|| ticker.to_string())
}

/// The patterns the check stage compiles, before it claims and pays for
/// the judge: the insight checks' (refused wording, dates, years, fiscal
/// labels, 百万) and the numbers'. The write, judge and verdict stages
/// compile none.
pub fn warm_check() -> usize {
    crate::insight::check::warm() + crate::numbers::warm()
}

/// Runs the code checks over the writer's points (`items`) into
/// `rec.points`; whether any point passed them (goes to the judge).
pub fn check_points(
    rec: &mut Record,
    items: Vec<Result<Point, String>>,
    src: &SummarySource,
    name: &str,
) -> bool {
    let mut kept: Vec<String> = Vec::new();
    rec.points.clear();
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
    !kept.is_empty()
}

/// The positions of the points sent to the judge: usable and not refused
/// by code (read before verdicts are applied).
fn sent(rec: &Record) -> Vec<usize> {
    (0..rec.points.len())
        .filter(|&i| rec.points[i].point.is_some() && rec.points[i].refusals.is_empty())
        .collect()
}

/// Applies the judge's verdicts (by position over `sent`) and sets the
/// final state.
fn apply_verdicts(rec: &mut Record, sent: &[usize], verdicts: Vec<Option<Verdict>>) {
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
    rec.stage = Stage::Done;
}

/// The kv row counting this ET month's model calls.
pub fn calls_key(now: DateTime<Utc>) -> String {
    format!("track_summary_calls:{}", et(now).format("%Y-%m"))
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
        .unwrap_or_else(|| match rec.stage {
            Stage::Write if rec.calls > 0 => "the writer call never returned".into(),
            _ => "the try did not finish".into(),
        })
}

/// One `track:summary` message, in shadow mode: the next stage of one
/// filing (a filing whose try is under way first, then a late notice before
/// an 8-K, then the newest, filed in the last `SUMMARY_DAYS`). `Ok` is a
/// log line and whether to queue one more message (the next stage, or
/// another filing waits); `Err` a store error, logged.
///
/// D1 queries (each store call is one): write 6 (the candidates, the
/// month's count, the text, the claim, the try's write, the reply's
/// write); check with the judge 7 (the candidates, the text, the check
/// try's write, the claim, the judge try's write, the reply's write, the
/// final write), 4 when it ends without the judge; a judge retry 6; the
/// verdicts alone 2. Plus 2 for an alert, and 1 for the queue mark when the
/// job queues the next message. Model calls: at most 1 a message.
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
    let mut open: Vec<(SummaryCandidate, Option<Record>)> = cands
        .into_iter()
        .filter(|c| c.has_text && matches!(c.state.as_deref(), None | Some("pending")))
        .map(|c| {
            let rec = c
                .record
                .as_deref()
                .and_then(|r| serde_json::from_str::<Record>(r).ok());
            (c, rec)
        })
        .collect();
    // A try under way first, then a late notice before an 8-K, then the
    // newest.
    let key = |(c, r): &(SummaryCandidate, Option<Record>)| {
        (
            r.as_ref().is_some_and(|r| r.stage != Stage::Write),
            is_notice(&c.form),
            c.accepted_at.clone(),
        )
    };
    open.sort_by_key(|x| std::cmp::Reverse(key(x)));
    let others = open.len() > 1;
    let Some((c, prev)) = open.into_iter().next() else {
        return Ok(tick("track:summary: nothing to summarise".into()));
    };
    let mut step = Step {
        now,
        store,
        alerts,
        cfg,
        label: format!(
            "track:summary {} ({} {} of {})",
            c.accession, c.ticker, c.form, c.filing_date
        ),
        row: SummaryRow {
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
        },
        c,
        others,
    };
    match prev {
        Some(rec) if rec.stage == Stage::Replied => step.check(rec, judge_llm).await,
        Some(rec) if rec.stage == Stage::Checked => step.judge(rec, None, judge_llm).await,
        Some(rec) if rec.stage == Stage::Judged => step.verdicts(rec).await,
        prev => step.write(prev, writer).await,
    }
}

/// One message's filing and what it needs to store and report.
struct Step<'a> {
    now: DateTime<Utc>,
    store: &'a dyn SummaryStore,
    alerts: &'a dyn Store,
    cfg: &'a Config,
    c: SummaryCandidate,
    label: String,
    row: SummaryRow,
    /// Another filing waits besides this one.
    others: bool,
}

impl Step<'_> {
    /// Writes the row with `rec` (one D1 query).
    async fn save(&mut self, rec: &Record) -> Result<(), String> {
        self.row.state = rec.state.code().into();
        self.row.points = if rec.state == State::Passed {
            Some(serde_json::to_string(&rec.passed()).map_err(|e| e.to_string())?)
        } else {
            None
        };
        self.row.record = serde_json::to_string(rec).map_err(|e| e.to_string())?;
        self.row.updated_at = iso(self.now);
        self.store.summary_write(&self.row).await
    }

    /// Claims one call under the cap (one D1 query unless the cap is 0).
    async fn claim(&self) -> Result<bool, String> {
        if self.cfg.cap == 0 {
            return Ok(false);
        }
        Ok(self
            .store
            .kv_claim(&calls_key(self.now), self.cfg.cap, &iso(self.now))
            .await?
            .is_some())
    }

    /// The cap is reached: the alert once a month, and the line.
    async fn at_cap(&self, what: &str) -> Tick {
        let month = et(self.now).format("%Y-%m").to_string();
        let msg = format!(
            "Watchlist summaries: the monthly cap of {} model calls is reached for {month}; summaries wait until next month",
            self.cfg.cap
        );
        let note = alert_once(
            self.alerts,
            &format!("track-summary-cap:{month}"),
            "warn",
            &msg,
        )
        .await;
        tick(format!(
            "{what} (monthly cap of {} calls); skipped{note}",
            self.cfg.cap
        ))
    }

    async fn source(&self) -> Result<Option<SummarySource>, String> {
        self.store.summary_source(&self.c.accession).await
    }

    fn try_of(&self) -> String {
        format!("try {} of {MAX_ATTEMPTS}", self.row.attempts)
    }

    /// The line of a final record; another message when another filing
    /// waits.
    fn done(&self, rec: &Record, note: &str) -> Tick {
        let written = rec.points.iter().filter(|p| p.point.is_some()).count();
        Tick {
            line: format!(
                "{}: {}, {} of {written} points passed, {} model calls; {}{note}",
                self.label,
                rec.state.code(),
                rec.passed().len(),
                rec.calls,
                self.try_of()
            ),
            follow_up: self.others,
        }
    }

    /// The `failed` record and its alert (once).
    async fn fail(&mut self, mut rec: Record, why: &str) -> Result<Tick, String> {
        rec.state = State::Failed;
        rec.stage = Stage::Done;
        rec.note = Some(why.to_string());
        self.save(&rec).await?;
        let note = given_up_alert(self.alerts, &self.c, why).await;
        Ok(self.done(&rec, &note))
    }

    /// This writer try cannot finish (its reply unreadable, its judge
    /// failed twice): `failed` after `MAX_ATTEMPTS` tries, else a new
    /// writer try is next, made by a later message (not at once, so a short
    /// outage does not use up every try in seconds).
    async fn try_over(&mut self, mut rec: Record) -> Result<Tick, String> {
        let why = unfinished(&rec);
        if self.row.attempts >= MAX_ATTEMPTS {
            return self.fail(rec, &why).await;
        }
        rec.stage = Stage::Write;
        self.save(&rec).await?;
        Ok(tick(format!(
            "{}: {} did not finish: {why}; a new try waits for a later message",
            self.label,
            self.try_of()
        )))
    }

    /// Stage 1: one writer call, its reply stored before anything reads it.
    async fn write(
        &mut self,
        prev: Option<Record>,
        writer: &dyn LlmProvider,
    ) -> Result<Tick, String> {
        if self.row.attempts >= MAX_ATTEMPTS {
            // Every try began and none finished (killed mid-call): no more.
            let why = prev
                .as_ref()
                .map(unfinished)
                .unwrap_or_else(|| "none of its tries finished".into());
            self.row.state = State::Failed.code().into();
            self.store.summary_write(&self.row).await?;
            let note = given_up_alert(self.alerts, &self.c, &why).await;
            return Ok(Tick {
                line: format!("{}: given up after {MAX_ATTEMPTS} tries{note}", self.label),
                follow_up: self.others,
            });
        }
        if calls_left(self.now, self.store, self.cfg.cap).await? < CALLS_TO_START {
            return Ok(self
                .at_cap(&format!(
                    "track:summary: fewer than {CALLS_TO_START} calls left"
                ))
                .await);
        }
        let Some(src) = self.source().await? else {
            return Ok(tick(format!("{}: no stored text; skipped", self.label)));
        };
        if !self.claim().await? {
            return Ok(self
                .at_cap("track:summary: the writer call was not made")
                .await);
        }
        let mut rec = Record::new(&src, self.cfg);
        if let Some(p) = &prev {
            rec.earlier = p.earlier.clone();
            if p.attempt > 0 {
                rec.earlier
                    .push(format!("try {}: {}", p.attempt, unfinished(p)));
            }
        }
        // The try and the call, counted before the call: a killed message
        // still counts them.
        self.row.attempts += 1;
        self.row.calls += 1;
        rec.attempt = self.row.attempts;
        rec.calls = 1;
        self.save(&rec).await?;
        let (system, user) = write::prompt(&src, &company_name(&src.ticker));
        match writer.complete_json(&system, &user).await {
            Ok(reply) => {
                rec.writer_reply = Some(reply);
                rec.stage = Stage::Replied;
                self.save(&rec).await?;
                Ok(Tick {
                    line: format!(
                        "{}: writer replied; checks queued; {}",
                        self.label,
                        self.try_of()
                    ),
                    follow_up: true,
                })
            }
            Err(e) => {
                let why = format!("writer call failed: {e}");
                rec.writer_error = Some(why.clone());
                if self.row.attempts >= MAX_ATTEMPTS {
                    return self.fail(rec, &why).await;
                }
                self.save(&rec).await?;
                // Tried again by a later message, not at once.
                Ok(tick(format!("{}: {why}; {}", self.label, self.try_of())))
            }
        }
    }

    /// Stage 2: the code checks over the stored reply, then the judge.
    async fn check(
        &mut self,
        mut rec: Record,
        judge_llm: &dyn LlmProvider,
    ) -> Result<Tick, String> {
        if rec.check_tries >= MAX_ATTEMPTS {
            return self
                .fail(rec, "the code checks never finished on the stored reply")
                .await;
        }
        let Some(src) = self.source().await? else {
            return Ok(tick(format!("{}: no stored text; skipped", self.label)));
        };
        // Counted before the checks, so a message killed during them counts.
        rec.check_tries += 1;
        self.save(&rec).await?;
        warm_check();
        let reply = rec.writer_reply.clone().unwrap_or(Value::Null);
        let items = match write::parse(&reply) {
            Err(e) => {
                rec.writer_error = Some(e);
                return self.try_over(rec).await;
            }
            Ok(Written::Nothing(why)) => {
                rec.nothing = Some(why);
                rec.state = State::Empty;
                rec.stage = Stage::Done;
                self.save(&rec).await?;
                return Ok(self.done(&rec, ""));
            }
            Ok(Written::Points(items)) => items,
        };
        if !check_points(&mut rec, items, &src, &company_name(&src.ticker)) {
            rec.state = State::Refused;
            rec.stage = Stage::Done;
            rec.note = Some("no point passed the code checks; the judge was not called".into());
            self.save(&rec).await?;
            return Ok(self.done(&rec, ""));
        }
        rec.stage = Stage::Checked;
        self.judge(rec, Some(src), judge_llm).await
    }

    /// Stage 3: one judge call, its reply stored before it is read.
    async fn judge(
        &mut self,
        mut rec: Record,
        src: Option<SummarySource>,
        judge_llm: &dyn LlmProvider,
    ) -> Result<Tick, String> {
        if rec.judge_tries >= MAX_JUDGE_TRIES {
            return self.try_over(rec).await;
        }
        let src = match src {
            Some(s) => s,
            None => match self.source().await? {
                Some(s) => s,
                None => return Ok(tick(format!("{}: no stored text; skipped", self.label))),
            },
        };
        if !self.claim().await? {
            // The checks' result is kept; the judge waits for the cap. No
            // try is counted.
            self.save(&rec).await?;
            return Ok(self
                .at_cap(&format!("{}: the judge waits", self.label))
                .await);
        }
        rec.judge_tries += 1;
        rec.calls += 1;
        self.row.calls += 1;
        self.save(&rec).await?;
        let points: Vec<Point> = sent(&rec)
            .iter()
            .filter_map(|&i| rec.points[i].point.clone())
            .collect();
        let (system, user) = judge::prompt(&src, &company_name(&src.ticker), &points);
        match judge_llm.complete_json_strict(&system, &user).await {
            Ok(reply) => {
                rec.judge_replies.push(reply);
                rec.stage = Stage::Judged;
                self.save(&rec).await?;
                self.verdicts(rec).await
            }
            Err(e) => {
                rec.judge_errors.push(format!("judge call failed: {e}"));
                self.retry_judge(rec).await
            }
        }
    }

    /// A judge call failed or its reply could not be read: one retry, else
    /// the try is over.
    async fn retry_judge(&mut self, mut rec: Record) -> Result<Tick, String> {
        rec.stage = Stage::Checked;
        if rec.judge_tries >= MAX_JUDGE_TRIES {
            return self.try_over(rec).await;
        }
        self.save(&rec).await?;
        let why = rec.judge_errors.last().cloned().unwrap_or_default();
        Ok(Tick {
            line: format!(
                "{}: {why}; judge retry queued; {}",
                self.label,
                self.try_of()
            ),
            follow_up: true,
        })
    }

    /// Stage 4: the stored judge reply read, the final state stored.
    async fn verdicts(&mut self, mut rec: Record) -> Result<Tick, String> {
        let sent = sent(&rec);
        let reply = rec.judge_replies.last().cloned().unwrap_or(Value::Null);
        match judge::parse(&reply, sent.len()) {
            Ok(v) => {
                apply_verdicts(&mut rec, &sent, v);
                self.save(&rec).await?;
                Ok(self.done(&rec, ""))
            }
            Err(e) => {
                rec.judge_errors.push(e);
                self.retry_judge(rec).await
            }
        }
    }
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
