//! `run`: the Worker's own stages (`step::compare_tick`) over the reports of
//! the folder, with every model call through the priced client.

use std::cell::RefCell;
use std::collections::HashMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::rc::Rc;

use async_trait::async_trait;
use chrono::{Duration, Utc};
use prebell_core::insight::step::{Config, Mode};
use prebell_core::llm::{api_key_var, llm_from_env};
use prebell_core::providers::{Http, HttpResp, LlmProvider, ProviderError};
use prebell_core::store::MemStore;
use prebell_core::track::compare::brief::Brief;
use prebell_core::track::compare::read::MemTextStore;
use prebell_core::track::compare::step::{
    compare_tick, config, MemCompareStore, Models, Record, Stage, State,
};
use prebell_core::track::compare::{judge, write};
use prebell_core::track::store::FilingRow;
use prebell_core::track::summary::company_name;
use serde_json::{json, Value};

use crate::brief::{filed_at, read_texts, Outcome};
use crate::docs::{wanted, DirDocs, Entry};
use crate::http::{check_key, prices, Budget, Call, RecordingHttp};
use crate::report::{Ran, ASKED_AGAIN};

/// More messages than a comparison can use: one for its brief, two writer
/// tries of one message and three check tries each, and their judge calls.
const MESSAGES_MAX: usize = 30;

/// One role's model behind the priced client.
struct Priced {
    llm: Box<dyn LlmProvider>,
    calls: Rc<RefCell<Vec<Call>>>,
}

/// A writer whose replies are files: the Worker's client reads each as it
/// would a model's, and nothing is sent.
struct Canned {
    dir: PathBuf,
    llm: Box<dyn LlmProvider>,
    /// The reply of the comparison under way, until it is asked for.
    text: Rc<RefCell<Option<String>>>,
}

struct CannedHttp(Rc<RefCell<Option<String>>>);

#[async_trait(?Send)]
impl Http for CannedHttp {
    async fn get(&self, _: &str, _: &[(&str, &str)]) -> Result<HttpResp, ProviderError> {
        Err(ProviderError::Network(
            "the canned writer sends nothing".into(),
        ))
    }

    async fn post_json(
        &self,
        _: &str,
        _: &[(&str, &str)],
        _: &Value,
    ) -> Result<HttpResp, ProviderError> {
        let text = self.0.borrow_mut().take();
        let text = text.ok_or(ProviderError::Network("no canned reply is left".into()))?;
        let body = json!({"content": [{"type": "text", "text": text}], "stop_reason": "end_turn",
            "usage": {"input_tokens": 0, "output_tokens": 0}});
        Ok(HttpResp {
            status: 200,
            body: body.to_string(),
            set_cookie: None,
            content_type: None,
        })
    }
}

/// The writer and the judge the Worker uses when nothing else is set.
pub struct Trial {
    writer: Priced,
    /// Answers in the writer's place (`--writer-from`).
    canned: Option<Canned>,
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
            canned: None,
            judge: priced(cfg.judge, cfg.judge_model, "judge")?,
            http: inner,
            key: keys["ANTHROPIC_API_KEY"].clone(),
            cfg,
            budget,
        })
    }

    /// Takes each comparison's writer reply from `dir/<ACCESSION>.json`, the
    /// text a model would have returned. No writer call is made.
    pub fn with_writer_from(mut self, dir: &Path) -> Result<Trial, String> {
        let text = Rc::new(RefCell::new(None));
        let http = CannedHttp(text.clone());
        let model = Some(self.cfg.writer_model.into());
        let warn = |m: &str| eprintln!("{m}");
        let llm = llm_from_env(self.cfg.writer, http, String::new(), model, None, warn)
            .map_err(|e| e.to_string())?;
        self.canned = Some(Canned {
            dir: dir.to_path_buf(),
            llm,
            text,
        });
        Ok(self)
    }

    /// Runs each report of the folder (or those of `only`) to its outcome,
    /// `after` seeing each one before the next begins. The reports not begun
    /// because the budget was reached or the key refused come second. `Err`
    /// before any model call when the provider does not take the key, and before
    /// the key is asked about when a canned reply is not there.
    pub async fn run(
        &self,
        dir: &Path,
        entries: &[Entry],
        only: &[String],
        mut after: impl FnMut(&Ran) -> Result<(), String>,
    ) -> Result<(Vec<Ran>, Vec<Entry>), String> {
        let docs = DirDocs::new(dir, entries)?;
        let wanted = wanted(entries, only)?;
        let mut replies = Vec::new();
        if let Some(c) = &self.canned {
            for e in &wanted {
                let path = c.dir.join(format!("{}.json", e.accession));
                let text = fs::read_to_string(&path)
                    .map_err(|e| format!("no canned writer reply: {}: {e}", path.display()))?;
                replies.push(text);
            }
        }
        let mut replies = replies.into_iter();
        check_key(self.http.as_ref(), &self.key).await?;
        let texts = MemTextStore::default();
        let mut out = Vec::new();
        let mut not_begun = Vec::new();
        for e in wanted {
            if let Some(c) = &self.canned {
                *c.text.borrow_mut() = replies.next();
            }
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
    /// one whose key is refused, ends it where it stands, and so does a canned
    /// writer's reply after which the Worker would ask the writer again.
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
                writer: match &self.canned {
                    Some(c) => c.llm.as_ref(),
                    None => self.writer.llm.as_ref(),
                },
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
            let is_asked_again = self.canned.is_some()
                && record.state == State::Pending
                && record.stage == Stage::Write
                && record.attempts > 0;
            if is_asked_again {
                messages.push(ASKED_AGAIN.into());
            }
            if record.state != State::Pending
                || is_asked_again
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
                    writer_from: self.canned.as_ref().map(|c| c.dir.clone()),
                    is_asked_again,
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
