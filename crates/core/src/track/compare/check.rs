//! The code checks on a written point (design section 5), before the judge
//! sees it. Each failure is one refusal line, prefixed with the field it is
//! about ("unit", "quote", "was", "en", "zh").

use super::brief::{Brief, ReportFacts, Run, Section, Unit};
use super::diff::{is_redated, keyed, sentences, Calendar, Item, Keyed};
use super::read::SectionText;
use super::write::{Point, MAX_UNIT_POINTS};
use crate::anchor::{has_word, normalize, verify_quote};
use crate::track::fiscal::Report;
use crate::track::store::SummarySource;
use crate::track::summary::{self, check as summary_check};

/// The words a was-point's Chinese sentence has right after the company.
const ZH_PREVIOUS: &str = "在上一份报告中称";
/// Names of the previous report, which a now-point's sentences never use:
/// any of the first with any of the second in English, and the Chinese
/// ones. "Previous reporting period" (上一报告期) is not one.
const PREVIOUS_EN: &[&str] = &["previous", "prior", "earlier", "preceding", "last"];
const REPORT_EN: &[&str] = &["report", "reports", "filing", "filings"];
const PREVIOUS_ZH: &[&str] = &[
    "上一份报告",
    "上份报告",
    "前一份报告",
    "上一份文件",
    "上一份季报",
    "上一份年报",
];

/// The report a passage came from as the summaries' checks read it: years,
/// dates and fiscal labels come from its facts and from `run`, the run that
/// holds the passage, with the context around it.
fn source(r: &ReportFacts, ticker: &str, run: &Run, about: &[&str]) -> SummarySource {
    SummarySource {
        accession: r.accession.clone(),
        ticker: ticker.to_string(),
        form: r.report.form().to_string(),
        filing_date: r.filed.to_string(),
        period_end: Some(r.period.to_string()),
        text: [&[run.text.as_str()], about].concat().join("\n"),
        ..Default::default()
    }
}

/// Why the point's fields do not fit its unit and its own shape.
fn shape(p: &Point, u: &Unit) -> Option<String> {
    let id = u.id;
    match (&p.quote, &p.was) {
        (None, None) => Some("quote: the point has neither a \"quote\" nor a \"was\"".into()),
        (Some(_), _) if u.now.is_empty() => Some(format!(
            "quote: unit {id} has no passage of the new report to quote"
        )),
        (Some(_), Some(_)) if u.earlier.is_empty() => Some(format!(
            "was: unit {id} has no earlier wording to give beside a quote"
        )),
        (None, Some(_)) if u.gone.is_empty() => Some(format!(
            "was: unit {id} has no passage that only the previous report has"
        )),
        _ => None,
    }
}

/// The one run of `runs` whose text holds `passage` soundly, else why there
/// is none. `field` is the passage's name, `list` the runs'.
pub(crate) fn place<'a>(
    runs: &'a [Run],
    passage: &str,
    field: &str,
    list: &str,
    unit: u32,
) -> Result<&'a Run, String> {
    let mut why = None;
    for run in runs.iter().filter(|r| verify_quote(&r.text, passage)) {
        match summary_check::passage_refusal(&run.text, passage) {
            None => return Ok(run),
            Some(w) => why = why.or(Some(w)),
        }
    }
    // A passage of the wrong length is refused for that, found or not.
    let n = passage.chars().count();
    if !(summary_check::QUOTE_MIN_CHARS..=summary_check::QUOTE_MAX_CHARS).contains(&n) {
        why = summary_check::passage_refusal("", passage);
    }
    Err(match why {
        Some(w) => named(w, field),
        None => format!("{field}: not in one \"{list}\" passage of unit {unit} word for word"),
    })
}

/// A refusal of the summaries' checks about its quote, under the field the
/// passage came in.
fn named(refusal: String, field: &str) -> String {
    match refusal.strip_prefix("quote:") {
        Some(rest) => format!("{field}:{rest}"),
        None => refusal,
    }
}

/// Whether `zh` opens "<company>在上一份报告中称": some name, with no
/// punctuation that would end a clause before it.
fn previous_form_zh(zh: &str) -> bool {
    zh.split_once(ZH_PREVIOUS)
        .is_some_and(|(co, _)| !co.trim().is_empty() && !co.contains(['，', '。', '、', '：', ',']))
}

fn names_previous_en(en: &str) -> bool {
    PREVIOUS_EN
        .iter()
        .any(|a| REPORT_EN.iter().any(|b| has_word(en, &format!("{a} {b}"))))
}

/// Where `words` stand in `text`, both keys, on word boundaries: what `text`
/// has before and after them.
fn places<'a>(text: &'a str, words: &'a str) -> impl Iterator<Item = (&'a str, &'a str)> {
    let is_edge = |c: Option<char>| c.is_none_or(|c| c == ' ');
    let mut from = 0;
    std::iter::from_fn(move || {
        let at = from + text[from..].find(words)?;
        // Past the first character: places may overlap.
        from = at + words.chars().next()?.len_utf8();
        Some((&text[..at], &text[at + words.len()..]))
    })
    .filter(move |(before, after)| {
        is_edge(before.chars().next_back()) && is_edge(after.chars().next())
    })
}

/// `words` stand in `text` as the comparison reads both: the same key, or
/// the same masked key with every item the `same` one.
fn stands(words: &Keyed, text: &Keyed, same: impl Fn(Item, Item) -> bool) -> bool {
    let is_digit = |c: Option<char>| c.is_some_and(|c| c.is_ascii_digit());
    // A key writes "5.2" as two words, and "5" is not a part of it.
    let is_whole = |(before, after): (&str, &str)| {
        let (first, last) = (words.key.chars().next(), words.key.chars().next_back());
        !(is_digit(first) && is_digit(before.trim_end().chars().next_back())
            || is_digit(last) && is_digit(after.trim_start().chars().next()))
    };
    places(&text.key, &words.key).any(is_whole)
        || places(&text.masked, &words.masked).any(|(before, _)| {
            let of = &text.items[before.matches('#').count()..];
            words.items.iter().zip(of).all(|(w, t)| same(*w, *t))
        })
}

/// The report an `earlier` or `gone` run is from.
fn report_of<'a>(brief: &'a Brief, run: &Run) -> &'a ReportFacts {
    let from = run.from.as_ref();
    from.and_then(|acc| brief.others.iter().find(|r| r.accession == *acc))
        .unwrap_or(&brief.previous)
}

/// The 10-Ks of the baseline, which a 10-Q's quarter is counted from.
fn annuals(brief: &Brief) -> Vec<&ReportFacts> {
    std::iter::once(&brief.previous)
        .chain(&brief.others)
        .filter(|r| r.report == Report::Annual)
        .collect()
}

/// For each of `wases`, the words of a was-point: why it is refused when it
/// stands in a paragraph of `text`, the new report's stored sections. The
/// brief has neither its unchanged sentences nor the units the ceiling left
/// out, so `check` cannot see those.
pub fn still_said(wases: &[&str], brief: &Brief, text: &[SectionText]) -> Vec<Option<String>> {
    let annuals = annuals(brief);
    let now = Calendar::of(&brief.new, &annuals);
    let then = Calendar::of(&brief.previous, &annuals);
    let wases: Vec<Keyed> = wases.iter().map(|w| keyed(w)).collect();
    let mut out = vec![None; wases.len()];
    for section in Section::ALL {
        let of = text.iter().filter(|t| t.section == section);
        for paragraph in of.flat_map(|t| t.body.lines()) {
            let paragraph = keyed(paragraph);
            for (was, why) in wases.iter().zip(&mut out).filter(|(_, why)| why.is_none()) {
                if stands(was, &paragraph, |w, t| is_redated(t, &now, w, &then)) {
                    *why = Some(format!(
                        "was: still stands in the new report, in its section \"{}\"; copy words it no longer has",
                        section.key()
                    ));
                }
            }
        }
    }
    out
}

