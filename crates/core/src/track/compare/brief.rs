//! The shapes the two halves of a report comparison share: a report's stored
//! prose by section, and the brief, the changed passages code hands the
//! writer. Design: `docs/superpowers/specs/2026-12-29-watchlist-comparison-design.md`,
//! sections 3 and 4.

use chrono::NaiveDate;
use serde::{Deserialize, Serialize};

use crate::track::fiscal::Report;

/// A section of a 10-Q or 10-K the comparison reads, in the order the brief
/// is filled (`notes` is split there into its legal part and the rest).
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Section {
    Controls,
    Legal,
    Risks,
    Other,
    Mda,
    Market,
    Notes,
}

impl Section {
    pub const ALL: [Section; 7] = [
        Section::Controls,
        Section::Legal,
        Section::Risks,
        Section::Other,
        Section::Mda,
        Section::Market,
        Section::Notes,
    ];

    /// The key stored in `tracked_report_texts.section` and written in JSON.
    pub fn key(self) -> &'static str {
        match self {
            Section::Controls => "controls",
            Section::Legal => "legal",
            Section::Risks => "risks",
            Section::Other => "other",
            Section::Mda => "mda",
            Section::Market => "market",
            Section::Notes => "notes",
        }
    }

    pub fn of_key(key: &str) -> Option<Section> {
        Section::ALL.into_iter().find(|s| s.key() == key)
    }
}

/// `Report` in JSON as its EDGAR form code (`10-Q`, `10-K`).
mod form {
    use super::Report;
    use serde::{Deserialize, Deserializer, Serializer};

    pub fn serialize<S: Serializer>(r: &Report, s: S) -> Result<S::Ok, S::Error> {
        s.serialize_str(r.form())
    }

    pub fn deserialize<'de, D: Deserializer<'de>>(d: D) -> Result<Report, D::Error> {
        let raw = String::deserialize(d)?;
        Report::of_form(&raw)
            .ok_or_else(|| serde::de::Error::custom(format!("not a 10-Q or 10-K: {raw}")))
    }
}

/// Which report: what a sentence about a passage of it may rely on (its
/// dates and fiscal labels), and what the calendar rule compares.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ReportFacts {
    pub accession: String,
    #[serde(rename = "form", with = "form")]
    pub report: Report,
    /// The last day of the period the report covers.
    pub period: NaiveDate,
    /// The day it was filed.
    pub filed: NaiveDate,
}

/// One report's stored prose: for each section found, its paragraphs in the
/// document's order.
#[derive(Debug, Clone, PartialEq)]
pub struct ReportText {
    pub facts: ReportFacts,
    pub sections: Vec<(Section, Vec<String>)>,
}

impl ReportText {
    pub fn section(&self, s: Section) -> Option<&[String]> {
        self.sections
            .iter()
            .find(|(k, _)| *k == s)
            .map(|(_, p)| p.as_slice())
    }
}

/// What code found a unit to be (design section 4, rule 7).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Kind {
    /// A paragraph of the new report with nothing of it in the baseline.
    New,
    /// A paragraph of the new report with added or reworded sentences, or
    /// one whose earlier form had sentences it no longer has.
    Changed,
    /// A paragraph of the previous report the new one no longer has.
    Removed,
    /// The same sentence with a different amount, count, term or date.
    Figures,
}

fn is_false(b: &bool) -> bool {
    !*b
}

/// What the writer's prompt puts around a unit's text, at most. The brief's
/// ceiling counts these with the text, so it bounds the prompt itself (the
/// labels come to a quarter of the text in a real brief). `compare::write`
/// has the test that its labels stay within them.
///
/// A unit's own line: blank line, number, section and kind.
pub const UNIT_LABEL_CHARS: usize = 50;
/// The tags a text block stands between.
pub const BLOCK_CHARS: usize = 29;
/// The line that names a context block.
pub const CONTEXT_LABEL_CHARS: usize = 10;
/// The line that names a run (`now`, `earlier`, `gone`).
pub const RUN_LABEL_CHARS: usize = 12;
/// What that line gains when it names the report an earlier wording is from.
pub const FROM_LABEL_CHARS: usize = 48;
/// The line that names the sentence before a run.
pub const AFTER_LABEL_CHARS: usize = 17;

/// A passage: in `now` and `gone`, consecutive sentences of one paragraph
/// joined by a space; in `earlier`, one sentence.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct Run {
    /// The only part a quote may come from.
    pub text: String,
    /// Context, never quotable: the sentence just before the run in its
    /// paragraph, when the run does not start the paragraph and that
    /// sentence is not already the unit's context.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub after: Option<String>,
    /// For a run of `earlier`: the accession of the report it is from, when
    /// that is not the previous report.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub from: Option<String>,
}

impl Run {
    /// Characters the run takes in the writer's prompt: its text, the
    /// sentence before it and their labels.
    pub fn sent_chars(&self) -> usize {
        RUN_LABEL_CHARS
            + BLOCK_CHARS
            + self.text.chars().count()
            + self.from.as_ref().map_or(0, |_| FROM_LABEL_CHARS)
            + self
                .after
                .as_ref()
                .map_or(0, |a| AFTER_LABEL_CHARS + BLOCK_CHARS + a.chars().count())
    }
}

