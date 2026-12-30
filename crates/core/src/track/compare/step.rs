//! The `track:compare` step (design section 7): the stages that turn a
//! stored brief into points, one stage of one comparison a message. Shadow
//! only: rows go to `tracked_comparisons` and nothing reaches a reader.
//!
//! The CPU ruling of 2026-11-17 (`docs/decisions.md`) holds as in
//! `track::summary`: a paid reply is stored before any heavy work, and the
//! patterns a message compiles are compiled before it claims and pays. A
//! comparison's stage is `Record::stage` of its pending row:
//!
//! 1. `Brief`: the brief is not stored yet. A comparison with no row, or at
//!    this stage, is not taken up by the stages here.
//! 2. `Write`: claim a call, count the try, call the writer, store its reply
//!    as `Replied`. No parse and no check; no pattern is compiled.
//! 3. `Replied`: count the check try, compile the checks' patterns, read the
//!    stored reply and run the code checks. "Nothing" is `empty`, no point
//!    left is `refused` (final, no judge). Else, in the same message:
//! 4. `Checked`: claim a call, count the judge try, call the judge, store
//!    its reply as `Judged`, and in the same message:
//! 5. `Judged`: read the stored verdicts and store the final state.
//!
//! Bounds: every call is claimed in kv before it is made, under the monthly
//! cap. At most `MAX_WRITER_TRIES` writer tries a comparison,
//! `MAX_JUDGE_TRIES` judge calls a writer reply and `MAX_CHECK_TRIES` check
//! tries a reply, each counted before the work it guards. So at most 6 model
//! calls a comparison and one a message. A claim the cap refuses counts no
//! try. A comparison at any stage that is not final `COMPARE_DAYS` after its
//! report was filed is `failed` with its alert (design section 2).

use std::cell::{Cell, RefCell};
use std::collections::BTreeMap;

use async_trait::async_trait;
use chrono::{DateTime, Duration, Utc};
use serde::{Deserialize, Serialize};
use serde_json::Value;

use super::brief::{Brief, Kind, LeftOut, ReportFacts, Section};
use super::check;
use super::judge::{self, Verdict, JUDGE_VERSION};
use super::write::{self, Point, Shape, Written, MAX_POINTS, WRITER_VERSION};
use crate::clock::et;
use crate::insight::step::{provider, Config, Mode, Tick};
use crate::providers::LlmProvider;
use crate::store::Store;
use crate::track::iso;
use crate::track::store::FilingRow;
use crate::track::summary::{company_name, warm_check};

/// Reports filed this many days back are compared. An older one is not
/// taken up, and a comparison not final by then is `failed`.
pub const COMPARE_DAYS: i64 = 45;
/// Writer tries a comparison gets before it is `failed`.
pub const MAX_WRITER_TRIES: i64 = 2;
/// Judge calls one writer reply gets (one call and one retry).
pub const MAX_JUDGE_TRIES: i64 = 2;
/// Check tries one writer reply gets.
pub const MAX_CHECK_TRIES: i64 = 3;
/// `TRACK_COMPARE_MONTHLY_CALLS` when unset.
pub const MONTHLY_CALLS_DEFAULT: u32 = 20;
/// A writer try starts only with this many calls left under the cap (the
/// writer's and the judge's).
pub const CALLS_TO_START: u32 = 2;
pub const RECORD_VERSION: &str = "compare-record/v1";

/// `TRACK_COMPARE_MODE`: unset or `off` is `Off`, `shadow` is `Shadow`,
/// anything else a config error.
pub fn mode(raw: Option<&str>) -> Result<Mode, String> {
    match raw {
        None | Some("off") => Ok(Mode::Off),
        Some("shadow") => Ok(Mode::Shadow),
        Some(other) => Err(format!(
            "unknown TRACK_COMPARE_MODE: {other} (use off or shadow)"
        )),
    }
}

