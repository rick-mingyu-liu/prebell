//! The priced HTTP layer, spend cap, ledger and key loading, taken from
//! `tools/insight-trial/src/http.rs` (itself from `tools/llm-eval`). Every
//! model call goes through `RecordingHttp`, which reserves the call's worst
//! case before it is sent and refuses it when that would pass the cap.
//!
//! Keys stay in memory: no request header is ever logged or written.

use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::fs;
use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::rc::Rc;

use async_trait::async_trait;
use chrono::{Datelike, Timelike, Utc, Weekday};
use prebell_core::providers::{Http, HttpResp, ProviderError};
use serde_json::{json, Value};

/// USD per 1M tokens: (uncached input, cached input, output); `None` for a
/// model without a price here (the tool then refuses to run).
pub(crate) fn prices(model: &str, at: chrono::DateTime<Utc>) -> Option<(f64, f64, f64)> {
    match model {
        // claude-api skill, cached 2026-10-06 (as tools/insight-trial).
        "claude-opus-5-5" => Some((4.00, 0.20, 20.00)),
        "claude-sonnet-5-5" => Some((2.00, 0.20, 10.00)),
        // api-docs.deepseek.com/quick_start/pricing, read 2026-11-06: legacy
        // names are served and billed as deepseek-flash. Off-peak is half.
        m if m.starts_with("deepseek") => Some(if deepseek_peak(at) {
            (0.30, 0.006, 1.20)
        } else {
            (0.15, 0.003, 0.60)
        }),
        _ => None,
    }
}

/// DeepSeek peak: 01:00-04:00 and 06:00-10:00 UTC, Monday to Friday.
fn deepseek_peak(at: chrono::DateTime<Utc>) -> bool {
    let h = at.hour();
    !matches!(at.weekday(), Weekday::Sat | Weekday::Sun)
        && ((1..4).contains(&h) || (6..10).contains(&h))
}

/// One call as billed.
#[derive(Clone, Debug, Default)]
pub(crate) struct Call {
    pub status: u16,
    pub input_tokens: u64,
    pub cached_input_tokens: u64,
    pub output_tokens: u64,
    pub cost_usd: f64,
}

/// Spend shared by every call: settled cost plus reservations in flight.
pub(crate) struct Budget {
    pub cap: f64,
    pub spent: Cell<f64>,
    pub reserved: Cell<f64>,
    pub exceeded: Cell<bool>,
    pub ledger: PathBuf,
}

impl Budget {
    /// A budget of `cap` USD that has already spent what `ledger` records.
    pub fn new(cap: f64, ledger: PathBuf) -> Self {
        Budget {
            cap,
            // `+ 0.0`: an empty ledger sums to -0.0.
            spent: Cell::new(read_ledger(&ledger) + 0.0),
            reserved: Cell::new(0.0),
            exceeded: Cell::new(false),
            ledger,
        }
    }
    fn reserve(&self, usd: f64) -> bool {
        if self.spent.get() + self.reserved.get() + usd > self.cap {
            self.exceeded.set(true);
            return false;
        }
        self.reserved.set(self.reserved.get() + usd);
        true
    }
    fn settle(&self, reserved: f64, call: &Call, model: &str, role: &str) {
        self.reserved.set(self.reserved.get() - reserved);
        self.spent.set(self.spent.get() + call.cost_usd);
        let line = json!({"at": Utc::now().to_rfc3339(), "model": model, "role": role,
            "input_tokens": call.input_tokens, "cached_input_tokens": call.cached_input_tokens,
            "output_tokens": call.output_tokens, "usd": call.cost_usd});
        let mut f = fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(&self.ledger)
            .expect("open spend ledger");
        writeln!(f, "{line}").expect("write spend ledger");
    }
}

pub(crate) fn read_ledger(path: &Path) -> f64 {
    fs::read_to_string(path)
        .unwrap_or_default()
        .lines()
        .filter_map(|l| serde_json::from_str::<Value>(l).ok())
        .filter_map(|v| v["usd"].as_f64())
        .sum()
}

/// The real HTTP client: POST only.
pub(crate) struct ReqwestHttp {
    pub client: reqwest::Client,
}

#[async_trait(?Send)]
impl Http for ReqwestHttp {
    async fn get(&self, url: &str, _: &[(&str, &str)]) -> Result<HttpResp, ProviderError> {
        Err(ProviderError::Network(format!(
            "trial harness makes no GET ({url})"
        )))
    }

