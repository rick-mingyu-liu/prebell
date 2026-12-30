//! What the watchlist comparison's rules make of real reports (a native dev
//! tool, not shipped; no network, no model). A document is `FORM=PATH`, a
//! report's primary document as EDGAR serves it, its name ending in the
//! period's end: `10-Q=NVDA-10-Q-2026-10-25.htm`.
//!
//! - `compare-brief [--json] NEW PREVIOUS [OTHER ...]`: the sections of the
//!   new and the previous report, the brief's units and what its ceiling
//!   left out; the others are the rest of the baseline. `--json` prints the
//!   brief itself.
//! - `compare-brief --text DOC [SECTION[:FROM-TO] ...]`: the stored
//!   paragraphs, each section under a `## key` line; with a range only those
//!   paragraphs (from 1). The tests' section fixtures are its output.
//! - `compare-brief --lines DOC [FROM-TO ...]`: the document's lines before
//!   the joining rule (from 1). The tests' line fixtures are its output.
//!
//! Run: `cargo run -p prebell-core --release --example compare-brief -- ...`

use std::process::ExitCode;

use prebell_core::track::compare::brief::{Kind, ReportFacts, ReportText, Section, Unit};
use prebell_core::track::compare::{diff, text};
use prebell_core::track::{fiscal::Report, notice};

type Res<T> = Result<T, String>;

fn html(doc: &str) -> Res<(Report, String, String)> {
    let (form, path) = doc.split_once('=').ok_or(format!("not FORM=PATH: {doc}"))?;
    let report = Report::of_form(form).ok_or(format!("not 10-Q or 10-K: {form}"))?;
    let html = std::fs::read_to_string(path).map_err(|e| format!("{path}: {e}"))?;
    let name = path.rsplit('/').next().unwrap_or(path);
    Ok((report, name.trim_end_matches(".htm").to_string(), html))
}

fn read(doc: &str) -> Res<(ReportText, text::Sections)> {
    let (report, name, html) = html(doc)?;
    let s = text::sections(&text::lines(&html), report);
    let period = name
        .get(name.len().saturating_sub(10)..)
        .and_then(|d| d.parse().ok())
        .ok_or(format!("{name}: no YYYY-MM-DD at the end of the name"))?;
    let t = ReportText {
        facts: ReportFacts {
            accession: name,
            report,
            period,
            // Not in the document's text, and the rules do not use it.
            filed: period,
        },
        sections: s.found.clone(),
    };
    Ok((t, s))
}

/// `FROM-TO` or one number, from 1, as a range from 0.
fn range(s: &str) -> Res<std::ops::Range<usize>> {
    let (a, b) = s.split_once('-').unwrap_or((s, s));
    match (a.parse::<usize>(), b.parse::<usize>()) {
        (Ok(a), Ok(b)) if a >= 1 && a <= b => Ok(a - 1..b),
        _ => Err(format!("not a range: {s}")),
    }
}

fn pick<T: AsRef<str>>(items: &[T], r: std::ops::Range<usize>) -> Res<()> {
    let part = items.get(r).ok_or("the range is past the end")?;
    part.iter().for_each(|l| println!("{}", l.as_ref()));
    Ok(())
}

fn print_lines(doc: &str, ranges: &[String]) -> Res<()> {
    let text = notice::text(&html(doc)?.2);
    let lines: Vec<&str> = text.lines().collect();
    if ranges.is_empty() {
        return pick(&lines, 0..lines.len());
    }
    ranges.iter().try_for_each(|r| pick(&lines, range(r)?))
}

fn print_text(doc: &str, picks: &[String]) -> Res<()> {
    let (t, _) = read(doc)?;
    if picks.is_empty() {
        for (s, p) in &t.sections {
            println!("## {}", s.key());
            pick(p, 0..p.len())?;
        }
        return Ok(());
    }
    let mut under = None;
    for p in picks {
        let (key, r) = p
            .split_once(':')
            .map_or((p.as_str(), None), |(k, r)| (k, Some(r)));
        let s = Section::of_key(key).ok_or(format!("no section {key}"))?;
        let paragraphs = t.section(s).ok_or(format!("{key} was not found"))?;
        if under != Some(s) {
            println!("## {key}");
            under = Some(s);
        }
        pick(paragraphs, r.map_or(Ok(0..paragraphs.len()), range)?)?;
    }
    Ok(())
}

/// The characters a unit takes of the brief's.
fn size(u: &Unit) -> usize {
    [&u.now, &u.earlier, &u.gone]
        .into_iter()
        .flatten()
        .flat_map(|r| std::iter::once(&r.text).chain(&r.after))
        .chain(&u.context)
        .map(|t| t.chars().count())
        .sum()
}

fn compare(docs: &[String], json: bool) -> Res<()> {
    let [new, previous, others @ ..] = docs else {
        return Err("give a new and a previous document".into());
    };
    let (new, new_s) = read(new)?;
    let (previous, previous_s) = read(previous)?;
    let others: Vec<ReportText> = others
        .iter()
        .map(|d| read(d).map(|(t, _)| t))
        .collect::<Res<_>>()?;
    let brief = diff::brief(&new, &previous, &others);
    if json {
        let j = serde_json::to_string_pretty(&brief).map_err(|e| e.to_string())?;
        println!("{j}");
        return Ok(());
    }
    println!(
        "{} against {}",
        new.facts.accession, previous.facts.accession
    );
    let rest: Vec<&str> = others.iter().map(|o| o.facts.accession.as_str()).collect();
    println!("rest of the baseline: {}", rest.join(", "));
    println!("like for like: {}\n", brief.like_for_like);
    let prose = |t: &ReportText, s| {
        t.section(s)
            .map_or("missing".into(), |p| text::chars(p).to_string())
    };
    println!(
        "{:<9}{:>9}{:>9}  {:<14}{:<14}{:<14}{:<14}left out",
        "section", "new", "before", "new", "changed", "removed", "figures"
    );
    for s in Section::ALL {
        let mut line = format!(
            "{:<9}{:>9}{:>9}  ",
            s.key(),
            prose(&new, s),
            prose(&previous, s)
        );
        for k in [Kind::New, Kind::Changed, Kind::Removed, Kind::Figures] {
            let of: Vec<_> = brief
                .units
                .iter()
                .filter(|u| (u.section, u.kind) == (s, k))
                .collect();
            let chars: usize = of.iter().map(|u| size(u)).sum();
            line += &format!("{:<14}", format!("{} ({chars})", of.len()));
        }
        for l in brief.left_out.sections.iter().filter(|l| l.section == s) {
            line += &format!("{} ({})", l.units, l.chars);
        }
        println!("{}", line.trim_end());
    }
    println!(
        "\nprose: new {} chars, previous {} chars",
        new_s.chars, previous_s.chars
    );
    println!(
        "brief: {} units, {} chars, {} units cut; left out: {} units, {} chars",
        brief.units.len(),
        brief.chars,
        brief.units.iter().filter(|u| u.cut).count(),
        brief.left_out.units,
        brief.left_out.chars
    );
    Ok(())
}

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let done = match args.split_first() {
        Some((flag, [doc, rest @ ..])) if flag == "--text" => print_text(doc, rest),
        Some((flag, [doc, rest @ ..])) if flag == "--lines" => print_lines(doc, rest),
        Some((flag, docs)) if flag == "--json" => compare(docs, true),
        _ => compare(&args, false),
    };
    match done {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("compare-brief: {e}");
            ExitCode::FAILURE
        }
    }
}
