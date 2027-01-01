//! The `compare_*` section fixtures are paragraphs of real reports as the
//! text step stores them. `D` is the folder with the documents as EDGAR
//! serves them:
//!
//! ```text
//! compare-brief --text 10-Q=$D/NVDA-10-Q-2026-10-25.htm controls legal risks notes:95-108
//! compare-brief --text 10-Q=$D/NVDA-10-Q-2026-07-26.htm controls legal risks notes:85-90
//! compare-brief --text 10-Q=$D/NVDA-10-Q-2026-04-26.htm controls legal risks notes:71-76
//! compare-brief --text 10-K=$D/NVDA-10-K-2026-01-25.htm controls legal risks notes:130-135
//! compare-brief --text 10-Q=$D/TSLA-10-Q-2026-09-30.htm controls legal risks mda:1-20
//! compare-brief --text 10-Q=$D/TSLA-10-Q-2026-06-30.htm controls legal risks mda:1-20
//! compare-brief --text 10-K=$D/TSLA-10-K-2025-12-31.htm mda:25
//! compare-brief --text 10-K=$D/TSLA-10-K-2024-12-31.htm mda:22
//! compare-brief --text 10-K=$D/META-10-K-2025-12-31.htm legal:8-12 notes:153-157
//! compare-brief --text 10-K=$D/META-10-K-2024-12-31.htm legal:8-12 notes:157-161
//! compare-brief --text 10-K=$D/TSLA-10-K-2025-12-31.htm notes:33 notes:44
//! compare-brief --text 10-K=$D/TSLA-10-K-2024-12-31.htm notes:30 notes:40
//! compare-brief --text 10-Q=$D/TSLA-10-Q-2025-06-30.htm notes:12 notes:14
//! compare-brief --text 10-Q=$D/TSLA-10-Q-2025-03-31.htm notes:12 notes:14
//! ```

use super::*;

macro_rules! fixture {
    ($name:literal, $report:ident, $period:literal) => {
        report(
            Report::$report,
            $period,
            &sections(include_str!(concat!(
                "../../../../tests/fixtures/compare_",
                $name,
                ".txt"
            ))),
        )
    };
}

/// A fixture's paragraphs under its `## key` lines.
fn sections(fixture: &str) -> Vec<(Section, Vec<&str>)> {
    let mut out: Vec<(Section, Vec<&str>)> = Vec::new();
    for l in fixture.lines() {
        match l.strip_prefix("## ") {
            Some(key) => out.push((Section::of_key(key).unwrap(), Vec::new())),
            None => out.last_mut().unwrap().1.push(l),
        }
    }
    out
}

/// A report whose accession is its period.
fn report(report: Report, period: &str, sections: &[(Section, Vec<&str>)]) -> ReportText {
    ReportText {
        facts: ReportFacts {
            accession: period.into(),
            report,
            period: period.parse().unwrap(),
            filed: period.parse().unwrap(),
        },
        sections: sections
            .iter()
            .map(|(s, p)| (*s, p.iter().map(|p| p.to_string()).collect()))
            .collect(),
    }
}

fn nvda_q3() -> ReportText {
    fixture!("nvda_10q_20261025", Quarterly, "2026-10-25")
}
fn nvda_q2() -> ReportText {
    fixture!("nvda_10q_20260726", Quarterly, "2026-07-26")
}
fn nvda_q1() -> ReportText {
    fixture!("nvda_10q_20260426", Quarterly, "2026-04-26")
}
fn nvda_10k() -> ReportText {
    fixture!("nvda_10k_20260125", Annual, "2026-01-25")
}

fn texts(runs: &[Run]) -> Vec<&str> {
    runs.iter().map(|r| r.text.as_str()).collect()
}

/// The one unit with `part` in its `now` runs.
fn unit<'a>(b: &'a Brief, part: &str) -> &'a Unit {
    let hits: Vec<&Unit> = b
        .units
        .iter()
        .filter(|u| u.now.iter().any(|r| r.text.contains(part)))
        .collect();
    assert_eq!(hits.len(), 1, "{part}");
    hits[0]
}

fn is_in_now(b: &Brief, part: &str) -> bool {
    b.units
        .iter()
        .any(|u| u.now.iter().any(|r| r.text.contains(part)))
}

/// One paragraph of `mda` in each report.
fn pair(new: (Report, &str, &str), old: (Report, &str, &str), others: &[ReportText]) -> Brief {
    let one = |(r, period, text)| report(r, period, &[(Section::Mda, vec![text])]);
    brief(&one(new), &one(old), others)
}

/// A 10-Q's risk factors are an update list: 145 sentences of Nvidia's third
/// quarter's are not in the second quarter's but stand word for word in the
/// 10-K or the first quarter's (counted by a separate script).
#[test]
fn a_sentence_of_the_older_baseline_is_not_new() {
    let alone = brief(&nvda_q3(), &nvda_q2(), &[]);
    let full = brief(&nvda_q3(), &nvda_q2(), &[nvda_q1(), nvda_10k()]);
    let risks = |b: &Brief| -> usize {
        let new = nvda_q3();
        let of = new.section(Section::Risks).unwrap();
        of.iter()
            .flat_map(|p| sentences(p))
            .filter(|s| is_in_now(b, s))
            .count()
    };
    for known in [
        "We have long manufacturing lead times and build finished products and maintain inventory",
        "In periods of shortages impacting the semiconductor industry and/or limited supply",
    ] {
        assert!(is_in_now(&alone, known), "{known}");
        assert!(!is_in_now(&full, known), "{known}");
    }
    assert!(risks(&alone) >= risks(&full) + 145);
    // Nothing of an update list is ever said to be gone.
    for b in [&alone, &full] {
        let of_risks = |u: &&Unit| u.section == Section::Risks;
        assert!(b.units.iter().filter(of_risks).all(|u| u.gone.is_empty()));
    }
}

/// Every case Nvidia names for the first time in its third quarter.
#[test]
fn new_lawsuits_in_the_notes_are_in_the_brief() {
    let b = brief(&nvda_q3(), &nvda_q2(), &[nvda_q1(), nvda_10k()]);
    for case in [
        "Vanegas v. Huang, et al.",
        "Schnipper v. Huang, et al.",
        "Lynn v. NVIDIA Corporation, et al.",
        "Jennis v. Huang, et al.",
        "Arrington et al. v. Huang, et al.",
        "Sherrill v. Huang, et al.",
    ] {
        let u = unit(&b, case);
        assert_eq!((u.section, u.kind), (Section::Notes, Kind::New), "{case}");
    }
    let whole = nvda_q3();
    let jennis = whole.section(Section::Notes).unwrap()[8].as_str();
    assert!(jennis.starts_with("On December 4, 2026,"));
    assert_eq!(texts(&unit(&b, "Jennis v. Huang").now), [jennis]);
    // Known by their whole paragraph as legal matters: before the risks.
    let first_risk = b.units.iter().find(|u| u.section == Section::Risks);
    assert!(unit(&b, "Vanegas v. Huang").id < first_risk.unwrap().id);
    assert!(unit(&b, "Sherrill v. Huang").id < first_risk.unwrap().id);
    // "Government entities, including the SEC, ... are investigating matters
    // related to Megaspeed": a government matter without the noun.
    let government = b.units.iter().find(|u| {
        let is_it = |r: &Run| r.text.starts_with("Government entities,");
        u.section == Section::Notes && u.now.iter().any(is_it)
    });
    assert!(government.unwrap().id < first_risk.unwrap().id);
    // One sentence of these paragraphs is an older case's, reworded.
    for case in ["Kistenmacher v. NVIDIA", "Lee v. NVIDIA"] {
        let u = unit(&b, case);
        assert_eq!((u.section, u.kind), (Section::Notes, Kind::Changed));
        assert_eq!(u.earlier.len(), 1);
        assert!(u.earlier[0]
            .text
            .starts_with("Plaintiffs sought class cert"));
    }
}