/// Why `passage`, words of the report `of`, does not differ: a passage of
/// any unit from the other side has them too, but for case, marks and the
/// calendar. A `quote` is looked for in every `earlier` and `gone`, a `was`
/// in every `now`. Of every unit, because a matter rewritten from scratch is
/// two: a `removed` one and a `new` one.
fn unchanged(brief: &Brief, passage: &str, field: &str, of: &ReportFacts) -> Option<String> {
    let annuals = annuals(brief);
    let is_quote = field == "quote";
    let words = keyed(passage);
    let ours = Calendar::of(of, &annuals);
    let has = |run: &Run| {
        let other = if is_quote {
            report_of(brief, run)
        } else {
            &brief.new
        };
        let theirs = Calendar::of(other, &annuals);
        stands(&words, &keyed(&run.text), |w, t| {
            if is_quote {
                is_redated(w, &ours, t, &theirs)
            } else {
                is_redated(t, &theirs, w, &ours)
            }
        })
    };
    let unit = brief.units.iter().find(|u| {
        if is_quote {
            u.earlier.iter().chain(&u.gone).any(has)
        } else {
            u.now.iter().any(has)
        }
    })?;
    let lists = if is_quote {
        "an \"earlier\" or \"gone\""
    } else {
        "a \"now\""
    };
    Some(format!(
        "{field}: also in {lists} passage of unit {}; copy words that differ",
        unit.id
    ))
}

/// The runs of `unit` that a point states: its `now` for a `quote`, its
/// `gone` for a `was` alone. All are from one paragraph.
fn stated_runs<'a>(p: &Point, unit: &'a Unit) -> &'a [Run] {
    if p.quote.is_some() {
        &unit.now
    } else {
        &unit.gone
    }
}

/// Whether the `was` beside `p`'s quote is no earlier wording but words of
/// the unit's `gone`: the point then goes on without it. A `was` that stands
/// in neither is refused by `check`.
pub(crate) fn is_was_from_gone(p: &Point, brief: &Brief) -> bool {
    let unit = brief.units.iter().find(|u| u.id == p.unit);
    let (Some(unit), Some(_), Some(w)) = (unit, &p.quote, &p.was) else {
        return false;
    };
    place(&unit.earlier, w, "was", "earlier", unit.id).is_err()
        && place(&unit.gone, w, "was", "gone", unit.id).is_ok()
}

/// The passages of `p`'s paragraph besides `run`, the one that holds its
/// words, for the judge: the writer saw them, and a sentence may name its
/// subject from them (which lawsuit). At most `AROUND_MAX_CHARS`.
pub(crate) fn around(p: &Point, unit: &Unit, run: &Run) -> Option<String> {
    let others = stated_runs(p, unit).iter().filter(|r| r.text != run.text);
    let others: Vec<&str> = others.map(|r| r.text.as_str()).collect();
    let text: String = others.join("\n").chars().take(AROUND_MAX_CHARS).collect();
    Some(text).filter(|t| !t.is_empty())
}
const AROUND_MAX_CHARS: usize = 3_000;

/// Words that limit what stands before them in a sentence.
const LIMITS: &[&str] = &[
    "except",
    "with the exception of",
    "excluding",
    "other than",
    "unless",
    "subject to",
    "provided that",
    "provided, however",
    "so long as",
    "as long as",
    "only if",
    "contingent on",
    "contingent upon",
    "conditioned on",
    "conditioned upon",
    "conditional on",
    "capped at",
    "not to exceed",
    "limited to",
];

/// The rest of the sentence of `text` that `passage` stops inside, when it
/// has one of `LIMITS`. At most `REST_MAX_CHARS`.
pub(crate) fn limit_after(text: &str, passage: &str) -> Option<String> {
    let (text, passage) = (normalize(text), normalize(passage));
    let end = text.find(&passage)? + passage.len();
    let is_limit = |rest: &str| {
        let rest = rest.replace("not limited to", "");
        LIMITS.iter().any(|w| has_word(&rest, w))
    };
    let mut from = 0;
    for s in sentences(&text) {
        // Slices of `text`, one space apart.
        let to = from + s.len();
        if end <= to {
            let rest = text.get(end..to)?.trim();
            return is_limit(rest).then(|| rest.chars().take(REST_MAX_CHARS).collect());
        }
        from = to + 1;
    }
    None
}
const REST_MAX_CHARS: usize = 1_000;

/// The refusals of point `p` over `brief`, whose company is called `name`,
/// given the points before it that were kept; empty when it passes.
pub fn check(p: &Point, brief: &Brief, ticker: &str, name: &str, kept: &[Point]) -> Vec<String> {
    let Some(unit) = brief.units.iter().find(|u| u.id == p.unit) else {
        return vec![format!("unit: the brief has no unit {}", p.unit)];
    };
    if let Some(why) = shape(p, unit) {
        return vec![why];
    }
    let mut out = vec![];
    if kept.iter().filter(|k| k.unit == p.unit).count() >= MAX_UNIT_POINTS {
        out.push(format!(
            "unit: {MAX_UNIT_POINTS} earlier points are about unit {}",
            p.unit
        ));
    }
    let quotes: Vec<&str> = kept.iter().filter_map(|k| k.quote.as_deref()).collect();
    let wases: Vec<&str> = kept.iter().filter_map(|k| k.was.as_deref()).collect();
    // The passage the sentences state, the report it is from, and the
    // passages it must not repeat.
    let (passage, field, list, runs, report, used) = match (&p.quote, &p.was) {
        (Some(q), _) => (q, "quote", "now", &unit.now, &brief.new, &quotes),
        (None, Some(w)) => (w, "was", "gone", &unit.gone, &brief.previous, &wases),
        (None, None) => return out,
    };
    match place(runs, passage, field, list, unit.id) {
        Err(why) => out.push(why),
        Ok(run) => {
            out.extend(unchanged(brief, passage, field, report));
            // What names the passage's subject: a figure in the sentence may
            // be that name's.
            let about: Vec<&str> = [&unit.context, &run.after]
                .into_iter()
                .filter_map(|t| t.as_deref())
                .collect();
            let stated = summary::Point {
                quote: passage.clone(),
                en: p.en.clone(),
                zh: p.zh.clone(),
            };
            let src = source(report, ticker, run, &about);
            let paragraph: Vec<&str> = runs.iter().map(|r| r.text.as_str()).collect();
            let paragraph = paragraph.join("\n");
            out.extend(
                summary_check::check_about(&stated, &src, name, used, &about, Some(&paragraph))
                    .into_iter()
                    .map(|r| named(r, field)),
            );
        }
    }
    if p.quote.is_some() {
        if let Some(w) = &p.was {
            out.extend(match place(&unit.earlier, w, "was", "earlier", unit.id) {
                Err(why) => Some(why),
                Ok(run) => unchanged(brief, w, "was", report_of(brief, run)),
            });
            if wases.iter().any(|k| normalize(k) == normalize(w)) {
                out.push("was: the same as an earlier point's".into());
            }
        }
        if names_previous_en(&p.en) {
            out.push("en: a point on the new report names the previous one".into());
        }
        if PREVIOUS_ZH.iter().any(|w| p.zh.contains(w)) {
            out.push("zh: a point on the new report names the previous one".into());
        }
    } else {
        if !p
            .en
            .starts_with(&format!("In the previous report, {name} said "))
        {
            out.push(format!(
                "en: a point on the previous report opens \"In the previous report, {name} said ...\""
            ));
        }
        if !previous_form_zh(&p.zh) {
            out.push(format!(
                "zh: a point on the previous report opens \"<公司>{ZH_PREVIOUS}……\""
            ));
        }
    }
    out
}