/// One changed passage. Never all three lists empty.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Unit {
    /// From 1, in the order the brief took the units.
    pub id: u32,
    pub section: Section,
    pub kind: Kind,
    /// From the new report: its added and reworded sentences, or the
    /// `figures` sentence.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub now: Vec<Run>,
    /// What a `now` sentence replaced: the earlier wording of each reworded
    /// sentence, or a `figures` sentence's earlier form. Never presented as
    /// dropped.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub earlier: Vec<Run>,
    /// Sentences of the previous report with no successor in the new one.
    /// Only in a like-for-like comparison, never in a 10-Q's risk factors.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub gone: Vec<Run>,
    /// Context, never quotable: the lead-in of the list the paragraph is an
    /// item of, then the paragraph's first sentence when no run starts with
    /// it (design section 4, rule 7).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub context: Option<String>,
    /// A run was longer than the cap and cut at a sentence end.
    #[serde(default, skip_serializing_if = "is_false")]
    pub cut: bool,
}

impl Unit {
    /// Characters the unit takes in the writer's prompt: what the brief's
    /// ceiling and `Brief::chars` count.
    pub fn sent_chars(&self) -> usize {
        UNIT_LABEL_CHARS
            + self
                .context
                .as_ref()
                .map_or(0, |c| CONTEXT_LABEL_CHARS + BLOCK_CHARS + c.chars().count())
            + [&self.now, &self.earlier, &self.gone]
                .into_iter()
                .flatten()
                .map(Run::sent_chars)
                .sum::<usize>()
    }
}

/// What of one section did not fit under the brief's ceiling.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct LeftOutSection {
    pub section: Section,
    pub units: u32,
    pub chars: u32,
}

/// What did not fit under the brief's ceiling: in all, and for each section
/// that lost a unit, in `Section::ALL` order.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct LeftOut {
    pub units: u32,
    pub chars: u32,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub sections: Vec<LeftOutSection>,
}

/// What `tracked_comparisons.brief` holds: the two reports, the changed
/// passages handed to the writer, and what the comparison could not cover.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Brief {
    pub v: u32,
    pub new: ReportFacts,
    pub previous: ReportFacts,
    /// The rest of the baseline a sentence was looked for in, newest first.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub others: Vec<ReportFacts>,
    /// The two reports have the same form, so a passage can be called
    /// removed.
    pub like_for_like: bool,
    pub units: Vec<Unit>,
    pub left_out: LeftOut,
    /// Sections not found in the new or the previous report: not compared.
    pub missing: Vec<Section>,
    /// What of the baseline is missing. From the step that knows them, the
    /// reports left out: the accession of one that could not be read, or for
    /// one the table never held, its form and period in words. Then, from
    /// the diff, each compared section an older report lacks, as
    /// "accession: section".
    pub baseline_missing: Vec<String>,
    /// Characters the units take in the writer's prompt, labels included
    /// (`Unit::sent_chars` over all units).
    pub chars: u32,
}

#[cfg(test)]
mod tests {
    use super::*;

    fn facts(accession: &str, report: Report, period: &str, filed: &str) -> ReportFacts {
        ReportFacts {
            accession: accession.into(),
            report,
            period: period.parse().unwrap(),
            filed: filed.parse().unwrap(),
        }
    }

    /// The stored JSON names a report by its form and leaves out what is
    /// empty, and reads back to the same brief.
    #[test]
    fn a_brief_round_trips_through_its_json() {
        let brief = Brief {
            v: 1,
            new: facts(
                "0000000000-26-000002",
                Report::Quarterly,
                "2026-07-26",
                "2026-08-27",
            ),
            previous: facts(
                "0000000000-26-000001",
                Report::Annual,
                "2026-01-25",
                "2026-02-26",
            ),
            others: vec![],
            like_for_like: false,
            units: vec![Unit {
                id: 1,
                section: Section::Legal,
                kind: Kind::Changed,
                now: vec![Run {
                    text: "The lawsuit has been stayed.".into(),
                    ..Default::default()
                }],
                earlier: vec![],
                gone: vec![],
                context: Some("On October 21, 2022, a lawsuit was filed.".into()),
                cut: false,
            }],
            left_out: LeftOut::default(),
            missing: vec![Section::Other],
            baseline_missing: vec![],
            chars: 199,
        };
        // 50 for the unit's line, 10 + 29 + 41 for the context, 12 + 29 + 28
        // for the run.
        assert_eq!(brief.units[0].sent_chars(), 199);
        let json = serde_json::to_string(&brief).unwrap();
        assert_eq!(
            json,
            r#"{"v":1,"new":{"accession":"0000000000-26-000002","form":"10-Q","period":"2026-07-26","filed":"2026-08-27"},"previous":{"accession":"0000000000-26-000001","form":"10-K","period":"2026-01-25","filed":"2026-02-26"},"like_for_like":false,"units":[{"id":1,"section":"legal","kind":"changed","now":[{"text":"The lawsuit has been stayed."}],"context":"On October 21, 2022, a lawsuit was filed."}],"left_out":{"units":0,"chars":0},"missing":["other"],"baseline_missing":[],"chars":199}"#
        );
        assert_eq!(serde_json::from_str::<Brief>(&json).unwrap(), brief);
        assert!(serde_json::from_str::<ReportFacts>(
            r#"{"accession":"a","form":"8-K","period":"2026-07-26","filed":"2026-08-27"}"#
        )
        .is_err());
    }
}
