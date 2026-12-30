//! `run`: the Worker's own stages (`step::compare_tick`) over the reports of
//! the folder, with every model call through the priced client.

use std::cell::RefCell;
use std::collections::HashMap;
use std::path::Path;
use std::rc::Rc;

use chrono::{Duration, Utc};
use prebell_core::insight::step::{Config, Mode};
use prebell_core::llm::{api_key_var, llm_from_env};
use prebell_core::providers::{Http, LlmProvider};
use prebell_core::store::MemStore;
use prebell_core::track::compare::brief::Brief;
use prebell_core::track::compare::read::MemTextStore;
use prebell_core::track::compare::step::{
    compare_tick, config, MemCompareStore, Models, Record, State,
};
use prebell_core::track::compare::{judge, write};
use prebell_core::track::store::FilingRow;
use prebell_core::track::summary::company_name;

use crate::brief::{filed_at, read_texts, Outcome};
use crate::docs::{wanted, DirDocs, Entry};
use crate::http::{check_key, prices, Budget, Call, RecordingHttp};
use crate::report::Ran;

/// More messages than a comparison can use: one for its brief, two writer
/// tries of one message and three check tries each, and their judge calls.
const MESSAGES_MAX: usize = 30;

/// One role's model behind the priced client.
struct Priced {
    llm: Box<dyn LlmProvider>,
    calls: Rc<RefCell<Vec<Call>>>,
}

/// The writer and the judge the Worker uses when nothing else is set.
pub struct Trial {
    writer: Priced,
    judge: Priced,
    /// Sends the key check; the model calls go through the priced clients.
    http: Rc<dyn Http>,
    key: String,
    cfg: Config,
    budget: Rc<Budget>,
}

/// The Worker's defaults. Its monthly cap does not bind here; `--budget`
/// does.
fn defaults() -> Result<Config, String> {
    config(None, None, Some("1000"))
}

impl Trial {
    /// `inner` sends the calls the budget lets through. `Err` without a price
    /// or a key for either model.
    pub fn new(
        inner: Rc<dyn Http>,
        keys: &HashMap<String, String>,
        budget: Rc<Budget>,
    ) -> Result<Trial, String> {
        let cfg = defaults()?;
        // One key, so one check covers both.
        if [cfg.writer, cfg.judge] != ["claude"; 2] {
            return Err("run checks an Anthropic key only".into());
        }
        let priced = |provider: &str, model: &str, role: &str| {
            prices(model, Utc::now()).ok_or(format!("no price for {model} in src/http.rs"))?;
            let var = api_key_var(provider).ok_or(format!("unknown provider {provider}"))?;
            let key = keys
                .get(var)
                .filter(|k| !k.is_empty())
                .ok_or(format!("{var} is not set (environment or --dev-vars)"))?;
            let http = RecordingHttp::new(inner.clone(), model, role, budget.clone());
            let calls = http.calls.clone();
            let warn = |m: &str| eprintln!("{m}");
            let effort = Some("low".into());
            let llm = llm_from_env(
                provider,
                http,
                key.clone(),
                Some(model.into()),
                effort,
                warn,
            )
            .map_err(|e| e.to_string())?;
            Ok::<Priced, String>(Priced { llm, calls })
        };
        Ok(Trial {
            writer: priced(cfg.writer, cfg.writer_model, "writer")?,
            judge: priced(cfg.judge, cfg.judge_model, "judge")?,
            http: inner,
            key: keys["ANTHROPIC_API_KEY"].clone(),
            cfg,
            budget,
        })
    }

