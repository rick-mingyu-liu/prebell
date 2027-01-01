//! The priced HTTP layer, spend cap, ledger and key loading, taken from
//! `tools/summary-trial/src/http.rs`. Every model call goes through
//! `RecordingHttp`, which reserves the call's worst case before it is sent
//! and refuses it when that would pass the cap. EDGAR is read through
//! `EdgarHttp`, a client of its own that only makes GETs.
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
use prebell_core::providers::{Http, HttpResp, ProviderError, Timer};
use serde_json::{json, Value};

/// USD per 1M tokens: (uncached input, cached input, output); `None` for a
/// model without a price here (the tool then refuses to run).
pub fn prices(model: &str, at: chrono::DateTime<Utc>) -> Option<(f64, f64, f64)> {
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
pub struct Call {
    pub status: u16,
    pub input_tokens: u64,
    pub cached_input_tokens: u64,
    pub output_tokens: u64,
    pub cost_usd: f64,
}

/// The provider does not take the key: a request so answered is not billed,
/// and every later one would be answered the same.
fn is_refusal(status: u16) -> bool {
    matches!(status, 401 | 403)
}

impl Call {
    /// The key was refused, before any token was read.
    pub fn is_refused(&self) -> bool {
        is_refusal(self.status) && self.input_tokens + self.output_tokens == 0
    }
}

/// Spend shared by every call: settled cost plus reservations in flight.
pub struct Budget {
    pub cap: f64,
    pub spent: Cell<f64>,
    pub reserved: Cell<f64>,
    pub exceeded: Cell<bool>,
    /// The status a model call was refused with, for its key.
    pub refused: Cell<Option<u16>>,
    pub ledger: PathBuf,
}

impl Budget {
    /// A budget of `cap` USD that has already spent what `ledger` records.
    pub fn new(cap: f64, ledger: PathBuf) -> Result<Self, String> {
        Ok(Budget {
            cap,
            spent: Cell::new(read_ledger(&ledger)?),
            reserved: Cell::new(0.0),
            exceeded: Cell::new(false),
            refused: Cell::new(None),
            ledger,
        })
    }
    /// No further call is sent.
    pub fn is_over(&self) -> bool {
        self.exceeded.get() || self.refused.get().is_some()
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
        let mut line = json!({"at": Utc::now().to_rfc3339(), "model": model, "role": role,
            "input_tokens": call.input_tokens, "cached_input_tokens": call.cached_input_tokens,
            "output_tokens": call.output_tokens, "usd": call.cost_usd});
        if call.is_refused() {
            line["note"] = json!(format!(
                "http {}: the request was refused before any token was read",
                call.status
            ));
        }
        let mut f = fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(&self.ledger)
            .expect("open spend ledger");
        writeln!(f, "{line}").expect("write spend ledger");
    }
}

/// The USD a ledger records; 0 when there is none yet. A ledger that cannot
/// be read whole is an error: what it hides would be spent twice.
pub fn read_ledger(path: &Path) -> Result<f64, String> {
    if !path.exists() {
        return Ok(0.0);
    }
    let raw = fs::read_to_string(path).map_err(|e| format!("{}: {e}", path.display()))?;
    let mut usd = 0.0;
    for (n, l) in raw.lines().enumerate() {
        usd += serde_json::from_str::<Value>(l)
            .ok()
            .and_then(|v| v["usd"].as_f64())
            .ok_or(format!("{}: line {} has no usd", path.display(), n + 1))?;
    }
    Ok(usd)
}

/// The real HTTP client for the models.
pub struct ReqwestHttp {
    client: reqwest::Client,
}

impl ReqwestHttp {
    /// No redirect is followed, so the key goes nowhere else.
    pub fn new() -> Result<Self, String> {
        reqwest::Client::builder()
            .redirect(reqwest::redirect::Policy::none())
            .timeout(std::time::Duration::from_secs(600))
            .build()
            .map(|client| ReqwestHttp { client })
            .map_err(|e| e.to_string())
    }
}

#[async_trait(?Send)]
impl Http for ReqwestHttp {
    /// Only the key check asks for anything.
    async fn get(&self, url: &str, headers: &[(&str, &str)]) -> Result<HttpResp, ProviderError> {
        let mut req = self.client.get(url);
        for (k, v) in headers {
            req = req.header(*k, *v);
        }
        answer(req).await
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
        answer(req).await
    }
}

async fn answer(req: reqwest::RequestBuilder) -> Result<HttpResp, ProviderError> {
    let net = |e: reqwest::Error| ProviderError::Network(e.without_url().to_string());
    let r = req.send().await.map_err(net)?;
    let status = r.status().as_u16();
    let body = r.text().await.map_err(net)?;
    Ok(HttpResp {
        status,
        body,
        set_cookie: None,
        content_type: None,
    })
}

/// Anthropic's list of models: it costs nothing and needs the key.
const MODELS_URL: &str = "https://api.anthropic.com/v1/models";
/// As `prebell_core::claude` sends it.
const API_VERSION: &str = "2026-10-21";

/// Asks for the list of models with `key`. `Err` on any answer but 200; it
/// never has the key or the answer's text in it.
pub async fn check_key(http: &dyn Http, key: &str) -> Result<(), String> {
    let headers = [("x-api-key", key), ("anthropic-version", API_VERSION)];
    match http.get(MODELS_URL, &headers).await {
        Ok(r) if r.status == 200 => Ok(()),
        Ok(r) if is_refusal(r.status) => Err(format!("the key was refused: http {}", r.status)),
        Ok(r) => Err(format!("the key could not be checked: http {}", r.status)),
        Err(e) => Err(format!("the key could not be checked: {e}")),
    }
}

/// The client for EDGAR: GET only, no redirect followed, so the identity
/// EDGAR asks for goes nowhere else.
pub struct EdgarHttp {
    client: reqwest::Client,
}

impl EdgarHttp {
    pub fn new() -> Result<Self, String> {
        reqwest::Client::builder()
            .redirect(reqwest::redirect::Policy::none())
            .timeout(std::time::Duration::from_secs(120))
            .build()
            .map(|client| EdgarHttp { client })
            .map_err(|e| e.to_string())
    }

    /// The reply, its body read up to `max` bytes, and whether it had more.
    async fn read(
        &self,
        url: &str,
        headers: &[(&str, &str)],
        max: usize,
    ) -> Result<(HttpResp, bool), ProviderError> {
        let net = |e: reqwest::Error| ProviderError::Network(e.without_url().to_string());
        let mut req = self.client.get(url);
        for (k, v) in sent_headers(headers) {
            req = req.header(k, v);
        }
        let mut r = req.send().await.map_err(net)?;
        let status = r.status().as_u16();
        let mut body: Vec<u8> = Vec::new();
        while body.len() <= max {
            let Some(chunk) = r.chunk().await.map_err(net)? else {
                break;
            };
            body.extend_from_slice(&chunk);
        }
        let more = body.len() > max;
        let resp = HttpResp {
            status,
            body: prefix(&body, max),
            set_cookie: None,
            content_type: None,
        };
        Ok((resp, more))
    }
}

/// The caller's headers less `Accept-Encoding`: this build of the client
/// does not decompress, so it must not ask for a compressed reply.
fn sent_headers<'a>(
    headers: &'a [(&'a str, &'a str)],
) -> impl Iterator<Item = (&'a str, &'a str)> + 'a {
    headers
        .iter()
        .copied()
        .filter(|(k, _)| !k.eq_ignore_ascii_case("accept-encoding"))
}