/// `TRACK_COMPARE_WRITER_PROVIDER`, `TRACK_COMPARE_JUDGE_PROVIDER` (both
/// default `claude`) and `TRACK_COMPARE_MONTHLY_CALLS` (default
/// `MONTHLY_CALLS_DEFAULT`).
pub fn config(
    writer: Option<&str>,
    judge: Option<&str>,
    monthly_calls: Option<&str>,
) -> Result<Config, String> {
    let (writer, writer_model) = provider("TRACK_COMPARE_WRITER_PROVIDER", writer)?;
    let (judge, judge_model) = provider("TRACK_COMPARE_JUDGE_PROVIDER", judge)?;
    let cap = match monthly_calls {
        None => MONTHLY_CALLS_DEFAULT,
        Some(raw) => raw.trim().parse().map_err(|_| {
            format!("TRACK_COMPARE_MONTHLY_CALLS is not a whole number of calls: {raw}")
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

/// `tracked_comparisons.state`, as the stages here set it.
#[derive(Serialize, Deserialize, Clone, Copy, Debug, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum State {
    /// A stage is under way or waits.
    Pending,
    /// At least one point passed the checks and the judge.
    Passed,
    /// Nothing changed, or the writer found no change worth a point.
    Empty,
    /// Points were written and none passed.
    Refused,
    /// Given up after the tries.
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

/// Where a pending comparison stands; see the module comment.
#[derive(Serialize, Deserialize, Clone, Copy, Debug, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum Stage {
    /// No brief is stored yet.
    Brief,
    /// The writer is next (or its call was made and no reply was stored).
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

impl Stage {
    pub fn code(self) -> &'static str {
        match self {
            Stage::Brief => "brief",
            Stage::Write => "write",
            Stage::Replied => "replied",
            Stage::Checked => "checked",
            Stage::Judged => "judged",
            Stage::Done => "done",
        }
    }

    /// `record.stage` as a candidate carries it.
    fn of_code(code: &str) -> Option<Stage> {
        serde_json::from_value(Value::String(code.to_string())).ok()
    }
}

/// A brief's facts besides its units, for the record.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Default)]
pub struct BriefCounts {
    pub like_for_like: bool,
    pub units: u32,
    pub chars: u32,
    pub left_out: LeftOut,
    pub missing: Vec<Section>,
    /// Accessions, the previous report first.
    pub baseline: Vec<String>,
    pub baseline_missing: Vec<String>,
}

/// One item of the writer's points list and what became of it.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Default)]
pub struct PointRecord {
    /// `None` when the item was unusable (`error`).
    pub point: Option<Point>,
    pub error: Option<String>,
    /// Its unit's, from the brief; `None` when it names no unit.
    pub kind: Option<Kind>,
    pub section: Option<Section>,
    /// The code checks' refusals; empty when it went to the judge.
    pub refusals: Vec<String>,
    pub verdict: Option<Verdict>,
    pub passed: bool,
}

/// One item of `tracked_comparisons.points`.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
pub struct StoredPoint {
    pub kind: Kind,
    pub section: Section,
    pub shape: Shape,
    #[serde(flatten)]
    pub point: Point,
}

/// The audit record of one comparison (`tracked_comparisons.record`): what
/// Rick reads in shadow.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
pub struct Record {
    pub version: String,
    pub state: State,
    pub stage: Stage,
    /// The new report.
    pub accession: String,
    pub ticker: String,
    pub form: String,
    pub filing_date: String,
    /// The report it is compared with; `None` while unknown.
    pub previous: Option<ReportFacts>,
    pub brief: BriefCounts,
    /// Tries of the brief stage, each counted before it reads the texts.
    pub brief_tries: i64,
    /// Why the brief could not be built, when its tries ran out.
    pub brief_error: Option<String>,
    /// Writer tries started.
    pub attempts: i64,
    /// Model calls over all tries, counted as each is claimed (never lower
    /// than the calls made).
    pub calls: i64,
    /// Check runs started on this try's stored reply.
    pub check_tries: i64,
    /// Judge calls made on this try's stored reply.
    pub judge_tries: i64,
    /// Why each earlier writer try did not finish.
    pub earlier: Vec<String>,
    pub writer_version: String,
    pub judge_version: String,
    pub writer_model: String,
    pub judge_model: String,
    /// The writer's reply as it came.
    pub writer_reply: Option<Value>,
    /// Why the writer gave no usable reply (the try did not finish).
    pub writer_error: Option<String>,
    /// The writer's reason when it found no change worth a point.
    pub nothing: Option<String>,
    pub points: Vec<PointRecord>,
    /// The judge's replies as they came, each stored before it is read.
    pub judge_replies: Vec<Value>,
    pub judge_errors: Vec<String>,
    pub note: Option<String>,
}

impl Record {
    /// A comparison before its first writer try: at `Brief` without a
    /// brief, at `Write` with one, and final (`empty`) when the brief has no
    /// unit (design section 4, rule 9).
    pub fn new(c: &CompareCandidate, brief: Option<&Brief>, cfg: &Config) -> Record {
        let (state, stage) = match brief {
            None => (State::Pending, Stage::Brief),
            Some(b) if b.units.is_empty() => (State::Empty, Stage::Done),
            Some(_) => (State::Pending, Stage::Write),
        };
        Record {
            version: RECORD_VERSION.into(),
            state,
            stage,
            accession: c.accession.clone(),
            ticker: c.ticker.clone(),
            form: c.form.clone(),
            filing_date: c.filing_date.clone(),
            previous: brief.map(|b| b.previous.clone()),
            brief: brief
                .map(|b| BriefCounts {
                    like_for_like: b.like_for_like,
                    units: b.units.len() as u32,
                    chars: b.chars,
                    left_out: b.left_out.clone(),
                    missing: b.missing.clone(),
                    baseline: std::iter::once(&b.previous)
                        .chain(&b.others)
                        .map(|r| r.accession.clone())
                        .collect(),
                    baseline_missing: b.baseline_missing.clone(),
                })
                .unwrap_or_default(),
            brief_tries: 0,
            brief_error: None,
            attempts: 0,
            calls: 0,
            check_tries: 0,
            judge_tries: 0,
            earlier: vec![],
            writer_version: WRITER_VERSION.into(),
            judge_version: JUDGE_VERSION.into(),
            writer_model: cfg.writer_model.into(),
            judge_model: cfg.judge_model.into(),
            writer_reply: None,
            writer_error: None,
            nothing: None,
            points: vec![],
            judge_replies: vec![],
            judge_errors: vec![],
            note: None,
        }
    }

    /// The record of the next writer try, its try and its call counted: what
    /// the comparison is, and why the try before it did not finish.
    fn next_try(mut self, cfg: &Config) -> Record {
        if self.attempts > 0 {
            let why = format!("try {}: {}", self.attempts, self.unfinished());
            self.earlier.push(why);
        }
        Record {
            stage: Stage::Write,
            attempts: self.attempts + 1,
            calls: self.calls + 1,
            check_tries: 0,
            judge_tries: 0,
            writer_version: WRITER_VERSION.into(),
            judge_version: JUDGE_VERSION.into(),
            writer_model: cfg.writer_model.into(),
            judge_model: cfg.judge_model.into(),
            writer_reply: None,
            writer_error: None,
            points: vec![],
            judge_replies: vec![],
            judge_errors: vec![],
            ..self
        }
    }

    /// Why the last writer try did not finish.
    fn unfinished(&self) -> String {
        if let Some(e) = &self.writer_error {
            return e.clone();
        }
        if self.writer_reply.is_none() {
            return "the writer call never returned".into();
        }
        match self.judge_errors.last() {
            Some(e) => e.clone(),
            None => "the judge call never returned".into(),
        }
    }

    /// The points that passed the checks and the judge, as stored.
    pub fn passed(&self) -> Vec<StoredPoint> {
        self.points
            .iter()
            .filter(|p| p.passed)
            .filter_map(|p| {
                let point = p.point.clone()?;
                Some(StoredPoint {
                    kind: p.kind?,
                    section: p.section?,
                    shape: point.shape(),
                    point,
                })
            })
            .collect()
    }

    /// The row that stores this record. `brief` is `None`: a write without
    /// one keeps the stored brief.
    pub fn row(&self, now: DateTime<Utc>) -> Result<CompareRow, String> {
        let json = |r: serde_json::Result<String>| r.map_err(|e| e.to_string());
        Ok(CompareRow {
            accession: self.accession.clone(),
            ticker: self.ticker.clone(),
            previous: self.previous.as_ref().map(|p| p.accession.clone()),
            state: self.state.code().into(),
            attempts: self.attempts,
            calls: self.calls,
            brief: None,
            points: match self.state {
                State::Passed => Some(json(serde_json::to_string(&self.passed()))?),
                _ => None,
            },
            record: json(serde_json::to_string(self))?,
            writer_version: self.writer_version.clone(),
            judge_version: self.judge_version.clone(),
            created_at: iso(now),
            updated_at: iso(now),
        })
    }
}

/// A new report the comparison step may take up: a 10-Q or 10-K filed in
/// the window, with its comparison row's state when it has one. Read without
/// the row's `brief` and `record`.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct CompareCandidate {
    pub accession: String,
    pub ticker: String,
    pub form: String,
    pub filing_date: String,
    pub accepted_at: String,
    pub period: Option<String>,
    /// `tracked_comparisons` columns; `None` / 0 when the report has no row.
    pub state: Option<String>,
    /// `record.stage`.
    pub stage: Option<String>,
    pub attempts: i64,
    pub calls: i64,
}

/// What a stage reads of its one comparison.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct StoredCompare {
    pub brief: Option<String>,
    pub record: String,
}

/// `tracked_comparisons` row (`migrations/0013_tracked_comparisons.sql`).
#[derive(Debug, Clone, PartialEq, Default)]
pub struct CompareRow {
    pub accession: String,
    pub ticker: String,
    pub previous: Option<String>,
    pub state: String,
    pub attempts: i64,
    pub calls: i64,
    /// JSON (`Brief`); a write with `None` keeps the stored one.
    pub brief: Option<String>,
    /// JSON array of `StoredPoint`; only when passed.
    pub points: Option<String>,
    pub record: String,
    pub writer_version: String,
    pub judge_version: String,
    pub created_at: String,
    pub updated_at: String,
}

/// What the comparison step reads and writes; each call is one D1 query.
#[async_trait(?Send)]
pub trait CompareStore {
    /// Every 10-Q and 10-K (no amendment, no transition report) filed on
    /// `since` (YYYY-MM-DD) or later, and any older one whose comparison is
    /// `pending`, with its comparison row's columns, in any order.
    async fn compare_candidates(&self, since: &str) -> Result<Vec<CompareCandidate>, String>;
    /// The stored comparison of one new report; `None` when it has no row.
    async fn compare_stored(&self, accession: &str) -> Result<Option<StoredCompare>, String>;
    /// Insert the row, or replace it by accession; a stored `created_at` is
    /// kept, and a stored `brief` or `previous` when the row has none.
    async fn compare_write(&self, row: &CompareRow) -> Result<(), String>;
    async fn kv_get(&self, key: &str) -> Result<Option<String>, String>;
    /// Adds one to the count in kv `key` when it is below `cap`, in one
    /// statement; the new count, or `None` at the cap.
    async fn kv_claim(&self, key: &str, cap: u32, now: &str) -> Result<Option<u32>, String>;
}

/// The step's two models.
pub struct Models<'a> {
    pub writer: &'a dyn LlmProvider,
    pub judge: &'a dyn LlmProvider,
}