#[cfg(test)]
pub(crate) mod tests {
    use super::super::brief::Kind;
    use super::super::write::tests::{brief, unit};
    use super::*;

    const CO: &str = "Halvorsen Mills";
    const NOW: &str = "We expect to open a second plant in Tarrow in 2027. We may not obtain the permits for it in time.";
    const NOW2: &str = "Two directors left our board in October 2026.";
    const BEFORE: &str = "We expect to open a second plant in Ostrow in 2025.";
    const BEFORE2: &str =
        "We do not intend to sell our Calder warehouse before the end of the lease.";
    const FIG_NOW: &str = "We plan capital expenditures of about $45 million for the next year.";
    const FIG_BEFORE: &str = "We plan capital expenditures of about $30 million for the next year.";
    const GONE: &str = "A former supplier filed a complaint against us seeking $12 million.";

    /// A point of a paid trial: in the first (2026-12-30), a refused one.
    #[derive(serde::Deserialize)]
    pub(crate) struct Tried {
        /// Its number in the trial's report.
        pub n: u32,
        pub point: Point,
        /// The judge's; in the first trial, only when it refused the point.
        pub verdict: Option<serde_json::Value>,
        /// By code.
        pub refused: Option<Vec<String>>,
    }
    #[derive(serde::Deserialize)]
    pub(crate) struct Trial {
        /// "holdout" or "probe1"; none in the first trial.
        #[serde(default)]
        pub run: String,
        pub ticker: String,
        /// With its points' units only.
        pub brief: Brief,
        pub points: Vec<Tried>,
        /// The judge's reply on `points`, when the test is about the reply.
        #[serde(default)]
        pub reply: Option<serde_json::Value>,
    }
    /// From the four runs of the v3 prompts: the judge's replies that left
    /// ids out and the one with a false flag it gave no words for, with the
    /// points sent and no units, and the points code
    /// refused for their length or for 持有待售.
    pub(crate) fn v3_trials() -> Vec<Trial> {
        serde_json::from_str(include_str!(
            "../../../tests/fixtures/compare_trial_v3.json"
        ))
        .unwrap()
    }
    /// Points of the holdout and of the judge's probe (2026-12-31), with the
    /// verdict each got or code's refusals. The holdout's are its refused
    /// ones; in the probe, `n` numbers the canned points of each report.
    pub(crate) fn later_trials() -> Vec<Trial> {
        serde_json::from_str(include_str!(
            "../../../tests/fixtures/compare_trial_20261231.json"
        ))
        .unwrap()
    }
    pub(crate) fn trial() -> Vec<Trial> {
        serde_json::from_str(include_str!(
            "../../../tests/fixtures/compare_trial_20261230.json"
        ))
        .unwrap()
    }

    /// Every point the first trial refused was true. The code checks pass
    /// all nine, the one with a `was` from "gone" without that `was`.
    #[test]
    fn the_first_trials_true_points_pass() {
        let mut by_code = vec![];
        for r in trial() {
            let name = summary::company_name(&r.ticker);
            for t in r.points {
                let mut p = t.point.clone();
                let is_from_gone = is_was_from_gone(&p, &r.brief);
                assert_eq!(is_from_gone, r.ticker == "TSLA" && t.n == 5);
                if is_from_gone {
                    assert_eq!(
                        check(&p, &r.brief, &r.ticker, &name, &[]),
                        t.refused.clone().unwrap()
                    );
                    p.was = None;
                }
                let got = check(&p, &r.brief, &r.ticker, &name, &[]);
                assert_eq!(got, Vec::<String>::new(), "{} {}", r.ticker, t.n);
                if t.refused.is_some() {
                    by_code.push((r.ticker.clone(), t.n));
                }
            }
        }
        let want = [("META", 1), ("NVDA", 4), ("TSLA", 5)];
        assert_eq!(by_code, want.map(|(t, n)| (t.to_string(), n)));
    }

    /// Every point of the holdout and the probe passes the code checks, the
    /// one on headcount that "will drop" included.
    #[test]
    fn the_later_trials_points_pass() {
        let mut by_code = vec![];
        for r in later_trials() {
            let name = summary::company_name(&r.ticker);
            for t in r.points {
                let got = check(&t.point, &r.brief, &r.ticker, &name, &[]);
                assert_eq!(got, Vec::<String>::new(), "{} {} {}", r.run, r.ticker, t.n);
                by_code.extend(t.refused);
            }
        }
        assert_eq!(by_code, [["en: refused wording: will drop"]]);
    }

    /// Three good points were over the prompt's 240 characters and one said
    /// 持有待售 ("held for sale"): code keeps them.
    #[test]
    fn the_v3_runs_good_points_pass() {
        let mut by_code = vec![];
        for r in v3_trials() {
            let name = summary::company_name(&r.ticker);
            for t in r.points.iter().filter(|t| t.refused.is_some()) {
                let got = check(&t.point, &r.brief, &r.ticker, &name, &[]);
                assert_eq!(got, Vec::<String>::new(), "{} {} {}", r.run, r.ticker, t.n);
                by_code.extend(t.refused.clone().unwrap());
            }
        }
        let want = [
            "en: 241 characters (at most 240)",
            "en: 253 characters (at most 240)",
            "en: 252 characters (at most 240)",
            "zh: refused wording: 持有",
        ];
        assert_eq!(by_code, want);
    }

    /// The rest of the sentence is given only when the passage stops inside
    /// it and the rest limits something.
    #[test]
    fn the_rest_of_a_sentence_is_given_when_it_limits() {
        let text =
            "We sold it. We will pay $5 million, subject to court approval. We own it unless sold.";
        let rest = |p: &str| limit_after(text, p);
        assert_eq!(
            rest("We will pay $5 million").as_deref(),
            Some(", subject to court approval.")
        );
        for whole in [
            "We sold it.",
            "We sold",
            "We will pay $5 million, subject to court approval.",
        ] {
            assert_eq!(rest(whole), None, "{whole}");
        }
        let list = "We face risks, including but not limited to fires.";
        assert_eq!(limit_after(list, "We face risks"), None);
    }