/// The first `max` bytes as text; a character the cut splits is dropped.
pub fn prefix(body: &[u8], max: usize) -> String {
    if body.len() <= max {
        return String::from_utf8_lossy(body).into_owned();
    }
    let mut end = max;
    while end > 0 && body[end] & 0xC0 == 0x80 {
        end -= 1;
    }
    String::from_utf8_lossy(&body[..end]).into_owned()
}

#[async_trait(?Send)]
impl Http for EdgarHttp {
    async fn get(&self, url: &str, headers: &[(&str, &str)]) -> Result<HttpResp, ProviderError> {
        self.get_capped(url, headers, prebell_core::edgar::MAX_BYTES)
            .await
    }

    async fn get_capped(
        &self,
        url: &str,
        headers: &[(&str, &str)],
        max_bytes: usize,
    ) -> Result<HttpResp, ProviderError> {
        match self.read(url, headers, max_bytes).await? {
            (_, true) => Err(ProviderError::TooLarge(max_bytes)),
            (r, false) => Ok(r),
        }
    }

    async fn get_prefix(
        &self,
        url: &str,
        headers: &[(&str, &str)],
        max_bytes: usize,
    ) -> Result<HttpResp, ProviderError> {
        Ok(self.read(url, headers, max_bytes).await?.0)
    }

