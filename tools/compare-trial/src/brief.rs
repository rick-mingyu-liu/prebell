//! `brief`: what the rules make of each report against its previous one, and
//! what its writer call would cost. No model, no network.

use std::cell::Cell;
use std::fmt::Write as _;
use std::path::Path;
use std::rc::Rc;

use async_trait::async_trait;
use chrono::{DateTime, NaiveDate, Utc};
use prebell_core::claude::{Claude, DEFAULT_MODEL};
use prebell_core::providers::{Http, HttpResp, LlmProvider, ProviderError};
use prebell_core::store::MemStore;
use prebell_core::track::compare::brief::{Brief, Kind, ReportFacts, ReportText, Section, Unit};
use prebell_core::track::compare::read::{
    plan, report_text, text_tick, MemTextStore, Next, Plan, ReportRow, TextStore,
};
use prebell_core::track::compare::{diff, text, write};
use prebell_core::track::summary::company_name;
use serde_json::Value;

use crate::docs::{wanted, DirDocs, Entry};
use crate::http::{estimate_usd, prices};

/// The writer's reply as the expected cost counts it: eight points of about
/// 300 tokens, and as much again and more for thinking at effort `low`. An
/// assumption until `run` has measured one.
pub const EXPECTED_REPLY_TOKENS: u64 = 4_000;

/// What became of one report.
pub enum Outcome {
    /// No earlier report to compare with: what was looked for.
    NoPrevious(String),
    /// The new or the previous report's text could not be read: accessions.
    Unreadable(Vec<String>),
    Compared(Box<Compared>),
}

pub struct Compared {
    pub new: ReportText,
    pub previous: ReportText,
    pub brief: Brief,
    /// The ids of its units in the legal part of `notes`.
    pub legal_notes: Vec<u32>,
    pub cost: Cost,
}

/// The writer call of one brief.
#[derive(Debug, Clone, PartialEq)]
pub struct Cost {
    /// The system and user prompts together.
    pub prompt_chars: usize,
    /// The request's body as sent, in bytes: what the priced client counts.
    pub body_bytes: usize,
    /// `prompt_chars` at 3 characters a token.
    pub tokens: u64,
    /// What the priced client sets aside before the call.
    pub reserved_usd: f64,
    /// `tokens` read and `EXPECTED_REPLY_TOKENS` written.
    pub expected_usd: f64,
}

/// Measures a request's body and sends nothing.
struct Measure(Rc<Cell<usize>>);

#[async_trait(?Send)]
impl Http for Measure {
    async fn get(&self, _: &str, _: &[(&str, &str)]) -> Result<HttpResp, ProviderError> {
        Err(ProviderError::Network("nothing is sent".into()))
    }
    async fn post_json(
        &self,
        _: &str,
        _: &[(&str, &str)],
        body: &Value,
    ) -> Result<HttpResp, ProviderError> {
        self.0.set(body.to_string().len());
        Err(ProviderError::Network("nothing is sent".into()))
    }
}

/// The writer call over `brief`, as the Worker's Claude client would send it.
async fn cost(ticker: &str, brief: &Brief) -> Result<Cost, String> {
    let (system, user) = write::prompt(ticker, &company_name(ticker), brief);
    let bytes = Rc::new(Cell::new(0));
    let client = Claude::new(Measure(bytes.clone()), String::new(), DEFAULT_MODEL.into());
    // Always an error: the measure sends nothing.
    let _ = client.complete_json(&system, &user).await;
    let (inp, _, out) =
        prices(DEFAULT_MODEL, Utc::now()).ok_or(format!("no price for {DEFAULT_MODEL}"))?;
    let prompt_chars = system.chars().count() + user.chars().count();
    let tokens = (prompt_chars as u64).div_ceil(3);
    Ok(Cost {
        prompt_chars,
        body_bytes: bytes.get(),
        tokens,
        reserved_usd: estimate_usd(DEFAULT_MODEL, bytes.get()),
        expected_usd: (tokens as f64 * inp + EXPECTED_REPLY_TOKENS as f64 * out) / 1e6,
    })
}

/// Noon in New York, or an hour later, on the day a report was filed.
pub fn filed_at(row: &ReportRow) -> Result<DateTime<Utc>, String> {
    let day: NaiveDate = row
        .filing_date
        .parse()
        .map_err(|_| format!("{}: bad filing date", row.accession))?;
    Ok(day.and_hms_opt(17, 0, 0).ok_or("no such time")?.and_utc())
}

