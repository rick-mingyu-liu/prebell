//! Replays every line, sentence and two-line join of each exhibit through
//! the earnings checker (`from_reply`, as production calls it) as if a model
//! had quoted it, with each number token as the amount, under six metrics,
//! their scales and both signs. Prints every acceptance, and for each stored
//! figure of a published check whether it still verifies to the same value
//! (lines starting "STORED"), so two builds can be compared.
//! usage: earnings-replay EXHIBITS_DIR FACTS_DIR (see replay.sh)
use prebell_core::earnings::extract::from_reply;
use prebell_core::earnings::facts::Metric;
use prebell_core::edgar::{html_to_text, MAX_BYTES};
use prebell_core::facts::Field;
use regex::Regex;
use std::collections::BTreeSet;

fn text_of(path: &std::path::Path) -> String {
    let bytes = std::fs::read(path).unwrap();
    let mut html = String::from_utf8_lossy(&bytes).into_owned();
    if html.len() + 4 > MAX_BYTES {
        let mut end = MAX_BYTES.min(html.len());
        while !html.is_char_boundary(end) {
            end -= 1;
        }
        html.truncate(end);
        let lower = html.to_ascii_lowercase();
        let end = ["</p>", "</tr>", "</div>", "</table>"]
            .iter()
            .filter_map(|tag| lower.rfind(tag).map(|i| i + tag.len()))
            .max()
            .unwrap_or(0);
        html.truncate(end);
    }
    html_to_text(&html)
}

/// One figure through `from_reply`: its value, or why it was refused.
fn check(text: &str, m: Metric, amount: &str, scale: &str, negative: bool, quote: &str) -> Result<f64, String> {
    let v = serde_json::json!({"metrics": {m.key(): {
        "amount": amount, "scale": scale, "negative": negative, "quote": quote
    }}});
    match from_reply(text, &v).metrics.get(m) {
        Field::Value(f) => Ok(f.value),
        Field::Missing { reason } => Err(reason.clone()),
    }
}

const ALL: &[&str] = &["units", "thousands", "millions", "billions"];
const METRICS: &[(Metric, &[&str])] = &[
    (Metric::EpsGaap, &["units"]),
    (Metric::EpsNonGaap, &["units"]),
    (Metric::Revenue, ALL),
    (Metric::NetIncome, ALL),
    (Metric::OperatingCashFlow, ALL),
    (Metric::FreeCashFlow, ALL),
];

fn replay(name: &str, text: &str) -> BTreeSet<String> {
    let num = Regex::new(r"\d{1,3}(?:,\d{3})+(?:\.\d+)?|\d+(?:\.\d+)?").unwrap();
    let mut out = BTreeSet::new();
    let mut quotes: BTreeSet<String> = BTreeSet::new();
    let lines: Vec<&str> = text.lines().map(str::trim).filter(|l| !l.is_empty()).collect();
    for (i, line) in lines.iter().enumerate() {
        quotes.insert(line.to_string());
        // Each sentence, and each of its fragments that starts after a
        // comma: a quote that begins mid-sentence.
        for s in line.split_inclusive(". ") {
            let s = s.trim();
            if s.len() < line.len() {
                quotes.insert(s.to_string());
            }
            if s.len() <= 600 {
                for (at, _) in s.match_indices(", ") {
                    quotes.insert(s[at + 2..].to_string());
                }
            }
        }
        // A quote that runs onto the next line.
        if let Some(next) = lines.get(i + 1) {
            if line.len() + next.len() < 400 {
                quotes.insert(format!("{line} {next}"));
            }
        }
    }
    for quote in &quotes {
        if quote.len() > 1200 || !quote.contains(|c: char| c.is_ascii_digit()) {
            continue;
        }
        let amounts: BTreeSet<&str> = num.find_iter(quote).map(|m| m.as_str()).collect();
        for amount in amounts {
            for &(metric, scales) in METRICS {
                let label = metric.key();
                for scale in scales {
                    for negative in [false, true] {
                        if let Ok(value) = check(text, metric, amount, scale, negative, quote) {
                            out.insert(format!(
                                "{name}\t{label}\t{scale}\tneg={negative}\t{amount}\t{value}\t{quote}"
                            ));
                        }
                    }
                }
            }
        }
    }
    out
}

fn stored(name: &str, text: &str, facts: &serde_json::Value) -> Vec<String> {
    let keys = [
        ("revenue", Metric::Revenue),
        ("net_income", Metric::NetIncome),
        ("eps_gaap", Metric::EpsGaap),
        ("eps_non_gaap", Metric::EpsNonGaap),
        ("operating_cash_flow", Metric::OperatingCashFlow),
        ("free_cash_flow", Metric::FreeCashFlow),
        ("gross_margin", Metric::GrossMargin),
        ("operating_margin", Metric::OperatingMargin),
    ];
    let mut out = Vec::new();
    for (key, metric) in keys {
        let Some(v) = facts["metrics"][key].get("Value") else { continue };
        let scale = match v["scale"].as_f64().unwrap_or(1.0) {
            s if s == 1e3 => "thousands",
            s if s == 1e6 => "millions",
            s if s == 1e9 => "billions",
            _ => "units",
        };
        let value = v["value"].as_f64().unwrap();
        let amount = v["amount"].as_str().unwrap();
        let quote = v["quote"].as_str().unwrap();
        let got = match check(text, metric, amount, scale, value < 0.0, quote) {
            Ok(got) if got == value => "same".to_string(),
            Ok(got) => format!("DIFFERENT value {got}"),
            Err(e) => format!("REFUSED {e}"),
        };
        out.push(format!("STORED\t{name}\t{key}\t{value}\t{got}"));
    }
    out
}

fn main() {
    let args: Vec<String> = std::env::args().collect();
    let mut paths: Vec<_> = std::fs::read_dir(&args[1]).unwrap().map(|e| e.unwrap().path()).collect();
    paths.sort();
    let facts_dir = std::path::PathBuf::from(&args[2]);
    let results: Vec<(Vec<String>, BTreeSet<String>)> = std::thread::scope(|s| {
        let handles: Vec<_> = paths
            .iter()
            .map(|p| {
                let facts_dir = &facts_dir;
                s.spawn(move || {
                    let name = p.file_stem().unwrap().to_string_lossy().to_string();
                    let text = text_of(p);
                    let (ticker, acc) = name.split_once('_').unwrap();
                    let f = facts_dir.join(format!("earnings_{ticker}_{acc}.json"));
                    let st = std::fs::read_to_string(&f)
                        .ok()
                        .and_then(|s| serde_json::from_str::<serde_json::Value>(&s).ok())
                        .map(|v| stored(&name, &text, &v))
                        .unwrap_or_default();
                    (st, replay(&name, &text))
                })
            })
            .collect();
        handles.into_iter().map(|h| h.join().unwrap()).collect()
    });
    for (st, acc) in results {
        for l in st { println!("{l}"); }
        for l in acc { println!("{l}"); }
    }
}
