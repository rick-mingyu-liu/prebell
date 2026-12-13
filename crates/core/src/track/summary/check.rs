//! The code checks a summary point passes before the judge sees it
//! (design section 2). Each failure is one refusal line, prefixed with the
//! field it is about ("quote", "en", "zh").

use chrono::NaiveDate;

use super::Point;
use crate::anchor::{has_word, normalize, verify_quote};
use crate::insight::check::{
    ascii_digits, dates_not_in, fiscal_labels, is_cjk, million_zh, numbers_from, one_sentence_with,
    refused_wording, zh_years,
};
use crate::numbers::{self, Lang};
use crate::track::store::SummarySource;

pub const QUOTE_MIN_CHARS: usize = 20;
pub const QUOTE_MAX_CHARS: usize = 400;
pub const EN_MAX_CHARS: usize = 240;
pub const ZH_MAX_CHARS: usize = 120;

/// Who says it, in English: the company (its ticker or name), "the
/// company", "the filing" or "the notice".
const EN_SUBJECTS: &[&str] = &["the company", "the filing", "the notice"];
/// The reporting verbs of an attributed sentence.
const EN_VERBS: &[&str] = &[
    "says",
    "said",
    "states",
    "stated",
    "reports",
    "reported",
    "discloses",
    "disclosed",
];
/// The Chinese forms (称, 表示, 披露, 文件显示).
const ZH_ATTRIBUTION: &[&str] = &["称", "表示", "披露", "文件显示"];

/// The dates the facts carry, which a point may name besides the text's.
fn fact_dates(src: &SummarySource) -> Vec<NaiveDate> {
    [Some(src.filing_date.as_str()), src.period_end.as_deref()]
        .into_iter()
        .flatten()
        .filter_map(|d| d.parse().ok())
        .collect()
}

/// A bare four-digit year standing alone in `text` ("2026", not "12026").
fn year_in(text: &str, raw: &str) -> bool {
    raw.len() == 4
        && (raw.starts_with("19") || raw.starts_with("20"))
        && raw.chars().all(|c| c.is_ascii_digit())
        && text.match_indices(raw).any(|(at, m)| {
            !text[..at].ends_with(|c: char| c.is_ascii_alphanumeric())
                && !text[at + m.len()..].starts_with(|c: char| c.is_ascii_alphanumeric())
        })
}

/// Whether `en` says who states it: a reporting verb and a subject, or
/// "according to the filing".
fn attributed_en(en: &str, src: &SummarySource, name: &str) -> bool {
    let lower = en.to_ascii_lowercase();
    if lower.contains("according to the filing") || lower.contains("according to the notice") {
        return true;
    }
    let first_word = name.split_whitespace().next().unwrap_or_default();
    let subject = EN_SUBJECTS.iter().any(|s| lower.contains(s))
        || [src.ticker.as_str(), name, first_word]
            .iter()
            .any(|s| has_word(en, s));
    subject && EN_VERBS.iter().any(|v| has_word(en, v))
}

