//! The trial's report: what became of each comparison, point by point, and
//! what it cost.

use std::fmt::Write as _;
use std::path::PathBuf;

use prebell_core::track::compare::brief::{Brief, Kind, Section};
use prebell_core::track::compare::step::{PointRecord, Record};
use prebell_core::track::compare::write::Shape;

use crate::docs::Entry;
use crate::http::Call;

/// One comparison as it ended, with the calls made for it.
pub struct Ran {
    pub record: Record,
    /// `None` when it ended before it had one.
    pub brief: Option<Brief>,
    pub writer_calls: Vec<Call>,
    pub judge_calls: Vec<Call>,
    /// Each message's log line.
    pub messages: Vec<String>,
    /// The folder the writer's reply was read from, when no model wrote it.
    pub writer_from: Option<PathBuf>,
    /// It ended at `ASKED_AGAIN`.
    pub is_asked_again: bool,
}

/// Why a comparison with a canned writer ends unfinished.
pub const ASKED_AGAIN: &str = "ended here: the Worker would ask the writer again, and the writer is canned, so no writer call was made";

impl Ran {
    pub fn usd(&self) -> f64 {
        let all = self.writer_calls.iter().chain(&self.judge_calls);
        all.map(|c| c.cost_usd).sum()
    }
}

/// A point's label, in the words the design allows (sections 1 and 4).
fn label(kind: Kind, shape: Shape, has_was: bool) -> &'static str {
    match (kind, shape, has_was) {
        (_, Shape::Was, _) => "this passage is not in the new report",
        (Kind::New, ..) => "a paragraph not in the earlier reports PreBell read",
        (Kind::Figures, ..) => "the same sentence with another figure, term or date",
        (_, _, true) => "reworded, earlier wording below",
        (_, _, false) => "in a changed paragraph",
    }
}

/// Text from a filing or a model, on one line and without markup.
fn plain(s: &str) -> String {
    let one = s.split_whitespace().collect::<Vec<_>>().join(" ");
    one.replace('&', "&amp;").replace('<', "&lt;")
}

fn field(out: &mut String, name: &str, text: Option<&str>) {
    if let Some(t) = text {
        let _ = writeln!(out, "- {name}: {}", plain(t));
    }
}

fn yes(b: bool) -> &'static str {
    if b {
        "yes"
    } else {
        "no"
    }
}

/// The judge's own entry among a point's refusals: it gave no verdict.
fn is_the_judge_s(refusal: &str) -> bool {
    refusal.starts_with("judge:")
}

fn code_refusals(p: &PointRecord) -> impl Iterator<Item = &String> {
    p.refusals.iter().filter(|r| !is_the_judge_s(r))
}

/// What became of a point; each has one fate, so the totals add up.
#[derive(Debug, Clone, Copy, PartialEq)]
enum Fate {
    Unusable,
    RefusedByCode,
    RefusedByJudge,
    /// The comparison ended before its verdict.
    NotJudged,
    Passed,
}

fn fate(p: &PointRecord) -> Fate {
    if p.passed {
        Fate::Passed
    } else if p.point.is_none() {
        Fate::Unusable
    } else if code_refusals(p).next().is_some() {
        Fate::RefusedByCode
    } else if p.verdict.is_some() || !p.refusals.is_empty() {
        Fate::RefusedByJudge
    } else {
        Fate::NotJudged
    }
}

/// How often each check refused, by the word its reason starts with
/// ("quote", "en", ...), most often first.
fn by_code(points: &[&PointRecord]) -> Vec<(String, usize)> {
    let mut out: Vec<(String, usize)> = Vec::new();
    for r in points.iter().flat_map(|p| code_refusals(p)) {
        let code = r.split([':', ' ']).next().unwrap_or_default();
        match out.iter_mut().find(|(c, _)| c == code) {
            Some((_, n)) => *n += 1,
            None => out.push((code.to_string(), 1)),
        }
    }
    out.sort_by(|a, b| b.1.cmp(&a.1).then(a.0.cmp(&b.0)));
    out
}

