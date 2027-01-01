use prebell_core::track::compare::judge::Verdict;
use prebell_core::track::compare::step::{config, CompareCandidate, State};
use prebell_core::track::compare::write::Point;
use serde_json::json;

use super::*;

fn call(usd: f64) -> Call {
    Call {
        cost_usd: usd,
        ..Default::default()
    }
}

fn brief() -> Brief {
    serde_json::from_value(json!({
        "v": 1,
        "new": {"accession": "n", "form": "10-Q", "period": "2026-07-26", "filed": "2026-08-26"},
        "previous": {"accession": "p", "form": "10-Q", "period": "2026-04-26", "filed": "2026-05-20"},
        "like_for_like": true,
        "units": [
            {"id": 1, "section": "legal", "kind": "changed", "context": "Calder <b>sued</b> us.",
             "now": [{"text": "The lawsuit is stayed."}], "earlier": [{"text": "The lawsuit goes on."}]},
            {"id": 2, "section": "risks", "kind": "removed", "gone": [{"text": "We have one supplier."}]}
        ],
        "left_out": {"units": 3, "chars": 900},
        "missing": [], "baseline_missing": [], "chars": 85
    }))
    .unwrap()
}

fn ran() -> Ran {
    let candidate = CompareCandidate {
        accession: "n".into(),
        ticker: "NVDA".into(),
        form: "10-Q".into(),
        filing_date: "2026-08-26".into(),
        ..Default::default()
    };
    let b = brief();
    let was = PointRecord {
        point: Some(Point {
            unit: 2,
            quote: None,
            was: Some("We have one supplier".into()),
            en: "In the previous report, Nvidia said it had two suppliers.".into(),
            zh: "x".into(),
        }),
        kind: Some(Kind::Removed),
        section: Some(Section::Risks),
        refusals: vec![
            "en: a number the was does not have: two".into(),
            "zh: no Chinese".into(),
        ],
        ..Default::default()
    };
    let now = PointRecord {
        point: Some(Point {
            unit: 1,
            quote: Some("The lawsuit is stayed".into()),
            was: Some("The lawsuit goes on".into()),
            en: "Nvidia says the lawsuit is stayed.".into(),
            zh: "y".into(),
        }),
        kind: Some(Kind::Changed),
        section: Some(Section::Legal),
        verdict: Some(Verdict {
            supported: true,
            faithful: true,
            was_fits: Some(true),
            no_change_claim: true,
            no_advice: true,
            no_prediction: true,
            person_attributed: true,
            note: "The passage says it.".into(),
            faults: vec!["supported: words of nowhere".into()],
            not_counted: vec!["supported".into()],
        }),
        passed: true,
        ..Default::default()
    };
    let unusable = PointRecord {
        error: Some("an item without \"zh\"".into()),
        ..Default::default()
    };
    Ran {
        record: Record {
            state: State::Passed,
            points: vec![now, was, unusable],
            ..Record::new(&candidate, Some(&b), &config(None, None, None).unwrap())
        },
        brief: Some(b),
        writer_calls: vec![call(0.10)],
        judge_calls: vec![call(0.02), call(0.01)],
        messages: vec![],
        writer_from: None,
        is_asked_again: false,
    }
}

