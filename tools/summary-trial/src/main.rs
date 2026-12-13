//! Watchlist summaries, offline trial (design section 8,
//! `docs/superpowers/specs/2026-12-12-watchlist-summaries-design.md`). Runs
//! the Worker's own step (`prebell_core::track::summary::summary_tick`: the
//! write, check, judge and verdict stages, message by message) over the
//! nine saved filing documents, read as the tracker reads them
//! (`notice::text` then `notice::read` or `body::read`) and held in an
//! in-memory store, and writes `OUT/report.md` and `OUT/records.jsonl`.
//! Every model call goes through `http::RecordingHttp`, priced and capped by
//! `--budget`.
//!
//! `--dry-run` prints the prompts and makes no call and reads no key.

mod http;

use std::fs;
use std::path::{Path, PathBuf};
use std::rc::Rc;

use prebell_core::insight::step::Config;
use prebell_core::llm::{api_key_var, llm_from_env};
use prebell_core::providers::LlmProvider;
use prebell_core::store::MemStore;
use prebell_core::track::store::{FilingRow, MemTrackStore, NoticeRow, SummarySource, TextRow};
use prebell_core::track::summary::{self, judge, write, Record, State};
use prebell_core::track::{body, is_notice, notice};

use http::{Budget, RecordingHttp, ReqwestHttp};

/// One saved document: the fixture file and what the tracker would know of
/// its filing. Dates are those signed in each document.
struct Doc {
    file: &'static str,
    /// The ticker, or for a company not on the earnings watchlist its
    /// name (the step names a company it does not know by its ticker).
    ticker: &'static str,
    form: &'static str,
    items: &'static str,
    filing_date: &'static str,
}

/// Nvidia's notice of 2026-12-04 first, then the other notices, then the
/// 8-Ks. The four notices of other companies carry their names as tickers.
const DOCS: &[Doc] = &[
    Doc {
        file: "edgar_track_nt10q_nvda.htm",
        ticker: "NVDA",
        form: "NT 10-Q",
        items: "",
        filing_date: "2026-12-04",
    },
    Doc {
        file: "edgar_track_nt10q_carmart.htm",
        ticker: "America's Car-Mart",
        form: "NT 10-Q",
        items: "",
        filing_date: "2026-12-11",
    },
    Doc {
        file: "edgar_track_nt10q_huckleberry.htm",
        ticker: "Huckleberry.ai",
        form: "NT 10-Q",
        items: "",
        filing_date: "2026-12-10",
    },
    Doc {
        file: "edgar_track_nt10q_magmagna.htm",
        ticker: "Mag Magna",
        form: "NT 10-Q",
        items: "",
        filing_date: "2026-12-11",
    },
    Doc {
        file: "edgar_track_nt10q_oceanpower.htm",
        ticker: "Ocean Power Technologies",
        form: "NT 10-Q",
        items: "",
        filing_date: "2026-12-11",
    },
    Doc {
        file: "edgar_track_8k_nvda_502.htm",
        ticker: "NVDA",
        form: "8-K",
        items: "5.02",
        filing_date: "2026-12-09",
    },
    Doc {
        file: "edgar_track_8k_nvda_502_exhibit.htm",
        ticker: "NVDA",
        form: "8-K",
        items: "5.02",
        filing_date: "2026-11-23",
    },
    Doc {
        file: "edgar_track_8k_spcx_203.htm",
        ticker: "SPCX",
        form: "8-K",
        items: "2.03",
        filing_date: "2026-12-04",
    },
    Doc {
        file: "edgar_track_8k_tsla_801.htm",
        ticker: "TSLA",
        form: "8-K",
        items: "8.01",
        filing_date: "2026-12-07",
    },
];