#[test]
fn a_conclusion_turned_round_is_a_changed_unit_with_both_wordings() {
    let b = brief(&nvda_q3(), &nvda_q2(), &[nvda_q1(), nvda_10k()]);
    let u = unit(&b, "were not effective to provide reasonable assurance");
    assert_eq!(u.id, 1);
    assert_eq!((u.section, u.kind), (Section::Controls, Kind::Changed));
    assert_eq!(u.earlier.len(), 1);
    assert!(u.earlier[0]
        .text
        .starts_with("Based on their evaluation as of July 26, 2026, our management,"));
    assert!(u.earlier[0].text.contains("were effective to provide"));
    assert_eq!(u.earlier[0].from, None);
}

/// The petition of April 8, 2026 is in the first quarter's report and gone
/// from the second's; the rest of the paragraph stands.
#[test]
fn a_paragraph_that_only_lost_a_sentence_is_a_changed_unit() {
    let b = brief(&nvda_q2(), &nvda_q1(), &[nvda_10k()]);
    let u = b
        .units
        .iter()
        .find(|u| u.gone.iter().any(|r| r.text.contains("April 8, 2026")))
        .unwrap();
    assert_eq!((u.section, u.kind), (Section::Notes, Kind::Changed));
    assert_eq!(texts(&u.now), [""; 0]);
    assert_eq!(texts(&u.earlier), [""; 0]);
    assert_eq!(
        texts(&u.gone),
        [
            "On April 8, 2026, NVIDIA filed a petition with the Ninth Circuit for permission to \
          appeal the district court’s order pursuant to Federal Rule of Civil Procedure 23(f)."
        ]
    );
    // Which case it is, and what stood before it.
    assert!(u
        .context
        .as_ref()
        .unwrap()
        .starts_with("The plaintiffs in the putative securities class action lawsuit, captioned"));
    let after = u.gone[0].after.as_ref().unwrap();
    assert!(after.starts_with("On March 25, 2026, the district court granted plaintiffs’"));
    assert!(after.chars().count() <= CONTEXT_MAX_CHARS);
}

#[test]
fn nothing_is_removed_when_the_two_reports_are_of_different_kinds() {
    let b = brief(&nvda_q1(), &nvda_10k(), &[]);
    assert!(!b.like_for_like);
    assert!(!b.units.is_empty());
    assert!(b
        .units
        .iter()
        .all(|u| u.gone.is_empty() && u.kind != Kind::Removed));
}

/// "since January 25, 2026", the quarter's own dates and Tesla's one-line
/// sections: nothing changed.
#[test]
fn re_dated_boilerplate_makes_no_unit() {
    let nvda = brief(&nvda_q3(), &nvda_q2(), &[nvda_q1(), nvda_10k()]);
    assert!(nvda.units.iter().all(|u| u.section != Section::Legal));
    // "As of July 26, 2026" for "As of April 26, 2026", in the notes.
    let accrued = "there are no accrued contingent liabilities associated with";
    let whole = |r: ReportText| r.section(Section::Notes).unwrap().join(" ");
    assert!(whole(nvda_q2()).contains(&format!("As of July 26, 2026, {accrued}")));
    assert!(whole(nvda_q1()).contains(&format!("As of April 26, 2026, {accrued}")));
    let second = brief(&nvda_q2(), &nvda_q1(), &[nvda_10k()]);
    assert!(!is_in_now(&second, accrued));
    let q3 = fixture!("tsla_10q_20260930", Quarterly, "2026-09-30");
    let q2 = fixture!("tsla_10q_20260630", Quarterly, "2026-06-30");
    let tsla = brief(&q3, &q2, &[]);
    // "as of September 30, 2026" for "as of June 30, 2026".
    assert!(q3.section(Section::Controls).unwrap()[1].contains("as of September 30, 2026"));
    assert!(tsla.units.iter().all(|u| u.section == Section::Mda));
}

/// Tesla writes SI where it wrote AI.
#[test]
fn a_renamed_term_is_reworded_and_not_new_and_removed() {
    let q3 = fixture!("tsla_10q_20260930", Quarterly, "2026-09-30");
    let q2 = fixture!("tsla_10q_20260630", Quarterly, "2026-06-30");
    let b = brief(&q3, &q2, &[]);
    let u = unit(&b, "We are focused on bringing SI into the real world");
    assert_eq!(u.kind, Kind::Changed);
    let whole = |r: &ReportText| r.section(Section::Mda).unwrap()[1].clone();
    assert_eq!(texts(&u.now), [whole(&q3)]);
    let was = whole(&q2);
    assert_eq!(texts(&u.earlier), sentences(&was));
    assert_eq!(u.earlier.len(), 2);
    assert_eq!((texts(&u.gone), &u.context), (vec![], &None));
}

/// Tesla's warranty terms from "10 to 25 years" to "1 to 25 years".
#[test]
fn a_changed_term_is_a_figures_unit_beside_its_earlier_form() {
    let b = brief(
        &fixture!("tsla_10k_20251231", Annual, "2025-12-31"),
        &fixture!("tsla_10k_20241231", Annual, "2024-12-31"),
        &[],
    );
    let u = unit(&b, "periods typically between 1 to 25 years.");
    assert_eq!(u.kind, Kind::Figures);
    assert_eq!(u.earlier.len(), 1);
    assert!(u.earlier[0]
        .text
        .ends_with("periods typically between 10 to 25 years."));
    // The other change in the paragraph is one reworded sentence.
    assert_eq!(b.units.len(), 2);
    let u = unit(&b, "as these service costs are expensed as incurred.");
    assert_eq!((u.kind, u.earlier.len()), (Kind::Changed, 1));
}

/// Nvidia's staff in Israel, "approximately 6,000" in the 10-K; the first
/// two quarters do not repeat the paragraph.
#[test]
fn an_earlier_form_from_an_older_report_says_which() {
    let b = brief(&nvda_q3(), &nvda_q2(), &[nvda_q1(), nvda_10k()]);
    let u = b
        .units
        .iter()
        .find(|u| {
            u.kind == Kind::Figures && u.now[0].text.contains("our approximately 6,600 employees")
        })
        .unwrap();
    assert_eq!(u.section, Section::Risks);
    assert!(u.earlier[0]
        .text
        .contains("our approximately 6,000 employees"));
    assert_eq!(u.earlier[0].from.as_deref(), Some("2026-01-25"));
}

/// Meta gives its legal matters in Item 3 and again in the notes.
#[test]
fn a_legal_matter_repeated_in_the_notes_is_one_unit() {
    let new = fixture!("meta_10k_20251231", Annual, "2025-12-31");
    let old = fixture!("meta_10k_20241231", Annual, "2024-12-31");
    // The paragraphs of both places, and they are the same.
    let (legal, notes) = (new.section(Section::Legal), new.section(Section::Notes));
    assert_eq!(legal.unwrap()[1..3], notes.unwrap()[1..3]);
    let b = brief(&new, &old, &[]);
    let of = |s: Section| b.units.iter().filter(move |u| u.section == s).count();
    assert!(of(Section::Legal) >= 2);
    assert_eq!(of(Section::Notes), 0);

    // Without Item 3 the notes' are the units.
    let notes_only = |mut r: ReportText| {
        r.sections.retain(|(s, _)| *s == Section::Notes);
        r
    };
    let b = brief(&notes_only(new), &notes_only(old), &[]);
    assert!(b.units.len() >= 2);
}