    /// What the paragraph lends a sentence is its subject's name: a year, or
    /// a count in the same words. An amount, a term, another count of the
    /// same number, or a number of another unit is still refused.
    #[test]
    fn a_number_from_the_paragraph_names_the_subject_only() {
        let r = trial().into_iter().find(|r| r.ticker == "META").unwrap();
        let of = |en: &str, zh: &str| {
            let mut p = r.points[0].point.clone();
            (p.en, p.zh) = (en.into(), zh.into());
            check(&p, &r.brief, "META", "Meta Platforms", &[])
        };
        let zh = "Meta Platforms称，该协议规定的付款最高约为185.9亿美元。";
        for (en, bad) in [
            (
                "its agreement with 52 attorneys general provides for payments",
                None,
            ),
            (
                "its agreement with 52 states provides for payments",
                Some("52"),
            ),
            (
                "its agreement with 52 attorneys and others provides for payments",
                Some("52"),
            ),
            (
                "its agreement over 28 attorneys general provides for payments",
                Some("28"),
            ),
            (
                "its agreement, beside $567 million in abatement costs, provides for payments",
                Some("567"),
            ),
            (
                "its agreement on users under 18 years old provides for payments",
                Some("18"),
            ),
        ] {
            let en = format!("Meta Platforms says {en} of up to approximately $18.59 billion.");
            let got = of(&en, zh);
            match bad {
                None => assert_eq!(got, Vec::<String>::new(), "{en}"),
                Some(n) => assert!(
                    got[0].starts_with("en: numbers not in the quote: ") && got[0].contains(n),
                    "{en}: {got:?}"
                ),
            }
        }
        // In Chinese only the count the English sentence has, as a count.
        let en = "Meta Platforms says its agreement with 52 attorneys general provides for payments of up to approximately $18.59 billion.";
        let zh = |s: &str| format!("Meta Platforms称，{s}付款最高约为185.9亿美元。");
        assert_eq!(
            of(en, &zh("与52名总检察长达成的协议规定，")),
            Vec::<String>::new()
        );
        for bad in [
            "协议规定52亿美元费用，",
            "协议规定52%的",
            "与29名总检察长达成的协议规定，",
        ] {
            assert!(!of(en, &zh(bad)).is_empty(), "{bad}");
        }
        assert!(!of("Meta Platforms says the agreement provides for payments of up to approximately $18.59 billion.", &zh("与52名总检察长达成的协议规定，")).is_empty());
        // A year as a name, of a matter the paragraph has with that year.
        let r = trial().into_iter().find(|r| r.ticker == "NVDA").unwrap();
        let p = &r.points.iter().find(|t| t.n == 4).unwrap().point;
        for (year, is_fine) in [
            (
                "the 2018 securities class action reached an agreement in principle to settle it",
                true,
            ),
            (
                "the class action saw in 2018 the United States court",
                false,
            ),
            (
                "the 2018 agreement in principle settled the class action",
                false,
            ),
            (
                "the class action reached an agreement in principle to settle it in 2018",
                false,
            ),
            (
                "the 2019 securities class action reached an agreement in principle to settle it",
                false,
            ),
        ] {
            let mut p = p.clone();
            p.en = format!("Nvidia says the parties to {year}.");
            p.zh = "英伟达称，集体诉讼各方已达成原则性和解协议。".into();
            assert_eq!(
                check(&p, &r.brief, "NVDA", "Nvidia", &[]).is_empty(),
                is_fine,
                "{year}"
            );
            p.zh = "英伟达称，2018年证券集体诉讼各方已达成原则性和解协议。".into();
            assert_eq!(
                check(&p, &r.brief, "NVDA", "Nvidia", &[]).is_empty(),
                is_fine,
                "{year}"
            );
        }
        // A year that no passage of the paragraph has.
        let en = "Meta Platforms says the 2019 agreement provides for payments of up to approximately $18.59 billion.";
        assert!(!of(en, &zh("")).is_empty());
    }

    /// Only a `was` of the unit's own "gone" is left out; words of nowhere
    /// are refused as before, and a was-point keeps its `was`.
    #[test]
    fn a_was_from_gone_is_left_out_beside_a_quote_only() {
        let with = |quote: Option<&str>, was: &str| point(2, quote, Some(was), "x", "x");
        assert!(is_was_from_gone(
            &with(Some(NOW), GONE),
            &brief(vec![unit(2, Kind::Changed, &[NOW], &[BEFORE], &[GONE])])
        ));
        assert!(is_was_from_gone(
            &with(Some(NOW), GONE),
            &brief(vec![unit(2, Kind::Changed, &[NOW], &[], &[GONE])])
        ));
        let b = b();
        assert!(!is_was_from_gone(&with(Some(NOW), BEFORE), &b));
        assert!(!is_was_from_gone(&with(Some(NOW), BEFORE2), &b));
        assert!(!is_was_from_gone(&with(Some(NOW), GONE), &b));
        assert!(!is_was_from_gone(&with(None, BEFORE2), &b));
    }

    /// 1 new, 2 changed with all three lists, 3 removed, 4 figures, 5
    /// changed with a `now` alone, 6 changed with a `gone` alone.
    fn b() -> Brief {
        brief(vec![
            unit(1, Kind::New, &[NOW2], &[], &[]),
            unit(
                2,
                Kind::Changed,
                &[NOW, NOW2],
                &[BEFORE, BEFORE2],
                &[BEFORE2],
            ),
            unit(3, Kind::Removed, &[], &[], &[GONE]),
            unit(4, Kind::Figures, &[FIG_NOW], &[FIG_BEFORE], &[]),
            unit(5, Kind::Changed, &[NOW], &[], &[]),
            unit(6, Kind::Changed, &[], &[], &[GONE]),
        ])
    }
    fn point(unit: u32, quote: Option<&str>, was: Option<&str>, en: &str, zh: &str) -> Point {
        Point {
            unit,
            quote: quote.map(str::to_string),
            was: was.map(str::to_string),
            en: en.into(),
            zh: zh.into(),
        }
    }
    const PLANT: &str = "We expect to open a second plant in Tarrow in 2027";
    const PLANT_WAS: &str = "We expect to open a second plant in Ostrow in 2025";
    fn plant() -> Point {
        point(
            2,
            Some(PLANT),
            None,
            "Halvorsen Mills says it expects to open a second plant in Tarrow in 2027.",
            "Halvorsen Mills称，公司预计于2027年在Tarrow开设第二家工厂。",
        )
    }
    fn directors(unit: u32) -> Point {
        point(
            unit,
            Some("Two directors left our board in October 2026"),
            None,
            "Halvorsen Mills says two directors left its board in October 2026.",
            "Halvorsen Mills称，两名董事于2026年10月离开董事会。",
        )
    }
    fn gone(unit: u32) -> Point {
        point(
            unit,
            None,
            Some("A former supplier filed a complaint against us seeking $12 million"),
            "In the previous report, Halvorsen Mills said a former supplier had filed a complaint against it seeking $12 million.",
            "Halvorsen Mills在上一份报告中称，一家前供应商对其提起诉讼，索赔1200万美元。",
        )
    }
    fn capex() -> Point {
        point(
            4,
            Some("We plan capital expenditures of about $45 million for the next year"),
            Some("We plan capital expenditures of about $30 million for the next year"),
            "Halvorsen Mills says it plans capital expenditures of about $45 million for the next year.",
            "Halvorsen Mills称，公司计划下一年资本支出约4500万美元。",
        )
    }
    fn refusals_after(p: &Point, kept: &[Point]) -> Vec<String> {
        check(p, &b(), "HALV", CO, kept)
    }
    fn refusals(p: &Point) -> Vec<String> {
        refusals_after(p, &[])
    }

    #[test]
    fn a_point_of_each_shape_passes_on_each_kind_it_fits() {
        let mut with_was = plant();
        with_was.was = Some(PLANT_WAS.into());
        for p in [directors(1), plant(), with_was, gone(3), gone(6), capex()] {
            assert_eq!(refusals(&p), Vec::<String>::new(), "{p:?}");
        }
    }

