//! `compare-trial fetch`, `brief` and `run`; see README.md. Only `run`
//! without `--dry-run` calls a model, and not before Rick approves the spend.

use std::fs;
use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::rc::Rc;

use chrono::NaiveDate;
use compare_trial::brief::{compare_all, render, Outcome};
use compare_trial::docs::{fetch, load, Entry, Source};
use compare_trial::http::{load_keys, Budget, EdgarHttp, ReqwestHttp, TokioTimer};
use compare_trial::report::{report, Ran};
use compare_trial::run::{prompts, Trial};
use prebell_core::edgar::Edgar;
use prebell_core::track::{tracked, Tracked};

/// `SEC_CONTACT` of `crates/generator/wrangler.toml`: the identity PreBell
/// declares to EDGAR.
const SEC_CONTACT: &str = "support@prebell.site";
/// Between two EDGAR requests: three a second at most.
const GAP_MS: u64 = 350;

const USAGE: &str = "usage:
  compare-trial fetch --docs DIR --ticker T [--ticker T ...] --since YYYY-MM-DD [--submissions DIR]
  compare-trial brief --docs DIR [--only ACCESSION ...] [--json DIR]
  compare-trial run --docs DIR --out DIR --budget USD [--only ACCESSION ...] [--dev-vars FILE]
                    [--writer-from DIR]
  compare-trial run --docs DIR [--only ACCESSION ...] --dry-run";

#[derive(Default)]
struct Args {
    docs: Option<PathBuf>,
    tickers: Vec<String>,
    since: Option<NaiveDate>,
    submissions: Option<PathBuf>,
    json: Option<PathBuf>,
    only: Vec<String>,
    out: Option<PathBuf>,
    budget: Option<f64>,
    dev_vars: Option<PathBuf>,
    writer_from: Option<PathBuf>,
    dry_run: bool,
}

/// USD, finite and above 0: NaN or infinity would let every call through.
fn usd(raw: &str) -> Result<f64, String> {
    raw.trim()
        .parse::<f64>()
        .ok()
        .filter(|b| b.is_finite() && *b > 0.0)
        .ok_or(format!("--budget is USD above 0, not {raw}"))
}

/// The options of one command; an option of the other one is an error.
fn options(allowed: &[&str], mut it: impl Iterator<Item = String>) -> Result<Args, String> {
    let mut a = Args::default();
    let mut last = String::new();
    while let Some(word) = it.next() {
        // `--only A B` as `--only A --only B`.
        let (k, given) = if last == "--only" && !word.starts_with("--") {
            (last.clone(), Some(word))
        } else {
            (word, None)
        };
        if !allowed.contains(&k.as_str()) {
            return Err(format!("unknown option {k}\n{USAGE}"));
        }
        last.clone_from(&k);
        if k == "--dry-run" {
            a.dry_run = true;
            continue;
        }
        let v = given
            .or_else(|| it.next())
            .ok_or(format!("{k} needs a value"))?;
        match k.as_str() {
            "--docs" => a.docs = Some(v.into()),
            "--ticker" => a.tickers.push(v),
            "--since" => {
                let day = v
                    .parse()
                    .map_err(|_| format!("--since is YYYY-MM-DD, not {v}"))?;
                a.since = Some(day);
            }
            "--only" => a.only.push(v),
            "--out" => a.out = Some(v.into()),
            "--budget" => a.budget = Some(usd(&v)?),
            "--dev-vars" => a.dev_vars = Some(v.into()),
            "--writer-from" => a.writer_from = Some(v.into()),
            "--submissions" => a.submissions = Some(v.into()),
            _ => a.json = Some(v.into()),
        }
    }
    Ok(a)
}

fn company(ticker: &str) -> Result<&'static Tracked, String> {
    tracked()
        .iter()
        .find(|t| t.ticker == ticker)
        .ok_or(format!("{ticker} is not in crates/core/data/tracked.tsv"))
}

/// Whether every report could be had.
async fn run_fetch(a: Args) -> Result<bool, String> {
    let docs = a.docs.ok_or("fetch needs --docs DIR")?;
    let since = a.since.ok_or("fetch needs --since YYYY-MM-DD")?;
    if a.tickers.is_empty() {
        return Err("fetch needs at least one --ticker".into());
    }
    let companies: Vec<&Tracked> = a
        .tickers
        .iter()
        .map(|t| company(t))
        .collect::<Result<_, _>>()?;
    let edgar = Edgar::new(EdgarHttp::new()?, TokioTimer, SEC_CONTACT)
        .map_err(|e| e.to_string())?
        .paced(GAP_MS);
    let source = match &a.submissions {
        Some(dir) => Source::Saved(dir),
        None => Source::Edgar(&edgar),
    };
    let got = fetch(&docs, &companies, since, source).await?;
    for (what, files) in [
        ("downloaded", &got.downloaded),
        ("already there, listed now", &got.adopted),
        ("not there, not asked for", &got.absent),
        ("FAILED", &got.failed),
    ] {
        files.iter().for_each(|f| println!("{what}: {f}"));
    }
    println!(
        "{} downloaded, {} listed now, {} already listed, {} not there, {} failed; the manifest has {}",
        got.downloaded.len(),
        got.adopted.len(),
        got.skipped,
        got.absent.len(),
        got.failed.len(),
        load(&docs)?.len()
    );
    Ok(got.failed.is_empty())
}

/// The folder's reports; one without any is an error.
fn listed(docs: &Path) -> Result<Vec<Entry>, String> {
    let entries = load(docs)?;
    if entries.is_empty() {
        return Err(format!("{} has no manifest; run fetch", docs.display()));
    }
    Ok(entries)
}