/// The checks of one sentence (`en` or `zh`) of a point.
fn check_line(
    out: &mut Vec<String>,
    field: &str,
    line: &str,
    lang: Lang,
    quote: &str,
    src: &SummarySource,
    name: &str,
) {
    let (max, label) = match lang {
        Lang::En => (EN_MAX_CHARS, "characters"),
        Lang::Zh => (ZH_MAX_CHARS, "characters"),
    };
    let n = line.chars().count();
    if line.trim().is_empty() {
        out.push(format!("{field}: empty"));
        return;
    }
    if n > max {
        out.push(format!("{field}: {n} {label} (at most {max})"));
    }
    if line.contains(['\n', '\r']) {
        out.push(format!("{field}: more than one line"));
    }
    if line.contains([';', '；']) {
        out.push(format!("{field}: has a semicolon"));
    }
    // Company-name forms a filing uses that the insight lines' list lacks.
    if !one_sentence_with(line.trim(), &["pte", "pty"]) {
        out.push(format!("{field}: not one sentence"));
    }
    // Every number from the quote; a bare year may come from anywhere in
    // the stored text or the facts.
    let facts = format!(
        "{} {}",
        src.filing_date,
        src.period_end.as_deref().unwrap_or_default()
    );
    if let Err(bad) = numbers_from(line, lang, &[quote]) {
        let bad: Vec<String> = bad
            .into_iter()
            .filter(|raw| !(year_in(&src.text, raw) || year_in(&facts, raw)))
            .collect();
        if !bad.is_empty() {
            out.push(format!(
                "{field}: numbers not in the quote: {}",
                bad.join(", ")
            ));
        }
    }
    // `numbers_from` accepts a figure written to fewer decimals ("$0.3
    // billion" for "$250 million"); here every figure must equal one of the
    // quote's, never rounded differently (design rule 2).
    let quoted: Vec<f64> = crate::facts::quote_numbers(&ascii_digits(quote))
        .iter()
        .map(|v| v.abs())
        .collect();
    let rounded: Vec<String> = numbers::extract(&ascii_digits(line), lang)
        .into_iter()
        .filter(|n| !(year_in(&src.text, &n.raw) || year_in(&facts, &n.raw)))
        .filter(|n| {
            let v = n.value.abs();
            let alt = (v / n.multiplier).abs();
            !quoted.iter().any(|q| {
                (q - v).abs() <= 1e-9 * q.max(1.0)
                    || (n.from_range && (q - alt).abs() <= 1e-9 * q.max(1.0))
            })
        })
        .map(|n| n.raw)
        .collect();
    if !rounded.is_empty() {
        out.push(format!(
            "{field}: a figure rounded or changed from the quote: {}",
            rounded.join(", ")
        ));
    }
    // A year written with 年 and a fiscal label (FY2027, 2027财年, Q3) are
    // not numbers to `numbers`: each must be in the stored text or facts.
    let known = format!("{} {facts}", src.text)
        .to_lowercase()
        .replace('-', " ");
    for y in zh_years(line) {
        let y = y.to_string();
        if !(year_in(&src.text, &y) || year_in(&facts, &y)) {
            out.push(format!("{field}: a year not in the filing: {y}年"));
        }
    }
    for (label, forms) in fiscal_labels(line) {
        if !forms.iter().any(|f| known.contains(f.as_str())) {
            out.push(format!(
                "{field}: fiscal label {label} is not in the filing"
            ));
        }
    }
    // A date may come from anywhere in the stored text or the facts.
    let year = src.filing_date.parse::<NaiveDate>().ok();
    let dates = dates_not_in(line, year, &fact_dates(src), &[&src.text]);
    if !dates.is_empty() {
        out.push(format!(
            "{field}: a date that is not in the filing: {}",
            dates.join(", ")
        ));
    }
    match lang {
        Lang::En => {
            if !attributed_en(line, src, name) {
                out.push(format!(
                    "{field}: not attributed (\"{name} says\", \"the filing states\", \"according to the filing\")"
                ));
            }
        }
        Lang::Zh => {
            if !line.chars().any(is_cjk) {
                out.push(format!("{field}: has no Chinese text"));
            }
            if !ZH_ATTRIBUTION.iter().any(|w| line.contains(w)) {
                out.push(format!(
                    "{field}: not attributed (称, 表示, 披露, 文件显示)"
                ));
            }
            if million_zh().is_match(line) {
                out.push(format!(
                    "{field}: a figure in 百万 or 千万: write it in 万 or 亿"
                ));
            }
        }
    }
    for w in refused_wording(line, false) {
        out.push(format!("{field}: refused wording: {w}"));
    }
}