    #[test]
    fn a_unit_the_brief_does_not_have_is_refused() {
        assert_eq!(refusals(&directors(9)), ["unit: the brief has no unit 9"]);
    }

    #[test]
    fn fields_that_do_not_fit_the_unit_or_the_shape_are_refused() {
        let mut none = plant();
        none.quote = None;
        assert_eq!(
            refusals(&none),
            ["quote: the point has neither a \"quote\" nor a \"was\""]
        );
        // A quote where the new report has nothing.
        for unit in [3, 6] {
            let mut p = plant();
            p.unit = unit;
            assert_eq!(
                refusals(&p),
                [format!(
                    "quote: unit {unit} has no passage of the new report to quote"
                )]
            );
        }
        // An earlier wording where no sentence was reworded.
        let mut p = plant();
        p.unit = 5;
        assert_eq!(refusals(&p), Vec::<String>::new());
        for unit in [1, 5] {
            p.unit = unit;
            p.was = Some(PLANT_WAS.into());
            assert_eq!(
                refusals(&p),
                [format!(
                    "was: unit {unit} has no earlier wording to give beside a quote"
                )]
            );
        }
        // A was-point where nothing is gone.
        for unit in [1, 4, 5] {
            assert_eq!(
                refusals(&gone(unit)),
                [format!(
                    "was: unit {unit} has no passage that only the previous report has"
                )]
            );
        }
    }

    /// A replaced wording is never presented as dropped, and a dropped
    /// sentence never as a quote's earlier wording.
    #[test]
    fn earlier_and_gone_passages_are_not_interchangeable() {
        let mut brief = b();
        brief.units[1].earlier.truncate(1);
        let go = |p: &Point| check(p, &brief, "HALV", CO, &[]);
        let p = point(
            2,
            None,
            Some(PLANT_WAS),
            "In the previous report, Halvorsen Mills said it expected to open a second plant in Ostrow in 2025.",
            "Halvorsen Mills在上一份报告中称，公司预计于2025年在Ostrow开设第二家工厂。",
        );
        assert_eq!(
            go(&p),
            ["was: not in one \"gone\" passage of unit 2 word for word"]
        );
        let mut p = plant();
        p.was = Some("We do not intend to sell our Calder warehouse".into());
        assert_eq!(
            go(&p),
            ["was: not in one \"earlier\" passage of unit 2 word for word"]
        );
    }

    #[test]
    fn a_quote_must_be_in_one_now_run_of_its_own_unit() {
        let refused = ["quote: not in one \"now\" passage of unit 2 word for word"];
        // Another unit's passage.
        let mut p = capex();
        p.unit = 2;
        p.was = None;
        assert_eq!(refusals(&p), refused);
        // The earlier wording given as the quote.
        let mut p = plant();
        p.quote = Some(PLANT_WAS.into());
        assert_eq!(refusals(&p), refused);
        // The end of one run and the start of the next.
        let mut p = plant();
        p.quote = Some("obtain the permits for it in time. Two directors left our board".into());
        assert_eq!(refusals(&p), refused);
        // Changed words.
        let mut p = plant();
        p.quote = Some("We expect to open a third plant in Tarrow in 2027".into());
        assert_eq!(refusals(&p), refused);
    }

    #[test]
    fn a_was_must_be_in_one_run_of_its_own_unit() {
        // The new wording given as the earlier one, beside a quote.
        let mut p = plant();
        p.was = Some(PLANT.into());
        assert_eq!(
            refusals(&p),
            ["was: not in one \"earlier\" passage of unit 2 word for word"]
        );
        // Two runs joined.
        p.was = Some("a second plant in Ostrow in 2025. We do not intend to sell".into());
        assert_eq!(
            refusals(&p),
            ["was: not in one \"earlier\" passage of unit 2 word for word"]
        );
        // Alone: another unit's passage.
        assert_eq!(
            refusals(&gone(2)),
            ["was: not in one \"gone\" passage of unit 2 word for word"]
        );
    }

    #[test]
    fn a_passage_is_sound_by_the_summaries_quote_rules_in_either_field() {
        let with = |quote: &str| {
            let mut p = plant();
            p.quote = Some(quote.into());
            refusals(&p)
        };
        assert!(with("a second plant").contains(&"quote: 14 characters (20 to 400)".to_string()));
        assert!(with(&"x".repeat(401)).contains(&"quote: 401 characters (20 to 400)".to_string()));
        assert!(with("e expect to open a second plant in Tarrow in 2027")
            .contains(&"quote: starts or ends inside a word or a figure of the text".to_string()));
        assert!(with("obtain the permits for it in time").contains(
            &"quote: the text has \"not\" just before it, which changes what it says".to_string()
        ));
        assert!(
            with("We expect to open a second plant in&#32;Tarrow in 2027")
                .contains(&"quote: has an HTML entity; copy the text as it reads".to_string())
        );
        // The same rules on a `was` beside a quote, the only thing wrong.
        for (was, want) in [
            ("a second plant", "was: 14 characters (20 to 400)"),
            (
                "e expect to open a second plant in Ostrow in 2025",
                "was: starts or ends inside a word or a figure of the text",
            ),
            (
                "intend to sell our Calder warehouse",
                "was: the text has \"not\" just before it, which changes what it says",
            ),
            (
                "We expect to open a second plant in&#32;Ostrow in 2025",
                "was: has an HTML entity; copy the text as it reads",
            ),
        ] {
            let mut p = plant();
            p.was = Some(was.into());
            assert_eq!(refusals(&p), [want], "{was}");
        }
        // And on a `was` alone.
        let p = point(
            2,
            None,
            Some("intend to sell our Calder warehouse"),
            "In the previous report, Halvorsen Mills said it did not intend to sell its Calder warehouse.",
            "Halvorsen Mills在上一份报告中称，公司不打算出售其Calder仓库。",
        );
        assert_eq!(
            refusals(&p),
            ["was: the text has \"not\" just before it, which changes what it says"]
        );
    }

    /// A stayed lawsuit whose subject only the text around it names.
    fn stayed() -> Brief {
        let mut brief = brief(vec![unit(
            1,
            Kind::Changed,
            &["The lawsuit has been stayed. The next hearing concerns three of our mills."],
            &[],
            &[],
        )]);
        brief.units[0].context =
            Some("On October 21, 2022, two former dealers sued us over 14 mills.".into());
        brief.units[0].now[0].after = Some("A second lawsuit was filed in Calder.".into());
        brief
    }
    fn stayed_point(en: &str, zh: &str) -> Vec<String> {
        let p = point(1, Some("The lawsuit has been stayed"), None, en, zh);
        check(&p, &stayed(), "HALV", CO, &[])
    }

    #[test]
    fn a_quote_from_context_is_refused() {
        for q in [
            "two former dealers sued us over 14 mills",
            "A second lawsuit was filed in Calder",
        ] {
            let mut p = plant();
            p.unit = 1;
            p.quote = Some(q.into());
            assert_eq!(
                check(&p, &stayed(), "HALV", CO, &[]),
                ["quote: not in one \"now\" passage of unit 1 word for word"]
            );
        }
    }

