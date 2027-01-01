use std::cell::RefCell;
use std::rc::Rc;

use prebell_core::edgar::Edgar;
use prebell_core::providers::{Http, HttpResp, Timer};
use prebell_core::track::tracked;
use serde_json::{json, Value};

use super::*;

/// A new empty folder of its own for one test.
pub(crate) fn temp(name: &str) -> PathBuf {
    let d = std::env::temp_dir().join(format!("compare-trial-{name}-{}", std::process::id()));
    let _ = fs::remove_dir_all(&d);
    fs::create_dir_all(&d).unwrap();
    d
}

/// Answers by URL (404 for any other) and keeps every request.
#[derive(Default)]
struct Fake {
    answers: HashMap<String, (u16, String)>,
    asked: RefCell<Vec<(String, String)>>,
}

#[derive(Clone)]
struct Shared(Rc<Fake>);

#[async_trait(?Send)]
impl Http for Shared {
    async fn get(&self, url: &str, headers: &[(&str, &str)]) -> Result<HttpResp, ProviderError> {
        let agent = headers.iter().find(|(k, _)| *k == "User-Agent").unwrap().1;
        let asked = (url.to_string(), agent.to_string());
        self.0.asked.borrow_mut().push(asked);
        let (status, body) = self
            .0
            .answers
            .get(url)
            .cloned()
            .unwrap_or((404, String::new()));
        Ok(HttpResp {
            status,
            body,
            set_cookie: None,
            content_type: None,
        })
    }
    async fn post_json(
        &self,
        _: &str,
        _: &[(&str, &str)],
        _: &Value,
    ) -> Result<HttpResp, ProviderError> {
        panic!("fetch posts nothing")
    }
}

struct NoWait;
#[async_trait(?Send)]
impl Timer for NoWait {
    async fn sleep(&self, _: std::time::Duration) {}
}

const LIST: &str = "https://data.sec.gov/submissions/CIK0001045810.json";
const Q3: &str =
    "https://www.sec.gov/Archives/edgar/data/1045810/000104581026000101/nvda-20261025.htm";
const Q2: &str =
    "https://www.sec.gov/Archives/edgar/data/1045810/000104581026000075/nvda-20260726.htm";
const Q1: &str =
    "https://www.sec.gov/Archives/edgar/data/1045810/000104581026000052/nvda-20260426.htm";

/// Nvidia's three 10-Qs of 2026, newest first, with an 8-K and an amended
/// report among them.
fn submissions() -> String {
    let rows = [
        (
            "0001045810-26-000101",
            "10-Q",
            "2026-12-09",
            "2026-10-25",
            "nvda-20261025.htm",
        ),
        (
            "0001045810-26-000099",
            "8-K",
            "2026-12-04",
            "2026-12-04",
            "nvda-8k.htm",
        ),
        (
            "0001045810-26-000080",
            "10-Q/A",
            "2026-09-10",
            "2026-07-26",
            "nvda-20260726a.htm",
        ),
        (
            "0001045810-26-000075",
            "10-Q",
            "2026-08-26",
            "2026-07-26",
            "nvda-20260726.htm",
        ),
        (
            "0001045810-26-000052",
            "10-Q",
            "2026-05-20",
            "2026-04-26",
            "nvda-20260426.htm",
        ),
    ];
    let column = |f: fn(&(&str, &str, &str, &str, &str)) -> String| -> Vec<String> {
        rows.iter().map(f).collect()
    };
    json!({"category": "Large accelerated filer", "filings": {"recent": {
        "accessionNumber": column(|r| r.0.into()),
        "form": column(|r| r.1.into()),
        "filingDate": column(|r| r.2.into()),
        "reportDate": column(|r| r.3.into()),
        "primaryDocument": column(|r| r.4.into()),
        "acceptanceDateTime": column(|r| format!("{}T21:05:00.000Z", r.2)),
        "items": column(|_| String::new()),
    }}})
    .to_string()
}

fn fake(answers: &[(&str, u16, &str)]) -> Shared {
    let mut f = Fake::default();
    f.answers.insert(LIST.into(), (200, submissions()));
    for (url, status, body) in answers {
        f.answers
            .insert(url.to_string(), (*status, body.to_string()));
    }
    Shared(Rc::new(f))
}

fn urls(f: &Shared) -> Vec<String> {
    f.0.asked.borrow().iter().map(|a| a.0.clone()).collect()
}

async fn run(dir: &Path, f: &Shared, since: &str) -> Result<Fetched, String> {
    let nvda = tracked().iter().find(|t| t.ticker == "NVDA").unwrap();
    let edgar = Edgar::new(f.clone(), NoWait, "support@prebell.site").unwrap();
    fetch(dir, &[nvda], since.parse().unwrap(), Source::Edgar(&edgar)).await
}