/// Every report of the folder (or those with the accessions `only`, when it
/// is not empty) against its previous one, read and compared as the Worker's
/// text step and rules do it on the day it was filed.
pub async fn compare_all(
    dir: &Path,
    entries: &[Entry],
    only: &[String],
) -> Result<Vec<(Entry, Outcome)>, String> {
    let docs = DirDocs::new(dir, entries)?;
    let store = MemTextStore::default();
    let mut out = Vec::new();
    for e in wanted(entries, only)? {
        read_texts(e, entries, &docs, &store).await?;
        out.push((e.clone(), compare(e, &store).await?));
    }
    Ok(out)
}

/// Reads what the comparison of `e` needs into `store`, as the Worker's text
/// step does on the day it was filed. Only this report is open, so nothing
/// else is read.
pub async fn read_texts(
    e: &Entry,
    entries: &[Entry],
    docs: &DirDocs,
    store: &MemTextStore,
) -> Result<(), String> {
    *store.reports.borrow_mut() = entries
        .iter()
        .map(|x| ReportRow {
            comparison: (x.accession != e.accession).then(|| "passed".to_string()),
            ..x.row()
        })
        .collect();
    let now = filed_at(&e.row())?;
    let alerts = MemStore::default();
    while text_tick(now, store, &alerts, docs).await?.next == Next::Text {}
    Ok(())
}

async fn compare(e: &Entry, store: &MemTextStore) -> Result<Outcome, String> {
    let rows = store.report_rows().await?;
    let new = rows
        .iter()
        .find(|r| r.accession == e.accession)
        .ok_or("the report is not in the store")?;
    let against = match plan(&rows, new).ok_or(format!("{}: not a 10-Q or 10-K", e.file))? {
        Plan::NoPrevious { looked_for } => return Ok(Outcome::NoPrevious(looked_for)),
        Plan::Against(a) => a,
    };
    let failed: Vec<String> = [new, against.previous]
        .into_iter()
        .filter(|r| r.is_failed())
        .map(|r| r.accession.clone())
        .collect();
    if !failed.is_empty() {
        return Ok(Outcome::Unreadable(failed));
    }
    let of = |r: &ReportRow| {
        let texts = store.texts.borrow();
        report_text(r, &texts).ok_or(format!("{}: its text was not read", r.accession))
    };
    let (new, previous) = (of(new)?, of(against.previous)?);
    let others: Vec<ReportText> = against
        .others
        .iter()
        .filter(|r| !r.is_failed())
        .map(|r| of(r))
        .collect::<Result<_, _>>()?;
    let mut brief = diff::brief(&new, &previous, &others);
    // The reports that are missing whole, then the sections the rules found
    // missing from an older one.
    let mut missing = against.baseline_missing();
    missing.append(&mut brief.baseline_missing);
    brief.baseline_missing = missing;
    let cost = cost(&e.ticker, &brief).await?;
    Ok(Outcome::Compared(Box::new(Compared {
        brief,
        legal_notes: diff::legal_notes(&new, &previous, &others),
        cost,
        new,
        previous,
    })))
}

/// The list in one line; "none" when it is empty.
fn or_none(list: &[String]) -> String {
    if list.is_empty() {
        "none".into()
    } else {
        list.join(", ")
    }
}

const KINDS: [Kind; 4] = [Kind::New, Kind::Changed, Kind::Removed, Kind::Figures];

/// The units of each kind and their characters, a column each.
fn kinds(units: &[&Unit]) -> String {
    let column = |k: &Kind| {
        let of: Vec<&&Unit> = units.iter().filter(|u| u.kind == *k).collect();
        let chars: usize = of.iter().map(|u| u.sent_chars()).sum();
        format!("{:<14}", format!("{} ({chars})", of.len()))
    };
    KINDS.iter().map(column).collect()
}