    /// Words that stand on both sides of a unit are no change: a reworded
    /// sentence's unchanged opening is refused, its changed part passes.
    #[test]
    fn a_point_rests_on_words_that_differ() {
        const OPENING: &str = "On December 22, 2022, the parties entered into a settlement agreement to resolve the lawsuit";
        let now = format!("{OPENING}, which the court approved in October 2023.");
        let before = format!("{OPENING}, subject to the approval of the court.");
        let en = "Halvorsen Mills says the parties entered into a settlement agreement on December 22, 2022 to resolve the lawsuit.";
        let zh = "Halvorsen Mills称，双方于2022年12月22日就该诉讼达成和解协议。";
        let en_was = "In the previous report, Halvorsen Mills said the parties entered into a settlement agreement on December 22, 2022 to resolve the lawsuit.";
        let zh_was = "Halvorsen Mills在上一份报告中称，双方于2022年12月22日就该诉讼达成和解协议。";
        let of = |earlier: &[&str], gone: &[&str], p: Point| {
            let b = brief(vec![unit(1, Kind::Changed, &[&now], earlier, gone)]);
            check(&p, &b, "HALV", CO, &[])
        };
        let quote =
            "quote: also in an \"earlier\" or \"gone\" passage of unit 1; copy words that differ";
        let was = "was: also in a \"now\" passage of unit 1; copy words that differ";
        let p = point(1, Some(OPENING), None, en, zh);
        assert_eq!(of(&[&before], &[], p.clone()), [quote]);
        assert_eq!(of(&[], &[&before], p), [quote]);
        let p = point(1, None, Some(OPENING), en_was, zh_was);
        assert_eq!(of(&[], &[&before], p), [was]);
        // The whole sentence differs, and so must an earlier wording.
        let whole = now.trim_end_matches('.');
        let mut p = point(1, Some(whole), Some(OPENING), en, zh);
        assert_eq!(of(&[&before], &[], p.clone()), [was]);
        p.was = Some(before.trim_end_matches('.').into());
        assert_eq!(of(&[&before], &[], p), Vec::<String>::new());
    }

    /// A lawsuit the company rewrote from scratch is a `removed` unit and a
    /// `new` one: words of the old text that the new one still has make no
    /// was-point, and neither do they make a point on the new report.
    #[test]
    fn a_matter_rewritten_from_scratch_answers_to_both_its_units() {
        const KEPT: &str = "Meta Platforms, Inc. et al., which was subsequently transferred to the U.S. District Court for the Northern District of California)";
        const DROPPED: &str = "the plaintiffs also claimed a share of our revenue";
        let old = format!(
            "Putative class actions were filed (one captioned Kadrey v. {KEPT}, and {DROPPED}."
        );
        let new = format!("Several authors sued us over our models (the first captioned Kadrey v. {KEPT}. The court ruled for us on one claim.");
        let b = brief(vec![
            unit(17, Kind::New, &[&new], &[], &[]),
            unit(20, Kind::Removed, &[], &[], &[&old]),
        ]);
        let was = |words: &str| {
            let p = point(
                20,
                None,
                Some(words),
                "In the previous report, Halvorsen Mills said a lawsuit had been filed against it.",
                "Halvorsen Mills在上一份报告中称，公司遭到起诉。",
            );
            check(&p, &b, "HALV", CO, &[])
        };
        assert_eq!(
            was(KEPT),
            ["was: also in a \"now\" passage of unit 17; copy words that differ"]
        );
        assert_eq!(was(DROPPED), Vec::<String>::new());
        let quote = |words: &str| {
            let p = point(
                17,
                Some(words),
                None,
                "Halvorsen Mills says it was sued.",
                "Halvorsen Mills称，公司遭到起诉。",
            );
            check(&p, &b, "HALV", CO, &[])
        };
        assert_eq!(
            quote(KEPT),
            ["quote: also in an \"earlier\" or \"gone\" passage of unit 20; copy words that differ"]
        );
        assert_eq!(
            quote("Several authors sued us over our models"),
            Vec::<String>::new()
        );
        // The earlier wording beside a quote, kept by another unit.
        let now = "The court ruled for us on one claim of the lawsuit in Calder.";
        let earlier = "The court in Calder has yet to hear the claims of our former dealers.";
        let b = brief(vec![
            unit(1, Kind::Changed, &[now], &[earlier], &[]),
            unit(2, Kind::New, &[&format!("As before: {earlier}")], &[], &[]),
        ]);
        let p = point(
            1,
            Some(now),
            Some(earlier),
            "Halvorsen Mills says the court ruled for it on one claim.",
            "Halvorsen Mills称，法院在一项诉求上判公司胜诉。",
        );
        assert_eq!(
            check(&p, &b, "HALV", CO, &[]),
            ["was: also in a \"now\" passage of unit 2; copy words that differ"]
        );
    }

    /// Why `words` of the new report, or of the previous one when `is_was`,
    /// do not differ from `other` on the other side: the new report is a
    /// third quarter to 2026-09-30, the previous one the second to 06-30.
    fn same(words: &str, other: &str, is_was: bool) -> bool {
        let facts = |report, period: &str| ReportFacts {
            accession: period.into(),
            report,
            period: period.parse().unwrap(),
            filed: period.parse().unwrap(),
        };
        let mut b = if is_was {
            brief(vec![
                unit(1, Kind::Removed, &[], &[], &[words]),
                unit(2, Kind::New, &[other], &[], &[]),
            ])
        } else {
            brief(vec![
                unit(1, Kind::New, &[words], &[], &[]),
                unit(2, Kind::Removed, &[], &[], &[other]),
            ])
        };
        b.new = facts(Report::Quarterly, "2026-09-30");
        b.previous = facts(Report::Quarterly, "2026-06-30");
        b.others = vec![facts(Report::Annual, "2025-12-31")];
        let (field, of) = if is_was {
            ("was", &b.previous)
        } else {
            ("quote", &b.new)
        };
        unchanged(&b, words, field, of).is_some()
    }

    /// The comparison drops case and marks, so words that differ only in
    /// those are no change; words are still whole words, and figures whole
    /// figures.
    #[test]
    fn words_that_differ_only_in_case_or_marks_do_not_differ() {
        for (words, other, want) in [
            (
                "The accompanying unaudited Condensed Consolidated Financial Statements",
                "The accompanying unaudited condensed consolidated financial statements were prepared by us.",
                true,
            ),
            ("our investment-grade rating", "We may lose our investment grade rating.", true),
            ("our investment-grade rating", "We may lose our investment grade ratings.", false),
            ("we may not sell the plant", "We may sell the plant.", false),
            // A figure is not a part of a longer one.
            ("our prices rose by 5%", "In June our prices rose by 5.2%.", false),
            ("234 plants were leased", "In June 1,234 plants were leased.", false),
            ("our prices rose by 5", "Our prices rose by 5, 2 of them twice.", true),
            // Every place counts, also one that overlaps another.
            ("5 and 6", "4 and 5 and 6 of them", true),
        ] {
            assert_eq!(same(words, other, false), want, "{words} / {other}");
            assert_eq!(same(words, other, true), want, "was: {words} / {other}");
        }
    }

