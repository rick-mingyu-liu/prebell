//! Report figures (`track:figures`): each Form 10-Q and 10-K the watchlist
//! stored gets a table of its own figures beside the previous quarter's and
//! those of a year earlier, from EDGAR's structured data (`companyconcept`,
//! one document per tag). Written by code: no model, no search, and the
//! report's document is not read. Contract:
//! `docs/superpowers/specs/2026-12-11-watchlist-contract.md`, section 8.
//!
//! One message does one report: at most `MAX_REQUESTS` EDGAR requests, on
//! the poll's serial queue, so EDGAR is never read by two of them at once.
//! The structured data is a separate feed from the filing list, so a report
//! can be listed before its figures are: it then stays `pending` and is
//! tried again about hourly, at most `MAX_TRIES` times.

use chrono::{DateTime, Duration, NaiveDate, Utc};
use serde::{Serialize, Serializer};

use super::fiscal::Report;
use super::store::{FigureCandidate, FiguresRow, FiguresStore};
use super::{iso, LOOKBACK_DAYS};
use crate::clock::et;
use crate::earnings::store::EarningsStore;
use crate::earnings::xbrl::{EPS_TAG, NET_INCOME_TAG, REVENUE_TAGS};
use crate::edgar::{Concept, FactEntry, Filings};
use crate::jobs::alert_once_today;
use crate::providers::ProviderError;
use crate::store::Store;

/// Tries a report gets before it is `failed`: about a day of hourly ones.
pub const MAX_TRIES: i64 = 24;
/// Requests one report costs at most: the revenue tags, then the others.
pub const MAX_REQUESTS: usize = REVENUE_TAGS.len() + OTHERS.len();
/// kv: RFC 3339, when the last `track:figures` message was queued; empty
/// when a never-tried report waits for the next check to queue one.
pub const KV_QUEUED: &str = "track_figures_queued";
/// A `track:check` that stored no new report queues a figures message only
/// when none was queued this long ago.
pub const QUEUE_EVERY_MINUTES: i64 = 60;
/// Facts that end longer before the report's period are not looked at: the
/// oldest one a table uses, the nine months of a 10-K's previous year, ends
/// about 455 days before it.
const FACT_DAYS: i64 = 800;
/// A tag another report of the same form used this many days before this one is filed is one
/// the company uses: a table waits for its row.
const IN_USE_DAYS: i64 = 400;

/// The rows of a table, in its order.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Metric {
    Revenue,
    GrossProfit,
    OperatingIncome,
    NetIncome,
    EpsDiluted,
}

/// The metrics with a single tag, fetched after revenue.
const OTHERS: [(Metric, &str); 4] = [
    (Metric::GrossProfit, "GrossProfit"),
    (Metric::OperatingIncome, "OperatingIncomeLoss"),
    (Metric::NetIncome, NET_INCOME_TAG),
    (Metric::EpsDiluted, EPS_TAG),
];

impl Metric {
    /// In an alert or a log line.
    fn name(self) -> &'static str {
        match self {
            Metric::Revenue => "revenue",
            Metric::GrossProfit => "gross profit",
            Metric::OperatingIncome => "operating income",
            Metric::NetIncome => "net income",
            Metric::EpsDiluted => "diluted EPS",
        }
    }
    fn unit(self) -> &'static str {
        match self {
            Metric::EpsDiluted => "USD/shares",
            _ => "USD",
        }
    }
    fn entries(self, c: &Concept) -> &[FactEntry] {
        match self {
            Metric::EpsDiluted => &c.units.usd_per_share,
            _ => &c.units.usd,
        }
    }
    /// Whether a year less its nine months is the fourth quarter: per-share
    /// figures do not subtract.
    fn subtracts(self) -> bool {
        self != Metric::EpsDiluted
    }
}

/// One cell of a table.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Figure {
    pub start: NaiveDate,
    pub end: NaiveDate,
    #[serde(serialize_with = "whole")]
    pub value: f64,
    /// Computed here (a year less its first nine months), not tagged.
    pub derived: bool,
}

/// Dollars as `115844000000`, not `115844000000.0`.
fn whole<S: Serializer>(v: &f64, s: S) -> Result<S::Ok, S::Error> {
    // Every whole number below 2^53 is exact in an f64.
    if v.fract() == 0.0 && v.abs() < 9_007_199_254_740_992.0 {
        s.serialize_i64(*v as i64)
    } else {
        s.serialize_f64(*v)
    }
}