fn point(out: &mut String, n: usize, p: &PointRecord, brief: Option<&Brief>) {
    let end = if p.passed { "passed" } else { "not passed" };
    let Some(pt) = &p.point else {
        let _ = writeln!(out, "\n### Point {n}: {end}\n");
        field(
            out,
            "unusable",
            Some(p.error.as_deref().unwrap_or("no reason given")),
        );
        return;
    };
    let label = p
        .kind
        .map_or("no such unit", |k| label(k, pt.shape(), pt.was.is_some()));
    let _ = writeln!(out, "\n### Point {n}: {end}\n\n- label: {label}");
    let section = p.section.map_or("unknown", |s| s.key());
    let _ = writeln!(out, "- section: {section}, unit {}", pt.unit);
    field(out, "en", Some(&pt.en));
    field(out, "zh", Some(&pt.zh));
    field(out, "quote", pt.quote.as_deref());
    field(out, "was", pt.was.as_deref());
    field(
        out,
        "was left out (words of \"gone\")",
        p.was_left_out.as_deref(),
    );
    let unit = brief.and_then(|b| b.units.iter().find(|u| u.id == pt.unit));
    field(out, "context", unit.and_then(|u| u.context.as_deref()));
    if code_refusals(p).next().is_some() {
        let _ = writeln!(out, "- refused by code:");
        for r in code_refusals(p) {
            let _ = writeln!(out, "  - {}", plain(r));
        }
    }
    if let Some(v) = &p.verdict {
        let _ = writeln!(
            out,
            "- judge: supported {}, faithful {}, was fits {}, no change claim {}, no advice {}, no prediction {}, person attributed {}. {}",
            yes(v.supported),
            yes(v.faithful),
            v.was_fits.map_or("not asked", yes),
            yes(v.no_change_claim),
            yes(v.no_advice),
            yes(v.no_prediction),
            yes(v.person_attributed),
            plain(&v.note)
        );
        for f in &v.faults {
            let _ = writeln!(out, "  - words at fault: {}", plain(f));
        }
        if !v.not_counted.is_empty() {
            let _ = writeln!(
                out,
                "  - false without words of the point, not counted: {}",
                v.not_counted.join(", ")
            );
        }
    } else if fate(p) != Fate::RefusedByCode {
        let _ = writeln!(out, "- judge: no verdict");
    }
}

/// The units the writer was given and those no point of its reply names, by
/// section: (section, given, not used). None before it gave a usable reply.
fn unused(r: &Ran) -> Vec<(Section, usize, usize)> {
    let rec = &r.record;
    let Some(b) = &r.brief else { return vec![] };
    if rec.points.is_empty() && rec.nothing.is_none() {
        return vec![];
    }
    let used: Vec<u32> = rec
        .points
        .iter()
        .filter_map(|p| Some(p.point.as_ref()?.unit))
        .collect();
    let count = |s: Section| {
        let of = b.units.iter().filter(|u| u.section == s);
        let left = of.clone().filter(|u| !used.contains(&u.id)).count();
        (s, of.count(), left)
    };
    let all = Section::ALL.into_iter().map(count);
    all.filter(|(_, given, _)| *given > 0).collect()
}

fn unused_table(out: &mut String, rows: &[(Section, usize, usize)]) {
    if rows.is_empty() {
        return;
    }
    let _ = writeln!(
        out,
        "\n| Section | Units given to the writer | In no point |\n|---|---|---|"
    );
    for (s, given, left) in rows {
        let _ = writeln!(out, "| {} | {given} | {left} |", s.key());
    }
}

fn comparison(out: &mut String, r: &Ran) {
    let rec = &r.record;
    let _ = writeln!(
        out,
        "\n## {} {} filed {} (`{}`)\n",
        rec.ticker, rec.form, rec.filing_date, rec.accession
    );
    let _ = writeln!(
        out,
        "Outcome **{}**. {} writer and {} judge calls, ${:.4} measured.",
        rec.state.code(),
        r.writer_calls.len(),
        r.judge_calls.len(),
        r.usd()
    );
    if let Some(p) = &rec.previous {
        let _ = writeln!(
            out,
            "Against the {} for the period ended {} (`{}`): {} units, {} characters, {} units left out.",
            p.report.form(),
            p.period,
            p.accession,
            rec.brief.units,
            rec.brief.chars,
            rec.brief.left_out.units
        );
    }
    let mut notes = String::new();
    field(&mut notes, "run", r.is_asked_again.then_some(ASKED_AGAIN));
    field(&mut notes, "nothing worth a point", rec.nothing.as_deref());
    field(&mut notes, "note", rec.note.as_deref());
    field(&mut notes, "brief", rec.brief_error.as_deref());
    field(&mut notes, "writer", rec.writer_error.as_deref());
    for e in &rec.judge_errors {
        field(&mut notes, "judge", Some(e));
    }
    for e in &rec.earlier {
        field(&mut notes, "earlier try", Some(e));
    }
    if !notes.is_empty() {
        let _ = write!(out, "\n{notes}");
    }
    unused_table(out, &unused(r));
    for (i, p) in rec.points.iter().enumerate() {
        point(out, i + 1, p, r.brief.as_ref());
    }
}