/// The kv row counting this ET month's model calls.
pub fn calls_key(now: DateTime<Utc>) -> String {
    format!("track_compare_calls:{}", et(now).format("%Y-%m"))
}

fn tick(line: String) -> Tick {
    Tick {
        line,
        follow_up: false,
    }
}

/// Adds the alert `key` unless one exists; the line's note.
async fn alert_once(alerts: &dyn Store, key: &str, msg: &str) -> String {
    match alerts.has_alert(key).await {
        Ok(true) => String::new(),
        Ok(false) => match alerts.add_alert(key, "warn", msg).await {
            Ok(()) => format!("; alerted {key}"),
            Err(e) => format!("; alert {key} failed: {e}"),
        },
        Err(e) => format!("; alert {key} failed: {e}"),
    }
}

/// Runs the code checks over the writer's points (`items`) into
/// `rec.points`; whether any point passed them (goes to the judge).
fn check_points(rec: &mut Record, items: Vec<Result<Point, String>>, brief: &Brief) -> bool {
    let name = company_name(&rec.ticker);
    let mut kept: Vec<Point> = Vec::new();
    rec.points.clear();
    for (i, item) in items.into_iter().enumerate() {
        let mut pr = PointRecord::default();
        match item {
            Err(e) => pr.error = Some(e),
            Ok(p) => {
                if let Some(u) = brief.units.iter().find(|u| u.id == p.unit) {
                    (pr.kind, pr.section) = (Some(u.kind), Some(u.section));
                }
                pr.refusals = if i >= MAX_POINTS {
                    vec![format!(
                        "point {}: more than {MAX_POINTS} points; the extras are refused",
                        i + 1
                    )]
                } else {
                    check::check(&p, brief, &rec.ticker, &name, &kept)
                };
                if pr.refusals.is_empty() {
                    kept.push(p.clone());
                }
                pr.point = Some(p);
            }
        }
        rec.points.push(pr);
    }
    !kept.is_empty()
}