    async fn post_json(
        &self,
        url: &str,
        _: &[(&str, &str)],
        _: &Value,
    ) -> Result<HttpResp, ProviderError> {
        Err(ProviderError::Network(format!(
            "the EDGAR client makes no POST ({url})"
        )))
    }
}

pub struct TokioTimer;

#[async_trait(?Send)]
impl Timer for TokioTimer {
    async fn sleep(&self, d: std::time::Duration) {
        tokio::time::sleep(d).await
    }
}

/// An HTTP client that enforces the spend cap and records every call.
#[derive(Clone)]
pub struct RecordingHttp {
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
pub fn estimate_usd(model: &str, prompt_chars: usize) -> f64 {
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

pub fn price_call(model: &str, c: &Call, at: chrono::DateTime<Utc>) -> f64 {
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
        if let Some(status) = self.budget.refused.get() {
            return Err(ProviderError::Network(format!(
                "not sent: the key was refused (http {status})"
            )));
        }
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
        // at its reserved worst case, never at 0. Only a refused key is not
        // billed for certain, and it ends the run.
        call.cost_usd = if call.input_tokens + call.output_tokens > 0 {
            price_call(&self.model, &call, Utc::now())
        } else if call.is_refused() {
            self.budget.refused.set(Some(call.status));
            0.0
        } else {
            reserve
        };
        self.budget.settle(reserve, &call, &self.model, &self.role);
        self.calls.borrow_mut().push(call);
        sent
    }
}

/// `KEY=value` lines (optionally quoted); only the two LLM keys are kept.
pub fn load_keys(dev_vars: Option<&Path>) -> Result<HashMap<String, String>, String> {
    let wanted = ["ANTHROPIC_API_KEY", "DEEPSEEK_API_KEY"];
    let mut keys: HashMap<String, String> = wanted
        .iter()
        .filter_map(|k| std::env::var(k).ok().map(|v| (k.to_string(), v)))
        .collect();
    if let Some(p) = dev_vars {
        let vars = fs::read_to_string(p).map_err(|e| format!("{}: {e}", p.display()))?;
        for line in vars.lines() {
            if let Some((k, v)) = line.split_once('=') {
                let k = k.trim();
                if wanted.contains(&k) {
                    let v = v.trim().trim_matches('"').trim_matches('\'');
                    keys.insert(k.to_string(), v.to_string());
                }
            }
        }
    }
    Ok(keys)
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
        let d = std::env::temp_dir().join(format!("compare-trial-{name}-{}", std::process::id()));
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
        let b = Rc::new(Budget::new(0.165, ledger.clone()).unwrap());
        let h = RecordingHttp::new(Rc::new(Fake), "claude-sonnet-5-5", "writer", b.clone());
        assert!(h.post_json("u", &[], &json!({"x": 1})).await.is_ok());
        // 1000 in at $2/M and 500 out at $10/M.
        assert!((read_ledger(&ledger).unwrap() - 0.007).abs() < 1e-9);
        assert!(h.post_json("u", &[], &json!({"x": 1})).await.is_err());
        assert!(b.exceeded.get());
        assert_eq!(h.calls.borrow().len(), 1);
        // A later run starts from what the ledger records.
        let again = Budget::new(1.0, ledger.clone()).unwrap();
        assert!((again.spent.get() - 0.007).abs() < 1e-9);
        // One it cannot read whole stops the run.
        let whole = fs::read_to_string(&ledger).unwrap();
        fs::write(&ledger, whole + "{\"at\": \"2026").unwrap();
        assert!(Budget::new(1.0, ledger).is_err());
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
            let b = Rc::new(Budget::new(1.0, ledger.clone()).unwrap());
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
            assert!(
                (read_ledger(&ledger).unwrap() - worst).abs() < 1e-12,
                "{network}"
            );
            assert!((b.spent.get() - worst).abs() < 1e-12);
            fs::remove_dir_all(d).unwrap();
        }
    }

    #[test]
    fn dev_vars_keep_only_the_two_keys() {
        let d = dir("keys");
        let p = d.join("vars");
        fs::write(&p, "ANTHROPIC_API_KEY=\"a-test\"\nOTHER=x\n").unwrap();
        let keys = load_keys(Some(&p)).unwrap();
        assert_eq!(
            keys.get("ANTHROPIC_API_KEY").map(String::as_str),
            Some("a-test")
        );
        assert!(!keys.contains_key("OTHER"));
        fs::remove_dir_all(d).unwrap();
    }

    #[test]
    fn edgar_is_not_asked_for_a_compressed_reply() {
        let asked = [("User-Agent", "x"), ("Accept-Encoding", "gzip, deflate")];
        let sent: Vec<_> = sent_headers(&asked).collect();
        assert_eq!(sent, [("User-Agent", "x")]);
    }

    /// Answers one request on this machine with `reply`; its address, and
    /// the request as it came.
    fn serve(reply: &'static str) -> (String, std::thread::JoinHandle<String>) {
        use std::io::Read as _;
        let l = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let url = format!("http://{}/doc", l.local_addr().unwrap());
        let asked = std::thread::spawn(move || {
            let (mut s, _) = l.accept().unwrap();
            let mut got = Vec::new();
            while !got.ends_with(b"\r\n\r\n") {
                let mut b = [0];
                s.read_exact(&mut b).unwrap();
                got.push(b[0]);
            }
            s.write_all(reply.as_bytes()).unwrap();
            String::from_utf8(got).unwrap().to_ascii_lowercase()
        });
        (url, asked)
    }

    #[tokio::test]
    async fn the_edgar_client_sends_its_identity_and_stops_at_the_cap() {
        let headers = [("User-Agent", "who"), ("Accept-Encoding", "gzip, deflate")];
        let http = EdgarHttp::new().unwrap();
        let ten = "HTTP/1.1 200 OK\r\nContent-Length: 10\r\nConnection: close\r\n\r\n0123456789";

        let (url, asked) = serve(ten);
        let r = http.get_prefix(&url, &headers, 4).await.unwrap();
        assert_eq!((r.status, r.body.as_str()), (200, "0123"));
        let asked = asked.join().unwrap();
        assert!(asked.contains("user-agent: who\r\n"), "{asked}");
        assert!(!asked.contains("accept-encoding"), "{asked}");

        let (url, _) = serve(ten);
        let r = http.get_capped(&url, &headers, 10).await.unwrap();
        assert_eq!(r.body, "0123456789");
        let (url, _) = serve(ten);
        let r = http.get_capped(&url, &headers, 9).await;
        assert!(matches!(r, Err(ProviderError::TooLarge(9))));

        // A redirect is an answer, not followed.
        let (url, _) = serve(
            "HTTP/1.1 302 Found\r\nLocation: http://127.0.0.1:1/\r\nContent-Length: 0\r\nConnection: close\r\n\r\n",
        );
        assert_eq!(http.get(&url, &headers).await.unwrap().status, 302);
    }

    #[tokio::test]
    async fn the_model_client_sends_the_key_with_a_get_and_follows_no_redirect() {
        let http = ReqwestHttp::new().unwrap();
        let (url, asked) = serve(
            "HTTP/1.1 302 Found\r\nLocation: http://127.0.0.1:1/\r\nContent-Length: 0\r\nConnection: close\r\n\r\n",
        );
        let r = http.get(&url, &[("x-api-key", "test-key")]).await.unwrap();
        assert_eq!(r.status, 302);
        let asked = asked.join().unwrap();
        assert!(asked.starts_with("get /doc "), "{asked}");
        assert!(asked.contains("x-api-key: test-key\r\n"), "{asked}");
    }

    #[test]
    fn a_prefix_never_ends_inside_a_character() {
        // "a", then a curly apostrophe of 3 bytes, then "b".
        let body = "a\u{2019}b".as_bytes();
        assert_eq!(prefix(body, 5), "a\u{2019}b");
        assert_eq!(prefix(body, 4), "a\u{2019}");
        assert_eq!(prefix(body, 3), "a");
        assert_eq!(prefix(body, 1), "a");
    }

    #[test]
    fn unknown_models_have_no_price() {
        assert!(prices("claude-sonnet-5-5", Utc::now()).is_some());
        assert!(prices("gpt-x", Utc::now()).is_none());
    }
}