/// What the tracker would store for `doc` (`None`: no text, so the step
/// would never summarise it).
fn source(doc: &Doc, html: &str) -> Option<SummarySource> {
    let text = notice::text(html);
    let mut src = SummarySource {
        accession: doc.file.trim_end_matches(".htm").to_string(),
        ticker: doc.ticker.into(),
        form: doc.form.into(),
        items: doc.items.into(),
        filing_date: doc.filing_date.into(),
        ..Default::default()
    };
    if is_notice(doc.form) {
        let n = notice::read(&text);
        src.text = n.reason?;
        src.cut = n.reason_cut;
        src.late_form = notice::late_form(doc.form).map(String::from);
        src.period_end = n.period_end.map(|d| d.to_string());
        src.seeks_extension = n.seeks_extension;
        src.change_expected = n.change_expected;
    } else {
        let b = body::read(&text);
        src.text = b.text?;
        src.cut = b.cut;
    }
    Some(src)
}

fn name_of(doc: &Doc) -> String {
    summary::company_name(doc.ticker)
}

/// The Worker's step over one document: its filing alone in an in-memory
/// store, one `summary_tick` a message until it queues no other (the
/// filing's record final, or a try stopped by a failed call or the
/// budget). The record it ends with, and each message's line.
async fn summarise(
    src: &SummarySource,
    writer: &dyn LlmProvider,
    judge_llm: &dyn LlmProvider,
    cfg: &Config,
) -> Result<(Option<Record>, Vec<String>), String> {
    let ts = MemTrackStore::default();
    ts.state.borrow_mut().filings.push(FilingRow {
        accession: src.accession.clone(),
        ticker: src.ticker.clone(),
        form: src.form.clone(),
        items: src.items.clone(),
        filing_date: src.filing_date.clone(),
        accepted_at: format!("{}T21:00:00Z", src.filing_date),
        read_state: "read".into(),
        ..Default::default()
    });
    if is_notice(&src.form) {
        ts.state.borrow_mut().notices.push(NoticeRow {
            accession: src.accession.clone(),
            ticker: src.ticker.clone(),
            late_form: src.late_form.clone(),
            period_end: src.period_end.clone(),
            seeks_extension: src.seeks_extension,
            change_expected: src.change_expected,
            reason: Some(src.text.clone()),
            reason_cut: src.cut,
        });
    } else {
        ts.texts.borrow_mut().push(TextRow {
            accession: src.accession.clone(),
            ticker: src.ticker.clone(),
            body: src.text.clone(),
            body_cut: src.cut,
        });
    }
    // The day after the filing, inside the step's window.
    let now = chrono::NaiveDate::parse_from_str(&src.filing_date, "%Y-%m-%d")
        .map_err(|e| e.to_string())?
        .succ_opt()
        .and_then(|d| d.and_hms_opt(16, 0, 0))
        .ok_or("bad filing date")?
        .and_utc();
    let alerts = MemStore::default();
    let mut lines = vec![];
    // A filing takes at most 9 calls, one a message, plus the messages
    // that make none: 30 is more than it can use.
    for _ in 0..30 {
        let t = summary::summary_tick(now, &ts, &alerts, writer, judge_llm, cfg).await?;
        lines.push(t.line);
        if !t.follow_up {
            break;
        }
    }
    let rec = ts
        .summaries
        .borrow()
        .first()
        .and_then(|r| serde_json::from_str(&r.record).ok());
    Ok((rec, lines))
}

struct Args {
    fixtures: PathBuf,
    out: PathBuf,
    budget: f64,
    dev_vars: Option<String>,
    writer: Option<String>,
    judge: Option<String>,
    only: Option<String>,
    dry_run: bool,
}

/// `--budget`: USD, finite and above 0 (NaN or inf would let every call
/// through the cap).
fn parse_budget(raw: &str) -> Result<f64, String> {
    raw.trim()
        .parse::<f64>()
        .ok()
        .filter(|b| b.is_finite() && *b > 0.0)
        .ok_or(format!("--budget is USD above 0, e.g. 1.0 (got {raw})"))
}