#[test]
fn every_point_is_shown_with_its_label_and_what_became_of_it() {
    let md = report(&[ran()], &[], 0.5, 2.0);
    let now = "### Point 1: passed\n\n\
        - label: reworded, earlier wording below\n\
        - section: legal, unit 1\n\
        - en: Nvidia says the lawsuit is stayed.\n\
        - zh: y\n\
        - quote: The lawsuit is stayed\n\
        - was: The lawsuit goes on\n\
        - context: Calder &lt;b>sued&lt;/b> us.\n\
        - judge: supported yes, faithful yes, was fits yes, no change claim yes, no advice yes, \
        no prediction yes, person attributed yes. The passage says it.\n  \
        - words at fault: supported: words of nowhere\n  \
        - false without words of the point, not counted: supported\n";
    assert!(md.contains(now), "{md}");
    let was = "### Point 2: not passed\n\n\
        - label: this passage is not in the new report\n\
        - section: risks, unit 2\n\
        - en: In the previous report, Nvidia said it had two suppliers.\n\
        - zh: x\n\
        - was: We have one supplier\n\
        - refused by code:\n  - en: a number the was does not have: two\n  - zh: no Chinese\n";
    assert!(md.contains(was), "{md}");
    assert!(md.contains("### Point 3: not passed\n\n- unusable: an item without \"zh\"\n"));

    let mut left = ran();
    let p = &mut left.record.points[0];
    p.was_left_out = p.point.as_mut().unwrap().was.take();
    let md = report(&[left], &[], 0.5, 2.0);
    let was = "\n- was left out (words of \"gone\"): The lawsuit goes on\n";
    assert!(md.contains(was), "{md}");
}

#[test]
fn the_totals_add_up_points_calls_and_cost() {
    let mut refused = ran();
    refused.record.state = State::Refused;
    refused.record.points[0].passed = false;
    // As the step stores a point the judge's reply passed over, and one
    // whose judge call never came back.
    let mut silent = refused.record.points[0].clone();
    silent.verdict = None;
    let not_judged = silent.clone();
    silent.refusals = vec!["judge: the reply has no verdict for this point".into()];
    refused.record.points.extend([silent, not_judged]);
    let md = report(&[ran(), refused], &[], 0.5, 2.0);
    for line in [
        "| comparisons | 2 (1 passed, 1 refused) |",
        "| points written | 8 |",
        "| unusable | 2 |",
        "| refused by code | 2 |",
        "| refused by the judge | 2 |",
        "| not judged | 1 |",
        "| passed | 1 |",
        "| Refusals by code | Times |\n|---|---|\n| en | 2 |\n| zh | 2 |\n",
        "| writer calls | 2 |",
        "| judge calls | 4 |",
        // Twice 0.10 + 0.02 + 0.01.
        "| measured cost of these comparisons | $0.2600 |",
        "| ledger, all runs | $0.5000 of $2.00 |",
        "Outcome **passed**. 1 writer and 2 judge calls, $0.1300 measured.",
        "Against the 10-Q for the period ended 2026-04-26 (`p`): 2 units, 85 characters, 3 units left out.",
    ] {
        assert!(md.contains(line), "{line}\n{md}");
    }
}

#[test]
fn units_in_no_point_are_counted_by_section() {
    let with = |change: fn(&mut Ran)| {
        let mut r = ran();
        let units = &mut r.brief.as_mut().unwrap().units;
        // Two more units: risks has two then, and mda one.
        for (id, section) in [(3, Section::Risks), (4, Section::Mda)] {
            let unit = prebell_core::track::compare::brief::Unit {
                id,
                section,
                ..units[1].clone()
            };
            units.push(unit);
        }
        change(&mut r);
        r
    };
    // The points name units 1 (legal) and 2 (risks), passed or not.
    let written = with(|_| {});
    assert_eq!(
        unused(&written),
        [
            (Section::Legal, 1, 0),
            (Section::Risks, 2, 1),
            (Section::Mda, 1, 1)
        ]
    );
    let nothing = with(|r| {
        r.record.points.clear();
        r.record.nothing = Some("No change matters.".into());
    });
    assert_eq!(unused(&nothing)[1], (Section::Risks, 2, 2));
    // A writer whose reply never came used nothing and skipped nothing.
    let failed = with(|r| r.record.points.clear());
    assert_eq!(unused(&failed), []);
    let md = report(&[written, nothing, failed], &[], 0.5, 2.0);
    let total = "| Section | Units given to the writer | In no point |\n|---|---|---|\n\
                 | legal | 2 | 1 |\n| risks | 4 | 3 |\n| mda | 2 | 2 |\n";
    assert!(md.contains(total), "{md}");
}