/// A quarter's or a year's columns (a year has no `year_ago`).
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Span {
    pub current: Figure,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub previous: Option<Figure>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub year_ago: Option<Figure>,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Row {
    pub metric: Metric,
    pub tag: &'static str,
    pub unit: &'static str,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub quarter: Option<Span>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub year: Option<Span>,
}

/// What `tracked_figures.figures` holds.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Table {
    pub v: u32,
    pub rows: Vec<Row>,
}

/// The report a table is for.
#[derive(Debug, Clone, PartialEq)]
pub struct Filed<'a> {
    pub report: Report,
    pub accession: &'a str,
    pub period: NaiveDate,
    /// YYYY-MM-DD.
    pub filing_date: &'a str,
}

/// One fetched concept document and the row it fills.
#[derive(Debug, Clone, PartialEq)]
pub struct Tagged {
    pub metric: Metric,
    pub tag: &'static str,
    pub concept: Concept,
}

/// A fact over a period, its dates read.
struct Fact<'a> {
    start: NaiveDate,
    end: NaiveDate,
    val: f64,
    filed: &'a str,
    /// Stated by the report itself.
    own: bool,
}

impl Fact<'_> {
    fn days(&self) -> i64 {
        (self.end - self.start).num_days()
    }
    fn is_quarter(&self) -> bool {
        (80..=100).contains(&self.days())
    }
    fn is_nine_months(&self) -> bool {
        (260..=285).contains(&self.days())
    }
    fn is_year(&self) -> bool {
        (350..=380).contains(&self.days())
    }
    /// Ends a year before `end`, give or take a 52/53-week year's week.
    fn ends_a_year_before(&self, end: NaiveDate) -> bool {
        (350..=380).contains(&(end - self.end).num_days())
    }
    fn ends_near(&self, day: NaiveDate) -> bool {
        (self.end - day).num_days().abs() <= 6
    }
    fn figure(&self) -> Figure {
        Figure {
            start: self.start,
            end: self.end,
            value: self.val,
            derived: false,
        }
    }
}

/// The facts of one concept a report's row may use: over a period, recent
/// enough, and not filed after the report (a later restatement never
/// changes its table).
struct Facts<'a>(Vec<Fact<'a>>);

impl<'a> Facts<'a> {
    fn of(entries: &'a [FactEntry], r: &Filed) -> Facts<'a> {
        // Compared as text first: a long history costs no date parsing.
        let from = (r.period - Duration::days(FACT_DAYS)).to_string();
        Facts(
            entries
                .iter()
                .filter(|e| e.end.as_str() >= from.as_str())
                .filter(|e| {
                    e.accn == r.accession
                        || (!e.filed.is_empty() && e.filed.as_str() <= r.filing_date)
                })
                .filter_map(|e| {
                    Some(Fact {
                        start: e.start.as_deref()?.parse().ok()?,
                        end: e.end.parse().ok()?,
                        val: e.val,
                        filed: &e.filed,
                        own: e.accn == r.accession,
                    })
                })
                .collect(),
        )
    }

    /// The latest filed fact that `is`, the report's own on a shared day.
    fn latest(&self, is: impl Fn(&Fact) -> bool) -> Option<&Fact<'a>> {
        self.0
            .iter()
            .filter(|f| is(f))
            .max_by_key(|f| (f.filed, f.own))
    }

    /// The report's own fact that `is`.
    fn own(&self, is: impl Fn(&Fact) -> bool) -> Option<&Fact<'a>> {
        self.latest(|f| f.own && is(f))
    }

    /// Whether the report counts shares as the earlier ones did: its own
    /// `comparative` for a year earlier is still about the figure first filed
    /// for that period. After a split it is not, and an earlier report's
    /// per-share figure does not belong beside this one's. Nothing to compare
    /// reads as unchanged.
    fn same_share_basis(&self, comparative: Option<&Fact>) -> bool {
        let Some(c) = comparative else {
            return true;
        };
        let first = self
            .0
            .iter()
            .filter(|f| f.start == c.start && f.end == c.end)
            .min_by_key(|f| (f.filed, !f.own))
            .map_or(c.val, |f| f.val);
        // A hair over 10%, for a difference that is exactly that.
        let close = (c.val - first).abs() <= first.abs() * 0.1 + 1e-9;
        c.val == first || (c.val * first > 0.0 && close)
    }

    /// The fourth quarter of `year`: the year less its first nine months.
    fn fourth_quarter(&self, year: &Fact) -> Option<Figure> {
        let nine = self.latest(|f| f.is_nine_months() && f.start == year.start)?;
        Some(Figure {
            start: nine.end + Duration::days(1),
            end: year.end,
            value: year.val - nine.val,
            derived: true,
        })
    }
}