/// The points sent to the judge, with their positions: usable and not
/// refused by code (read before verdicts are applied).
fn sent(rec: &Record) -> Vec<(usize, Point)> {
    rec.points
        .iter()
        .enumerate()
        .filter(|(_, p)| p.refusals.is_empty())
        .filter_map(|(i, p)| Some((i, p.point.clone()?)))
        .collect()
}

/// Applies the judge's verdicts (by position over `sent`) and sets the
/// final state.
fn apply_verdicts(rec: &mut Record, sent: &[(usize, Point)], verdicts: Vec<Option<Verdict>>) {
    for ((i, point), v) in sent.iter().zip(verdicts) {
        let p = &mut rec.points[*i];
        p.passed = v.as_ref().is_some_and(|v| v.passed(point));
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

/// One `track:compare` message: the next stage of one comparison whose brief
/// is stored (one past its deadline first, which is ended, then one whose
/// try is under way, then the newest). With the mode off nothing is read; `models` is
/// `Err` with the name of the API key that is not set, and then nothing is
/// read either. `Ok` is a log line and whether to queue one more message;
/// `Err` a store error, logged.
///
/// D1 queries (each store call is one): write 6 (the candidates, the
/// comparison, the month's count, the claim, the try's write, the reply's
/// write); check with the judge 7 (the candidates, the comparison, the check
/// try's write, the claim, the judge try's write, the reply's write, the
/// final write), 4 when it ends without the judge; a judge retry 6; the
/// verdicts alone 3; a comparison past its deadline 3. Plus 2 for an alert. Model calls: at most 1 a message.
pub async fn compare_tick(
    now: DateTime<Utc>,
    mode: Mode,
    store: &dyn CompareStore,
    alerts: &dyn Store,
    models: Result<Models<'_>, &str>,
    cfg: &Config,
) -> Result<Tick, String> {
    if mode == Mode::Off {
        return Ok(tick("track:compare: off; skipped".into()));
    }
    let models = match models {
        Ok(m) => m,
        Err(var) => {
            return Ok(tick(format!(
                "track:compare: secret {var} is not set; skipped"
            )))
        }
    };
    let since = (et(now).date_naive() - Duration::days(COMPARE_DAYS))
        .format("%Y-%m-%d")
        .to_string();
    let cands = match store.compare_candidates(&since).await {
        Ok(c) => c,
        Err(e) if crate::track::missing_table(&e) => {
            return Ok(tick(
                "track:compare: tables missing (apply migration 0013); skipped".into(),
            ))
        }
        Err(e) => return Err(e),
    };
    let mut open: Vec<(Stage, CompareCandidate)> = cands
        .into_iter()
        .filter(|c| c.state.as_deref() == Some("pending"))
        .filter_map(|c| Some((c.stage.as_deref().and_then(Stage::of_code)?, c)))
        .filter(|(stage, c)| *stage != Stage::Brief || c.filing_date < since)
        .collect();
    open.sort_by_key(|(stage, c)| {
        let overdue = c.filing_date < since;
        std::cmp::Reverse((overdue, *stage != Stage::Write, c.accepted_at.clone()))
    });
    let others = open.len() > 1;
    let Some((stage, c)) = open.into_iter().next() else {
        return Ok(tick("track:compare: nothing to compare".into()));
    };
    let step = Step {
        now,
        store,
        alerts,
        cfg,
        label: format!(
            "track:compare {} ({} {} of {})",
            c.accession, c.ticker, c.form, c.filing_date
        ),
        others,
    };
    let stored = store.compare_stored(&c.accession).await?;
    let read = stored.ok_or("no row".to_string()).and_then(|s| {
        let rec = serde_json::from_str(&s.record).map_err(|e| format!("its record: {e}"))?;
        Ok((rec, s.brief))
    });
    let read = match read {
        // Past its deadline a comparison ends where it stands.
        Ok((rec, _)) if c.filing_date < since => {
            let why = format!(
                "it was not finished {COMPARE_DAYS} days after the report was filed (it stood at the stage \"{}\")",
                stage.code()
            );
            return step.fail(rec, &why).await;
        }
        Ok((rec, brief)) => Loaded::read(rec, brief),
        Err(e) => Err(e),
    };
    let l = match read {
        Ok(l) => l,
        Err(e) => {
            // Never readable again: ended here, so it cannot hold up the
            // comparisons after it.
            let rec = Record {
                attempts: c.attempts,
                calls: c.calls,
                ..Record::new(&c, None, cfg)
            };
            return step
                .fail(rec, &format!("the stored comparison cannot be read: {e}"))
                .await;
        }
    };
    match l.rec.stage {
        Stage::Replied => step.check(l, models.judge).await,
        Stage::Checked => step.judge(l, models.judge).await,
        Stage::Judged => step.verdicts(l.rec).await,
        _ => step.write(l, models.writer).await,
    }
}

/// A stored comparison as its stages use it.
struct Loaded {
    rec: Record,
    brief: Brief,
}

impl Loaded {
    fn read(rec: Record, brief: Option<String>) -> Result<Loaded, String> {
        let brief = brief.ok_or("it has no brief")?;
        Ok(Loaded {
            brief: serde_json::from_str(&brief).map_err(|e| format!("its brief: {e}"))?,
            rec,
        })
    }
}

/// One message's comparison and what it needs to store and report.
struct Step<'a> {
    now: DateTime<Utc>,
    store: &'a dyn CompareStore,
    alerts: &'a dyn Store,
    cfg: &'a Config,
    label: String,
    /// Another comparison waits besides this one.
    others: bool,
}

impl Step<'_> {
    /// Writes the row with `rec` (one D1 query).
    async fn save(&self, rec: &Record) -> Result<(), String> {
        self.store.compare_write(&rec.row(self.now)?).await
    }

    /// The calls left under this month's cap; an unreadable count reads as
    /// the cap reached.
    async fn calls_left(&self) -> Result<u32, String> {
        let used: u32 = match self.store.kv_get(&calls_key(self.now)).await? {
            Some(v) => v.trim().parse().unwrap_or(self.cfg.cap),
            None => 0,
        };
        Ok(self.cfg.cap.saturating_sub(used))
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
            "Watchlist comparisons: the monthly cap of {} model calls is reached for {month}; comparisons wait until next month",
            self.cfg.cap
        );
        let note = alert_once(self.alerts, &format!("track-compare-cap:{month}"), &msg).await;
        tick(format!(
            "{}: {what} (monthly cap of {} calls); skipped{note}",
            self.label, self.cfg.cap
        ))
    }

    /// Stores the final record; another message when another comparison
    /// waits.
    async fn done(&self, rec: &Record) -> Result<Tick, String> {
        self.save(rec).await?;
        let written = rec.points.iter().filter(|p| p.point.is_some()).count();
        Ok(Tick {
            line: format!(
                "{}: {}, {} of {written} points passed, {} model calls; try {} of {MAX_WRITER_TRIES}",
                self.label,
                rec.state.code(),
                rec.passed().len(),
                rec.calls,
                rec.attempts
            ),
            follow_up: self.others,
        })
    }

    /// The `failed` record and its alert (once).
    async fn fail(&self, mut rec: Record, why: &str) -> Result<Tick, String> {
        rec.state = State::Failed;
        rec.stage = Stage::Done;
        rec.note = Some(why.to_string());
        let mut t = self.done(&rec).await?;
        let msg = format!(
            "Watchlist comparisons: gave up comparing the {} that {} filed on {}: {why}",
            rec.form, rec.ticker, rec.filing_date
        );
        let key = format!("track-compare-failed:{}", rec.accession);
        t.line.push_str(&alert_once(self.alerts, &key, &msg).await);
        Ok(t)
    }

    /// This writer try cannot finish (its call failed, its reply is
    /// unreadable, its judge failed twice): `failed` after the last try,
    /// else a new one is made by a later message (not at once, so a short
    /// outage does not use up every try in seconds).
    async fn try_over(&self, mut rec: Record) -> Result<Tick, String> {
        let why = rec.unfinished();
        if rec.attempts >= MAX_WRITER_TRIES {
            return self.fail(rec, &why).await;
        }
        rec.stage = Stage::Write;
        self.save(&rec).await?;
        Ok(tick(format!(
            "{}: try {} of {MAX_WRITER_TRIES} did not finish: {why}; a new try waits for a later message",
            self.label, rec.attempts
        )))
    }

    /// Stage `Write`: one writer call, its reply stored before anything
    /// reads it.
    async fn write(&self, l: Loaded, writer: &dyn LlmProvider) -> Result<Tick, String> {
        if l.rec.attempts >= MAX_WRITER_TRIES {
            // The last try began and never finished (killed mid-call).
            return self.try_over(l.rec).await;
        }
        if self.calls_left().await? < CALLS_TO_START {
            return Ok(self
                .at_cap(&format!("fewer than {CALLS_TO_START} calls left"))
                .await);
        }
        let name = company_name(&l.rec.ticker);
        let (system, user) = write::prompt(&l.rec.ticker, &name, &l.brief);
        if !self.claim().await? {
            return Ok(self.at_cap("the writer call was not made").await);
        }
        // The try and the call, counted before the call: a killed message
        // still counts them.
        let mut rec = l.rec.next_try(self.cfg);
        self.save(&rec).await?;
        match writer.complete_json(&system, &user).await {
            Ok(reply) => {
                rec.writer_reply = Some(reply);
                rec.stage = Stage::Replied;
                self.save(&rec).await?;
                Ok(Tick {
                    line: format!(
                        "{}: writer replied; checks queued; try {} of {MAX_WRITER_TRIES}",
                        self.label, rec.attempts
                    ),
                    follow_up: true,
                })
            }
            Err(e) => {
                rec.writer_error = Some(format!("writer call failed: {e}"));
                self.try_over(rec).await
            }
        }
    }

    /// Stage `Replied`: the code checks over the stored reply, then the
    /// judge.
    async fn check(&self, mut l: Loaded, judge_llm: &dyn LlmProvider) -> Result<Tick, String> {
        if l.rec.check_tries >= MAX_CHECK_TRIES {
            return self
                .fail(l.rec, "the code checks never finished on the stored reply")
                .await;
        }
        // Counted before the checks, so a message killed during them counts.
        l.rec.check_tries += 1;
        self.save(&l.rec).await?;
        warm_check();
        let reply = l.rec.writer_reply.clone().unwrap_or(Value::Null);
        let items = match write::parse(&reply) {
            Err(e) => {
                l.rec.writer_error = Some(e);
                return self.try_over(l.rec).await;
            }
            Ok(Written::Nothing(why)) => {
                l.rec.nothing = Some(why);
                l.rec.state = State::Empty;
                l.rec.stage = Stage::Done;
                return self.done(&l.rec).await;
            }
            Ok(Written::Points(items)) => items,
        };
        if !check_points(&mut l.rec, items, &l.brief) {
            l.rec.state = State::Refused;
            l.rec.stage = Stage::Done;
            l.rec.note = Some("no point passed the code checks; the judge was not called".into());
            return self.done(&l.rec).await;
        }
        l.rec.stage = Stage::Checked;
        self.judge(l, judge_llm).await
    }

    /// Stage `Checked`: one judge call, its reply stored before it is read.
    async fn judge(&self, l: Loaded, judge_llm: &dyn LlmProvider) -> Result<Tick, String> {
        let mut rec = l.rec;
        if rec.judge_tries >= MAX_JUDGE_TRIES {
            return self.try_over(rec).await;
        }
        let points: Vec<Point> = sent(&rec).into_iter().map(|(_, p)| p).collect();
        let name = company_name(&rec.ticker);
        let (system, user) = judge::prompt(&rec.ticker, &name, &l.brief, &points);
        if !self.claim().await? {
            // The checks' result is kept; the judge waits for the cap. No
            // try is counted.
            self.save(&rec).await?;
            return Ok(self.at_cap("the judge waits").await);
        }
        rec.judge_tries += 1;
        rec.calls += 1;
        self.save(&rec).await?;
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

    /// A judge call failed or its reply could not be read: one retry, made
    /// by a later message, else the try is over.
    async fn retry_judge(&self, mut rec: Record) -> Result<Tick, String> {
        if rec.judge_tries >= MAX_JUDGE_TRIES {
            return self.try_over(rec).await;
        }
        rec.stage = Stage::Checked;
        self.save(&rec).await?;
        Ok(tick(format!(
            "{}: {}; the judge's retry waits for a later message",
            self.label,
            rec.unfinished()
        )))
    }

    /// Stage `Judged`: the stored judge reply read, the final state stored.
    async fn verdicts(&self, mut rec: Record) -> Result<Tick, String> {
        let sent = sent(&rec);
        let reply = rec.judge_replies.last().cloned().unwrap_or(Value::Null);
        match judge::parse(&reply, sent.len()) {
            Ok(v) => {
                apply_verdicts(&mut rec, &sent, v);
                self.done(&rec).await
            }
            Err(e) => {
                rec.judge_errors.push(e);
                self.retry_judge(rec).await
            }
        }
    }
}