/// The whole paragraph decides, in whichever report it stands.
#[test]
fn the_legal_notes_are_told_apart_from_the_others() {
    let stayed = "A former supplier filed a lawsuit against us in Tarrow. ";
    let changed = format!("{stayed}The hearing is now set for next autumn.");
    let earlier = format!("{stayed}Nobody has told our counsel when judges will meet.");
    let lost = "Our Calder warehouse holds dyed yarn for three mills.";
    let lost_more = format!("{lost} A plaintiff wants the rent of that building repaid.");
    let q = |period, legal: &[(Section, Vec<&str>)]| report(Report::Quarterly, period, legal);
    let new = q(
        "2026-07-26",
        &[
            (
                Section::Legal,
                vec!["A jury will hear the case over our Ostrow mill."],
            ),
            (
                Section::Risks,
                vec!["Bad weather may close the port that we ship from."],
            ),
            (
                Section::Notes,
                vec![&changed, lost, "Leases of looms are carried at their cost."],
            ),
        ],
    );
    let old = q(
        "2026-04-26",
        &[
            (Section::Legal, vec!["None."]),
            (Section::Risks, vec!["None."]),
            (
                Section::Notes,
                vec![
                    &earlier,
                    &lost_more,
                    "The subpoena from Halvorsen was withdrawn.",
                ],
            ),
        ],
    );
    let b = brief(&new, &old, &[]);
    let legal = legal_notes(&new, &old, &[]);
    let is_legal_note = |part: &str| {
        let is_it = |u: &&Unit| u.now.iter().chain(&u.gone).any(|r| r.text.contains(part));
        let u = b
            .units
            .iter()
            .find(is_it)
            .unwrap_or_else(|| panic!("{part}"));
        legal.contains(&u.id)
    };
    // The changed sentence has no legal word; its paragraph has.
    assert!(is_legal_note("The hearing is now set"));
    assert!(is_legal_note("The subpoena from Halvorsen"));
    // The new report's paragraph decides, and it has none.
    assert!(!is_legal_note("A plaintiff wants the rent"));
    assert!(!is_legal_note("Leases of looms"));
    // Legal, and not in the notes.
    assert!(!is_legal_note("A jury will hear"));
    assert_eq!(legal.len(), 2);
}

#[test]
fn sentences_end_at_a_mark_before_a_capital_and_not_after_an_abbreviation() {
    let split = |p| sentences(p);
    assert_eq!(
        split(
            "In Smith v. Tesla, Inc. et al. the court ruled on U.S. Patent No. 7 in Sept. 2025. \
             Did it end? “Yes.” (See Note 3.) That was J. Doe’s case."
        ),
        [
            "In Smith v. Tesla, Inc. et al. the court ruled on U.S. Patent No. 7 in Sept. 2025.",
            "Did it end?",
            "“Yes.”",
            "(See Note 3.)",
            "That was J. Doe’s case.",
        ]
    );
    assert_eq!(
        split("It rose by 1.5 points. and fell"),
        ["It rose by 1.5 points. and fell"]
    );
}

/// Case names as Nvidia's, Meta's and Tesla's reports write them.
#[test]
fn a_case_name_does_not_end_a_sentence() {
    for one in [
        "On November 25, 2026, a putative securities class action lawsuit was filed in the \
         Superior Court of the State of California, County of Santa Clara, captioned Lynn v. \
         NVIDIA Corporation, et al. (Case No. 26CV509582), naming NVIDIA, Mr. Huang and Colette \
         Kress as defendants.",
        "In re Meta Pixel Tax Filing Cases; Frasco v. Flo Health, Inc.; Doe v. Hey Favor, Inc. \
         et al.; Doe v. GoodRx Holdings, Inc. et al. in the U.S. District Court for the Northern \
         District of California; and Rickwalder, et al. v. Meta Platforms, Inc. in the Santa \
         Clara County Superior Court).",
        "The action captioned Tornetta v. Elon Musk et al., C.A. No. 2018-0408-KSJM (Del. Ch.), \
         or any pending or future appeal, including In re Tesla, Inc. Derivative Litigation, \
         Nos. 10, 2025, 11, 2025 (Del.) (a “Tornetta Decision Event”).",
        "It seeks unspecified damages (Ohio Pub. Empl. Ret. Sys. v. Meta Platforms, Inc.).",
    ] {
        assert_eq!(sentences(one), [one]);
    }
}

#[test]
fn a_masked_key_has_a_sign_for_each_figure_month_ordinal_and_length() {
    let k = keyed("In the third quarter and nine months ended Oct 25, 2026, $1,234.5 was paid.");
    assert_eq!(
        k.key,
        "in the third quarter and nine months ended oct 25 2026 1 234 5 was paid"
    );
    assert_eq!(
        k.masked,
        "in the # quarter and # months ended oct # # # was paid"
    );
    let k = keyed("The first payment is due in May, see Note 12.");
    assert_eq!(k.masked, "the first payment is due in # see note #");
    assert_eq!(k.items, [Item::Month("May"), Item::Reference("12")]);
}

/// Rule 3's calendar, a line each: third quarter of 2026 against the second.
#[test]
fn only_the_calendar_explains_a_different_figure() {
    use Report::{Annual, Quarterly};
    let annual = || {
        report(
            Annual,
            "2025-12-31",
            &[(Section::Mda, vec!["Nothing here."])],
        )
    };
    let quarters = |new, old| {
        let b = pair(
            (Quarterly, "2026-09-30", new),
            (Quarterly, "2026-06-30", old),
            &[annual()],
        );
        b.units.iter().map(|u| u.kind).collect::<Vec<_>>()
    };
    for (new, old) in [
        (
            "We had no debt at September 30, 2026.",
            "We had no debt at June 30, 2026.",
        ),
        (
            "The third quarter was typical of a year.",
            "The second quarter was typical of a year.",
        ),
        (
            "In the nine months ended then we grew.",
            "In the six months ended then we grew.",
        ),
        (
            "Leases are described in Note 12 below.",
            "Leases are described in Note 9 below.",
        ),
    ] {
        assert_eq!(quarters(new, old), [], "{new}");
    }
    for (new, old) in [
        (
            "We have 6,600 employees in the region.",
            "We have 6,000 employees in the region.",
        ),
        (
            "The lease begins in the fourth quarter.",
            "The lease begins in the third quarter.",
        ),
        (
            "The plan ends on December 7, 2026.",
            "The plan ends on October 7, 2026.",
        ),
        // The two periods end in one year, so no year may move.
        (
            "The credit expires in the year 2036.",
            "The credit expires in the year 2035.",
        ),
    ] {
        assert_eq!(quarters(new, old), [Kind::Figures], "{new}");
    }

    // Nvidia's quarters end on different days of the month.
    let days = |new: &str, old: &str| {
        let b = pair(
            (Quarterly, "2026-10-25", new),
            (Quarterly, "2026-07-26", old),
            &[],
        );
        b.units.len()
    };
    let debt = |day| format!("We had no debt at {day}, 2026.");
    assert_eq!(days(&debt("October 25"), &debt("July 26")), 0);
    assert_eq!(days(&debt("October 26"), &debt("July 26")), 0);
    assert_eq!(days(&debt("October 24"), &debt("July 26")), 1);

    // An amount is no day.
    let amount = |n| format!("We bought back ${n} million of shares in the period.");
    let b = pair(
        (Quarterly, "2026-10-31", &amount(31)),
        (Quarterly, "2026-07-30", &amount(30)),
        &[],
    );
    assert_eq!(texts(&unit(&b, "$31 million").earlier), [amount(30)]);

    let years = |new, old| {
        let b = pair(
            (Annual, "2025-12-31", new),
            (Annual, "2024-12-31", old),
            &[],
        );
        b.units.len()
    };
    assert_eq!(
        years(
            "Sales rose in 2025 from 2024.",
            "Sales rose in 2024 from 2023."
        ),
        0
    );
    assert_eq!(
        years(
            "We expect more of it in 2026.",
            "We expect more of it in 2025."
        ),
        0
    );
    assert_eq!(
        years(
            "We expect more of it in 2027.",
            "We expect more of it in 2026."
        ),
        1
    );
    assert_eq!(
        years(
            "Sales rose in 2025 from 2022.",
            "Sales rose in 2024 from 2023."
        ),
        1
    );
}

