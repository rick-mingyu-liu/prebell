//! `compare-trial fetch` and `compare-trial brief`; see README.md. Neither
//! calls a model.

use std::fs;
use std::path::PathBuf;
use std::process::ExitCode;

use chrono::NaiveDate;
use compare_trial::brief::{compare_all, render, Outcome};
use compare_trial::docs::{fetch, load, Source};
use compare_trial::http::{EdgarHttp, TokioTimer};
use prebell_core::edgar::Edgar;
use prebell_core::track::{tracked, Tracked};

/// `SEC_CONTACT` of `crates/generator/wrangler.toml`: the identity PreBell
/// declares to EDGAR.
const SEC_CONTACT: &str = "support@prebell.site";
/// Between two EDGAR requests: three a second at most.
const GAP_MS: u64 = 350;

const USAGE: &str = "usage:
  compare-trial fetch --docs DIR --ticker T [--ticker T ...] --since YYYY-MM-DD [--submissions DIR]
  compare-trial brief --docs DIR [--only ACCESSION ...] [--json DIR]";

#[derive(Default)]
struct Args {
    docs: Option<PathBuf>,
    tickers: Vec<String>,
    since: Option<NaiveDate>,
    submissions: Option<PathBuf>,
    json: Option<PathBuf>,
    only: Vec<String>,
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

async fn run_brief(a: Args) -> Result<bool, String> {
    let docs = a.docs.ok_or("brief needs --docs DIR")?;
    let entries = load(&docs)?;
    if entries.is_empty() {
        return Err(format!("{} has no manifest; run fetch", docs.display()));
    }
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
}