    /// Nor do words re-dated from one report to the next; a date, an amount
    /// or a term the calendar does not explain differs.
    #[test]
    fn words_that_differ_only_by_the_calendar_do_not_differ() {
        for (new, old, want) in [
            (
                "As of September 30, 2026, we lease nine plants in Ohio",
                "As of June 30, 2026, we lease nine plants in Ohio",
                true,
            ),
            (
                "Sales fell in the third quarter and the nine months",
                "Sales fell in the second quarter and the six months",
                true,
            ),
            (
                "described in Note 7 to our statements",
                "described in Note 6 to our statements",
                true,
            ),
            (
                "As of September 30, 2026, we lease 12 plants in Ohio",
                "As of June 30, 2026, we lease 14 plants in Ohio",
                false,
            ),
            (
                "The hearing is set for October 14, 2026",
                "The hearing is set for August 4, 2026",
                false,
            ),
            (
                "We expect to open the plant in 2028",
                "We expect to open the plant in 2027",
                false,
            ),
        ] {
            let around = |s: &str| format!("In Calder, too: {s}, as we said.");
            assert_eq!(same(new, &around(old), false), want, "{new}");
            assert_eq!(same(old, &around(new), true), want, "was: {old}");
        }
    }

    /// Looked for in every section, a paragraph at a time, with the calendar
    /// and whole figures as in the brief.
    #[test]
    fn a_was_is_looked_for_in_the_whole_new_report() {
        let mut b = b();
        let facts = |report, period: &str| ReportFacts {
            report,
            period: period.parse().unwrap(),
            ..b.new.clone()
        };
        let (new, previous, annual) = (
            facts(Report::Quarterly, "2026-09-30"),
            facts(Report::Quarterly, "2026-06-30"),
            facts(Report::Annual, "2025-12-31"),
        );
        (b.new, b.previous, b.others) = (new, previous, vec![annual]);
        let of = |section, body: &str| SectionText {
            accession: "new".into(),
            section,
            ticker: "HALV".into(),
            body: body.into(),
        };
        let text = [
            of(
                Section::Notes,
                "We sold a mill.\nAs of September 30, 2026, we lease nine plants.",
            ),
            of(
                Section::Risks,
                "We rely on one supplier.\nOur costs rose by 5.2% in the period.",
            ),
        ];
        let got = still_said(
            &[
                "As of June 30, 2026, we lease nine plants",
                "we rely on ONE supplier",
                "Our costs rose by 5",
                "we rely on one supplier. Our costs rose",
                "As of June 30, 2026, we lease ten plants",
            ],
            &b,
            &text,
        );
        let why = |s: &str| {
            Some(format!(
                "was: still stands in the new report, in its section \"{s}\"; copy words it no longer has"
            ))
        };
        assert_eq!(got, [why("notes"), why("risks"), None, None, None]);
    }

    /// The same through `check`: each passage is read by the calendar of the
    /// report it is from, an `earlier` run's own one when it names another.
    #[test]
    fn a_point_is_read_by_the_calendar_of_its_own_report() {
        let facts = |report, period: &str| ReportFacts {
            accession: period.into(),
            report,
            period: period.parse().unwrap(),
            filed: period.parse().unwrap(),
        };
        let leases = |day: &str| format!("As of {day}, 2026, we lease nine plants in Ohio");
        let (march, june, september) = (
            leases("March 31"),
            leases("June 30"),
            leases("September 30"),
        );
        let of = |units: Vec<Unit>, quote: Option<&str>, was: Option<&str>| {
            let mut b = brief(units);
            b.new = facts(Report::Quarterly, "2026-09-30");
            b.previous = facts(Report::Quarterly, "2026-06-30");
            b.others = vec![
                facts(Report::Quarterly, "2026-03-31"),
                facts(Report::Annual, "2025-12-31"),
            ];
            let (en, zh) = if quote.is_some() {
                (
                    "Halvorsen Mills says it leases plants in Ohio.",
                    "Halvorsen Mills称，公司在俄亥俄州租用工厂。",
                )
            } else {
                (
                    "In the previous report, Halvorsen Mills said it leased plants in Ohio.",
                    "Halvorsen Mills在上一份报告中称，公司在俄亥俄州租用工厂。",
                )
            };
            check(&point(1, quote, was, en, zh), &b, "HALV", CO, &[])
        };
        let not_a_change = |field: &str, lists: &str| {
            [format!(
                "{field}: also in {lists} passage of unit 2; copy words that differ"
            )]
        };
        let (old, now) = ("an \"earlier\" or \"gone\"", "a \"now\"");
        let new_unit = |text: &str| unit(1, Kind::New, &[text], &[], &[]);

        let gone = unit(2, Kind::Removed, &[], &[], &[&june]);
        let got = of(vec![new_unit(&september), gone], Some(&september), None);
        assert_eq!(got, not_a_change("quote", old));

        // The earlier wording from the first quarter's report: March is its
        // month, and is not the second quarter's.
        for (from, want) in [(Some("2026-03-31"), true), (None, false)] {
            let mut other = unit(2, Kind::Changed, &["We sold one."], &[&march], &[]);
            other.earlier[0].from = from.map(String::from);
            let got = of(vec![new_unit(&september), other], Some(&september), None);
            assert_eq!(!got.is_empty(), want, "{from:?}: {got:?}");
        }

        let units = vec![
            unit(1, Kind::Removed, &[], &[], &[&june]),
            unit(2, Kind::New, &[&september], &[], &[]),
        ];
        assert_eq!(of(units, None, Some(&june)), not_a_change("was", now));

        const LEASE: &str = "We lease nine plants in Ohio and have an option on a tenth one there.";
        let mut own = unit(1, Kind::Changed, &[LEASE], &[&march], &[]);
        own.earlier[0].from = Some("2026-03-31".into());
        let units = vec![own, unit(2, Kind::New, &[&september], &[], &[])];
        assert_eq!(
            of(units, Some(LEASE), Some(&march)),
            not_a_change("was", now)
        );

        // Case and marks.
        let units = vec![
            new_unit("We may lose our investment-grade rating this year."),
            unit(
                2,
                Kind::Removed,
                &[],
                &[],
                &["You know we may lose our investment grade rating."],
            ),
        ];
        assert_eq!(
            of(units, Some("We may lose our investment-grade rating"), None),
            not_a_change("quote", old)
        );
    }

    /// The subject's name may carry the context's date, count or figure; a
    /// number from the rest of the run, or from nowhere, is refused.
    #[test]
    fn a_sentence_may_take_its_subjects_numbers_from_context_only() {
        let zh = "Halvorsen Mills称，两名前经销商于2022年10月就14家工厂提起的诉讼已中止审理。";
        assert_eq!(
            stayed_point("Halvorsen Mills says the lawsuit two former dealers filed on October 21, 2022 over 14 mills has been stayed.", zh),
            Vec::<String>::new()
        );
        let zh = "Halvorsen Mills称，该诉讼已中止审理。";
        assert_eq!(
            stayed_point(
                "Halvorsen Mills says the lawsuit over three mills has been stayed.",
                zh
            ),
            ["en: number words not in the quote: three"]
        );
        assert_eq!(
            stayed_point(
                "Halvorsen Mills says the lawsuit over 15 mills has been stayed.",
                zh
            ),
            [
                "en: numbers not in the quote: 15",
                "en: a figure rounded or changed from the quote: 15"
            ]
        );
    }

    /// Two runs may hold the same words, one of them after a "not": the
    /// sound one counts.
    #[test]
    fn a_passage_that_is_sound_in_one_run_passes() {
        let words = "expect to sell our Calder warehouse in 2027";
        let brief = brief(vec![unit(
            1,
            Kind::Changed,
            &[
                "We do not expect to sell our Calder warehouse in 2027.",
                "The buyer and we expect to sell our Calder warehouse in 2027.",
            ],
            &[],
            &[],
        )]);
        let p = point(
            1,
            Some(words),
            None,
            "Halvorsen Mills says it expects to sell its Calder warehouse in 2027.",
            "Halvorsen Mills称，公司预计于2027年出售其Calder仓库。",
        );
        let r = check(&p, &brief, "HALV", CO, &[]);
        assert_eq!(r, Vec::<String>::new());
    }