/// Which quarter a 10-Q is for is counted from the last 10-K; without it no
/// ordinal is the report's own.
#[test]
fn a_quarter_is_not_forgiven_without_the_annual_report() {
    let new = (
        Report::Quarterly,
        "2026-09-30",
        "The third quarter was typical of a year.",
    );
    let old = (
        Report::Quarterly,
        "2026-06-30",
        "The second quarter was typical of a year.",
    );
    let b = pair(new, old, &[]);
    assert_eq!(b.units.len(), 1);
    assert_eq!(b.units[0].kind, Kind::Figures);
}

#[test]
fn an_earlier_wording_is_looked_for_in_the_older_reports_too() {
    let now = "We may be unable to hire enough skilled engineers for our new plants.";
    let was = "We may be unable to hire enough skilled engineers for our plants.";
    let older = |period| report(Report::Quarterly, period, &[(Section::Mda, vec![was])]);
    let b = pair(
        (Report::Quarterly, "2026-09-30", now),
        (Report::Quarterly, "2026-06-30", "Sales were flat."),
        &[older("2026-03-31"), older("2025-12-31")],
    );
    let u = unit(&b, now);
    assert_eq!(u.kind, Kind::Changed);
    assert_eq!(texts(&u.earlier), [was]);
    assert_eq!(u.earlier[0].from.as_deref(), Some("2026-03-31"));
    // The previous report's own sentence has no successor.
    let gone = b.units.iter().find(|u| u.kind == Kind::Removed).unwrap();
    assert_eq!(texts(&gone.gone), ["Sales were flat."]);
}

#[test]
fn an_item_of_a_list_carries_the_line_that_opens_the_list() {
    let lead = "Our results may be hurt by many things. Among them are:";
    let paragraphs = |last| vec![lead, "• a shortage of parts;", last];
    let of = |period, last| {
        report(
            Report::Quarterly,
            period,
            &[(Section::Risks, paragraphs(last))],
        )
    };
    let b = brief(
        &of("2026-09-30", "• a strike at one of our plants."),
        &of("2026-06-30", "• a flood."),
        &[],
    );
    let u = unit(&b, "a strike at one of our plants");
    assert_eq!(u.kind, Kind::New);
    assert_eq!(u.context.as_deref(), Some("Among them are:"));
}

/// `n` distinct words that no other `tag` shares.
fn words(tag: &str, n: usize) -> String {
    let letter = |i: usize| char::from(b'a' + (i % 26) as u8);
    (0..n)
        .map(|i| {
            let (a, b, c) = (letter(i), letter(i / 26), letter(i / 676));
            format!("{tag}{a}{b}{c} ")
        })
        .collect()
}

/// A sentence of about 5,000 characters that shares no word with another
/// `tag`'s.
fn long(tag: &str) -> String {
    let mut s = words(tag, 4_990 / (tag.len() + 4));
    s.replace_range(..1, &s[..1].to_uppercase());
    format!("{}.", s.trim_end())
}

#[test]
fn the_ceiling_takes_the_parts_in_order_and_says_what_it_left() {
    let tags = |s: &str, n: usize| -> Vec<String> {
        (0..n)
            .map(|i| long(&format!("{s}{}", char::from(b'a' + i as u8))))
            .collect()
    };
    let lawsuit = format!("A lawsuit was filed. {}", long("suit"));
    let (risks, mda, notes) = (tags("risk", 12), tags("mda", 23), tags("note", 10));
    let mut in_notes: Vec<&str> = notes.iter().map(String::as_str).collect();
    in_notes.push(&lawsuit);
    fn all(p: &[String]) -> Vec<&str> {
        p.iter().map(String::as_str).collect()
    }
    let new = report(
        Report::Quarterly,
        "2026-09-30",
        &[
            (Section::Mda, all(&mda)),
            (Section::Risks, all(&risks)),
            (Section::Notes, in_notes),
        ],
    );
    let none = vec!["Nothing of note happened."];
    let old = report(
        Report::Quarterly,
        "2026-06-30",
        &[
            (Section::Mda, none.clone()),
            (Section::Risks, none.clone()),
            (Section::Notes, none),
        ],
    );
    let b = brief(&new, &old, &[]);
    let sizes: usize = b.units.iter().map(Unit::sent_chars).sum();
    assert_eq!(b.chars as usize, sizes);
    assert!(sizes <= BRIEF_MAX_CHARS);
    assert!(b
        .units
        .iter()
        .enumerate()
        .all(|(i, u)| u.id as usize == i + 1));

    // A unit of one run takes 91 characters around its text: a risk and a
    // general note are 5,077, one of the discussion 5,075, the lawsuit 5,096
    // and a short sentence that is gone 116. The first pass takes the
    // lawsuit, then 7 risks and 7 of the discussion (at most 40,000 a part)
    // and the discussion's sentence that is gone.
    let order: Vec<Section> = b.units.iter().map(|u| u.section).collect();
    assert!(b.units[0].now[0].text.starts_with("A lawsuit was filed."));
    assert_eq!(order[1..8], [Section::Risks; 7]);
    assert_eq!(order[8..16], [Section::Mda; 8]);
    assert_eq!(b.units[15].kind, Kind::Removed);
    // The second takes the other 5 risks and 15 of the discussion's 16; of
    // the general notes only the sentence that is gone still fits.
    assert_eq!(order[16..21], [Section::Risks; 5]);
    assert_eq!(order[21..36], [Section::Mda; 15]);
    assert_eq!(order[36..], [Section::Notes]);
    assert_eq!(b.units[36].kind, Kind::Removed);
    assert_eq!(sizes, 5_096 + 12 * 5_077 + 22 * 5_075 + 2 * 116);
    let mut expected = vec![(Section::Mda, 1, 5_075), (Section::Notes, 10, 50_770)];
    expected.sort_by_key(|l| Section::ALL.iter().position(|s| *s == l.0));
    assert_eq!(left_out(&b), expected);
    assert_eq!((b.left_out.units, b.left_out.chars), (11, 55_845));
}

/// What the brief left out: (section, units, characters).
fn left_out(b: &Brief) -> Vec<(Section, u32, u32)> {
    let of = &b.left_out.sections;
    of.iter().map(|l| (l.section, l.units, l.chars)).collect()
}