fn args() -> Result<Args, String> {
    let mut a = Args {
        fixtures: Path::new(env!("CARGO_MANIFEST_DIR")).join("../../crates/core/tests/fixtures"),
        out: PathBuf::from("out"),
        budget: 1.0,
        dev_vars: None,
        writer: None,
        judge: None,
        only: None,
        dry_run: false,
    };
    let mut it = std::env::args().skip(1);
    while let Some(k) = it.next() {
        let mut v = || it.next().ok_or(format!("{k} needs a value"));
        match k.as_str() {
            "--fixtures" => a.fixtures = PathBuf::from(v()?),
            "--out" => a.out = PathBuf::from(v()?),
            "--budget" => a.budget = parse_budget(&v()?)?,
            "--dev-vars" => a.dev_vars = Some(v()?),
            "--writer" => a.writer = Some(v()?),
            "--judge" => a.judge = Some(v()?),
            "--only" => a.only = Some(v()?),
            "--dry-run" => a.dry_run = true,
            other => return Err(format!("unknown argument {other} (see README.md)")),
        }
    }
    Ok(a)
}

/// The documents to run, with their sources.
fn load(a: &Args) -> Result<Vec<(&'static Doc, Option<SummarySource>)>, String> {
    DOCS.iter()
        .filter(|d| a.only.as_deref().is_none_or(|o| d.file.contains(o)))
        .map(|d| {
            let path = a.fixtures.join(d.file);
            let html = fs::read_to_string(&path).map_err(|e| format!("{}: {e}", path.display()))?;
            Ok((d, source(d, &html)))
        })
        .collect()
}

fn dry_run(docs: &[(&Doc, Option<SummarySource>)]) {
    let mut first = true;
    for (d, src) in docs {
        println!(
            "==== {} ({} {} of {})",
            d.file, d.ticker, d.form, d.filing_date
        );
        let Some(src) = src else {
            println!("no stored text: the step would not summarise it\n");
            continue;
        };
        let (system, user) = write::prompt(src, &name_of(d));
        if first {
            println!("---- writer system ({})\n{system}\n", write::WRITER_VERSION);
            let (system, _) = judge::prompt(src, "", &[]);
            println!("---- judge system ({})\n{system}\n", judge::JUDGE_VERSION);
            first = false;
        }
        println!("---- writer user\n{user}\n");
    }
    println!("dry run: no model call made, no key read");
}

/// One row of the report: a document's try, its calls and their cost.
struct Ran {
    doc: &'static Doc,
    record: Option<Record>,
    calls: usize,
    usd: f64,
}

fn cell(s: &str) -> String {
    s.replace('|', "\\|").replace('\n', " ")
}