/// The refusals of point `p` over the filing `src` (whose company is called
/// `name`), given the quotes of the points before it that were kept; empty
/// when it passes.
pub fn check(p: &Point, src: &SummarySource, name: &str, earlier: &[&str]) -> Vec<String> {
    let mut out = Vec::new();
    let quote = p.quote.trim();
    let n = quote.chars().count();
    if !(QUOTE_MIN_CHARS..=QUOTE_MAX_CHARS).contains(&n) {
        out.push(format!(
            "quote: {n} characters ({QUOTE_MIN_CHARS} to {QUOTE_MAX_CHARS})"
        ));
    } else if !verify_quote(&src.text, quote) {
        out.push("quote: not in the filing's text word for word".to_string());
    }
    if earlier.iter().any(|q| normalize(q) == normalize(quote)) {
        out.push("quote: the same as an earlier point's".to_string());
    }
    check_line(&mut out, "en", p.en.trim(), Lang::En, quote, src, name);
    check_line(&mut out, "zh", p.zh.trim(), Lang::Zh, quote, src, name);
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    const TEXT: &str = "Item 8.01 Other Events.\n\
        Calder Ridge Instruments, Inc. said on November 3, 2026 that its board approved a \
        $250 million share repurchase program running through 2028.\n\
        The company expects to complete the sale of its Ohio plant by March 31, 2027.";
    const QUOTE: &str =
        "its board approved a $250 million share repurchase program running through 2028";

    fn src() -> SummarySource {
        SummarySource {
            accession: "0000000000-26-000001".into(),
            ticker: "CRDG".into(),
            form: "8-K".into(),
            items: "8.01".into(),
            filing_date: "2026-11-04".into(),
            text: TEXT.into(),
            ..Default::default()
        }
    }
    fn point(quote: &str, en: &str, zh: &str) -> Point {
        Point {
            quote: quote.into(),
            en: en.into(),
            zh: zh.into(),
        }
    }
    fn good() -> Point {
        point(
            QUOTE,
            "Calder Ridge says its board approved a $250 million share repurchase program running through 2028.",
            "Calder Ridge称，董事会批准了一项2.5亿美元的股票回购计划，期限至2028年。",
        )
    }
    fn refusals(p: &Point) -> Vec<String> {
        check(p, &src(), "Calder Ridge", &[])
    }
    fn has(r: &[String], want: &str) -> bool {
        r.iter().any(|x| x.contains(want))
    }

    #[test]
    fn a_point_that_keeps_every_rule_passes() {
        assert_eq!(refusals(&good()), Vec::<String>::new());
        // "the filing states" and "according to the filing" attribute too.
        let mut p = good();
        p.en = "The filing states that the board approved a $250 million share repurchase program."
            .into();
        assert_eq!(refusals(&p), Vec::<String>::new());
        p.en =
            "According to the filing, the board approved a $250 million repurchase program.".into();
        assert_eq!(refusals(&p), Vec::<String>::new());
    }

    #[test]
    fn a_quote_not_in_the_text_is_refused() {
        let mut p = good();
        p.quote = "its board approved a $300 million share repurchase program".into();
        assert!(has(&refusals(&p), "quote: not in the filing's text"));
        // Whitespace and curly quotes are normalised, as `verify_quote` does.
        p.quote = "its  board approved\na $250 million share repurchase program".into();
        assert!(!has(&refusals(&p), "quote:"), "{:?}", refusals(&p));
    }

    #[test]
    fn a_number_not_in_the_quote_is_refused_in_either_language() {
        let mut p = good();
        p.en =
            "Calder Ridge says its board approved a $300 million share repurchase program.".into();
        assert!(has(
            &refusals(&p),
            "en: numbers not in the quote: $300 million"
        ));
        let mut p = good();
        p.zh = "Calder Ridge称，董事会批准了一项5亿美元的股票回购计划。".into();
        assert!(has(&refusals(&p), "zh: numbers not in the quote"));
        let mut p = good();
        p.en =
            "Calder Ridge says its board approved a $0.35 billion share repurchase program.".into();
        assert!(has(&refusals(&p), "en: numbers not in the quote"));
        // A figure rounded from the quote's is refused in either language.
        let mut p = good();
        p.en =
            "Calder Ridge says its board approved a $0.3 billion share repurchase program.".into();
        p.zh = "Calder Ridge称，董事会批准了一项3亿美元的股票回购计划。".into();
        let r = refusals(&p);
        assert!(
            has(
                &r,
                "en: a figure rounded or changed from the quote: $0.3 billion"
            ),
            "{r:?}"
        );
        assert!(
            has(&r, "zh: a figure rounded or changed from the quote: 3亿"),
            "{r:?}"
        );
        // The same figure in another unit is the quote's.
        let mut p = good();
        p.en =
            "Calder Ridge says its board approved a $0.25 billion share repurchase program.".into();
        assert_eq!(refusals(&p), Vec::<String>::new());
    }

    #[test]
    fn a_year_or_fiscal_label_outside_the_filing_is_refused() {
        let mut p = good();
        p.en = "Calder Ridge says its board approved a $250 million repurchase program for fiscal 2031."
            .into();
        p.zh = "Calder Ridge称，董事会批准了一项2.5亿美元的股票回购计划，期限至2029年。".into();
        let r = refusals(&p);
        assert!(has(&r, "en: fiscal label"), "{r:?}");
        assert!(has(&r, "zh: a year not in the filing: 2029年"), "{r:?}");
        p.zh = "Calder Ridge称，董事会批准了一项2.5亿美元的股票回购计划，用于2029财年。".into();
        assert!(has(&refusals(&p), "zh: fiscal label"));
        // 2028年 is in the text (`good`).
        assert_eq!(refusals(&good()), Vec::<String>::new());
    }

    #[test]
    fn a_singapore_or_australian_company_name_is_one_sentence() {
        let mut p = good();
        p.en = "Calder Ridge says its board approved a $250 million repurchase program with Tarrow Holdings Pte. Ltd. as agent."
            .into();
        p.zh = "Calder Ridge称，董事会批准了一项2.5亿美元的回购计划，由Tarrow Holdings Pty. Ltd.代理。".into();
        let r = refusals(&p);
        assert!(!has(&r, "not one sentence"), "{r:?}");
    }

    #[test]
    fn a_year_or_date_may_come_from_anywhere_in_the_text() {
        // 2027 and March 31 are in the text, not in this point's quote.
        let mut p = good();
        p.en = "Calder Ridge says its board approved a $250 million repurchase program, and it expects the plant sale by March 31, 2027."
            .into();
        assert!(!has(&refusals(&p), "en: numbers"), "{:?}", refusals(&p));
        assert!(!has(&refusals(&p), "en: a date"), "{:?}", refusals(&p));
        // A year or date in neither the text nor the facts is refused.
        p.en = "Calder Ridge says its board approved a $250 million repurchase program running through 2029."
            .into();
        assert!(has(&refusals(&p), "en: numbers not in the quote: 2029"));
        p.en = "Calder Ridge says its board approved a $250 million repurchase program on December 9, 2026."
            .into();
        assert!(has(&refusals(&p), "en: a date that is not in the filing"));
        // The filing date is a fact the writer is given.
        p.en = "Calder Ridge says its board approved a $250 million repurchase program, as filed on November 4, 2026."
            .into();
        assert!(!has(&refusals(&p), "en: a date"), "{:?}", refusals(&p));
    }

    #[test]
    fn a_point_without_attribution_is_refused_in_each_language() {
        let mut p = good();
        p.en = "The board approved a $250 million share repurchase program running through 2028."
            .into();
        assert!(has(&refusals(&p), "en: not attributed"));
        // A subject without a reporting verb is not attribution.
        p.en =
            "Calder Ridge approved a $250 million share repurchase program running through 2028."
                .into();
        assert!(has(&refusals(&p), "en: not attributed"));
        let mut p = good();
        p.zh = "董事会批准了一项2.5亿美元的股票回购计划，期限至2028年。".into();
        assert!(has(&refusals(&p), "zh: not attributed"));
        // The ticker names the company too.
        let mut p = good();
        p.en = "CRDG says its board approved a $250 million share repurchase program.".into();
        assert!(!has(&refusals(&p), "en: not attributed"));
    }

    #[test]
    fn advice_and_prediction_wording_is_refused_in_each_language() {
        let mut p = good();
        p.en = "Calder Ridge says its board approved a $250 million buyback, so investors should buy the shares."
            .into();
        assert!(has(&refusals(&p), "en: refused wording"));
        let mut p = good();
        p.en = "Calder Ridge says its board approved a $250 million buyback, which beat analyst estimates."
            .into();
        assert!(has(&refusals(&p), "en: refused wording"));
        let mut p = good();
        p.zh = "Calder Ridge称，董事会批准了2.5亿美元回购计划，建议买入。".into();
        assert!(has(&refusals(&p), "zh: refused wording"));
    }

    #[test]
    fn lengths_lines_and_semicolons() {
        let mut p = good();
        p.quote = "board approved a".into();
        assert!(has(&refusals(&p), "quote: 16 characters (20 to 400)"));
        p.quote = "x".repeat(401);
        assert!(has(&refusals(&p), "quote: 401 characters"));
        let mut p = good();
        p.en = format!("Calder Ridge says {}.", "a ".repeat(120));
        assert!(has(&refusals(&p), "en: 259 characters (at most 240)"));
        let mut p = good();
        p.zh = format!("Calder Ridge称，{}。", "回购".repeat(60));
        assert!(has(&refusals(&p), "(at most 120)"));
        let mut p = good();
        p.en = "Calder Ridge says its board approved a $250 million program; it runs through 2028."
            .into();
        assert!(has(&refusals(&p), "en: has a semicolon"));
        p.en =
            "Calder Ridge says its board approved a $250 million program.\nIt runs through 2028."
                .into();
        assert!(has(&refusals(&p), "en: more than one line"));
        p.en = "Calder Ridge says its board approved a $250 million program. It runs through 2028."
            .into();
        assert!(has(&refusals(&p), "en: not one sentence"));
    }

    #[test]
    fn chinese_must_be_chinese_with_wan_and_yi() {
        let mut p = good();
        p.zh = p.en.clone();
        let r = refusals(&p);
        assert!(has(&r, "zh: has no Chinese text"), "{r:?}");
        let mut p = good();
        p.zh = "Calder Ridge称，董事会批准了一项250百万美元的股票回购计划。".into();
        assert!(has(&refusals(&p), "zh: a figure in 百万"));
    }

    #[test]
    fn two_points_never_share_a_quote() {
        let r = check(&good(), &src(), "Calder Ridge", &[QUOTE]);
        assert!(has(&r, "quote: the same as an earlier point's"));
        let r = check(
            &good(),
            &src(),
            "Calder Ridge",
            &["The company expects to complete"],
        );
        assert!(!has(&r, "quote:"));
    }
}