/// Five lists of 40,000 characters and more would leave a changed figure no
/// room.
#[test]
fn figures_have_a_share_of_a_full_brief() {
    let filler = |tag: &str| -> Vec<String> {
        (0..9)
            .map(|i| long(&format!("{tag}{}", char::from(b'a' + i as u8))))
            .collect()
    };
    // Too long for what the first pass leaves, not for the second.
    let short = format!("Newly {}set up.", words("mid", 180));
    let mut mda = filler("mdaa");
    mda[8] = short.clone();
    let parts = [
        (Section::Controls, filler("cont")),
        (Section::Legal, filler("lega")),
        (Section::Risks, filler("risk")),
        (Section::Other, filler("othe")),
        (Section::Mda, mda),
    ];
    // 40 sentences of 500 characters whose count of plants changes.
    let counted = |plants: &str| -> Vec<String> {
        (0..40)
            .map(|i| {
                let tag = format!(
                    "fig{}{}",
                    char::from(b'a' + i / 26),
                    char::from(b'a' + i % 26)
                );
                format!("In {}we ran {plants} plants.", words(&tag, 52))
            })
            .collect()
    };
    let of = |period, plants: &str, with: bool| {
        let mut r = report(Report::Quarterly, period, &[]);
        for (s, p) in &parts {
            let p = if with {
                p.clone()
            } else {
                vec!["Nothing.".into()]
            };
            r.sections.push((*s, p));
        }
        r.sections.push((Section::Market, counted(plants)));
        r
    };
    let b = brief(
        &of("2026-09-30", "14", true),
        &of("2026-06-30", "12", false),
        &[],
    );
    let of_kind = |k: Kind| b.units.iter().filter(move |u| u.kind == k);
    let is_figures: Vec<bool> = b.units.iter().map(|u| u.kind == Kind::Figures).collect();
    let figures: Vec<&Unit> = of_kind(Kind::Figures).collect();
    // `now` and `earlier`, 2 x 488 characters, with 50 for the unit and 41
    // around each.
    assert_eq!(figures[0].sent_chars(), 1_108);
    assert!(figures[0].now[0].text.ends_with("we ran 14 plants."));
    assert!(figures[0].earlier[0].text.ends_with("we ran 12 plants."));
    // The first pass stops at 164,000: 7 fillers of 5,077 characters from
    // each of four parts, 4 from the discussion, and four short sentences
    // that are gone (never one of the risks). Then 14 figures in the share of
    // 16,000, and in what is left the discussion's sentence of 1,273.
    let order = [vec![false; 32 + 4], vec![true; 14], vec![false]];
    assert_eq!(is_figures, order.concat());
    assert_eq!(texts(&b.units[50].now), [short]);
    assert_eq!(b.chars, 32 * 5_077 + 4 * 99 + 14 * 1_108 + 1_364);
    assert!(left_out(&b).contains(&(Section::Market, 26, 26 * 1_108)));
}

/// The two real changes of a count and a term, when new general notes would
/// fill the brief on their own: 40 of about 5,000 characters, then 90 of
/// about 100 for the gap the long ones leave.
#[test]
fn the_staff_count_and_the_warranty_term_get_into_a_full_brief() {
    let crowd = |mut r: ReportText, notes: Vec<String>| {
        match r.sections.iter_mut().find(|(s, _)| *s == Section::Notes) {
            Some((_, p)) => p.extend(notes),
            None => r.sections.push((Section::Notes, notes)),
        }
        r
    };
    let filler = || -> Vec<String> {
        let letter = |i: u8| char::from(b'a' + i);
        (0..40)
            .map(|i| long(&format!("not{}{}", letter(i / 26), letter(i % 26))))
            .chain((0..90).map(|i| {
                let tag = format!("gap{}{}", letter(i / 26), letter(i % 26));
                format!("The {}end.", words(&tag, 10))
            }))
            .collect()
    };
    let none = || vec!["Nothing of note happened.".to_string()];
    let staff = brief(
        &crowd(nvda_q3(), filler()),
        &crowd(nvda_q2(), none()),
        &[nvda_q1(), nvda_10k()],
    );
    let warranty = brief(
        &crowd(
            fixture!("tsla_10k_20251231", Annual, "2025-12-31"),
            filler(),
        ),
        &crowd(fixture!("tsla_10k_20241231", Annual, "2024-12-31"), none()),
        &[],
    );
    for (b, now, was) in [
        (
            &staff,
            "approximately 6,600 employees",
            "approximately 6,000 employees",
        ),
        (&warranty, "between 1 to 25 years", "between 10 to 25 years"),
    ] {
        assert!(b.left_out.units > 0, "the brief is not full");
        let of_it = |u: &&Unit| u.kind == Kind::Figures && u.now[0].text.contains(now);
        let u = b.units.iter().find(of_it).expect(now);
        assert!(u.earlier[0].text.contains(was));
    }
}

/// A sentence given twice before and three times now.
#[test]
fn an_earlier_form_is_shown_once() {
    let of = |period, counts: &[u32]| {
        let p: Vec<String> = counts
            .iter()
            .map(|n| format!("We expect to open {n} plants there."))
            .collect();
        let p = p.iter().map(String::as_str).collect();
        report(Report::Quarterly, period, &[(Section::Mda, p)])
    };
    let b = brief(
        &of("2026-09-30", &[31, 32, 33]),
        &of("2026-06-30", &[21, 22]),
        &[of("2026-03-31", &[11, 12, 13])],
    );
    let earlier: Vec<&str> = b
        .units
        .iter()
        .flat_map(|u| texts(&u.earlier))
        .map(|t| &t[18..20])
        .collect();
    assert_eq!(earlier, ["21", "22"]);
    assert_eq!(b.units.len(), 3);
}

/// The caller's order of the older reports does not matter.
#[test]
fn the_older_reports_are_taken_newest_first() {
    let b = |others: &[ReportText]| brief(&nvda_q3(), &nvda_q2(), others);
    let one = b(&[nvda_q1(), nvda_10k()]);
    assert_eq!(one, b(&[nvda_10k(), nvda_q1()]));
    let others: Vec<&str> = one.others.iter().map(|f| f.accession.as_str()).collect();
    assert_eq!(others, ["2026-04-26", "2026-01-25"]);
}

/// A sentence that is still there was not replaced by the one beside it.
#[test]
fn a_standing_sentence_of_an_older_report_is_no_earlier_wording() {
    let stands = "We may be unable to hire enough skilled engineers for our plants.";
    let added = "We may be unable to hire enough skilled engineers for our new plants.";
    let of = |period, p: Vec<&str>| report(Report::Quarterly, period, &[(Section::Mda, p)]);
    let b = brief(
        &of("2026-09-30", vec![stands, added]),
        &of("2026-06-30", vec!["Sales were flat."]),
        &[of("2026-03-31", vec![stands])],
    );
    let u = unit(&b, added);
    assert_eq!((u.kind, u.earlier.len()), (Kind::New, 0));
}

#[test]
fn a_barely_changed_unit_comes_after_the_others_of_its_part() {
    let twenty = "one alpha beta gamma delta epsilon zeta eta theta iota kappa lambda mu nu xi \
                  omicron pi rho sigma tau";
    let s = |head: &str, tail: &str| format!("{head} {twenty} {tail}.");
    let of = |period, p: [String; 3]| {
        let p: Vec<&str> = p.iter().map(String::as_str).collect();
        report(Report::Quarterly, period, &[(Section::Mda, p)])
    };
    let b = brief(
        &of(
            "2026-09-30",
            [
                s("Plants", "ran well"),
                s("Offices", "did not close"),
                "Everything else in this paragraph is new to us.".into(),
            ],
        ),
        &of(
            "2026-06-30",
            [
                s("Plants", "ran"),
                s("Offices", "did close"),
                "Something quite unlike it stood here before.".into(),
            ],
        ),
        &[],
    );
    let firsts: Vec<&str> = b
        .units
        .iter()
        .flat_map(|u| u.now.iter().chain(&u.gone))
        .map(|r| r.text.split(' ').next().unwrap())
        .collect();
    // "not" is one word of 24 and still no light change.
    assert_eq!(firsts, ["Offices", "Everything", "Plants", "Something"]);
}