    async fn post_json(
        &self,
        url: &str,
        headers: &[(&str, &str)],
        body: &Value,
    ) -> Result<HttpResp, ProviderError> {
        let mut req = self.client.post(url).json(body);
        // `.json` already sets Content-Type; a second one makes DeepSeek answer 415.
        for (k, v) in headers
            .iter()
            .filter(|(k, _)| !k.eq_ignore_ascii_case("content-type"))
        {
            req = req.header(*k, *v);
        }
        let r = req
            .send()
            .await
            .map_err(|e| ProviderError::Network(e.without_url().to_string()))?;
        let status = r.status().as_u16();
        let text = r
            .text()
            .await
            .map_err(|e| ProviderError::Network(e.without_url().to_string()))?;
        Ok(HttpResp {
            status,
            body: text,
            set_cookie: None,
            content_type: None,
        })
    }
}

/// An HTTP client that enforces the spend cap and records every call.
#[derive(Clone)]
pub(crate) struct RecordingHttp {
    pub inner: Rc<dyn Http>,
    pub model: String,
    /// "writer" or "judge", for the ledger.
    pub role: String,
    pub budget: Rc<Budget>,
    pub calls: Rc<RefCell<Vec<Call>>>,
}

impl RecordingHttp {
    pub fn new(inner: Rc<dyn Http>, model: &str, role: &str, budget: Rc<Budget>) -> Self {
        RecordingHttp {
            inner,
            model: model.to_string(),
            role: role.to_string(),
            budget,
            calls: Rc::new(RefCell::new(vec![])),
        }
    }
}

/// The most output a call can bill: Claude's `MAX_TOKENS` (16,000, thinking
/// included) and DeepSeek's `max_tokens` (4,096).
fn max_output_tokens(model: &str) -> f64 {
    if model.starts_with("claude") {
        16_000.0
    } else {
        4_096.0
    }
}

/// Worst case for one call: the prompt at ~3 chars a token plus the longest
/// reply the provider allows, at today's rates.
pub(crate) fn estimate_usd(model: &str, prompt_chars: usize) -> f64 {
    let (inp, _, out) = prices(model, Utc::now()).unwrap_or((f64::MAX, 0.0, f64::MAX));
    (prompt_chars as f64 / 3.0 * inp + max_output_tokens(model) * out) / 1e6
}

/// Usage from a Claude or DeepSeek response body.
fn read_usage(model: &str, v: &Value, c: &mut Call) {
    let u = &v["usage"];
    let n = |p: &str| u.pointer(p).and_then(Value::as_u64).unwrap_or(0);
    if model.starts_with("claude") {
        c.cached_input_tokens = n("/cache_read_input_tokens");
        c.input_tokens =
            n("/input_tokens") + n("/cache_creation_input_tokens") + c.cached_input_tokens;
        c.output_tokens = n("/output_tokens");
    } else {
        c.input_tokens = n("/prompt_tokens");
        c.cached_input_tokens = n("/prompt_cache_hit_tokens");
        c.output_tokens = n("/completion_tokens");
    }
}

pub(crate) fn price_call(model: &str, c: &Call, at: chrono::DateTime<Utc>) -> f64 {
    let (inp, cached, out) = prices(model, at).unwrap_or_default();
    let uncached = c.input_tokens.saturating_sub(c.cached_input_tokens) as f64;
    (uncached * inp + c.cached_input_tokens as f64 * cached + c.output_tokens as f64 * out) / 1e6
}

#[async_trait(?Send)]
impl Http for RecordingHttp {
    async fn get(&self, url: &str, _: &[(&str, &str)]) -> Result<HttpResp, ProviderError> {
        Err(ProviderError::Network(format!(
            "trial harness makes no GET ({url})"
        )))
    }

    async fn post_json(
        &self,
        url: &str,
        headers: &[(&str, &str)],
        body: &Value,
    ) -> Result<HttpResp, ProviderError> {
        let reserve = estimate_usd(&self.model, body.to_string().len());
        if !self.budget.reserve(reserve) {
            return Err(ProviderError::Network("trial budget cap reached".into()));
        }
        let sent = self.inner.post_json(url, headers, body).await;
        let mut call = Call::default();
        if let Ok(r) = &sent {
            call.status = r.status;
            if let Ok(v) = serde_json::from_str::<Value>(&r.body) {
                read_usage(&self.model, &v, &mut call);
            }
        }
        // A call whose usage cannot be read (a network error after it was
        // sent, a body that is not JSON) may still be billed: it is settled
        // at its reserved worst case, never at 0.
        call.cost_usd = if call.input_tokens + call.output_tokens > 0 {
            price_call(&self.model, &call, Utc::now())
        } else {
            reserve
        };
        self.budget.settle(reserve, &call, &self.model, &self.role);
        self.calls.borrow_mut().push(call);
        sent
    }
}