/// Whether every report was begun and no call was refused, for the budget or
/// for the key.
async fn run_trial(a: Args) -> Result<bool, String> {
    let docs = a.docs.ok_or("run needs --docs DIR")?;
    if a.dry_run && a.writer_from.is_some() {
        return Err("--writer-from is not for --dry-run, which shows the writer's prompts".into());
    }
    if a.dry_run {
        let all = compare_all(&docs, &listed(&docs)?, &a.only).await?;
        print!("{}", prompts(&all));
        return Ok(true);
    }
    let out = a.out.ok_or("run needs --out DIR")?;
    let cap = a
        .budget
        .ok_or("run needs --budget USD; it has no default")?;
    let entries = listed(&docs)?;
    fs::create_dir_all(&out).map_err(|e| format!("{}: {e}", out.display()))?;
    let budget = Rc::new(Budget::new(cap, out.join("spend.jsonl"))?);
    let keys = load_keys(a.dev_vars.as_deref())?;
    let mut trial = Trial::new(Rc::new(ReqwestHttp::new()?), &keys, budget.clone())?;
    if let Some(dir) = &a.writer_from {
        trial = trial.with_writer_from(dir)?;
    }
    let records = out.join("records.jsonl");
    // Kept as each comparison ends: its calls are paid.
    let keep = |r: &Ran| {
        eprintln!(
            "{}: {}, ${:.4}",
            r.record.accession,
            r.record.state.code(),
            r.usd()
        );
        let line = serde_json::json!({
            "record": r.record, "brief": r.brief, "messages": r.messages
        });
        fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(&records)
            .and_then(|mut f| writeln!(f, "{line}"))
            .map_err(|e| format!("{}: {e}", records.display()))
    };
    let (all, not_begun) = trial.run(&docs, &entries, &a.only, keep).await?;
    let path = out.join("report.md");
    fs::write(&path, report(&all, &not_begun, budget.spent.get(), cap))
        .map_err(|e| format!("{}: {e}", path.display()))?;
    println!("{}", path.display());
    if budget.exceeded.get() {
        eprintln!("the budget was reached: a call was refused");
    }
    if let Some(status) = budget.refused.get() {
        eprintln!("the key was refused: http {status}; the run ended, that call at $0");
    }
    Ok(!budget.is_over())
}

async fn run_brief(a: Args) -> Result<bool, String> {
    let docs = a.docs.ok_or("brief needs --docs DIR")?;
    let entries = listed(&docs)?;
    let all = compare_all(&docs, &entries, &a.only).await?;
    if let Some(dir) = &a.json {
        fs::create_dir_all(dir).map_err(|e| format!("{}: {e}", dir.display()))?;
        for (e, o) in &all {
            if let Outcome::Compared(c) = o {
                let path = dir.join(&e.file).with_extension("json");
                let json = serde_json::to_string_pretty(&c.brief).map_err(|e| e.to_string())?;
                fs::write(&path, json).map_err(|e| format!("{}: {e}", path.display()))?;
            }
        }
    }
    print!("{}", render(&all));
    Ok(true)
}

#[tokio::main(flavor = "current_thread")]
async fn main() -> ExitCode {
    let mut it = std::env::args().skip(1);
    let done = match it.next().as_deref() {
        Some("fetch") => match options(&["--docs", "--ticker", "--since", "--submissions"], it) {
            Ok(a) => run_fetch(a).await,
            Err(e) => Err(e),
        },
        Some("brief") => match options(&["--docs", "--json", "--only"], it) {
            Ok(a) => run_brief(a).await,
            Err(e) => Err(e),
        },
        Some("run") => {
            let allowed = [
                "--docs",
                "--out",
                "--budget",
                "--only",
                "--dev-vars",
                "--writer-from",
                "--dry-run",
            ];
            match options(&allowed, it) {
                Ok(a) => run_trial(a).await,
                Err(e) => Err(e),
            }
        }
        _ => Err(USAGE.into()),
    };
    match done {
        Ok(true) => ExitCode::SUCCESS,
        Ok(false) => ExitCode::FAILURE,
        Err(e) => {
            eprintln!("compare-trial: {e}");
            ExitCode::FAILURE
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_takes_one_accession_or_more() {
        let of = |words: &str| {
            options(
                &["--docs", "--only", "--json"],
                words.split(' ').map(String::from),
            )
        };
        let a = of("--only A B --docs D --only C --json J").unwrap();
        assert_eq!(a.only, ["A", "B", "C"]);
        assert_eq!((a.docs, a.json), (Some("D".into()), Some("J".into())));
        assert!(of("--docs D E").is_err());
        assert!(of("--since 2026-01-01").is_err());
    }

    /// Without a budget nothing is opened, no key is read and no call made.
    #[tokio::test]
    async fn run_needs_a_budget_above_0() {
        let of = |words: &str| {
            let allowed = ["--docs", "--out", "--budget", "--only", "--dry-run"];
            options(&allowed, words.split(' ').map(String::from))
        };
        for bad in ["0", "-1", "nan", "inf", "all"] {
            assert!(of(&format!("--budget {bad}")).is_err(), "{bad}");
        }
        assert_eq!(of("--budget 2.5").unwrap().budget, Some(2.5));
        let none = of("--docs /nowhere --out /nowhere/out").unwrap();
        let err = run_trial(none).await.unwrap_err();
        assert_eq!(err, "run needs --budget USD; it has no default");
        let a = of("--only A --dry-run --docs D").unwrap();
        assert!(a.dry_run && a.only == ["A"] && a.docs == Some("D".into()));
    }
}