#[test]
fn a_long_run_is_cut_at_a_sentence_end() {
    let (a, b) = (long("run"), long("walk"));
    let of = |period, p: &str| report(Report::Quarterly, period, &[(Section::Other, vec![p])]);
    let whole = format!("{a} {b}");
    let brief = brief(
        &of("2026-09-30", &whole),
        &of("2026-06-30", "Nothing to say."),
        &[],
    );
    let u = &brief.units[0];
    assert!(whole.chars().count() > RUN_MAX_CHARS);
    assert_eq!((texts(&u.now), u.cut), (vec![a.as_str()], true));
    // The cut sentence is counted, and is no unit of its own.
    let dropped = b.chars().count() as u32;
    assert_eq!(left_out(&brief), [(Section::Other, 0, dropped)]);
    assert_eq!((brief.left_out.units, brief.left_out.chars), (0, dropped));
}

/// The second of two long sentences is a rewording, and the cut drops it.
#[test]
fn a_sentence_cut_away_has_no_earlier_wording() {
    let (a, old) = (long("run"), long("walk"));
    let new = old.replace("walkbaa", "strolled");
    assert_ne!(new, old);
    let of = |period, p: &str| report(Report::Quarterly, period, &[(Section::Other, vec![p])]);
    let b = brief(
        &of("2026-09-30", &format!("{a} {new}")),
        &of("2026-06-30", &old),
        &[],
    );
    let u = &b.units[0];
    assert_eq!((b.units.len(), u.kind), (1, Kind::Changed));
    assert_eq!(texts(&u.now), [a.as_str()]);
    assert_eq!((u.earlier.len(), u.gone.len()), (0, 0));
    assert_eq!(b.left_out.chars as usize, new.chars().count());
}

#[test]
fn a_section_missing_on_one_side_is_not_compared() {
    let mut old = nvda_q2();
    old.sections.retain(|(s, _)| *s != Section::Controls);
    let b = brief(&nvda_q3(), &old, &[nvda_q1(), nvda_10k()]);
    // The fixtures have no `other`, `mda` and `market`.
    assert_eq!(
        b.missing.iter().copied().collect::<HashSet<_>>(),
        HashSet::from([
            Section::Controls,
            Section::Other,
            Section::Mda,
            Section::Market
        ])
    );
    assert!(b.units.iter().all(|u| u.section != Section::Controls));
    assert_eq!(b.baseline_missing, [] as [&str; 0]);

    // One missing from an older report is still compared, and named.
    let mut q1 = nvda_q1();
    q1.sections
        .retain(|(s, _)| !matches!(s, Section::Controls | Section::Risks));
    let mut annual = nvda_10k();
    annual.sections.retain(|(s, _)| *s != Section::Legal);
    // Newest first, whatever order they are given in.
    let b = brief(&nvda_q3(), &old, &[annual.clone(), q1.clone()]);
    assert_eq!(
        b.baseline_missing,
        ["2026-04-26: risks", "2026-01-25: legal"]
    );
    assert_eq!(b, brief(&nvda_q3(), &old, &[q1, annual]));
    assert!(b.units.iter().any(|u| u.section == Section::Risks));
}

#[test]
fn the_same_reports_give_the_same_bytes() {
    let json = || {
        let b = brief(&nvda_q3(), &nvda_q2(), &[nvda_q1(), nvda_10k()]);
        serde_json::to_string(&b).unwrap()
    };
    assert_eq!(json(), json());
    // A report against itself has nothing to say.
    let b = brief(&nvda_q3(), &nvda_q3(), &[]);
    assert_eq!((b.units.len(), b.chars, b.left_out.units), (0, 0, 0));
}

/// Nvidia's third quarter: "Q." ends the sentence before, so the next one is
/// the same whether or not the pointer to the note stands before it.
#[test]
fn a_form_s_letter_ends_a_sentence() {
    let pointer =
        "Refer to Note 10 of the Notes to Condensed Consolidated Financial Statements in \
                   Part I, Item 1 of this Quarterly Report on Form 10-Q.";
    let expect = "We expect our large cloud service provider customers and investment-grade \
                  enterprises to continue to secure land, power, and shell commitments \
                  independently.";
    let both = format!("{pointer} {expect}");
    assert_eq!(sentences(&both), [pointer, expect]);
    let filed =
        "It was filed on Form 10-K. J. Smith of the U.S. Treasury and R.&D. Partners signed.";
    assert_eq!(
        sentences(filed),
        [
            "It was filed on Form 10-K.",
            "J. Smith of the U.S. Treasury and R.&D. Partners signed."
        ]
    );
    let b = pair(
        (Report::Quarterly, "2026-10-25", expect),
        (Report::Quarterly, "2026-07-26", &both),
        &[],
    );
    assert_eq!(b.units.len(), 1);
    assert_eq!(texts(&b.units[0].gone), [pointer]);
}

/// Sentences of Meta's and Nvidia's annual reports and of Nvidia's quarterly
/// ones that were only extended, or cut short: too little overlap, and yet
/// one is the other's earlier wording.
#[test]
fn a_sentence_extended_or_cut_short_is_reworded() {
    let appeal = "On October 14, 2024, plaintiffs filed their notice of appeal.";
    let argued = "On October 14, 2024, plaintiffs filed their notice of appeal and oral argument \
                  was held on January 6, 2026.";
    let data =
        "Our AI initiatives also depend on our access to data to effectively train our models.";
    let more_data =
        "Our AI initiatives also depend on our access to data to effectively train our \
                     models, which is subject to risks related to the availability or costs of \
                     data, regulatory or other legal developments, or other factors, as well as \
                     our ability to attract and retain specialized personnel.";
    let pillar = "A number of countries in which we conduct business have enacted, or are in the \
                  process of enacting, elements of the Pillar Two rules.";
    let more_pillar = "A number of countries in which we conduct business have enacted, or are in \
                       the process of enacting, elements of the Pillar Two rules, including the \
                       recently released \"side-by-side\" framework, which provides certain \
                       additional safe harbors and coordination mechanisms.";
    let games = "Additionally, restrictions imposed by the Chinese government on the duration of \
                 gaming activities and access to games may adversely affect our Edge Computing \
                 revenue.";
    let more_games =
        "Additionally, restrictions imposed by the Chinese government on the duration \
                      of gaming activities and access to games may adversely affect our Edge \
                      Computing revenue, and even if we are able to participate in the China data \
                      center compute market, increased oversight of digital platform companies may \
                      adversely affect our Data Center revenue.";
    for (new, old) in [
        (argued, appeal),
        (more_data, data),
        (more_pillar, pillar),
        (games, more_games),
    ] {
        let b = pair(
            (Report::Annual, "2025-12-31", new),
            (Report::Annual, "2024-12-31", old),
            &[],
        );
        assert_eq!(b.units.len(), 1, "{new}");
        let u = &b.units[0];
        assert_eq!((u.kind, u.gone.len()), (Kind::Changed, 0), "{new}");
        assert_eq!((texts(&u.now), texts(&u.earlier)), (vec![new], vec![old]));
    }
    // On word boundaries, and from six words on.
    for (new, old) in [
        (
            "We rely on one plant in Ohioville for the greater part of all that we make there.",
            "We rely on one plant in Ohio.",
        ),
        (
            "Sales fell in all regions as prices rose and as buyers waited for new models.",
            "Sales fell in all regions.",
        ),
    ] {
        let b = pair(
            (Report::Annual, "2025-12-31", new),
            (Report::Annual, "2024-12-31", old),
            &[],
        );
        assert!(b.units.iter().all(|u| u.earlier.is_empty()), "{new}");
    }
}