/// `OUT/report.md`. `spent` is the ledger's total, over every run with the
/// same `OUT`; `not_begun` are the reports the budget, or a
/// refused key, left out.
pub fn report(all: &[Ran], not_begun: &[Entry], spent: f64, budget: f64) -> String {
    let mut out = String::from("# Watchlist report comparison trial\n");
    if let Some(r) = all.first() {
        let writer = match &r.writer_from {
            Some(dir) => format!(
                "**The writer was canned**: its replies were read from `{}`, and no writer call was made. Only the judge is a model",
                dir.display()
            ),
            None => format!(
                "Writer `{}` with `{}`",
                r.record.writer_model, r.record.writer_version
            ),
        };
        let _ = writeln!(
            out,
            "\n{writer}, judge `{}` with `{}`.",
            r.record.judge_model, r.record.judge_version
        );
    }
    let mut outcomes: Vec<(&str, usize)> = Vec::new();
    for r in all {
        let code = r.record.state.code();
        match outcomes.iter_mut().find(|(c, _)| *c == code) {
            Some((_, n)) => *n += 1,
            None => outcomes.push((code, 1)),
        }
    }
    let outcomes: Vec<String> = outcomes.iter().map(|(c, n)| format!("{n} {c}")).collect();
    let points: Vec<&PointRecord> = all.iter().flat_map(|r| &r.record.points).collect();
    let count = |f: Fate| points.iter().filter(|p| fate(p) == f).count();
    let _ = writeln!(
        out,
        "\n| Total | |\n|---|---|\n\
         | comparisons | {} ({}) |\n\
         | points written | {} |\n\
         | unusable | {} |\n\
         | refused by code | {} |\n\
         | refused by the judge | {} |\n\
         | not judged | {} |\n\
         | passed | {} |\n\
         | writer calls | {} |\n\
         | judge calls | {} |\n\
         | measured cost of these comparisons | ${:.4} |\n\
         | ledger, all runs | ${spent:.4} of ${budget:.2} |",
        all.len(),
        outcomes.join(", "),
        points.len(),
        count(Fate::Unusable),
        count(Fate::RefusedByCode),
        count(Fate::RefusedByJudge),
        count(Fate::NotJudged),
        count(Fate::Passed),
        all.iter().map(|r| r.writer_calls.len()).sum::<usize>(),
        all.iter().map(|r| r.judge_calls.len()).sum::<usize>(),
        all.iter().map(Ran::usd).sum::<f64>(),
    );
    let codes = by_code(&points);
    if !codes.is_empty() {
        let _ = writeln!(out, "\n| Refusals by code | Times |\n|---|---|");
        for (code, n) in codes {
            let _ = writeln!(out, "| {} | {n} |", plain(&code));
        }
    }
    let mut sums: Vec<(Section, usize, usize)> = Vec::new();
    for s in Section::ALL {
        let of = all.iter().flat_map(unused).filter(|u| u.0 == s);
        let (given, left) = of.fold((0, 0), |sum, u| (sum.0 + u.1, sum.1 + u.2));
        if given > 0 {
            sums.push((s, given, left));
        }
    }
    unused_table(&mut out, &sums);
    if !not_begun.is_empty() {
        let mut calls = all
            .iter()
            .flat_map(|r| r.writer_calls.iter().chain(&r.judge_calls));
        let why = match calls.find(|c| c.is_refused()) {
            Some(c) => format!("the key was refused (http {})", c.status),
            None => "the budget was reached".into(),
        };
        let _ = writeln!(out, "\nNot begun, {why}:\n");
        for e in not_begun {
            let _ = writeln!(
                out,
                "- {} {} {} (`{}`)",
                e.ticker, e.form, e.period, e.accession
            );
        }
    }
    for r in all {
        comparison(&mut out, r);
    }
    out
}

#[cfg(test)]
mod tests;
