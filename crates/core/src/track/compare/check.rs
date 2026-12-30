//! The code checks on a written point (design section 5), before the judge
//! sees it. Each failure is one refusal line, prefixed with the field it is
//! about ("unit", "quote", "was", "en", "zh").

use super::brief::{Brief, ReportFacts, Run, Unit};
use super::write::{Point, MAX_UNIT_POINTS};
use crate::anchor::{has_word, normalize, verify_quote};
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

/// Why a passage the point rests on does not differ: it stands in one of
/// `runs` too, passages of the other report, each with its unit's id.
fn unchanged<'a>(
    mut runs: impl Iterator<Item = (u32, &'a Run)>,
    passage: &str,
    field: &str,
    lists: &str,
) -> Option<String> {
    let (unit, _) = runs.find(|(_, r)| verify_quote(&r.text, passage))?;
    Some(format!(
        "{field}: also in {lists} passage of unit {unit}; copy words that differ"
    ))
}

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
            out.extend(if p.quote.is_some() {
                let other = unit.earlier.iter().chain(&unit.gone);
                let other = other.map(|r| (unit.id, r));
                unchanged(other, passage, field, "an \"earlier\" or \"gone\"")
            } else {
                // Of every unit: a matter rewritten from scratch is a
                // `removed` unit, with no `now` of its own, and a `new` one.
                let units = brief.units.iter();
                let now = units.flat_map(|u| u.now.iter().map(|r| (u.id, r)));
                unchanged(now, passage, field, "a \"now\"")
            });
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
            out.extend(
                summary_check::check_about(&stated, &src, name, used, &about)
                    .into_iter()
                    .map(|r| named(r, field)),
            );
        }
    }
    if p.quote.is_some() {
        if let Some(w) = &p.was {
            out.extend(match place(&unit.earlier, w, "was", "earlier", unit.id) {
                Err(why) => Some(why),
                Ok(_) => {
                    let now = unit.now.iter().map(|r| (unit.id, r));
                    unchanged(now, w, "was", "a \"now\"")
                }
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
mod tests {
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
    /// was-point, words it dropped do. A quote answers to its own unit only.
    #[test]
    fn a_was_point_rests_on_words_no_unit_of_the_new_report_has() {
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
        let p = point(
            17,
            Some(KEPT),
            None,
            "Halvorsen Mills says a lawsuit was transferred to another court.",
            "Halvorsen Mills称，一宗诉讼已移交另一法院。",
        );
        assert_eq!(check(&p, &b, "HALV", CO, &[]), Vec::<String>::new());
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