/// In-memory `CompareStore`, for tests and trials outside the Worker.
#[derive(Default)]
pub struct MemCompareStore {
    /// `tracked_filings`.
    pub filings: RefCell<Vec<FilingRow>>,
    /// `tracked_comparisons`.
    pub comparisons: RefCell<Vec<CompareRow>>,
    pub kv: RefCell<BTreeMap<String, String>>,
    /// Calls made (each one D1 query in the generator).
    pub calls: Cell<usize>,
    /// When set, every call fails with this message.
    pub fail: Option<String>,
    /// When set, the first row write whose record contains this text, or
    /// the first claim on a kv key that does, is stored and never returns:
    /// the message is killed right after it (once; tests only).
    pub kill_after: RefCell<Option<String>>,
}

impl MemCompareStore {
    fn call(&self) -> Result<(), String> {
        self.calls.set(self.calls.get() + 1);
        self.fail.clone().map_or(Ok(()), Err)
    }

    async fn maybe_kill(&self, stored: &str) {
        let hit = self
            .kill_after
            .borrow()
            .as_deref()
            .is_some_and(|m| stored.contains(m));
        if hit {
            self.kill_after.borrow_mut().take();
            std::future::pending::<()>().await;
        }
    }

    /// The stored comparison row of `accession`.
    pub fn row(&self, accession: &str) -> Option<CompareRow> {
        self.comparisons
            .borrow()
            .iter()
            .find(|r| r.accession == accession)
            .cloned()
    }
}