/// Tesla's notes give one sentence for several accounting standards. The
/// longer one is there in both reports, so nothing takes the short one's
/// place, and its words still stand.
#[test]
fn words_that_still_stand_are_neither_gone_nor_new() {
    let short = "We are currently evaluating the provisions of this ASU.";
    let long = "We are currently evaluating the provisions of this ASU and do not expect this ASU \
                to have a material impact on our consolidated financial statements.";
    let of = |period, p: Vec<&str>| report(Report::Quarterly, period, &[(Section::Notes, p)]);
    let (one, two) = (
        of("2026-09-30", vec![long]),
        of("2026-06-30", vec![long, short]),
    );
    assert_eq!(brief(&one, &two, &[]).units, []);
    let (one, two) = (
        of("2026-09-30", vec![long, short]),
        of("2026-06-30", vec![long]),
    );
    assert_eq!(brief(&one, &two, &[]).units, []);
    // In another section of the older report it does not count as known.
    let elsewhere = report(
        Report::Quarterly,
        "2026-06-30",
        &[
            (Section::Notes, vec!["Nothing of note happened."]),
            (Section::Mda, vec![long]),
        ],
    );
    let new = report(
        Report::Quarterly,
        "2026-09-30",
        &[(Section::Notes, vec![short]), (Section::Mda, vec![long])],
    );
    assert!(is_in_now(&brief(&new, &elsewhere, &[]), short));
}

/// A sentence that moved to an item the previous report does not have.
#[test]
fn a_sentence_that_moved_to_a_section_not_compared_is_not_gone() {
    let moved = "Our chief executive adopted a trading plan for the sale of shares.";
    let stays = "Sales were flat.";
    let new = report(
        Report::Quarterly,
        "2026-09-30",
        &[(Section::Mda, vec![stays]), (Section::Other, vec![moved])],
    );
    let old = report(
        Report::Quarterly,
        "2026-06-30",
        &[(Section::Mda, vec![stays, moved])],
    );
    let b = brief(&new, &old, &[]);
    assert!(b.missing.contains(&Section::Other));
    assert_eq!(b.units, []);
}

/// Tesla's third quarter against its second: each sentence is given for three
/// months and again for nine.
#[test]
fn an_earlier_form_is_of_the_same_kind_of_period() {
    let cost = |sum: &str, share: u32, months: &str, day: &str| {
        format!(
            "Cost of services and other revenue increased {sum}, or {share}%, in the {months} \
             months ended {day}, 2026 as compared to the {months} months ended {day}, 2025."
        )
    };
    let q3 = |sum, share, months| cost(sum, share, months, "September 30");
    let q2 = |sum, share, months| cost(sum, share, months, "June 30");
    let of = |report_, period, p: &[String]| {
        let p = p.iter().map(String::as_str).collect();
        report(report_, period, &[(Section::Mda, p)])
    };
    let annual = of(Report::Annual, "2025-12-31", &["Nothing here.".into()]);
    let (three, nine) = (
        q3("$762 million", 25, "three"),
        q3("$2.68 billion", 31, "nine"),
    );
    let was_nine = q2("$1.92 billion", 35, "six");
    let was_three = q2("$1.05 billion", 37, "three");
    // Whichever stands first.
    let new = of(
        Report::Quarterly,
        "2026-09-30",
        &[nine.clone(), three.clone()],
    );
    let old = [was_three.clone(), was_nine.clone()];
    let b = brief(
        &new,
        &of(Report::Quarterly, "2026-06-30", &old),
        std::slice::from_ref(&annual),
    );
    assert_eq!(texts(&unit(&b, &nine).earlier), [was_nine.as_str()]);
    // Only three months before: no earlier form for the nine.
    let b = brief(
        &new,
        &of(Report::Quarterly, "2026-06-30", &old[..1]),
        &[annual],
    );
    let u = unit(&b, &nine);
    assert_eq!((u.kind, u.earlier.len()), (Kind::Figures, 0));
}

/// Nvidia's annual reports give the goodwill of two year ends each.
#[test]
fn an_earlier_form_is_the_one_a_report_earlier() {
    let of = |day: &str, sum: &str| {
        format!("As of January {day}, the total carrying amount of goodwill was ${sum} billion.")
    };
    let (y26, y25, y24) = (
        of("25, 2026", "20.8"),
        of("26, 2025", "5.2"),
        of("28, 2024", "4.4"),
    );
    let b = pair(
        (Report::Annual, "2026-01-25", &format!("{y26} {y25}")),
        (Report::Annual, "2025-01-26", &format!("{y25} {y24}")),
        &[],
    );
    assert_eq!(b.units.len(), 1);
    assert_eq!(texts(&b.units[0].now), [y26]);
    assert_eq!(texts(&b.units[0].earlier), [y25]);
}

/// Tesla gives the same sentences for its regulatory credits and then for its
/// energy contracts.
#[test]
fn an_earlier_form_is_the_one_whose_paragraph_is_most_alike() {
    let earlier = |b: &Brief, part: &str| texts(&unit(b, part).earlier).join(" ");
    let b = brief(
        &fixture!("credits_tsla_10k_20251231", Annual, "2025-12-31"),
        &fixture!("credits_tsla_10k_20241231", Annual, "2024-12-31"),
        &[],
    );
    // The credits' own sum is now "$841 million", another masked key.
    let energy = earlier(&b, "more than one year was $10.42 billion.");
    assert!(energy.ends_with("was $7.18 billion."), "{energy}");

    let b = brief(
        &fixture!("credits_tsla_10q_20250630", Quarterly, "2025-06-30"),
        &fixture!("credits_tsla_10q_20250331", Quarterly, "2025-03-31"),
        &[],
    );
    for (now, before) in [
        ("was $3.47 billion.", "was $4.58 billion."),
        ("was $10.38 billion.", "was $9.95 billion."),
        ("recognize $5.47 billion in", "recognize $4.71 billion in"),
    ] {
        let earlier = earlier(&b, now);
        assert!(earlier.contains(before), "{now} {earlier}");
    }
}

/// One officer's trading plan, then another's; a motion in one case, then in
/// another. Neither paragraph is the other one a report earlier.
#[test]
fn another_matter_s_date_is_no_earlier_form() {
    let plan = |who: &str, shares: &str, end: &str| {
        format!(
            "On {who}, entered into a trading plan intended to satisfy the affirmative defense \
             conditions of Rule 10b5-1(c) under the Securities Exchange Act of 1934, as amended. \
             The trading plan provides for the sale of an aggregate of {shares} shares of our \
             Class A common stock. The plan will terminate on {end}, subject to early \
             termination for certain specified events set forth in the plan."
        )
    };
    let kimmitt = "August 15, 2025, Robert M. Kimmitt, a member of our board of directors";
    let cox = "May 5, 2025, Christopher K. Cox, our Chief Product Officer";
    let b = pair(
        (
            Report::Quarterly,
            "2025-09-30",
            &plan(kimmitt, "3,500", "April 15, 2026"),
        ),
        (
            Report::Quarterly,
            "2025-06-30",
            &plan(cox, "up to 75,000", "July 31, 2026"),
        ),
        &[],
    );
    let u = unit(&b, "The plan will terminate on April 15, 2026");
    assert_eq!((u.kind, u.earlier.len()), (Kind::Figures, 0));

    let b = pair(
        (
            Report::Quarterly,
            "2026-09-30",
            "On June 4, 2026, a proposed class action was filed in the U.S. District Court for \
             the Northern District of California against Tesla, Inc. and related entities. On \
             September 22, 2026, Tesla moved to dismiss the amended complaint.",
        ),
        (
            Report::Quarterly,
            "2026-06-30",
            "On February 27, 2023, a proposed class action was filed in the U.S. District Court \
             for the Northern District of California against Tesla, Inc., Elon Musk and certain \
             current and former Company executives. On November 6, 2023, Tesla moved to dismiss \
             the amended complaint.",
        ),
        &[],
    );
    let u = unit(&b, "On September 22, 2026, Tesla moved to dismiss");
    assert_eq!((u.kind, u.earlier.len()), (Kind::Figures, 0));
}

