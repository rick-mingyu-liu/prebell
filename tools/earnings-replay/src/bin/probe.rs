//! One quote through the checker (`from_reply`), as a model would give it.
//! usage: probe TEXTFILE METRIC AMOUNT SCALE QUOTE [neg]
//!        probe --html EXHIBIT.htm
//! TEXTFILE is the exhibit as plain text; METRIC is a metric key (revenue,
//! net_income, eps_gaap_diluted, eps_non_gaap, ...); SCALE is units,
//! thousands, millions or billions; any sixth argument sets `negative`.
//! Prints the value or the refusal. With `--html`, prints the text the
//! checker sees for an exhibit's HTML.
use prebell_core::earnings::extract::from_reply;
use prebell_core::earnings::facts::Metric;
use prebell_core::facts::Field;

fn main() {
    let a: Vec<String> = std::env::args().collect();
    if a.len() == 3 && a[1] == "--html" {
        let html = String::from_utf8_lossy(&std::fs::read(&a[2]).unwrap()).into_owned();
        print!("{}", prebell_core::edgar::html_to_text(&html));
        return;
    }
    if a.len() < 6 {
        eprintln!("usage: probe TEXTFILE METRIC AMOUNT SCALE QUOTE [neg] | probe --html EXHIBIT.htm");
        std::process::exit(2);
    }
    let text = std::fs::read_to_string(&a[1]).unwrap();
    let Some(m) = Metric::ALL.into_iter().find(|m| m.key() == a[2]) else {
        let keys: Vec<_> = Metric::ALL.iter().map(|m| m.key()).collect();
        eprintln!("unknown metric {:?}; one of {keys:?}", a[2]);
        std::process::exit(2);
    };
    let v = serde_json::json!({"metrics": {m.key(): {
        "amount": a[3], "scale": a[4], "negative": a.len() > 6, "quote": a[5]
    }}});
    match from_reply(&text, &v).metrics.get(m) {
        Field::Value(f) => println!("Ok({})", f.value),
        Field::Missing { reason } => println!("Err({reason})"),
    }
}