#[async_trait(?Send)]
impl CompareStore for MemCompareStore {
    async fn compare_candidates(&self, since: &str) -> Result<Vec<CompareCandidate>, String> {
        self.call()?;
        Ok(self
            .filings
            .borrow()
            .iter()
            .filter(|f| matches!(f.form.as_str(), "10-Q" | "10-K"))
            .map(|f| (f, self.row(&f.accession)))
            .filter(|(f, r)| {
                f.filing_date.as_str() >= since || r.as_ref().is_some_and(|r| r.state == "pending")
            })
            .map(|(f, r)| {
                let stage = r.as_ref().and_then(|r| {
                    let v: Value = serde_json::from_str(&r.record).ok()?;
                    Some(v["stage"].as_str()?.to_string())
                });
                CompareCandidate {
                    accession: f.accession.clone(),
                    ticker: f.ticker.clone(),
                    form: f.form.clone(),
                    filing_date: f.filing_date.clone(),
                    accepted_at: f.accepted_at.clone(),
                    period: f.period.clone(),
                    stage,
                    attempts: r.as_ref().map_or(0, |r| r.attempts),
                    calls: r.as_ref().map_or(0, |r| r.calls),
                    state: r.map(|r| r.state),
                }
            })
            .collect())
    }

    async fn compare_stored(&self, accession: &str) -> Result<Option<StoredCompare>, String> {
        self.call()?;
        Ok(self.row(accession).map(|r| StoredCompare {
            brief: r.brief,
            record: r.record,
        }))
    }