#[tokio::test]
async fn fetch_downloads_the_reports_since_the_date_and_lists_them() {
    let d = temp("fetch");
    let f = fake(&[(Q3, 200, "<html>q3</html>"), (Q2, 200, "<html>q2</html>")]);
    let got = run(&d, &f, "2026-08-26").await.unwrap();
    assert_eq!(
        got.downloaded,
        ["NVDA-10-Q-2026-10-25.htm", "NVDA-10-Q-2026-07-26.htm"]
    );
    assert_eq!(urls(&f), [LIST, Q3, Q2]);
    // The identity the Worker's EDGAR requests declare, on every request.
    for (url, agent) in f.0.asked.borrow().iter() {
        assert_eq!(
            agent, "PreBell/0.1 (+https://prebell.site; support@prebell.site)",
            "{url}"
        );
    }
    assert_eq!(
        fs::read_to_string(d.join("NVDA-10-Q-2026-10-25.htm")).unwrap(),
        "<html>q3</html>"
    );
    let listed = load(&d).unwrap();
    assert_eq!(listed.len(), 2);
    assert_eq!(
        listed[0],
        Entry {
            ticker: "NVDA".into(),
            company: company_name("NVDA"),
            accession: "0001045810-26-000101".into(),
            form: "10-Q".into(),
            period: "2026-10-25".into(),
            filed: "2026-12-09".into(),
            url: Q3.into(),
            file: "NVDA-10-Q-2026-10-25.htm".into(),
        }
    );
    // A second run asks for the list alone.
    let again = fake(&[]);
    let got = run(&d, &again, "2026-08-26").await.unwrap();
    assert_eq!((got.skipped, got.downloaded.len()), (2, 0));
    assert_eq!(urls(&again), [LIST]);
    fs::remove_dir_all(d).unwrap();
}

#[tokio::test]
async fn a_document_already_there_is_adopted_and_not_asked_for() {
    let d = temp("adopt");
    fs::write(d.join("NVDA-10-Q-2026-07-26.htm"), "<html>mine</html>").unwrap();
    let f = fake(&[(Q3, 200, "<html>q3</html>")]);
    let got = run(&d, &f, "2026-08-26").await.unwrap();
    assert_eq!(got.adopted, ["NVDA-10-Q-2026-07-26.htm"]);
    assert_eq!(got.downloaded, ["NVDA-10-Q-2026-10-25.htm"]);
    assert_eq!(urls(&f), [LIST, Q3]);
    let listed = load(&d).unwrap();
    assert_eq!(listed[1].accession, "0001045810-26-000075");
    assert_eq!(listed[1].url, Q2);
    assert_eq!(
        fs::read_to_string(d.join(&listed[1].file)).unwrap(),
        "<html>mine</html>"
    );
    fs::remove_dir_all(d).unwrap();
}

#[tokio::test]
async fn saved_submissions_adopt_and_download_nothing() {
    let (d, saved) = (temp("saved-docs"), temp("saved-subs"));
    fs::write(saved.join("sub-0001045810.json"), submissions()).unwrap();
    fs::write(d.join("NVDA-10-Q-2026-04-26.htm"), "<html>q1</html>").unwrap();
    let nvda = tracked().iter().find(|t| t.ticker == "NVDA").unwrap();
    let since = "2026-01-01".parse().unwrap();
    let got = fetch(&d, &[nvda], since, Source::Saved(&saved))
        .await
        .unwrap();
    assert_eq!(got.adopted, ["NVDA-10-Q-2026-04-26.htm"]);
    assert_eq!(
        got.absent,
        ["NVDA-10-Q-2026-10-25.htm", "NVDA-10-Q-2026-07-26.htm"]
    );
    let listed = load(&d).unwrap();
    assert_eq!(listed.len(), 1);
    assert_eq!(
        (listed[0].url.as_str(), &*listed[0].filed),
        (Q1, "2026-05-20")
    );
    fs::remove_dir_all(d).unwrap();
    fs::remove_dir_all(saved).unwrap();
}

#[tokio::test]
async fn a_403_or_429_stops_the_run_and_keeps_what_came() {
    for status in [403, 429] {
        let d = temp(&format!("stop-{status}"));
        let f = fake(&[(Q3, 200, "<html>q3</html>"), (Q2, status, "")]);
        let err = run(&d, &f, "2026-01-01").await.unwrap_err();
        assert!(err.contains("EDGAR refused"), "{err}");
        // Nothing after the refusal: the first quarter's was never asked for.
        assert_eq!(urls(&f), [LIST, Q3, Q2]);
        let listed = load(&d).unwrap();
        assert_eq!(listed.len(), 1);
        assert_eq!(listed[0].file, "NVDA-10-Q-2026-10-25.htm");
        fs::remove_dir_all(d).unwrap();
    }
}

#[tokio::test]
async fn another_failure_is_named_and_the_run_goes_on() {
    let d = temp("goes-on");
    let f = fake(&[(Q3, 200, "\u{1f}\u{8b}gzip"), (Q1, 200, "<html>q1</html>")]);
    let got = run(&d, &f, "2026-01-01").await.unwrap();
    assert_eq!(got.downloaded, ["NVDA-10-Q-2026-04-26.htm"]);
    // What is not HTML, and a 404.
    assert_eq!(got.failed.len(), 2);
    assert!(!d.join("NVDA-10-Q-2026-10-25.htm").exists());
    assert_eq!(load(&d).unwrap().len(), 1);
    fs::remove_dir_all(d).unwrap();
}