/// One metric's row, by the contract's "Which figure goes where"; `None`
/// when the report states no current figure for it.
fn row(r: &Filed, t: &Tagged) -> Option<Row> {
    let facts = Facts::of(t.metric.entries(&t.concept), r);
    let fourth = |year: &Fact| {
        t.metric
            .subtracts()
            .then(|| facts.fourth_quarter(year))
            .flatten()
    };
    // Only a per-share figure depends on the share count.
    let comparable =
        |a_year_ago: Option<&Fact>| t.metric.subtracts() || facts.same_share_basis(a_year_ago);
    let (quarter, year) = match r.report {
        Report::Quarterly => {
            let current = facts.own(|f| f.is_quarter() && f.end == r.period)?;
            let before = current.start - Duration::days(1);
            let previous = facts
                .latest(|f| f.is_quarter() && f.ends_near(before))
                .map(Fact::figure)
                // The quarter before a first quarter: no company here tags
                // a fourth quarter by itself.
                .or_else(|| fourth(facts.latest(|f| f.is_year() && f.ends_near(before))?));
            let year_ago = facts.own(|f| f.is_quarter() && f.ends_a_year_before(current.end));
            let quarter = Span {
                current: current.figure(),
                previous: previous.filter(|_| comparable(year_ago)),
                year_ago: year_ago.map(Fact::figure),
            };
            (Some(quarter), None)
        }
        Report::Annual => {
            let year = facts.own(|f| f.is_year() && f.end == r.period);
            let last_year =
                year.and_then(|y| facts.own(|f| f.is_year() && f.ends_a_year_before(y.end)));
            let quarter = facts
                .own(|f| f.is_quarter() && f.end == r.period)
                .map(Fact::figure)
                .or_else(|| fourth(year?))
                .map(|current| {
                    let before = current.start - Duration::days(1);
                    Span {
                        previous: facts
                            .latest(|f| f.is_quarter() && f.ends_near(before))
                            .filter(|_| comparable(last_year))
                            .map(Fact::figure),
                        year_ago: last_year.and_then(|y| {
                            facts
                                .latest(|f| f.is_quarter() && f.end == y.end)
                                .map(Fact::figure)
                                .or_else(|| fourth(y))
                        }),
                        current,
                    }
                });
            let year = year.map(|y| Span {
                current: y.figure(),
                previous: last_year.map(Fact::figure),
                year_ago: None,
            });
            (quarter, year)
        }
    };
    if quarter.is_none() && year.is_none() {
        return None;
    }
    Some(Row {
        metric: t.metric,
        tag: t.tag,
        unit: t.metric.unit(),
        quarter,
        year,
    })
}

/// The table of one report from its fetched concepts (in row order, as
/// `fetch` returns them); no row when they hold no figure of it yet.
pub fn table(r: &Filed, concepts: &[Tagged]) -> Table {
    Table {
        v: 1,
        rows: concepts.iter().filter_map(|t| row(r, t)).collect(),
    }
}

/// Whether another report of the form `by`, filed in the `IN_USE_DAYS` before
/// `r`, has a fact in `entries`.
fn in_use(entries: &[FactEntry], r: &Filed, by: Report) -> bool {
    let Ok(filing_date) = r.filing_date.parse::<NaiveDate>() else {
        return false;
    };
    let from = (filing_date - Duration::days(IN_USE_DAYS)).to_string();
    entries.iter().any(|e| {
        e.form == by.form()
            && e.accn != r.accession
            && e.filed.as_str() >= from.as_str()
            && e.filed.as_str() < r.filing_date
    })
}

/// What EDGAR has for one report.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct Fetched {
    /// The documents its table is built from, in row order.
    pub concepts: Vec<Tagged>,
    /// The metrics the company's earlier reports of this form tag (it may tag
    /// a figure in its 10-K only); before its first one of this form, those
    /// its reports of the other form tag. The table is complete when it has a
    /// row for each. Empty for a company's very first report.
    pub in_use: Vec<Metric>,
}

impl Fetched {
    /// The metrics in use that `t` has no row for.
    fn missing(&self, t: &Table) -> Vec<Metric> {
        self.in_use
            .iter()
            .copied()
            .filter(|m| !t.rows.iter().any(|r| r.metric == *m))
            .collect()
    }
}