    async fn compare_write(&self, row: &CompareRow) -> Result<(), String> {
        self.call()?;
        // The table's own check.
        if (row.state == "passed") != row.points.is_some() {
            return Err("CHECK constraint failed: tracked_comparisons".into());
        }
        let mut row = row.clone();
        let record = row.record.clone();
        {
            let mut rows = self.comparisons.borrow_mut();
            match rows.iter_mut().find(|r| r.accession == row.accession) {
                Some(old) => {
                    row.brief = row.brief.or(old.brief.take());
                    row.previous = row.previous.or(old.previous.take());
                    row.created_at = old.created_at.clone();
                    *old = row;
                }
                None => rows.push(row),
            }
        }
        self.maybe_kill(&record).await;
        Ok(())
    }

    async fn kv_get(&self, key: &str) -> Result<Option<String>, String> {
        self.call()?;
        Ok(self.kv.borrow().get(key).cloned())
    }

    async fn kv_claim(&self, key: &str, cap: u32, _now: &str) -> Result<Option<u32>, String> {
        self.call()?;
        let n: u32 = self
            .kv
            .borrow()
            .get(key)
            .map_or(0, |v| v.parse().unwrap_or(u32::MAX));
        if n >= cap {
            return Ok(None);
        }
        self.kv.borrow_mut().insert(key.into(), (n + 1).to_string());
        self.maybe_kill(key).await;
        Ok(Some(n + 1))
    }
}

#[cfg(test)]
mod tests;