fn report(rows: &[Ran], cfg: &Config, budget: &Budget, run_usd: f64) -> String {
    let mut out = format!(
        "# Watchlist summaries trial\n\nWriter `{}` ({}), judge `{}` ({}), prompts `{}` and `{}`. \
         This run: {} calls, ${run_usd:.4}. Ledger total ${:.4} of the ${:.2} budget.\n",
        cfg.writer_model,
        cfg.writer,
        cfg.judge_model,
        cfg.judge,
        write::WRITER_VERSION,
        judge::JUDGE_VERSION,
        rows.iter().map(|r| r.calls).sum::<usize>(),
        budget.spent.get(),
        budget.cap,
    );
    for r in rows {
        out += &format!(
            "\n## {} {} of {} (`{}`)\n\n",
            r.doc.ticker, r.doc.form, r.doc.filing_date, r.doc.file
        );
        let Some(rec) = &r.record else {
            out += "No stored text: the step would not summarise it. No call.\n";
            continue;
        };
        out += &format!(
            "State **{}**, {} model calls, ${:.4}.{}\n",
            rec.state.code(),
            r.calls,
            r.usd,
            if rec.text_cut {
                " The stored text was cut."
            } else {
                ""
            }
        );
        if let Some(why) = &rec.nothing {
            out += &format!("\nNothing to summarise: {}\n", cell(why));
        }
        if let Some(e) = &rec.writer_error {
            out += &format!("\nWriter: {}\n", cell(e));
        }
        for e in &rec.judge_errors {
            out += &format!("\nJudge: {}\n", cell(e));
        }
        if let Some(n) = &rec.note {
            out += &format!("\nNote: {}\n", cell(n));
        }
        if rec.points.is_empty() {
            continue;
        }
        out += "\n| # | quote | en | zh | code refusals | judge | passed |\n|---|---|---|---|---|---|---|\n";
        for (i, p) in rec.points.iter().enumerate() {
            let (q, en, zh) = p
                .point
                .as_ref()
                .map(|p| (p.quote.as_str(), p.en.as_str(), p.zh.as_str()))
                .unwrap_or(("", "", ""));
            let refusals = match &p.error {
                Some(e) => format!("unusable: {e}"),
                None => p.refusals.join("; "),
            };
            let verdict = p.verdict.as_ref().map_or(String::new(), |v| {
                format!(
                    "supported {}, faithful {}, no advice {}, no prediction {}, person attributed {}: {}",
                    v.supported, v.faithful, v.no_advice, v.no_prediction, v.person_attributed, v.note
                )
            });
            out += &format!(
                "| {} | {} | {} | {} | {} | {} | {} |\n",
                i + 1,
                cell(q),
                cell(en),
                cell(zh),
                cell(&refusals),
                cell(&verdict),
                if p.passed { "yes" } else { "no" }
            );
        }
    }
    out
}