/// The concepts of the report `r`: the first revenue tag with a fact of it
/// (at most 3 requests), then the other four. A tag the company never used
/// is skipped; any error ends the fetch.
pub async fn fetch(src: &dyn Filings, cik: u64, r: &Filed<'_>) -> Result<Fetched, ProviderError> {
    let other = match r.report {
        Report::Quarterly => Report::Annual,
        Report::Annual => Report::Quarterly,
    };
    let mut out = Fetched::default();
    let mut in_other: Vec<Metric> = Vec::new();
    let metric = Metric::Revenue;
    for tag in REVENUE_TAGS {
        let Some(concept) = src.company_concept(cik, tag).await? else {
            continue;
        };
        let entries = metric.entries(&concept);
        // One metric whichever tag it is: in use by any of them.
        if out.in_use.is_empty() && in_use(entries, r, r.report) {
            out.in_use.push(metric);
        }
        if in_other.is_empty() && in_use(entries, r, other) {
            in_other.push(metric);
        }
        if entries.iter().any(|e| e.accn == r.accession) {
            out.concepts.push(Tagged {
                metric,
                tag,
                concept,
            });
            break;
        }
    }
    for (metric, tag) in OTHERS {
        if let Some(concept) = src.company_concept(cik, tag).await? {
            let entries = metric.entries(&concept);
            if in_use(entries, r, r.report) {
                out.in_use.push(metric);
            }
            if in_use(entries, r, other) {
                in_other.push(metric);
            }
            out.concepts.push(Tagged {
                metric,
                tag,
                concept,
            });
        }
    }
    // All or nothing: one earlier report of this form decides for every tag.
    if out.in_use.is_empty() {
        out.in_use = in_other;
    }
    Ok(out)
}

/// `TRACK_FIGURES_ENABLED`: on only when it is exactly `true`, and only
/// with `TRACK_ENABLED` (`track`) on.
pub fn enabled(raw: Option<&str>, track: Option<&str>) -> bool {
    raw == Some("true") && super::enabled(track)
}

/// The error before migration 0012 is applied.
fn missing_table(err: &str) -> bool {
    err.contains("no such table: tracked_figures")
}