fn show(c: &Compared) -> String {
    let b = &c.brief;
    let mut out = String::new();
    let name = |f: &ReportFacts| format!("{} {} ({})", f.report.form(), f.period, f.accession);
    let others: Vec<String> = b.others.iter().map(name).collect();
    let _ = writeln!(
        out,
        "against {}, {}",
        name(&b.previous),
        if b.like_for_like {
            "like for like"
        } else {
            "not like for like"
        }
    );
    let _ = writeln!(out, "rest of the baseline: {}", or_none(&others));
    let _ = writeln!(out, "baseline missing: {}\n", or_none(&b.baseline_missing));
    let _ = writeln!(
        out,
        "{:<9}{:>9}{:>9}  {:<14}{:<14}{:<14}{:<14}left out",
        "section", "new", "previous", "new", "changed", "removed", "figures"
    );
    let prose = |t: &ReportText, s| {
        t.section(s)
            .map_or("missing".into(), |p| text::chars(p).to_string())
    };
    for s in Section::ALL {
        let of: Vec<&Unit> = b.units.iter().filter(|u| u.section == s).collect();
        let mut line = format!(
            "{:<9}{:>9}{:>9}  {}",
            s.key(),
            prose(&c.new, s),
            prose(&c.previous, s),
            kinds(&of)
        );
        for l in b.left_out.sections.iter().filter(|l| l.section == s) {
            line += &format!("{} ({})", l.units, l.chars);
        }
        let _ = writeln!(out, "{}", line.trim_end());
        if s == Section::Notes {
            let (legal, rest): (Vec<&Unit>, Vec<&Unit>) =
                of.iter().partition(|u| c.legal_notes.contains(&u.id));
            for (part, units) in [("  legal part", legal), ("  the rest", rest)] {
                let line = format!("{part:<29}{}", kinds(&units));
                let _ = writeln!(out, "{}", line.trim_end());
            }
        }
    }
    let _ = writeln!(
        out,
        "\nbrief: {} units, {} characters, {} units cut; left out by the ceiling: {} units, {} characters",
        b.units.len(),
        b.chars,
        b.units.iter().filter(|u| u.cut).count(),
        b.left_out.units,
        b.left_out.chars
    );
    let k = &c.cost;
    if b.units.is_empty() {
        let _ = writeln!(out, "no unit: no writer call");
        return out;
    }
    let _ = writeln!(
        out,
        "writer call: {} characters, {} tokens at 3 characters a token; reserved ${:.3}, expected ${:.3}",
        k.prompt_chars, k.tokens, k.reserved_usd, k.expected_usd
    );
    out
}

/// The whole of `brief`'s output.
pub fn render(all: &[(Entry, Outcome)]) -> String {
    let mut out = String::from(
        "Sections: characters of prose in each report. Kinds: units in the brief (their characters).\n",
    );
    for (e, o) in all {
        let _ = write!(
            out,
            "\n=== {} {} {}, filed {} ({})\n",
            e.ticker, e.form, e.period, e.filed, e.accession
        );
        out += &match o {
            Outcome::NoPrevious(looked_for) => {
                format!("no previous report in the folder; looked for: {looked_for}\n")
            }
            Outcome::Unreadable(which) => format!("unreadable: {}\n", which.join(", ")),
            Outcome::Compared(c) => show(c),
        };
    }
    let costs: Vec<&Cost> = all
        .iter()
        .filter_map(|(_, o)| match o {
            Outcome::Compared(c) if !c.brief.units.is_empty() => Some(&c.cost),
            _ => None,
        })
        .collect();
    let total = |f: fn(&Cost) -> f64| costs.iter().map(|c| f(c)).sum::<f64>();
    let _ = write!(
        out,
        "\nTOTAL: {} writer calls with {DEFAULT_MODEL}, {} tokens read at 3 characters a token; reserved ${:.2}, expected ${:.2}\n\
         - Reserved is what the priced client sets aside, and refuses the call without: the request's bytes at 3 a token, plus the longest reply the client allows (16,000 tokens). The reply's part is a hard bound; the prompt's is a rule for counting tokens, not a measured count.\n\
         - Expected is an estimate, not measured: the prompt at 3 characters a token plus an assumed reply of {EXPECTED_REPLY_TOKENS} tokens, thinking included.\n\
         - Both are for one writer call a comparison. Judge calls and second tries are not in them.\n",
        costs.len(),
        costs.iter().map(|c| c.tokens).sum::<u64>(),
        total(|c| c.reserved_usd),
        total(|c| c.expected_usd),
    );
    out
}

#[cfg(test)]
pub(crate) mod tests;