    /// Runs each report of the folder (or those of `only`) to its outcome,
    /// `after` seeing each one before the next begins. The reports not begun
    /// because the budget was reached or the key refused come second. `Err`
    /// before any model call when the provider does not take the key.
    pub async fn run(
        &self,
        dir: &Path,
        entries: &[Entry],
        only: &[String],
        mut after: impl FnMut(&Ran) -> Result<(), String>,
    ) -> Result<(Vec<Ran>, Vec<Entry>), String> {
        let docs = DirDocs::new(dir, entries)?;
        let wanted = wanted(entries, only)?;
        check_key(self.http.as_ref(), &self.key).await?;
        let texts = MemTextStore::default();
        let mut out = Vec::new();
        let mut not_begun = Vec::new();
        for e in wanted {
            if self.budget.is_over() {
                not_begun.push(e.clone());
                continue;
            }
            read_texts(e, entries, &docs, &texts).await?;
            let ran = self.compare(e, &texts).await?;
            after(&ran)?;
            out.push(ran);
        }
        Ok((out, not_begun))
    }

    /// One comparison, message by message, an hour passing where the Worker
    /// leaves the next step to the hourly one. A call the budget refuses, or
    /// one whose key is refused, ends it where it stands.
    async fn compare(&self, e: &Entry, texts: &MemTextStore) -> Result<Ran, String> {
        let row = e.row();
        let store = MemCompareStore::default();
        store.filings.borrow_mut().push(FilingRow {
            accession: row.accession.clone(),
            ticker: row.ticker.clone(),
            form: row.form.clone(),
            filing_date: row.filing_date.clone(),
            accepted_at: row.accepted_at.clone(),
            period: row.period.clone(),
            ..Default::default()
        });
        let alerts = MemStore::default();
        let mut now = filed_at(&row)?;
        let mut messages = Vec::new();
        loop {
            let models = Models {
                writer: self.writer.llm.as_ref(),
                judge: self.judge.llm.as_ref(),
            };
            let t = compare_tick(
                now,
                Mode::Shadow,
                &store,
                texts,
                &alerts,
                Ok(models),
                &self.cfg,
            )
            .await?;
            messages.push(t.line);
            let stored = store.row(&e.accession).ok_or(format!(
                "{}: the step took up no comparison: {}",
                e.file,
                messages.join("; ")
            ))?;
            let record: Record = serde_json::from_str(&stored.record).map_err(|e| e.to_string())?;
            if record.state != State::Pending
                || self.budget.is_over()
                || messages.len() >= MESSAGES_MAX
            {
                let brief: Option<Brief> = stored
                    .brief
                    .map(|b| serde_json::from_str(&b).map_err(|e| e.to_string()))
                    .transpose()?;
                return Ok(Ran {
                    record,
                    brief,
                    writer_calls: self.writer.calls.take(),
                    judge_calls: self.judge.calls.take(),
                    messages,
                });
            }
            if !t.follow_up {
                now += Duration::hours(1);
            }
        }
    }
}

/// `--dry-run`: the prompts of each comparison's writer call, and the judge's
/// instructions (its points come from the writer). No call and no key.
pub fn prompts(all: &[(Entry, Outcome)]) -> String {
    let mut out = String::new();
    let mut is_first = true;
    for (e, o) in all {
        out += &format!(
            "==== {} {} {}, filed {} ({})\n",
            e.ticker, e.form, e.period, e.filed, e.accession
        );
        let c = match o {
            Outcome::Compared(c) if !c.brief.units.is_empty() => c,
            Outcome::Compared(_) => {
                out += "nothing changed: no call\n\n";
                continue;
            }
            Outcome::NoPrevious(_) => {
                out += "no previous report in the folder: no call\n\n";
                continue;
            }
            Outcome::Unreadable(_) => {
                out += "a text could not be read: no call\n\n";
                continue;
            }
        };
        let name = company_name(&e.ticker);
        let (system, user) = write::prompt(&e.ticker, &name, &c.brief);
        if is_first {
            let judge_system = judge::prompt(&e.ticker, &name, &c.brief, &[]).0;
            out += &format!(
                "---- writer, system ({})\n{system}\n\n---- judge, system ({})\n{judge_system}\n\n",
                write::WRITER_VERSION,
                judge::JUDGE_VERSION
            );
            is_first = false;
        }
        out += &format!("---- writer, user\n{user}\n\n");
    }
    out + "dry run: no model call made, no key read\n"
}

#[cfg(test)]
mod tests;