/// Whether a `track:check` that ran queues a `track:figures` message: when
/// it stored a new 10-Q or 10-K, or when none was queued in the last
/// `QUEUE_EVERY_MINUTES` (an empty, unreadable or future mark reads as none).
pub async fn queue_due(
    new_report: bool,
    es: &dyn EarningsStore,
    now: DateTime<Utc>,
) -> Result<bool, String> {
    if new_report {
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

/// One `track:figures` message: one report's table. `Ok` is a log line,
/// `Err` a store error.
///
/// D1 queries (each store call is one): the candidates, the try's write and
/// the table's write; 1 more when a never-tried report still waits (the
/// queue mark), 2 more for an alert.
pub async fn figures_tick(
    now: DateTime<Utc>,
    store: &dyn FiguresStore,
    es: &dyn EarningsStore,
    alerts: &dyn Store,
    src: &dyn Filings,
) -> Result<String, String> {
    let since = (et(now).date_naive() - Duration::days(LOOKBACK_DAYS)).to_string();
    let cands = match store.figure_candidates(&since).await {
        Ok(c) => c,
        Err(e) if missing_table(&e) => {
            return Ok("track:figures: tables missing (apply migration 0012); skipped".to_string())
        }
        Err(e) => return Err(e),
    };
    // A report EDGAR gives no period for has no quarter to look up.
    let open: Vec<(FigureCandidate, Report, NaiveDate)> = cands
        .into_iter()
        .filter(|c| matches!(c.state.as_deref(), None | Some("pending")))
        .filter_map(|c| {
            let report = Report::of_form(&c.form)?;
            let period = c.period.as_deref()?.parse().ok()?;
            Some((c, report, period))
        })
        .collect();
    // Never tried is no row at all: a refused try that was not counted
    // leaves one, or it would come first again at the next check.
    let untried = open.iter().filter(|(c, ..)| c.state.is_none()).count();
    let Some((c, report, period)) = open.into_iter().max_by(|(a, ..), (b, ..)| {
        (a.state.is_none(), &a.accepted_at).cmp(&(b.state.is_none(), &b.accepted_at))
    }) else {
        return Ok("track:figures: no report waits".into());
    };
    let more_untried = untried > usize::from(c.state.is_none());
    let label = format!(
        "track:figures {} ({} {} of {})",
        c.accession, c.ticker, c.form, c.filing_date
    );
    let mut row = FiguresRow {
        accession: c.accession.clone(),
        ticker: c.ticker.clone(),
        state: "pending".into(),
        attempts: c.attempts,
        figures: None,
        updated_at: iso(now),
    };
    if row.attempts >= MAX_TRIES {
        // The last try began and never finished (the message was killed).
        return give_up(
            row,
            &c,
            "its last try did not finish",
            store,
            alerts,
            &label,
        )
        .await;
    }
    // Counted before EDGAR is asked, so a killed message counts too.
    row.attempts += 1;
    store.figures_write(&row).await?;

    let filed = Filed {
        report,
        accession: &c.accession,
        period,
        filing_date: &c.filing_date,
    };
    let why = match fetch(src, c.cik as u64, &filed).await {
        Ok(got) => {
            let t = table(&filed, &got.concepts);
            let missing: Vec<&str> = got.missing(&t).into_iter().map(Metric::name).collect();
            let missing = missing.join(", ");
            // EDGAR may publish a report tag by tag, and a stored table is
            // final: one with a row missing waits, until the last try.
            if !t.rows.is_empty() && (missing.is_empty() || row.attempts >= MAX_TRIES) {
                let mut note = String::new();
                if !missing.is_empty() {
                    let msg = format!(
                        "Watchlist: the figures of the {} that {} filed on {} still lack {missing} after {} tries; EDGAR's structured data has none, and the table is to be stored as found",
                        c.form, c.ticker, c.filing_date, row.attempts
                    );
                    let key = format!("track-figures-partial:{}", c.accession);
                    note = format!(
                        ", without {missing}{}",
                        alert_once(alerts, &key, &msg).await
                    );
                }
                row.state = "done".into();
                row.figures = Some(serde_json::to_string(&t).map_err(|e| e.to_string())?);
                store.figures_write(&row).await?;
                let next = queue_next(more_untried, es, now).await;
                return Ok(format!("{label}: done, {} rows{note}{next}", t.rows.len()));
            }
            if t.rows.is_empty() {
                "EDGAR's structured data has no figure of this report yet".to_string()
            } else {
                format!("EDGAR's structured data has no {missing} of this report yet")
            }
        }
        Err(e @ ProviderError::Http(403 | 429)) => {
            // EDGAR refusing requests says nothing about this report: the
            // try is not counted, and the next message waits for the hour.
            row.attempts -= 1;
            store.figures_write(&row).await?;
            let msg = format!(
                "SEC EDGAR refused requests (403/429) in the watchlist's report figures: {}: {e}",
                c.accession
            );
            alert_once_today(now, "sec-throttled", "error", &msg, alerts).await?;
            return Ok(format!("{label}: {e}; refused by EDGAR, try not counted"));
        }
        Err(e) => e.to_string(),
    };
    let line = if row.attempts >= MAX_TRIES {
        give_up(row, &c, &why, store, alerts, &label).await?
    } else {
        format!("{label}: {why}; try {} of {MAX_TRIES}", row.attempts)
    };
    Ok(format!("{line}{}", queue_next(more_untried, es, now).await))
}

/// Clears the queue mark while a never-tried report waits, so the next check
/// queues a message for it; the log note. Each message gives one such report
/// its row, so this ends, and a `pending` report never causes it.
async fn queue_next(more_untried: bool, es: &dyn EarningsStore, now: DateTime<Utc>) -> String {
    if !more_untried {
        return String::new();
    }
    match es.kv_set(KV_QUEUED, "", &iso(now)).await {
        Ok(()) => "; another report waits for the next check".into(),
        Err(e) => format!("; queue mark not cleared: {e}"),
    }
}

/// Adds the warn alert `key` unless it exists. One that cannot be written is
/// logged (the returned note) and does not hold up the row: its state must
/// reach the store.
async fn alert_once(alerts: &dyn Store, key: &str, msg: &str) -> String {
    let alerted = match alerts.has_alert(key).await {
        Ok(true) => Ok(()),
        Ok(false) => alerts.add_alert(key, "warn", msg).await,
        Err(e) => Err(e),
    };
    match alerted {
        Ok(()) => String::new(),
        Err(e) => format!("; alert {key} failed: {e}"),
    }
}

/// Stores the report as `failed`, with one alert for it.
async fn give_up(
    mut row: FiguresRow,
    c: &FigureCandidate,
    why: &str,
    store: &dyn FiguresStore,
    alerts: &dyn Store,
    label: &str,
) -> Result<String, String> {
    row.state = "failed".into();
    let key = format!("track-figures-failed:{}", c.accession);
    let msg = format!(
        "Watchlist: gave up on the figures of the {} that {} filed on {} after {} tries: {why}",
        c.form, c.ticker, c.filing_date, row.attempts
    );
    let note = alert_once(alerts, &key, &msg).await;
    store.figures_write(&row).await?;
    Ok(format!(
        "{label}: {why}; failed after {} tries{note}",
        row.attempts
    ))
}

#[cfg(test)]
mod tests;