/// Nvidia's year ends on another day each year, which the calendar does not
/// explain for the year before last; a trial's date moves. Both paragraphs
/// are the same ones: the first begins alike, the second shares a sentence.
#[test]
fn a_moved_date_in_the_same_paragraph_keeps_its_earlier_form() {
    let balance = |support: &str, dates: &str, sums: &str| {
        format!(
            "(2)Includes customer advances and unearned revenue related to {support}, cloud \
             services, and license and development arrangements. The balance as of {dates} \
             included {sums} of customer advances, respectively."
        )
    };
    let b = pair(
        (
            Report::Annual,
            "2026-01-25",
            &balance(
                "hardware and software support",
                "January 25, 2026 and January 26, 2025",
                "$160 million and $81 million",
            ),
        ),
        (
            Report::Annual,
            "2025-01-26",
            &balance(
                "hardware support, software support",
                "January 26, 2025 and January 28, 2024",
                "$81 million and $233 million",
            ),
        ),
        &[],
    );
    let earlier = texts(&unit(&b, "included $160 million").earlier).join(" ");
    assert!(earlier.contains("included $81 million and $233 million"));

    let trial = |opening: &str, day: &str| {
        format!("{opening} The case was sent back to the trial court. Trial is scheduled to begin on {day}.")
    };
    let b = pair(
        (
            Report::Quarterly,
            "2025-03-31",
            &trial("Several suits are pending.", "July 16, 2025"),
        ),
        (
            Report::Annual,
            "2024-12-31",
            &trial("Beginning in 2018, we were sued.", "April 2, 2025"),
        ),
        &[],
    );
    let earlier = texts(&unit(&b, "July 16, 2025").earlier).join(" ");
    assert_eq!(earlier, "Trial is scheduled to begin on April 2, 2025.");
}

/// Tesla's one line about another standard is contained in the sentence, and
/// its own earlier form is one word away.
#[test]
fn a_nearly_equal_sentence_goes_before_a_contained_one() {
    let short = "Adoption of this ASU can be applied prospectively for reporting periods after \
                 its effective date";
    let long = |follow: &str| {
        format!(
            "{short}; or {follow} a modified transition approach that is based on the status of \
             the respective projects and whether software costs were capitalized before the date \
             of adoption; or retrospectively to any or all prior periods presented in the \
             consolidated financial statements."
        )
    };
    let (now, was) = (long("following"), long("follow"));
    let b = pair(
        (Report::Quarterly, "2026-03-31", &now),
        (Report::Annual, "2025-12-31", &format!("{short}. {was}")),
        &[],
    );
    assert_eq!(texts(&unit(&b, &now).earlier), [was]);
}

/// Meta made one sentence of two. The second old one shares more words with
/// it (63%) than the one it extended (57%).
#[test]
fn an_extended_sentence_keeps_its_own_beginning_as_its_earlier_wording() {
    let was = "Further, we face significant competition from other companies that are developing \
               their own AI features and technologies.";
    let other = "Other companies may develop AI features and technologies that are similar or \
                 superior to our technologies or are more cost-effective to develop and deploy.";
    let now = format!(
        "{}, including competition from AI features and technologies that may be similar or \
         superior to our technologies or more cost-effective to develop and deploy.",
        was.trim_end_matches('.')
    );
    let b = pair(
        (Report::Quarterly, "2025-03-31", &now),
        (Report::Annual, "2024-12-31", &format!("{was} {other}")),
        &[],
    );
    assert_eq!(texts(&unit(&b, &now).earlier), [was]);
}

/// Nvidia added Japan in its 10-Q of April 2025: its next 10-K has that
/// 10-Q's sentence, and the one before is not gone. The other one is.
#[test]
fn a_sentence_that_a_10_q_of_the_year_reworded_is_not_gone_from_the_10_k() {
    let list = |end: &str| {
        format!(
            "Our position in markets relating to AI has led to increased interest in our \
             business from regulators worldwide, including the European Union, the United \
             States, the United Kingdom, {end}."
        )
    };
    let (was, now) = (
        list("South Korea and China"),
        list("South Korea, Japan, and China"),
    );
    let cloud = "NVIDIA DGX Cloud services may not be successful and will take time, \
                 resources, and investment.";
    let of = |r, period, text: String| report(r, period, &[(Section::Risks, vec![&*text])]);
    let b = brief(
        &of(Report::Annual, "2026-01-25", now.clone()),
        &of(Report::Annual, "2025-01-26", format!("{was} {cloud}")),
        &[of(Report::Quarterly, "2025-04-27", now.clone())],
    );
    assert_eq!(b.units.len(), 1);
    assert_eq!(texts(&b.units[0].gone), [cloud]);
    assert!(b.units[0].now.is_empty());
}

/// In a 10-Q the older reports come before the previous one: Meta's went
/// back to the 10-K's sentence, without the Tennessee trial's date.
#[test]
fn a_10_q_that_goes_back_to_older_words_lost_the_newer_ones() {
    let short = "Trials in other state attorneys general cases are currently scheduled or \
                 expected to be scheduled in the second half of 2026 or in 2027";
    let now = format!("{short}.");
    let was = format!(
        "{short}, including the Tennessee Attorney General's case which is scheduled to begin \
         on July 20, 2026."
    );
    let b = pair(
        (Report::Quarterly, "2026-06-30", &now),
        (Report::Quarterly, "2026-03-31", &was),
        &[report(
            Report::Annual,
            "2025-12-31",
            &[(Section::Mda, vec![&*now])],
        )],
    );
    assert_eq!(b.units.len(), 1);
    assert_eq!(texts(&b.units[0].gone), [was]);
}

/// The work of a brief of two made-up reports grows with their size.
fn assert_grows_with_size(paragraphs: impl Fn(usize, usize) -> Vec<String>, size: usize) {
    let run = |n: usize| {
        let of = |period, k| {
            let mut r = report(Report::Quarterly, period, &[]);
            r.sections.push((Section::Notes, paragraphs(n, k)));
            r
        };
        brief(&of("2026-09-30", 1), &of("2026-06-30", 2), &[]);
    };
    crate::work::assert_grows_with_size(run, size);
}

#[test]
fn a_paragraph_of_changed_figures_is_compared_in_one_go() {
    // Two wordings, so that both sizes have more copies of each than are kept.
    let of = |n, k| {
        let of = |i| format!("Plant {}made {} cars.", words("p", i % 2 + 1), i * 10 + k);
        vec![(0..n).map(of).collect::<Vec<_>>().join(" ")]
    };
    assert_grows_with_size(of, 250);
}

#[test]
fn a_paragraph_given_many_times_is_compared_in_one_go() {
    let of = |n, _| vec![format!("We {}sell them.", words("again", 20)); n];
    assert_grows_with_size(of, 300);
}
