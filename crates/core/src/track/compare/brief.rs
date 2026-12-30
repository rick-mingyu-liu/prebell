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

/// One report's stored prose: for each section found, its paragraphs in the
/// document's order.
#[derive(Debug, Clone, PartialEq)]
pub struct ReportText {
    pub accession: String,
    pub report: Report,
    /// The last day of the period the report covers: its month, day and
    /// year are the period markers a re-dated sentence may differ by.
    pub period: NaiveDate,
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
    /// The same sentence with a new amount.
    Figures,
}

fn is_false(b: &bool) -> bool {
    !*b
}

/// One changed passage. `now` and `before` are runs: consecutive sentences
/// of one paragraph joined by a space. Never both empty.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Unit {
    /// From 1, in the order the brief took the units.
    pub id: u32,
    pub section: Section,
    pub kind: Kind,
    /// From the new report.
    pub now: Vec<String>,
    /// From the previous report (a `figures` unit's: from the newest
    /// baseline report that has the sentence).
    pub before: Vec<String>,
    /// What the passage is about: the lead-in of the list the paragraph is
    /// an item of, then the paragraph's first sentence when no run starts
    /// with it (design section 4, rule 7). Chosen by code, shown to the
    /// writer and the judge, never quotable.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub context: Option<String>,
    /// A run was longer than the cap and cut at a sentence end.
    #[serde(default, skip_serializing_if = "is_false")]
    pub cut: bool,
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

/// What `tracked_comparisons.brief` holds: the changed passages handed to
/// the writer, and what the comparison could not cover.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Brief {
    pub v: u32,
    /// The two reports have the same form, so a passage can be called
    /// removed.
    pub like_for_like: bool,
    pub units: Vec<Unit>,
    pub left_out: LeftOut,
    /// Sections not found in the new or the previous report: not compared.
    pub missing: Vec<Section>,
    /// Accessions of the reports a sentence was looked for in, the previous
    /// report first.
    pub baseline: Vec<String>,
    /// Baseline reports left out: the accession of one that could not be
    /// read, or for one the table never held, its form and period in words.
    /// Set by the step that knows them, not by the diff.
    pub baseline_missing: Vec<String>,
    /// Characters of `now`, `before` and `context` over all units.
    pub chars: u32,
}