async fn run(a: &Args, docs: Vec<(&'static Doc, Option<SummarySource>)>) -> Result<bool, String> {
    // The step's own cap does not bind here; `--budget` does.
    let cfg = summary::config(a.writer.as_deref(), a.judge.as_deref(), Some("1000"))?;
    for m in [cfg.writer_model, cfg.judge_model] {
        if http::prices(m, chrono::Utc::now()).is_none() {
            return Err(format!(
                "no price for {m} in src/http.rs; add it before a run"
            ));
        }
    }
    let keys = http::load_keys(a.dev_vars.as_deref());
    let key = |provider: &str| -> Result<String, String> {
        let var = api_key_var(provider).ok_or(format!("unknown provider {provider}"))?;
        keys.get(var)
            .filter(|k| !k.is_empty())
            .cloned()
            .ok_or(format!("{var} is not set (environment or --dev-vars)"))
    };
    let (writer_key, judge_key) = (key(cfg.writer)?, key(cfg.judge)?);
    fs::create_dir_all(&a.out).map_err(|e| e.to_string())?;
    let budget = Rc::new(Budget::new(a.budget, a.out.join("spend.jsonl")));
    let start = budget.spent.get();
    let inner: Rc<dyn prebell_core::providers::Http> = Rc::new(ReqwestHttp {
        client: reqwest::Client::new(),
    });
    let w_http = RecordingHttp::new(inner.clone(), cfg.writer_model, "writer", budget.clone());
    let j_http = RecordingHttp::new(inner, cfg.judge_model, "judge", budget.clone());
    let warn = |m: &str| eprintln!("{m}");
    let build = |provider: &str, h: RecordingHttp, model: &str, k: String| {
        llm_from_env(provider, h, k, Some(model.into()), Some("low".into()), warn)
            .map_err(|e| e.to_string())
    };
    let writer: Box<dyn LlmProvider> =
        build(cfg.writer, w_http.clone(), cfg.writer_model, writer_key)?;
    let judge_llm: Box<dyn LlmProvider> =
        build(cfg.judge, j_http.clone(), cfg.judge_model, judge_key)?;
    let calls = || {
        let all: Vec<http::Call> = w_http
            .calls
            .borrow()
            .iter()
            .chain(j_http.calls.borrow().iter())
            .cloned()
            .collect();
        (all.len(), all.iter().map(|c| c.cost_usd).sum::<f64>())
    };
    let mut rows = Vec::new();
    let mut records = String::new();
    for (doc, src) in docs {
        let Some(src) = src else {
            rows.push(Ran {
                doc,
                record: None,
                calls: 0,
                usd: 0.0,
            });
            continue;
        };
        if budget.exceeded.get() {
            eprintln!("budget reached: {} not run", doc.file);
            break;
        }
        let (n0, usd0) = calls();
        let (rec, lines) = summarise(&src, writer.as_ref(), judge_llm.as_ref(), &cfg).await?;
        let (n1, usd1) = calls();
        for l in &lines {
            eprintln!("  {l}");
        }
        let Some(rec) = rec else {
            eprintln!("{}: no record", doc.file);
            continue;
        };
        eprintln!(
            "{}: {} ({} calls, ${:.4})",
            doc.file,
            rec.state.code(),
            n1 - n0,
            usd1 - usd0
        );
        records += &serde_json::to_string(&rec).map_err(|e| e.to_string())?;
        records.push('\n');
        rows.push(Ran {
            doc,
            record: Some(rec),
            calls: n1 - n0,
            usd: usd1 - usd0,
        });
    }
    let run_usd = budget.spent.get() - start;
    fs::write(
        a.out.join("report.md"),
        report(&rows, &cfg, &budget, run_usd),
    )
    .map_err(|e| e.to_string())?;
    let mut f = fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(a.out.join("records.jsonl"))
        .map_err(|e| e.to_string())?;
    std::io::Write::write_all(&mut f, records.as_bytes()).map_err(|e| e.to_string())?;
    println!(
        "wrote {}; this run ${run_usd:.4}, ledger ${:.4} of ${:.2}",
        a.out.join("report.md").display(),
        budget.spent.get(),
        budget.cap
    );
    let passed = rows
        .iter()
        .filter(|r| r.record.as_ref().is_some_and(|x| x.state == State::Passed))
        .count();
    println!("{passed} of {} documents passed", rows.len());
    Ok(!budget.exceeded.get())
}

#[tokio::main(flavor = "current_thread")]
async fn main() {
    let result = async {
        let a = args()?;
        let docs = load(&a)?;
        if a.dry_run {
            dry_run(&docs);
            return Ok(true);
        }
        run(&a, docs).await
    }
    .await;
    match result {
        Ok(true) => {}
        Ok(false) => {
            eprintln!("stopped at the budget cap");
            std::process::exit(2);
        }
        Err(e) => {
            eprintln!("summary-trial: {e}");
            std::process::exit(1);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn fixtures() -> PathBuf {
        Path::new(env!("CARGO_MANIFEST_DIR")).join("../../crates/core/tests/fixtures")
    }

    /// A model double: fixed replies in order.
    struct Fake(std::cell::RefCell<Vec<serde_json::Value>>);
    #[async_trait::async_trait(?Send)]
    impl LlmProvider for Fake {
        async fn complete_json(
            &self,
            _: &str,
            _: &str,
        ) -> Result<serde_json::Value, prebell_core::providers::ProviderError> {
            Ok(self.0.borrow_mut().remove(0))
        }
        async fn complete_json_strict(
            &self,
            s: &str,
            u: &str,
        ) -> Result<serde_json::Value, prebell_core::providers::ProviderError> {
            self.complete_json(s, u).await
        }
    }

    /// The tool runs the Worker's stages: a stored writer reply, the
    /// checks, the judge, the verdicts, over the real Nvidia notice.
    #[tokio::test]
    async fn a_document_goes_through_every_stage_of_the_step() {
        let a = Args {
            fixtures: fixtures(),
            out: PathBuf::from("out"),
            budget: 1.0,
            dev_vars: None,
            writer: None,
            judge: None,
            only: Some("nt10q_nvda".into()),
            dry_run: true,
        };
        let docs = load(&a).unwrap();
        let src = docs[0].1.clone().unwrap();
        let quote = "commenced an independent investigation of Jen-Hsun Huang";
        assert!(src.text.contains(quote));
        let w = Fake(std::cell::RefCell::new(vec![
            serde_json::json!({"points": [
            {"quote": "the Board, commenced an independent investigation of Jen-Hsun Huang",
             "en": "Nvidia says its board commenced an independent investigation of Jen-Hsun Huang.",
             "zh": "英伟达称，其董事会已对黄仁勋展开独立调查。"}]}),
        ]));
        let j = Fake(std::cell::RefCell::new(vec![
            serde_json::json!({"verdicts": [
            {"id": 1, "supported": true, "faithful": true, "no_advice": true,
             "no_prediction": true, "person_attributed": true, "note": "ok"}]}),
        ]));
        let cfg = summary::config(None, None, Some("1000")).unwrap();
        let (rec, lines) = summarise(&src, &w, &j, &cfg).await.unwrap();
        let rec = rec.unwrap();
        assert_eq!(rec.state, State::Passed, "{lines:?} {:?}", rec.points);
        assert_eq!(rec.calls, 2);
        assert_eq!(lines.len(), 2, "{lines:?}");
        assert!(lines[0].ends_with("writer replied; checks queued; try 1 of 3"));
    }

    #[test]
    fn the_budget_is_a_finite_amount_above_zero() {
        assert_eq!(parse_budget("1.5"), Ok(1.5));
        for bad in ["NaN", "nan", "inf", "-inf", "infinity", "0", "-1", "x", ""] {
            assert!(parse_budget(bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn every_document_loads_and_nvidias_notice_comes_first() {
        let a = Args {
            fixtures: fixtures(),
            out: PathBuf::from("out"),
            budget: 1.0,
            dev_vars: None,
            writer: None,
            judge: None,
            only: None,
            dry_run: true,
        };
        let docs = load(&a).unwrap();
        assert_eq!(docs.len(), 9);
        assert_eq!(docs[0].0.file, "edgar_track_nt10q_nvda.htm");
        let nvda = docs[0].1.as_ref().unwrap();
        assert!(nvda.text.contains("commenced an independent investigation"));
        assert_eq!(nvda.period_end.as_deref(), Some("2026-10-25"));
        assert_eq!(name_of(docs[0].0), "Nvidia");
        // The notices all have a reason, the 8-Ks other than the exhibit
        // document their item text.
        for (d, src) in &docs {
            if d.file != "edgar_track_8k_nvda_502_exhibit.htm" {
                assert!(src.is_some(), "{}", d.file);
            }
        }
    }

    #[test]
    fn the_report_lists_each_point_and_a_document_without_text() {
        let src = SummarySource {
            accession: "a".into(),
            ticker: "NVDA".into(),
            form: "NT 10-Q".into(),
            filing_date: "2026-12-04".into(),
            text: "t".into(),
            ..Default::default()
        };
        let cfg = summary::config(None, None, None).unwrap();
        let mut rec = Record::new(&src, &cfg);
        rec.state = State::Refused;
        rec.points.push(summary::PointRecord {
            point: Some(summary::Point {
                quote: "q | with a bar".into(),
                en: "e".into(),
                zh: "z".into(),
            }),
            refusals: vec!["quote: not in the filing's text word for word".into()],
            ..Default::default()
        });
        let budget = Budget::new(1.0, std::env::temp_dir().join("summary-trial-none.jsonl"));
        let rows = [
            Ran {
                doc: &DOCS[0],
                record: Some(rec),
                calls: 1,
                usd: 0.01,
            },
            Ran {
                doc: &DOCS[6],
                record: None,
                calls: 0,
                usd: 0.0,
            },
        ];
        let md = report(&rows, &cfg, &budget, 0.01);
        assert!(md.contains("State **refused**, 1 model calls, $0.0100."));
        assert!(md.contains("| 1 | q \\| with a bar | e | z | quote: not in the filing's text word for word |  | no |"));
        assert!(md.contains("No stored text: the step would not summarise it."));
    }
}