/// `KEY=value` lines (optionally quoted); only the two LLM keys are kept.
pub(crate) fn load_keys(dev_vars: Option<&str>) -> HashMap<String, String> {
    let wanted = ["ANTHROPIC_API_KEY", "DEEPSEEK_API_KEY"];
    let mut keys: HashMap<String, String> = wanted
        .iter()
        .filter_map(|k| std::env::var(k).ok().map(|v| (k.to_string(), v)))
        .collect();
    if let Some(p) = dev_vars {
        for line in fs::read_to_string(p).expect("read dev vars").lines() {
            if let Some((k, v)) = line.split_once('=') {
                let k = k.trim();
                if wanted.contains(&k) {
                    let v = v.trim().trim_matches('"').trim_matches('\'');
                    keys.insert(k.to_string(), v.to_string());
                }
            }
        }
    }
    keys
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A fake endpoint that answers with fixed usage.
    struct Fake;
    #[async_trait(?Send)]
    impl Http for Fake {
        async fn get(&self, _: &str, _: &[(&str, &str)]) -> Result<HttpResp, ProviderError> {
            unreachable!()
        }
        async fn post_json(
            &self,
            _: &str,
            _: &[(&str, &str)],
            _: &Value,
        ) -> Result<HttpResp, ProviderError> {
            Ok(HttpResp {
                status: 200,
                body: json!({"usage": {"input_tokens": 1000, "output_tokens": 500}}).to_string(),
                set_cookie: None,
                content_type: None,
            })
        }
    }

    fn dir(name: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("summary-trial-{name}-{}", std::process::id()));
        fs::create_dir_all(&d).unwrap();
        d
    }

    #[tokio::test]
    async fn a_call_past_the_budget_is_refused_and_spend_spans_runs() {
        let d = dir("budget");
        let ledger = d.join("spend.jsonl");
        // Sonnet: a small prompt's worst case is about $0.16 (16,000 output
        // tokens at $10/M); after the first call's $0.007 the second's
        // reservation passes $0.165.
        let b = Rc::new(Budget::new(0.165, ledger.clone()));
        let h = RecordingHttp::new(Rc::new(Fake), "claude-sonnet-5-5", "writer", b.clone());
        assert!(h.post_json("u", &[], &json!({"x": 1})).await.is_ok());
        // 1000 in at $2/M and 500 out at $10/M.
        assert!((read_ledger(&ledger) - 0.007).abs() < 1e-9);
        assert!(h.post_json("u", &[], &json!({"x": 1})).await.is_err());
        assert!(b.exceeded.get());
        assert_eq!(h.calls.borrow().len(), 1);
        // A later run starts from what the ledger records.
        let again = Budget::new(1.0, ledger);
        assert!((again.spent.get() - 0.007).abs() < 1e-9);
        fs::remove_dir_all(d).unwrap();
    }

    /// An endpoint whose answer carries no usage: a body that is not JSON,
    /// or a network error after sending.
    struct Lost(bool);
    #[async_trait(?Send)]
    impl Http for Lost {
        async fn get(&self, _: &str, _: &[(&str, &str)]) -> Result<HttpResp, ProviderError> {
            unreachable!()
        }
        async fn post_json(
            &self,
            _: &str,
            _: &[(&str, &str)],
            _: &Value,
        ) -> Result<HttpResp, ProviderError> {
            if self.0 {
                return Err(ProviderError::Network("connection reset".into()));
            }
            Ok(HttpResp {
                status: 502,
                body: "<html>Bad gateway</html>".into(),
                set_cookie: None,
                content_type: None,
            })
        }
    }

    #[tokio::test]
    async fn a_call_without_readable_usage_is_settled_at_its_worst_case() {
        for network in [false, true] {
            let d = dir(&format!("lost-{network}"));
            let ledger = d.join("spend.jsonl");
            let b = Rc::new(Budget::new(1.0, ledger.clone()));
            let h = RecordingHttp::new(
                Rc::new(Lost(network)),
                "claude-sonnet-5-5",
                "judge",
                b.clone(),
            );
            let body = json!({"x": 1});
            let _ = h.post_json("u", &[], &body).await;
            let worst = estimate_usd("claude-sonnet-5-5", body.to_string().len());
            assert!(worst > 0.15);
            assert!((read_ledger(&ledger) - worst).abs() < 1e-12, "{network}");
            assert!((b.spent.get() - worst).abs() < 1e-12);
            fs::remove_dir_all(d).unwrap();
        }
    }

    #[test]
    fn dev_vars_keep_only_the_two_keys() {
        let d = dir("keys");
        let p = d.join("vars");
        fs::write(&p, "ANTHROPIC_API_KEY=\"a-test\"\nOTHER=x\n").unwrap();
        let keys = load_keys(Some(p.to_str().unwrap()));
        assert_eq!(
            keys.get("ANTHROPIC_API_KEY").map(String::as_str),
            Some("a-test")
        );
        assert!(!keys.contains_key("OTHER"));
        fs::remove_dir_all(d).unwrap();
    }

    #[test]
    fn unknown_models_have_no_price() {
        assert!(prices("claude-sonnet-5-5", Utc::now()).is_some());
        assert!(prices("gpt-x", Utc::now()).is_none());
    }
}