    #[test]
    fn the_sentences_keep_the_summaries_point_rules() {
        let en = |p: Point, en: &str| {
            let mut p = p;
            p.en = en.into();
            refusals(&p)
        };
        let zh = |p: Point, zh: &str| {
            let mut p = p;
            p.zh = zh.into();
            refusals(&p)
        };
        assert_eq!(
            en(capex(), "Halvorsen Mills says it plans capital expenditures of about $30 million for the next year."),
            ["en: numbers not in the quote: $30 million", "en: a figure rounded or changed from the quote: $30 million"]
        );
        assert_eq!(
            en(plant(), "A second plant will open in Tarrow in 2027."),
            ["en: not attributed (\"Halvorsen Mills says\", \"the filing states\", \"according to the filing\")"]
        );
        assert_eq!(
            en(plant(), "Halvorsen Mills says it expects to open a second plant in Tarrow in 2027, so investors should buy."),
            ["en: refused wording: should", "en: refused wording: buy"]
        );
        assert_eq!(
            zh(plant(), "公司预计于2027年在Tarrow开设第二家工厂。"),
            ["zh: not attributed (称, 表示, 披露, 文件显示)"]
        );
        assert_eq!(
            zh(
                directors(1),
                "Halvorsen Mills称，三名董事于2026年10月离开董事会。"
            ),
            ["zh: counts the English sentence does not state: 三名"]
        );
        // The same rules on a was-point.
        assert_eq!(
            en(gone(3), "In the previous report, Halvorsen Mills said a former supplier had filed a complaint against it; it seeks $12 million."),
            ["en: has a semicolon"]
        );
    }

    /// Years and dates come from the run and the facts of the report the
    /// passage is from, never from the other report.
    #[test]
    fn years_and_dates_come_from_the_passages_own_report() {
        let en = |p: Point, en: &str| {
            let mut p = p;
            p.en = en.into();
            refusals(&p)
        };
        // The new report's filing date and period, on a now-point.
        assert_eq!(
            en(plant(), "Halvorsen Mills says in the report filed on November 5, 2026 that it expects to open a second plant in Tarrow in 2027."),
            Vec::<String>::new()
        );
        // The previous report's, on a now-point.
        assert_eq!(
            en(plant(), "Halvorsen Mills says it expects to open a second plant in Tarrow in 2027, as of August 6, 2026."),
            ["en: a date that is not in the filing: August 6, 2026"]
        );
        // The previous report's, on a was-point; the new one's there.
        assert_eq!(
            en(gone(3), "In the previous report, Halvorsen Mills said on August 6, 2026 that a former supplier had filed a complaint seeking $12 million."),
            Vec::<String>::new()
        );
        assert_eq!(
            en(gone(3), "In the previous report, Halvorsen Mills said on November 5, 2026 that a former supplier had filed a complaint seeking $12 million."),
            ["en: a date that is not in the filing: November 5, 2026"]
        );
        // A year only another run of the unit has.
        assert_eq!(
            en(
                directors(2),
                "Halvorsen Mills says two directors left its board ahead of 2027."
            ),
            [
                "en: numbers not in the quote: 2027",
                "en: a figure rounded or changed from the quote: 2027"
            ]
        );
    }

    /// The fixed forms: what the design review found the summaries' check
    /// refuses and passes, and the form itself.
    #[test]
    fn a_was_point_names_the_previous_report_in_the_fixed_forms() {
        let form = "en: a point on the previous report opens \"In the previous report, Halvorsen Mills said ...\"";
        let mut p = gone(3);
        p.en =
            "The previous report said a former supplier had filed a complaint seeking $12 million."
                .into();
        assert_eq!(
            refusals(&p),
            [
                "en: not attributed (\"Halvorsen Mills says\", \"the filing states\", \"according to the filing\")",
                form
            ]
        );
        for en in [
            "Halvorsen Mills said a former supplier had filed a complaint seeking $12 million.",
            "In the previous report, the company said a former supplier had filed a complaint seeking $12 million.",
            "In the previous report, Halvorsen Mills says a former supplier filed a complaint seeking $12 million.",
        ] {
            let mut p = gone(3);
            p.en = en.into();
            assert_eq!(refusals(&p), [form], "{en}");
        }
        let form = "zh: a point on the previous report opens \"<公司>在上一份报告中称……\"";
        for zh in [
            "Halvorsen Mills称，一家前供应商对其提起诉讼，索赔1200万美元。",
            "Halvorsen Mills在上一份报告中表示，一家前供应商对其提起诉讼，索赔1200万美元。",
            "在上一份报告中称，一家前供应商对其提起诉讼，索赔1200万美元。",
            "一家前供应商提起诉讼，公司在上一份报告中称索赔1200万美元。",
        ] {
            let mut p = gone(3);
            p.zh = zh.into();
            assert_eq!(refusals(&p), [form], "{zh}");
        }
        // A Chinese company name is fine.
        let mut p = gone(3);
        p.zh = "哈沃森纺织在上一份报告中称，一家前供应商对其提起诉讼，索赔1200万美元。".into();
        assert_eq!(refusals(&p), Vec::<String>::new());
    }

    #[test]
    fn a_now_point_never_names_the_previous_report() {
        let named = "a point on the new report names the previous one";
        for en in [
            "Halvorsen Mills says, unlike in its previous report, that it expects to open a second plant in Tarrow in 2027.",
            "Halvorsen Mills says it expects to open a second plant in Tarrow in 2027, later than its prior filing gave.",
        ] {
            let mut p = plant();
            p.en = en.into();
            assert!(refusals(&p).contains(&format!("en: {named}")), "{en}");
        }
        let mut p = plant();
        p.zh =
            "Halvorsen Mills称，与上一份报告不同，公司预计于2027年在Tarrow开设第二家工厂。".into();
        assert_eq!(refusals(&p), [format!("zh: {named}")]);
        // A reporting period is not a report.
        assert!(!names_previous_en("sales in the prior reporting period"));
    }

    #[test]
    fn no_two_points_share_a_passage_and_a_unit_has_two_at_most() {
        assert_eq!(
            refusals_after(&plant(), &[plant()]),
            ["quote: the same as an earlier point's"]
        );
        assert_eq!(
            refusals_after(&gone(6), &[gone(3)]),
            ["was: the same as an earlier point's"]
        );
        // The same earlier wording beside two different quotes.
        let mut first = directors(2);
        first.was = Some(PLANT_WAS.into());
        let mut second = plant();
        second.was = Some(PLANT_WAS.into());
        assert_eq!(
            refusals_after(&second, &[first]),
            ["was: the same as an earlier point's"]
        );
        // A third point on one unit.
        let mut other = plant();
        other.quote = Some("We may not obtain the permits for it in time".into());
        assert_eq!(
            refusals_after(&plant(), &[directors(2)]),
            Vec::<String>::new()
        );
        assert_eq!(
            refusals_after(&plant(), &[directors(2), other]),
            ["unit: 2 earlier points are about unit 2"]
        );
    }
}
