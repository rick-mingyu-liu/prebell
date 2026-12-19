//! Press-release figures, extracted by the LLM with verbatim quotes and kept
//! only when code can anchor each one in the fetched exhibit text.

use std::sync::OnceLock;

use regex::Regex;
use serde::Deserialize;
use serde_json::Value;

use crate::anchor::{has_word, verify_quote, verify_reason};
use crate::earnings::facts::{Figure, FiscalPeriod, Metric, Metrics, Note, Unit, NOT_STATED};
use crate::facts::{Field, NewsReason};
use crate::numbers::{extract as extract_numbers, Lang};
use crate::premarket::draft::reject_markup;
use crate::providers::LlmProvider;

const PROMPT: &str = include_str!("../../prompts/earnings_extract_v1.md");
/// Press releases with full statements run 20-60k characters.
const MAX_DOC_CHARS: usize = 60_000;
const MAX_NOTES: usize = 4;
/// How far into the exhibit a headline naming the period may sit (contact
/// blocks and a dateline can come first).
const HEADLINE_CHARS: usize = 1500;
const HEADLINE_WORDS: usize = 4;
const HEADLINE_MAX_CHARS: usize = 160;
/// Why an amount on a later line than its quote's first is rejected: a
/// quote run onto the next line takes that line's figures with it (AIG's
/// "... $0.93 $1.60 Net investment income $772 ..." gave 772, a header's
/// "September 30," gave 30). Every stored quote is a single line.
const NEXT_LINE: &str = "the amount must be on the line the quote starts on";
/// Why a table amount from another period's column is rejected.
const CURRENT_COLUMN: &str = "a table amount must be in the current period's column: the row's first number, or the column the year header above gives the latest year";

/// What one press release yields.
#[derive(Debug, Clone, PartialEq)]
pub struct Extracted {
    pub fiscal_period: Field<FiscalPeriod>,
    pub metrics: Metrics,
    pub guidance: Field<Vec<Note>>,
    pub highlights: Field<Vec<Note>>,
}

/// One figure as the LLM proposes it.
#[derive(Debug, Clone, Deserialize, PartialEq)]
pub struct RawFigure {
    pub amount: String,
    #[serde(default)]
    pub scale: String,
    #[serde(default)]
    pub negative: bool,
    pub quote: String,
}

fn collapse(s: &str) -> String {
    s.split_whitespace().collect::<Vec<_>>().join(" ")
}

fn scale_of(word: &str) -> Option<f64> {
    match word.trim().to_ascii_lowercase().as_str() {
        "" | "units" | "unit" | "ones" => Some(1.0),
        "thousands" => Some(1e3),
        "millions" => Some(1e6),
        "billions" => Some(1e9),
        _ => None,
    }
}

/// Where `amount` stands as a whole number in `quote`: not glued to another
/// digit, decimal point or thousands comma on either side, so "$1.8" never
/// matches inside "$1.85" nor "7,466" inside "27,466".
fn whole_match(quote: &str, amount: &str) -> Option<usize> {
    let numeric = |c: char| c.is_ascii_digit() || matches!(c, '.' | ',');
    quote.match_indices(amount).map(|(i, _)| i).find(|&i| {
        let before = quote[..i].chars().next_back();
        let mut after = quote[i + amount.len()..].chars();
        let next = after.next();
        let glued_after = match next {
            Some('.') | Some(',') => after.next().is_some_and(|c| c.is_ascii_digit()),
            Some(c) => c.is_ascii_digit(),
            None => false,
        };
        !before.is_some_and(numeric) && !glued_after
    })
}

/// A per-share amount is written to the cent, two decimals ("$3.89",
/// "(0.50)", "41.19"), as every release prints earnings per share. A whole
/// number or one decimal in a per-share quote is something else: CRM's
/// share count in "Diluted net income per share $2.47 ... Shares used in
/// computing diluted net income per share 823 952 838 962", MCD's "Weighted
/// average shares outstanding-diluted 708.3", the day in DIS's "$1.00 per
/// share on January 22, 2027", a footnote marker or a page number.
fn cents(amount: &str) -> bool {
    amount
        .split_once('.')
        .is_some_and(|(_, d)| d.chars().take_while(char::is_ascii_digit).count() == 2)
}

/// "loss" just before the amount ("net loss of $25 million", "loss per
/// share $(0.25)"), ignoring "(loss)" in a row label like "Net income (loss)".
fn loss_before(quote: &str, at: usize) -> bool {
    let lead = quote[..at].to_ascii_lowercase().replace("(loss)", "");
    let tail: String = lead
        .chars()
        .rev()
        .take(40)
        .collect::<Vec<_>>()
        .into_iter()
        .rev()
        .collect();
    tail.contains("loss")
}

/// Words one of which the quote's label (the text before the amount) must
/// contain, as whole words, for the figure to be that metric.
pub fn label_keywords(m: Metric) -> &'static [&'static str] {
    match m {
        Metric::Revenue => &["revenue", "revenues", "net sales", "total revenues"],
        // A loss is reported on the net income line; Berkshire's is "Net
        // earnings attributable to Berkshire shareholders".
        Metric::NetIncome => &["net income", "net loss", "net earnings"],
        Metric::EpsGaap | Metric::EpsNonGaap => &["diluted", "per share", "eps"],
        Metric::GrossMargin => &["gross margin"],
        Metric::OperatingMargin => &["operating margin"],
        Metric::OperatingCashFlow => &["operating activities", "operating cash flow"],
        Metric::FreeCashFlow => &["free cash flow"],
    }
}

/// Words naming a part of the company or a share of it held by others: a
/// segment, a consolidating (by-entity) table, joint ventures and other
/// investees and the equity-method income from them, a pro-rata share,
/// the noncontrolling (minority) interests and limited partners, the
/// parent company alone.
const PARTS: &[&str] = &[
    "segment",
    "segments",
    "intersegment",
    "eliminations",
    "consolidating",
    "joint venture",
    "joint ventures",
    "unconsolidated",
    "equity method",
    "equity-method",
    "equity in earnings",
    "equity in net earnings",
    "equity in income",
    "equity in net income",
    "equity in losses",
    "equity in net losses",
    "equity in loss",
    "equity in net loss",
    "pro-rata",
    "pro rata",
    "our share",
    "noncontrolling",
    "non-controlling",
    "non controlling",
    "minority",
    "limited partners",
    "parent company only",
];

/// The part of the company `s` names, if any. A row's own label or group
/// line (`row`) also may not name discontinued operations, "NCI", or (but
/// for a per-share figure: "Earnings per share of common stock") a "share
/// of" something; a table title may, as a statement covers those rows too.
/// "Subsidiaries" is a part too, but for the company's own "Acme Corp and
/// (its) (consolidated | wholly-owned) Subsidiaries" (`own_group`).
fn part_named(m: Metric, s: &str, row: bool) -> Option<&'static str> {
    static SUBSIDIARIES: OnceLock<Regex> = OnceLock::new();
    let subsidiaries = SUBSIDIARIES
        .get_or_init(|| Regex::new(r"(?i)\bsubsidiar(?:y|ies)\b").expect("valid built-in regex"));
    // "non\u{2011}controlling": a filer's non-breaking hyphen.
    let s = &own_group(s).replace(['\u{2010}', '\u{2011}'], "-");
    if subsidiaries.is_match(s) {
        return Some("subsidiaries");
    }
    let per_share = matches!(m, Metric::EpsGaap | Metric::EpsNonGaap);
    let row_parts: &[&'static str] = match (row, per_share) {
        (false, _) => &[],
        (true, true) => &["discontinued", "nci"],
        (true, false) => &["discontinued", "nci", "share of"],
    };
    PARTS
        .iter()
        .chain(row_parts)
        .find(|w| has_word(s, w))
        .copied()
}

/// `s` without the company's own group ("and its consolidated
/// subsidiaries"), which names the whole company, not a part.
fn own_group(s: &str) -> std::borrow::Cow<'_, str> {
    static OWN: OnceLock<Regex> = OnceLock::new();
    OWN.get_or_init(|| {
        Regex::new(r"(?i)(?:\band\b|\bits\b|&)\s+(?:(?:its|our|the|consolidated|wholly[- ]owned|majority[- ]owned)\s+)*subsidiar(?:y|ies)\b")
            .expect("valid built-in regex")
    })
    .replace_all(s, " ")
}

/// A line longer than this is prose, not a table's label.
const PROSE_CHARS: usize = 200;

/// A line with words and no figures: digits only in years, month days,
/// footnote markers ("(1)", "(a)") and words such as "Q3" or "Ohio(a)";
/// not prose.
fn label_only(s: &str) -> bool {
    label_line(s, true)
}

/// `label_only` for the line right above a quoted row: any cells it ends
/// in, "(1) (2)" or a single "(1)" too, are that row's figures.
fn group_label(s: &str) -> bool {
    label_line(s, false)
}

fn label_line(s: &str, markers_allowed: bool) -> bool {
    static R: OnceLock<Regex> = OnceLock::new();
    let r = R.get_or_init(|| {
        Regex::new(r"(?i)\b(?:19|20)\d\d\b|'\d\d\b|\b(?:jan|feb|mar|apr|may|jun|jul|aug|sep|oct|nov|dec)[a-z]*\.?\s+\d{1,2}\b|\(\w{1,2}\)|\w*[a-z]\d+\w*|\b\d+[a-z]\w*")
            .expect("valid built-in regex")
    });
    // A row of dashes or small negatives ("— —", "$ — $ —", "(5) (3)",
    // "(2) (1)") is a row of figures. Above a table, footnote markers are
    // not: a single "(1)", or "(1) (2)" counting up from one; nor is one
    // dash after a title ("Segment Results –").
    static CELLS: OnceLock<Regex> = OnceLock::new();
    let cells = CELLS.get_or_init(|| {
        Regex::new(r"\s(?:\s*(?:\$\s*)?(?:[—–]|\(\d{1,2}\)))+\s*$").expect("valid built-in regex")
    });
    let figures = cells.find(s).is_some_and(|c| {
        let c = c.as_str();
        let dashes = c.matches(['—', '–']).count();
        let parens: Vec<u32> = c
            .split(|ch: char| !ch.is_ascii_digit())
            .filter_map(|n| n.parse().ok())
            .collect();
        let markers = parens.iter().zip(1..).all(|(&n, i)| n == i);
        !markers_allowed
            || dashes >= 2
            || c.contains('$')
            || dashes == 1 && !parens.is_empty()
            || parens.len() >= 2 && !markers
    });
    s.len() <= PROSE_CHARS
        && s.chars().any(char::is_alphabetic)
        && !figures
        && !r.replace_all(s, "").contains(|c: char| c.is_ascii_digit())
}

/// A footnote: a marker ("(1)", "*", "†", "‡", "Note") and then words
/// that do not read as a title ("(1) Includes unconsolidated joint
/// ventures", "Note: excludes noncontrolling interests"): the end of the
/// table before. A marker before a few title words ("Note: Segment
/// Information", "(a) Joint Venture Statements of Operations") is a title,
/// unless a sentence or six or more words follow.
fn footnote(s: &str) -> bool {
    static NOTE: OnceLock<Regex> = OnceLock::new();
    static TITLE: OnceLock<Regex> = OnceLock::new();
    let note = NOTE.get_or_init(|| {
        Regex::new(r"(?i)^\s*(?:\(\w{1,2}\)|[*†‡]|notes?\b)").expect("valid built-in regex")
    });
    let title = TITLE.get_or_init(|| {
        Regex::new(r"(?i)\b(?:statements?|results?|information|financial|operations|income|reconciliations?|summary|table)\b")
            .expect("valid built-in regex")
    });
    note.find(s).is_some_and(|m| {
        let rest = &s[m.end()..];
        sentence(s) || rest.split_whitespace().count() >= 6 || !title.is_match(rest)
    })
}

/// A line ending in a period ("Provides pharmacy benefit services.",
/// "(Unaudited)."), not an abbreviation ("Simon Property Group, Inc.").
fn sentence(s: &str) -> bool {
    static ABBREVIATION: OnceLock<Regex> = OnceLock::new();
    let abbreviation = ABBREVIATION.get_or_init(|| {
        Regex::new(r"(?i)\b(?:inc|corp|co|ltd|llc|plc|l\.p|n\.a)\.$").expect("valid built-in regex")
    });
    let s = s.trim();
    s.ends_with('.') && !abbreviation.is_match(s)
}

/// The words of a prose quote's label that qualify its metric: the last
/// keyword (`label_keywords`) with up to three words before it, within its
/// clause, and the rest of that clause up to the amount ("Data Center
/// segment revenue was", "net income attributable to noncontrolling
/// interests was"); without a keyword, the last clause's last six words.
fn metric_phrase(m: Metric, label: &str) -> &str {
    let lower = label.to_ascii_lowercase();
    let delimiter = |c: char| ",;:()•—–".contains(c) || c == '.';
    let kw = label_keywords(m)
        .iter()
        .flat_map(|w| {
            lower
                .match_indices(w)
                .filter(|&(i, _)| {
                    let before = lower[..i].chars().next_back();
                    let after = lower[i + w.len()..].chars().next();
                    !before.is_some_and(char::is_alphanumeric)
                        && !after.is_some_and(char::is_alphanumeric)
                })
                .map(|(i, w)| (i, i + w.len()))
        })
        .max();
    let (start, end) = match kw {
        Some((at, kw_end)) => {
            let end = label[kw_end..]
                .find(delimiter)
                .map_or(label.len(), |e| kw_end + e);
            (at, end)
        }
        None => (label.len(), label.len()),
    };
    let clause = label[..start]
        .char_indices()
        .rfind(|&(_, c)| delimiter(c))
        .map_or(0, |(d, c)| d + c.len_utf8());
    let words = if kw.is_some() { 3 } else { 6 };
    let mut from = start;
    for _ in 0..words {
        match label[clause..from].trim_end().rfind(char::is_whitespace) {
            Some(w) => from = clause + w,
            None => {
                from = clause;
                break;
            }
        }
    }
    label[from..end].trim()
}

/// The quote names the metric: its label holds one of `label_keywords`
/// (per-share figures may say "per share" right after the amount), a
/// per-share quote is never about a dividend, the label names no part of
/// the company (`part_named`; in prose, `metric_phrase` only) nor funds
/// from operations or a pro forma figure (or, for net income, an adjustment
/// or reconciliation), and a table row is no "Less:"/"Add:" adjustment.
fn names_metric(
    m: Metric,
    label: &str,
    amount: &str,
    after: &str,
    group: Option<&str>,
) -> Result<(), String> {
    static ADJUSTMENT: OnceLock<Regex> = OnceLock::new();
    let adjustment = ADJUSTMENT
        .get_or_init(|| Regex::new(r"(?i)^\s*(?:less|add|plus)\b").expect("valid built-in regex"));
    // In prose (words after the amount, not a row's "NM", or a verb right
    // before it) only the words
    // qualifying the metric count: "Across our three segments, revenue
    // was ..." is the company's revenue.
    static WORD: OnceLock<Regex> = OnceLock::new();
    static VERB: OnceLock<Regex> = OnceLock::new();
    let word =
        WORD.get_or_init(|| Regex::new(r"[a-z]{2,}|[A-Za-z]{3,}").expect("valid built-in regex"));
    let verb = VERB.get_or_init(|| {
        Regex::new(r"(?i)\b(?:was|were|is|are|of|totaled|totalled|reached|to|at|approximately|about|record)\s*$")
            .expect("valid built-in regex")
    });
    let prose = word.is_match(after) || verb.is_match(label);
    // "Acme and its consolidated subsidiaries reported revenue ...": the
    // company's own group is no qualifier.
    let own = own_group(label);
    let qualifier = if prose { metric_phrase(m, &own) } else { &own };
    if let Some(w) = part_named(m, qualifier, true) {
        return Err(format!(
            "the quote's label names {w:?}, a part of the company"
        ));
    }
    // A REIT's funds from operations is not earnings; reconciling items
    // are not net income ("Total adjustments to net income (344)",
    // "Adjustments to reconcile net income to net cash ..."), nor is a
    // part or a wider measure of it: pre-tax, continuing operations,
    // comprehensive income.
    let other = match m {
        Metric::NetIncome => &[
            "adjustment",
            "adjustments",
            "reconcile",
            "reconciliation",
            "pro forma",
            "pro-forma",
            "before income taxes",
            "pre-tax",
            "pretax",
            "continuing operations",
            "comprehensive",
        ][..],
        _ => &[
            "ffo",
            "affo",
            "funds from operations",
            "funds available for distribution",
            "pro forma",
            "pro-forma",
        ][..],
    };
    if let Some(w) = other.iter().find(|w| has_word(label, w)) {
        return Err(format!(
            "the quote's label names {w:?}: another measure, not {}",
            m.key()
        ));
    }
    if !prose && adjustment.is_match(label) {
        return Err(
            "a \"Less:\" or \"Add:\" row adjusts a total; it is a part of the company's figure"
                .into(),
        );
    }
    let lower = label.to_ascii_lowercase();
    if matches!(m, Metric::EpsGaap | Metric::EpsNonGaap)
        && (lower.contains("dividend") || after.to_ascii_lowercase().contains("dividend"))
    {
        return Err("a dividend per share is not earnings per share".into());
    }
    let near_after: String = after.chars().take(30).collect();
    if m == Metric::NetIncome
        && (["per share", "per diluted share", "per basic share"]
            .iter()
            .any(|w| has_word(label, w) || has_word(&near_after, w))
            || per_class_share(label).is_some())
    {
        return Err("a per share figure is not net income".into());
    }
    let per_share = matches!(m, Metric::EpsGaap | Metric::EpsNonGaap);
    let per_share_after = per_share
        && (has_word(&near_after, "per share") || has_word(&near_after, "per diluted share"));
    // A per-share row may take its name from its group line: SPG's "Net
    // income attributable to common stockholders $1.54 ..." under "BASIC
    // AND DILUTED EARNINGS PER COMMON SHARE:". The row must still name
    // earnings ("Book value", "Operating income" or "Declared" under "PER
    // SHARE DATA:" do not), and a group naming another basis or measure
    // (FFO, dividends, pro forma, combined, recast, supplemental, as
    // adjusted, basic only; for GAAP EPS non-GAAP, adjusted or core) names
    // no EPS. Under such a group a row naming no measure itself ("Diluted
    // $3.09" under an FFO group) is that measure.
    let group = group.filter(|_| per_share);
    let words = label_keywords(m);
    // Berkshire's "Net earnings per average equivalent Class B Share": net
    // earnings per share of a class, not basic ("Net income per common
    // share — basic").
    let per_class = per_share
        && net_per_class_share(label).is_some()
        && !has_word(label, "basic")
        && !has_word(&near_after, "basic");
    let own = per_share_after || per_class || words.iter().any(|w| has_word(label, w));
    let any = |s: &str, ws: &[&str]| ws.iter().any(|w| has_word(s, w));
    let basic = |s: &str| has_word(s, "basic") && !has_word(s, "diluted");
    let group_basis = group.is_some_and(|g| {
        other.iter().any(|w| has_word(g, w))
            || any(
                g,
                &[
                    "dividend",
                    "dividends",
                    "combined",
                    "supplemental",
                    "recast",
                    "as adjusted",
                    "predecessor",
                    "successor",
                ],
            )
            || basic(g)
            || m == Metric::EpsGaap && (non_gaap_wording(g) || has_word(g, "core"))
    });
    if group_basis && (!own || !any(label, &["income", "earnings", "eps", "profit"])) {
        return Err(format!(
            "the row's group {:?} names another basis or measure, not {}",
            group.unwrap_or_default(),
            m.key()
        ));
    }
    // ... and holds cents: "$498" under SPG's group is a numerator.
    let group_names_eps = !own
        && amount.contains('.')
        && !basic(label)
        && any(
            label,
            &["income", "earnings", "eps", "diluted", "net", "profit"],
        )
        && !any(label, &["operating", "pre-tax", "pretax", "before"])
        && group.is_some_and(|g| {
            any(
                g,
                &[
                    "per share",
                    "per common share",
                    "per diluted share",
                    "earnings per",
                    "eps",
                ],
            )
        });
    if own || group_names_eps {
        return Ok(());
    }
    Err(format!(
        "the quote's label does not name {} (needs one of {words:?})",
        words[0]
    ))
}

/// The figure is basic earnings per share: the last of "basic" and
/// "diluted" before the amount, in its sentence, is "basic" ("Basic
/// earnings per share $3.73 $3.63", "Earnings per share: Basic $3.43
/// $2.39", "basic EPS was $1.01"). "Basic and Diluted $1.99" (DUK's) and
/// "Diluted and basic EPS were $1.08" are diluted. ("$1.01 per basic
/// share" names no EPS: `names_metric`.)
fn basic_at(label: &str) -> bool {
    static WORD: OnceLock<Regex> = OnceLock::new();
    let word = WORD.get_or_init(|| {
        Regex::new(
            r"(?i-u)\b(?:(?:basic|diluted)\s*(?:and|&|/|or)\s*(?:basic|diluted)|basic|diluted)\b",
        )
        .expect("valid built-in regex")
    });
    word.find_iter(label)
        .last()
        .is_some_and(|w| w.as_str().eq_ignore_ascii_case("basic"))
}

/// A group heading that names a loss as what its rows report: "Net loss
/// per share:", "Loss per share", "Net loss attributable to common
/// stockholders per share:". Not "Net income/loss per share:", "Net income
/// (loss) per share:" or "Earnings per share, excluding loss on
/// extinguishment:".
fn loss_heading(group: &str) -> bool {
    static R: OnceLock<Regex> = OnceLock::new();
    R.get_or_init(|| {
        Regex::new(r"(?i-u)^(?:basic\s+and\s+diluted\s+)?(?:net\s+)?loss(?:es)?\s+(?:per|attributable|available|applicable)\b")
            .expect("valid built-in regex")
    })
    .is_match(group.trim_start_matches(|c: char| !c.is_alphanumeric()))
}

/// The amount's own sentence in a quote, as cuts into the text before the
/// amount (`label`, from the returned start) and after it (up to the
/// returned end): a sentence ends at ".", "!" or "?" before a capital
/// letter (or a quotation mark and one), not after an abbreviation ("Inc.",
/// "Corp.", "U.S.", "No.") or a note's number ("see Note 2. Reconciliation"),
/// and at a bullet ("•", "▪", "■", "◦") of a
/// release's highlights. TJX's paragraph "The TJX Companies, Inc. (NYSE:
/// TJX), the leading off-price apparel ... retailer ... Third quarter Fiscal
/// 2027 adjusted diluted earnings per share were $1.34, ..." gives the last
/// sentence; a table row is one sentence.
fn sentence_bounds(label: &str, after: &str) -> (usize, usize) {
    static END: OnceLock<Regex> = OnceLock::new();
    static ABBREVIATION: OnceLock<Regex> = OnceLock::new();
    let end = END.get_or_init(|| {
        Regex::new(r#"(?-u)[.!?]["')]?\s+(?:["(]|“)?[A-Z]"#).expect("valid built-in regex")
    });
    let abbreviation = ABBREVIATION.get_or_init(|| {
        Regex::new(
            r"(?i-u)\b(?:inc|corp|co|ltd|llc|plc|l\.p|n\.a|u\.s|no|nos|vs|mr|ms|dr|st|jr|sr|notes?\s+\d+)$",
        )
        .expect("valid built-in regex")
    });
    // Each break as (where the sentence before it ends, where the next
    // one starts).
    let breaks = |s: &'_ str| {
        let mut b: Vec<(usize, usize)> = end
            .find_iter(s)
            .filter(|m| !abbreviation.is_match(&s[..m.start()]))
            .map(|m| (m.start() + 1, m.end() - 1))
            .collect();
        b.extend(
            s.match_indices(['•', '▪', '■', '◦'])
                .map(|(i, c)| (i, i + c.len())),
        );
        b.sort_unstable();
        b
    };
    let from = breaks(label).last().map_or(0, |&(_, next)| next);
    let to = breaks(after).first().map_or(after.len(), |&(end, _)| end);
    (from, to)
}

/// A basis other than GAAP that the words before a per-share figure, in
/// its sentence, give it: a non-GAAP basis (`non_gaap_basis`), pro forma
/// or funds from operations anywhere in them, or a part of the GAAP
/// figures (`scope_named`). Anywhere: so a quote cut after its sentence's
/// "Adjusted" ("or $2.06 per diluted share." of AIG's "Adjusted after-tax
/// income was $1.1 billion, or $2.06 per diluted share.") is still
/// adjusted. A qualifier only in the words qualifying the figure
/// (`metric_phrase`: "Core EPS of", "Diluted earnings from continuing
/// operations"); elsewhere in the sentence ("operating income was $3.9
/// billion, net income was $3.5 billion and diluted earnings per share was
/// $2.09") it qualifies something else.
fn other_basis(before: &str) -> Option<String> {
    static ANYWHERE: OnceLock<Regex> = OnceLock::new();
    let anywhere = ANYWHERE.get_or_init(|| {
        Regex::new(r"(?i-u)\b(?:pro[\s-]?forma|ffo|affo|funds\s+from\s+operations)\b")
            .expect("valid built-in regex")
    });
    non_gaap_basis(before)
        .or_else(|| {
            anywhere
                .find(before)
                .map(|w| w.as_str().to_ascii_lowercase())
        })
        .or_else(|| scope_named(before))
}

/// Words a non-GAAP basis is named by, anywhere: "Adj.", "before special
/// items" ("EPS before special items was $1.10").
fn basis_anywhere() -> &'static Regex {
    static R: OnceLock<Regex> = OnceLock::new();
    R.get_or_init(|| {
        Regex::new(r"(?i-u)\badj\.|\bbefore\s+(?:special|certain|notable|significant|one-time|unusual)\s+items\b")
            .expect("valid built-in regex")
    })
}

/// The non-GAAP basis the words before a per-share figure, in its
/// sentence, name, if any: non-GAAP wording (`non_gaap_wording`) or
/// `basis_anywhere` anywhere in them; in the words qualifying the figure
/// (`metric_phrase`) core, operating, cash, comparable, underlying,
/// organic, normalized, recurring, distributable or ongoing ("Comparable
/// EPS of $0.80", "Operating earnings per share were $2.45", "Ongoing
/// earnings per share were $1.10"). The same words that refuse a GAAP EPS
/// figure (`other_basis`) name a non-GAAP one.
fn non_gaap_basis(before: &str) -> Option<String> {
    static QUALIFIER: OnceLock<Regex> = OnceLock::new();
    let qualifier = QUALIFIER.get_or_init(|| {
        Regex::new(r"(?i-u)\b(?:core|operating|cash|comparable|underlying|organic|normali[sz]ed|recurring|distributable|ongoing)\b")
            .expect("valid built-in regex")
    });
    if non_gaap_wording(before) {
        return Some("non-GAAP wording".into());
    }
    basis_anywhere()
        .find(before)
        .or_else(|| qualifier.find(metric_phrase(Metric::EpsGaap, before)))
        .map(|w| w.as_str().to_ascii_lowercase())
}

/// A part of the company's GAAP figures that the words qualifying a
/// per-share figure (`metric_phrase`) name: continuing or discontinued
/// operations, noncontrolling interests. AMD's "Diluted earnings from
/// continuing operations $1.46 $1.39 ..." is neither its GAAP diluted EPS
/// nor a non-GAAP one.
fn scope_named(before: &str) -> Option<String> {
    static SCOPE: OnceLock<Regex> = OnceLock::new();
    SCOPE
        .get_or_init(|| {
            Regex::new(r"(?i-u)\b(?:continuing\s+operations|discontinued|non-?\s?controlling)\b")
                .expect("valid built-in regex")
        })
        .find(metric_phrase(Metric::EpsGaap, before))
        .map(|w| w.as_str().to_ascii_lowercase())
}

/// A group or title line that names a non-GAAP figure: `non_gaap_wording`,
/// `basis_anywhere`, core, comparable, underlying, normalized, ongoing,
/// recurring, distributable, operating or cash earnings ("Comparable
/// Results", "Operating earnings per share:"); not "Operating Results" or
/// "Cash Flows", titles of GAAP statements.
fn non_gaap_named(s: &str) -> bool {
    static R: OnceLock<Regex> = OnceLock::new();
    non_gaap_wording(s)
        || basis_anywhere().is_match(s)
        || R.get_or_init(|| {
            Regex::new(r"(?i-u)\b(?:core|comparable|underlying|normali[sz]ed|ongoing|recurring|distributable|(?:operating|cash)\s+(?:earnings|eps))\b")
                .expect("valid built-in regex")
        })
        .is_match(s)
}

/// The title of a table that has no scale heading (AMD's "Non-GAAP(*)
/// Quarterly Financial Results" over "Q3'26 Q3'25 Y/Y ..." and its rows):
/// the run of label lines nearest above the quote's line, past the rows of
/// figures in between, up to `TITLE_REACH` lines up; none when prose comes
/// first.
fn title_above(lines: &Lines, quote_at: usize) -> Vec<&str> {
    let at = lines.line_of(quote_at);
    let mut title = Vec::new();
    for i in (at.saturating_sub(TITLE_REACH)..at).rev() {
        let s = lines.line(i, quote_at);
        if s.len() > PROSE_CHARS || sentence(s) || footnote(s) {
            break;
        }
        if label_only(s) {
            title.push(s);
        } else if !title.is_empty() {
            break;
        }
    }
    title
}

/// How far up `title_above` reads: AMD's title is nine lines above its EPS
/// row.
const TITLE_REACH: usize = 16;

/// A table title that is about a basis other than GAAP's, for a GAAP EPS
/// row: it starts with that basis (NVDA's second summary table under
/// "Non-GAAP", AMD's "Non-GAAP(*) Quarterly Financial Results", "Adjusted
/// Results", "Core Earnings"): non-GAAP wording (`non_gaap_wording`),
/// another basis (`basis_word`), core, comparable, underlying,
/// distributable or FFO; and names neither GAAP nor the reported figure,
/// as a reconciliation's title does ("Reconciliation of Non-GAAP Adjusted
/// EPS", "GAAP Non-GAAP"). A title that names the basis later covers the
/// GAAP rows too ("Selected Financial Data and Non-GAAP Measures", "Third
/// Quarter Highlights (Adjusted results exclude special items)").
fn other_basis_title(s: &str) -> bool {
    static FIRST: OnceLock<Regex> = OnceLock::new();
    let first = FIRST.get_or_init(|| {
        Regex::new(r"(?i-u)^(?:core|comparable|underlying|distributable|ffo|affo)\b")
            .expect("valid built-in regex")
    });
    let lead = s.trim_start_matches(|c: char| !c.is_alphanumeric());
    let other_basis = first.is_match(lead)
        || non_gaap_wording(lead.split_whitespace().next().unwrap_or(""))
        || basis_word().find(lead).is_some_and(|m| m.start() == 0);
    other_basis && !names_gaap(s)
}

/// `s` names GAAP itself (not in "Non-GAAP"), the reported figure or a
/// reconciliation.
fn names_gaap(s: &str) -> bool {
    static GAAP: OnceLock<Regex> = OnceLock::new();
    GAAP.get_or_init(|| {
        Regex::new(r"(?i-u)\bnon[\s-]?gaap\b|\b(gaap|reported|reconciliations?)\b")
            .expect("valid built-in regex")
    })
    .captures_iter(s)
    .any(|c| c.get(1).is_some())
}

/// Why a per-share figure in prose is another period's or a forecast, if
/// it is. Words before it count only in its own clause (`own_clause`):
/// "Revenue was $5.1 billion, up 8% versus prior year, and diluted EPS was
/// $1.20" is the current figure. There, a forecast ("expects",
/// "estimates", "range", "between", "at least", "will be"; not
/// "Better-than-expected") bars it, and so does a
/// comparison ("compared with third-quarter 2025 earnings of $1.7 billion,
/// or $1.38 per share", COP; "versus", "prior", "last year", "a year ago")
/// unless the figure is what something changed to ("Diluted EPS increased
/// 12% versus the prior year to $1.20"). A sentence that opens on another
/// period ("In the prior-year quarter, diluted EPS was $1.07") names it for
/// every clause, and an outlook, guidance or forecast names it for the
/// whole sentence, unless the figure is measured against it ("Ahead of
/// our guidance, diluted EPS was $1.20"). Right before the figure:
/// "approximately" or "about" (LOW's outlook "of approximately $11.75";
/// not "$500 million, or approximately $1.20 per diluted share" or "was
/// approximately $1.20"), "from", "over", "against" or
/// "than" (DIS's "increased to $1.51 from $0.73", ACN's "a 15% increase
/// over $3.54"; not AMGN's "from $5.93 to $7.08"), or a range's start
/// ("$1.42 - $1.44"; not "increased $0.12 to $1.20" or "in the third
/// quarter of 2026 to $1.20"). Right after it: a range's end ("$1.03 -
/// $1.23", "$2.55 to $2.60", "$0.89 +/- $0.09"; not a table's next cell,
/// "$1.20 -$0.45" or "$1.20 -4%", nor "$1.20 - 12% above prior year"), or
/// the prior period itself ("$1.07 a year ago", "$1.07 in the prior-year
/// period"; not "$1.20, 12% higher than the prior year").
fn prior_or_outlook(before: &str, after: &str) -> Option<&'static str> {
    static FORECAST: OnceLock<Regex> = OnceLock::new();
    static COMPARE: OnceLock<Regex> = OnceLock::new();
    static OUTLOOK: OnceLock<Regex> = OnceLock::new();
    static APPROXIMATE: OnceLock<Regex> = OnceLock::new();
    static REPORTED: OnceLock<Regex> = OnceLock::new();
    static MEASURED: OnceLock<Regex> = OnceLock::new();
    static CHANGED_TO: OnceLock<Regex> = OnceLock::new();
    static OPENER: OnceLock<Regex> = OnceLock::new();
    static RIGHT_BEFORE: OnceLock<Regex> = OnceLock::new();
    static RANGE_START: OnceLock<Regex> = OnceLock::new();
    static RANGE_END: OnceLock<Regex> = OnceLock::new();
    static AGO: OnceLock<Regex> = OnceLock::new();
    static FROM_TO: OnceLock<Regex> = OnceLock::new();
    let forecast = FORECAST.get_or_init(|| {
        Regex::new(r"(?i-u)\b(?:expects?|expecting|expected\s+to|anticipates?|guidance|outlook|forecasts?|projected|projections?|estimated?|estimates|targets?|at\s+least|range|between|will\s+be)\b")
            .expect("valid built-in regex")
    });
    // AMAT's "This outlook for non-GAAP diluted EPS excludes ... and
    // includes a net income tax benefit of $0.04": an outlook's sentence
    // is all outlook.
    let outlook = OUTLOOK.get_or_init(|| {
        Regex::new(r"(?i-u)\b(?:outlook|guidance|forecasts?|projections?)\b")
            .expect("valid built-in regex")
    });
    let measured = MEASURED.get_or_init(|| {
        Regex::new(r"(?i-u)\b(?:ahead\s+of|above|below|beat|beats|exceed\w*|surpass\w*|in\s+line\s+with|than|within|end\s+of|top\s+of|versus|vs)\b")
            .expect("valid built-in regex")
    });
    // "of approximately $11.75" (LOW's outlook), "which amounts to
    // approximately $0.70 per share" (AMGN's tax impact); not "$500
    // million, or approximately $1.20 per diluted share" nor "Diluted EPS
    // was approximately $1.20".
    let approximate = APPROXIMATE.get_or_init(|| {
        Regex::new(r"(?i-u)\b(?:approximately|about|roughly|nearly|around)\s*\$?\s*\(?$")
            .expect("valid built-in regex")
    });
    let reported = REPORTED.get_or_init(|| {
        Regex::new(
            r"(?i-u)\b(?:or|was|were)\s+(?:approximately|about|roughly|nearly|around)\s*\$?\s*\(?$",
        )
        .expect("valid built-in regex")
    });
    let compare = COMPARE.get_or_init(|| {
        Regex::new(r"(?i-u)\b(?:compared|comparison|versus|vs|prior|previous|last\s+year|a\s+year\s+ago|year-ago|same\s+period)\b")
            .expect("valid built-in regex")
    });
    let changed_to = CHANGED_TO.get_or_init(|| {
        Regex::new(r"(?is)\b(?:increased?|increasing|decreased?|decreasing|rose|risen|grew|grown|climbed|improved|declined|fell|dropped|expanded|up|down)\b.*\bto\s*\$?\s*\(?\s*$")
            .expect("valid built-in regex")
    });
    let opener = OPENER.get_or_init(|| {
        Regex::new(r"(?i)^\W*(?:in|for|during)\b[^,;]*,").expect("valid built-in regex")
    });
    let right_before = RIGHT_BEFORE.get_or_init(|| {
        Regex::new(r"(?i-u)\b(?:from|over|against|than)\s*\$?\s*\(?$")
            .expect("valid built-in regex")
    });
    let range_start = RANGE_START.get_or_init(|| {
        Regex::new(r"(?i-u)\d(?:\s*to\s*|\s+(?:-|–|—)\s+|-|–|—)\$?\s*\(?$")
            .expect("valid built-in regex")
    });
    let range_end = RANGE_END.get_or_init(|| {
        Regex::new(r"(?i-u)^\)?(?:\s*(?:to|±|\+/-)\s*|\s+(?:-|–|—)\s+|-|–|—)\$?\s*\(?[\d.,]*\d(\s*%|\s*percent)?")
            .expect("valid built-in regex")
    });
    let ago = AGO.get_or_init(|| {
        Regex::new(r"(?i-u)^\)?\s*(?:per\s+(?:diluted\s+|common\s+)?share\s*)?,?\s*(?:(?:in|for|during)\s+)?(?:the\s+)?(?:same\s+)?(?:a\s+year\s+(?:ago|earlier)|last\s+year|(?:prior|previous)[\s-]+(?:year|quarter|period|fiscal)|year[\s-]+(?:ago|earlier))\b")
            .expect("valid built-in regex")
    });
    // "increased 19% from $5.93 to $7.08" (AMGN): the figure after "to"
    // is the current one.
    let from_to = FROM_TO.get_or_init(|| {
        Regex::new(r"(?i-u)\bfrom\s*\$?\s*\(?[\d.,]+\)?\s*to\s*\$?\s*\(?$")
            .expect("valid built-in regex")
    });
    let clause = own_clause(before);
    let changed = changed_to.is_match(clause);
    let opening = opener.find(before).map_or("", |m| m.as_str());
    // An outlook the figure is measured against is no forecast of it:
    // "Ahead of our guidance, diluted EPS was $1.20".
    let against = |at: usize| {
        let mut from = at.saturating_sub(40);
        while !before.is_char_boundary(from) {
            from -= 1;
        }
        measured.is_match(&before[from..at])
    };
    let outlook_of_it = outlook.find_iter(before).any(|m| !against(m.start()));
    if forecast.is_match(clause) || forecast.is_match(opening) || outlook_of_it {
        return Some("names a forecast before it");
    }
    if approximate.is_match(before) && !reported.is_match(before) {
        return Some("is an estimate");
    }
    if (compare.is_match(clause) || compare.is_match(opening)) && !changed {
        return Some("names another period before it");
    }
    if right_before.is_match(before) && !from_to.is_match(before)
        || range_start.is_match(before) && !changed
        || range_end
            .captures(after)
            .is_some_and(|c| c.get(1).is_none())
    {
        return Some("is a compared figure or an end of a range");
    }
    ago.is_match(after).then_some("is the prior period's")
}

/// The clause of `before` that a figure at its end belongs to: from the
/// last ",", ";", ":", "and", "but" or "while". A clause of only "or",
/// "approximately" or "(" ("..., compared with net income of $1.065
/// billion, or $3.93 per share", Deere's) continues the one before it, and
/// so does one after a bare "and" with no verb of its own (TGT's "compared
/// with prior-year GAAP EPS of $1.51 and Adjusted EPS of $1.78", DUK's
/// "compared to reported and adjusted EPS of $1.81"); ", and diluted EPS
/// of $1.20" starts its own.
fn own_clause(before: &str) -> &str {
    static CUT: OnceLock<Regex> = OnceLock::new();
    static FILLER: OnceLock<Regex> = OnceLock::new();
    static VERB: OnceLock<Regex> = OnceLock::new();
    let cut = CUT.get_or_init(|| {
        Regex::new(r"(?i-u)[,;:]|\b(?:and|but|while|whereas)\b").expect("valid built-in regex")
    });
    let filler = FILLER.get_or_init(|| {
        Regex::new(r"(?i-u)^[\s($]*(?:(?:or|and)\s+)?(?:(?:approximately|about|nearly|roughly)\s*)?[\s($]*$")
            .expect("valid built-in regex")
    });
    let verb = VERB.get_or_init(|| {
        Regex::new(r"(?i-u)\b(?:was|were|is|are|rose|grew|fell|increased|decreased|declined|improved|totaled|totalled|reached|reported|came|amounted|exceeded)\b")
            .expect("valid built-in regex")
    });
    let mut end = before.len();
    for c in cut.find_iter(before).collect::<Vec<_>>().into_iter().rev() {
        let clause = &before[c.end()..end];
        let bare_and = c.as_str().eq_ignore_ascii_case("and")
            && !before[..c.start()].trim_end().ends_with(',');
        if !filler.is_match(clause) && !(bare_and && !verb.is_match(clause)) {
            return &before[c.end()..];
        }
        end = c.start();
    }
    before
}

/// What a per-share quote names that is not earnings per share, if any. In
/// the label: a dividend in any wording (a "dividend", "payable in two
/// installments of $1.00 per share"), book value or net asset value ("Book
/// value per share $75.45 $74.96", AIG's), revenue or sales per share, a
/// price (SPG's "repurchased 1,137,182 shares of its common stock at an
/// average price of $207.98 per share", "The closing price on September
/// 30, 2026 was $53.39 per share"). Right after the amount, attached to it:
/// a dividend's words ("$2.52 per share that was paid on September 11,
/// 2026 to all stockholders of record", an offer of "$50.00 per share in
/// cash"); further on they are about something else ("Diluted EPS of $2.36
/// benefited from share repurchases", "or $1.38 per share, driven by
/// higher realized prices"). In the label only: a share count ("Diluted
/// shares 270.62", "Weighted-average shares used to compute net income per
/// share"), as the plural "shares" or a weighted average before any "per
/// ... share" ("Net income per share attributable to ordinary shares" is
/// earnings).
fn per_share_other(label: &str, after: &str) -> Option<String> {
    static ANY: OnceLock<Regex> = OnceLock::new();
    static LABEL: OnceLock<Regex> = OnceLock::new();
    static ATTACHED: OnceLock<Regex> = OnceLock::new();
    static PER_SHARE: OnceLock<Regex> = OnceLock::new();
    let any = ANY.get_or_init(|| {
        Regex::new(r"(?i-u)\b(?:dividends?|distributions?|payable|paid|of\s+record|record\s+date|book\s+value|net\s+asset\s+value|nav|(?:revenues?|sales)\s+per|prices?|repurchased?|repurchases|buybacks?|in\s+cash|tender\s+offer)\b")
            .expect("valid built-in regex")
    });
    let count = LABEL.get_or_init(|| {
        Regex::new(r"(?i-u)\b(?:shares|weighted[\s-]+average)\b").expect("valid built-in regex")
    });
    let attached = ATTACHED.get_or_init(|| {
        Regex::new(r"(?i-u)^\)?\s*(?:per\s+(?:common\s+|diluted\s+)?share\b)?[\s,]*(?:(?:that|which)\s+(?:was|were|is|are|will\s+be)\s+)?(?:dividends?|distributions?|payable|paid|of\s+record|in\s+cash|tender\s+offer)\b")
            .expect("valid built-in regex")
    });
    let per_share = PER_SHARE.get_or_init(|| {
        Regex::new(r"(?i-u)\bper\s+(?:[a-z]+\s+){0,4}share\b").expect("valid built-in regex")
    });
    // A count named before any "per ... share": "Net income per share
    // attributable to ordinary shares" names an earnings row.
    let counted = count
        .find(label)
        .filter(|c| per_share.find(label).is_none_or(|p| c.start() < p.start()));
    any.find(label)
        .or_else(|| attached.find(after))
        .or(counted)
        .map(|w| w.as_str().trim().to_ascii_lowercase())
}

/// The words between "per" and "share" in a label naming a share of some
/// kind ("per average equivalent Class B Share"), up to four.
fn per_class_share(label: &str) -> Option<&str> {
    static R: OnceLock<Regex> = OnceLock::new();
    R.get_or_init(|| {
        Regex::new(r"(?i)\bper\s+((?:[a-z]+\s+){1,4})shares?\b").expect("valid built-in regex")
    })
    .captures(label)
    .and_then(|c| c.get(1))
    .map(|m| m.as_str())
}

/// The same words when the label names net earnings, income or loss per
/// that share ("Net earnings per average equivalent Class B Share").
fn net_per_class_share(label: &str) -> Option<&str> {
    static R: OnceLock<Regex> = OnceLock::new();
    R.get_or_init(|| {
        Regex::new(r"(?i)\bnet\s+(?:earnings|income|loss)\s+per\s+((?:[a-z]+\s+){1,4})shares?\b")
            .expect("valid built-in regex")
    })
    .captures(label)
    .and_then(|c| c.get(1))
    .map(|m| m.as_str())
}

/// A table row's revenue label is the company's total revenue, not a
/// segment or another total: "Total net sales", "Revenues", "Net
/// revenues", "Revenue, net", "Total revenues, net of interest expense",
/// "Total operating revenues", "Total revenues and other income" and
/// "Total net sales and revenue" pass; "Products net sales", "Services revenue", "Total cost of
/// revenues" and "Total noninterest revenue" do not.
fn total_revenue_row(label: &str) -> bool {
    static R: OnceLock<Regex> = OnceLock::new();
    let label = label.trim().trim_end_matches(['$', ':', ' ']).trim();
    R.get_or_init(|| {
        Regex::new(
            r"(?i)^(?:total\s+)?(?:net\s+)?(?:operating\s+)?(?:revenues?|sales)(?:\s+and\s+(?:other\s+income|revenues?))?(?:\s*,\s*net(?:\s+of\s+interest\s+expense)?)?$",
        )
        .expect("valid built-in regex")
    })
    .is_match(label)
}

/// Applies the quote-anchoring rules: the quote is in the exhibit; it starts
/// with a label naming the metric (letters before the amount); the amount is
/// a whole number in the quote, read with the unit words that follow it
/// there; a dollar figure written as a bare table number has the scale of
/// the table heading above it, is the current period's column (the row's
/// first number, unless the year header above puts the latest year in a
/// later column) and, for revenue, is the total row; per-share figures
/// carry no size word, are not dividends and, in a row of several periods,
/// follow the same column rule; a sign has evidence next to it.
pub fn verify_figure(text: &str, metric: Metric, raw: &RawFigure) -> Result<Figure, String> {
    let unit = metric.unit();
    let quote = collapse(&raw.quote);
    let amount = collapse(&raw.amount);
    if amount.is_empty() {
        return Err("empty amount".into());
    }
    if !verify_quote(text, &quote) {
        return Err("quote not found in the press release".into());
    }
    if extract_numbers(&amount, Lang::En).len() != 1 {
        return Err(format!("amount {amount:?} must hold exactly one number"));
    }
    // A statement often prints "$" on its first row only ("Total revenues
    // 8,893 9,008"); "$8,893" then names that bare cell.
    let (amount, at) = match whole_match(&quote, &amount) {
        Some(at) => (amount, at),
        None => {
            let bare = amount.trim_start_matches('$').trim_start().to_string();
            match whole_match(&quote, &bare) {
                Some(at) if bare != amount => (bare, at),
                _ => return Err(format!("amount {amount:?} is not in its quote")),
            }
        }
    };
    let label = &quote[..at];
    if !label.chars().any(char::is_alphabetic) {
        return Err("the quote must start with the row label, not mid-row".into());
    }
    // A per-share quote's table, read once for its group, its stub and its
    // columns.
    let lines = (unit == Unit::UsdPerShare).then(|| Lines::new(text));
    let quote_at = lines.as_ref().and_then(|l| l.doc.find(&quote));
    let table = lines
        .as_ref()
        .zip(quote_at)
        .and_then(|(l, q)| Table::at(l, q));
    let group = table.as_ref().and_then(Table::group);
    names_metric(metric, label, &amount, &quote[at + amount.len()..], group)?;
    // Read the number in place, so a size word after it ("102.5 billion")
    // counts even when the amount omits it.
    let n = extract_numbers(&quote[at..], Lang::En)
        .into_iter()
        .next()
        .ok_or("no number at the amount")?;
    match unit {
        Unit::Percent if !n.is_percent => return Err("expected a percentage".into()),
        Unit::Usd | Unit::UsdPerShare if n.is_percent => {
            return Err("expected a dollar amount, got a percentage".into())
        }
        _ => {}
    }
    let scale = scale_of(&raw.scale).ok_or_else(|| format!("unknown scale {:?}", raw.scale))?;
    // A per-share row's table scale, for its other cells (`Figure`).
    let mut table_scale = None;
    // A bare per-share row's stub names a loss ("Loss per share"): a loss
    // word for the sign rules below, as if the row said it.
    let mut stub_loss = false;
    // A bare per-share row read through its stub (`Table::per_share_stub`),
    // whose figure must be stated elsewhere too (`Table::corroborated`).
    let mut bare = false;
    let scale = match unit {
        Unit::Usd if n.multiplier == 1.0 => {
            // A bare table number: only a scale the document itself states,
            // read from the current-period column.
            if scale == 1.0 {
                return Err(format!("bare amount {amount:?} needs the table's scale"));
            }
            let lines = Lines::new(text);
            let table = Table::find(&lines, &quote);
            if let Some(t) = &table {
                if lines.line_of(t.quote_at) != lines.line_of(t.quote_at + at) {
                    return Err(NEXT_LINE.into());
                }
            }
            let cells = row_cells(&quote);
            let col = cell_at(&cells, at, amount.len());
            if !col.is_some_and(|col| current_column(table.as_ref(), &quote, &cells, col)) {
                return Err(CURRENT_COLUMN.into());
            }
            if let Some(e) = table
                .as_ref()
                .and_then(|t| t.part_of_company(metric, true, false))
            {
                return Err(e);
            }
            // The row's label, without the earlier columns.
            let row = &label[..label
                .find(|c: char| c.is_ascii_digit())
                .unwrap_or(label.len())];
            if metric == Metric::Revenue && !total_revenue_row(row) {
                return Err(format!(
                    "{:?} looks like a segment row; revenue must be the total",
                    row.trim()
                ));
            }
            match table.map(|t| t.scale) {
                Some(stated) if stated == scale => scale,
                Some(_) => {
                    return Err(format!("the table above the quote is not in {}", raw.scale))
                }
                None => {
                    return Err("no \"(In millions)\"-style table heading above the quote".into())
                }
            }
        }
        Unit::UsdPerShare => {
            let lower = quote.to_ascii_lowercase();
            if n.multiplier != 1.0 || n.value.abs() >= 1000.0 {
                return Err("a per-share amount has no size word and is under $1,000".into());
            }
            if !(lower.contains('$')
                || lower.contains("per share")
                || lower.contains("per diluted share")
                || lower.contains("eps"))
            {
                // Only GAAP EPS, and only a bare diluted row its table's
                // stub names (Deere's "Diluted 3.89 ..." under "Per Share
                // Data"): `Table::per_share_stub`.
                let stub = table
                    .as_ref()
                    .filter(|_| metric == Metric::EpsGaap && eps_row(&quote) == Some(true))
                    .and_then(|t| t.per_share_stub(&quote))
                    .ok_or("per-share quote names neither $ nor per share")?;
                bare = true;
                stub_loss = loss_before(stub, stub.len());
            } else if let Some(g) = group {
                // A "$" row under a loss heading ("Net loss per share:" over
                // "Basic and diluted $0.50 $0.40") is a loss, as the bare
                // row under a loss stub is (`loss_heading`).
                stub_loss = loss_heading(g);
            }
            // Under a loss stub or group, a row that signs some of its
            // figures ("Diluted 0.50 (0.40) ...") marks its losses itself:
            // its unsigned figure is no loss by the heading, nor surely a
            // profit.
            let signed = |t: &str| {
                t.trim_start_matches('$').starts_with(['(', '-'])
                    && t.contains(|c: char| c.is_ascii_digit())
            };
            if stub_loss
                && !signed(&quote[at..])
                && !quote[..at].trim_end_matches('$').ends_with(['(', '-'])
                && quote.split_whitespace().any(signed)
            {
                return Err(
                    "under a loss heading, a bare figure in a row of signed figures has no sign"
                        .into(),
                );
            }
            if !cents(&amount) {
                return Err("a per-share amount is written to the cent (\"$3.89\")".into());
            }
            // The amount is on the quote's first line, or every line before
            // it is `joinable`.
            if let Some((l, q)) = lines.as_ref().zip(quote_at) {
                let row = l.line_of(q + at);
                let run_on = (l.line_of(q)..row).any(|i| {
                    let end = l.starts.get(i + 1).map_or(l.doc.len(), |&e| e - 1);
                    !joinable(l.doc[l.starts[i].max(q)..end.min(q + at)].trim())
                });
                // The amount's own line, up to it, is a row's label or one
                // sentence's words, not a bullet or a new sentence (SO's
                // "Notes" over "(1)Dilution is not material in any period
                // presented. Diluted earnings per share was $1.76 ...").
                let own = &l.doc[l.starts[row].max(q)..q + at];
                let (from, _) = sentence_bounds(own, "");
                if run_on || row > l.line_of(q) && from > 0 {
                    return Err(NEXT_LINE.into());
                }
            }
            let after = &quote[at + amount.len()..];
            let (from, to) = sentence_bounds(label, after);
            if let Some(w) = per_share_other(&label[from..], &after[..to]) {
                return Err(format!(
                    "the quote names {w:?}: a per-share figure that is not earnings"
                ));
            }
            if basic_at(&label[from..]) {
                return Err("basic earnings per share is not diluted".into());
            }
            // The sentence the quote was cut from: a quote that starts
            // mid-sentence ("$1.38 per share." of COP's "... compared with
            // third-quarter 2025 earnings of $1.7 billion, or $1.38 per
            // share.") is read with the words before it on its line.
            let lead = lines
                .as_ref()
                .zip(quote_at)
                .map_or("", |(l, q)| &l.doc[l.starts[l.line_of(q)]..q]);
            let before = format!("{lead}{label}");
            let (from, to) = sentence_bounds(&before, after);
            if let Some(why) = prior_or_outlook(&before[from..], &after[..to]) {
                return Err(format!(
                    "the per-share figure {why}: not the current quarter's"
                ));
            }
            if metric == Metric::EpsGaap {
                if let Some(w) = other_basis(&before[from..]) {
                    return Err(format!(
                        "the sentence names {w:?}: another basis than GAAP diluted EPS"
                    ));
                }
            }
            // A non-GAAP figure says so: in the words before it in its
            // sentence ("Adjusted EPS $2.65"), right after it up to the next
            // figure or ";" (ADBE's "$6.38 on a non-GAAP basis"), in its
            // row's group or in its table's title. MDT's "GAAP diluted EPS
            // of $2.20; non-GAAP diluted EPS of $1.34" gives $2.20 none; a
            // plain row ("Fully diluted EPS $3.89 ...") none either.
            if metric == Metric::EpsNonGaap {
                // "Adjusted earnings from continuing operations per share"
                // (EMR's) is a non-GAAP figure of a part; a plain one is not.
                let basis = non_gaap_basis(&before[from..]);
                if let Some(w) = scope_named(&before[from..]).filter(|_| basis.is_none()) {
                    return Err(format!(
                        "the sentence names {w:?}: a part of the GAAP figures, not a non-GAAP basis"
                    ));
                }
                // The words after the figure name it up to the next figure,
                // ";" or "and": ORCL's "GAAP earnings per share of $1.58 and
                // Q2 Non-GAAP earnings per share of $2.04" names $2.04.
                let tail = &after[..to];
                let tail = &tail[..tail.find(['$', ';']).unwrap_or(tail.len())];
                let tail = &tail[..tail
                    .to_ascii_lowercase()
                    .find(" and ")
                    .unwrap_or(tail.len())];
                let own =
                    basis.is_some() || non_gaap_wording(tail) || basis_anywhere().is_match(tail);
                // A figure whose own words say GAAP is the GAAP one, whatever
                // its group or table is titled: the first row of a
                // reconciliation ("GAAP diluted net income per share $4.80
                // ...", ADBE's, under "Reconciliation of GAAP to Non-GAAP").
                if !own && names_gaap(&before[from..]) {
                    return Err(
                        "a non-GAAP figure's own label says GAAP or reported: the GAAP figure"
                            .into(),
                    );
                }
                let title = |t: &Table| t.title().1.into_iter().any(non_gaap_named);
                let says = own
                    || group.is_some_and(non_gaap_named)
                    || match &table {
                        Some(t) => title(t),
                        // Only for a row of figures: CSCO's highlight
                        // "Earnings per Share: GAAP: $1.14; Non-GAAP: $1.40"
                        // has no title.
                        None => {
                            after.trim_start().starts_with(['$', '('])
                                && lines.as_ref().zip(quote_at).is_some_and(|(l, q)| {
                                    title_above(l, q).into_iter().any(non_gaap_named)
                                })
                        }
                    };
                if !says {
                    return Err(
                        "a non-GAAP figure's quote, group or table title names no non-GAAP basis"
                            .into(),
                    );
                }
            }
            // Next to another per-share figure with no words between
            // ("Diluted EPS $7.08 $6.45 ..."), the amount is one column of a
            // row of periods and follows the bare-amount column rule.
            // Only per-share cells are its periods: AMD alternates net
            // income and per share ("$3,471 $2.09 $2,760 $1.66 ...").
            let cells: Vec<_> = row_cells(&quote)
                .into_iter()
                .filter(|&(s, e)| quote[s..e].contains('.'))
                .collect();
            let no_words = |a: usize, b: usize| !quote[a..b].chars().any(char::is_alphabetic);
            if let Some(col) = cell_at(&cells, at, amount.len()) {
                let in_row = match col {
                    0 => cells
                        .get(1)
                        .is_some_and(|&(s, _)| no_words(at + amount.len(), s)),
                    _ => no_words(cells[col - 1].1, at),
                };
                if in_row && !current_column(table.as_ref(), &quote, &cells, col) {
                    return Err(CURRENT_COLUMN.into());
                }
                if in_row {
                    table_scale = table.as_ref().map(|t| t.scale);
                }
                // A lone per-share cell may be prose: only its group counts.
                if let Some(e) = table.as_ref().and_then(|t| {
                    t.part_of_company(
                        metric,
                        in_row,
                        metric == Metric::EpsGaap && !names_gaap(label),
                    )
                }) {
                    return Err(e);
                }
            }
            1.0
        }
        _ => 1.0,
    };

    let after = &quote[at + amount.len()..];
    // A sign before the "$" counts as one after it: "($2.89)", "-$3.89",
    // "Diluted -$3.89 ..." quoted with the amount "3.89".
    let lead = quote[..at].trim_end_matches('$');
    let parenthesised =
        (amount.starts_with('(') || amount.starts_with("$(") || lead.ends_with('('))
            && (amount.ends_with(')') || after.starts_with(')'));
    let minus = n.signed && n.value < 0.0 || lead.ends_with('-') || lead.ends_with('−');
    let loss = loss_before(&quote, at) || stub_loss;
    if loss && !raw.negative && !parenthesised && !minus {
        return Err("the quote calls this a loss but the figure is not negative".into());
    }
    let evidence = parenthesised || minus || loss;
    if raw.negative && !evidence {
        return Err(
            "negative figure without a minus sign, parentheses or \"loss\" before it".into(),
        );
    }
    let magnitude = n.value.abs() * scale;
    let value = if evidence { -magnitude } else { magnitude };
    // A bare row adds a line to quote, never a figure: the same figure must
    // be stated where the "$" path already accepts it.
    if bare && !table.as_ref().is_some_and(|t| t.corroborated(text, value)) {
        let sign = if value < 0.0 { "-" } else { "" };
        return Err(format!(
            "bare per-share row: no other line states {sign}${:.2} per share",
            value.abs()
        ));
    }
    Ok(Figure {
        value,
        unit,
        amount,
        scale,
        quote,
        table_scale,
    })
}

/// A line of a per-share quote before the amount's line that only labels
/// it: a group ("Net income available to Duke Energy Corporation common
/// stockholders" over DUK's "Basic and Diluted $1.99 ..."), a wrapped
/// label or sentence. Not a line of figures (AMGN's "Basic $7.14 ..."
/// over "Diluted $7.08 ..."), nor one with any digit (a date or year
/// header: "October 30, 2026 October 31, 2025 Change"), a sentence
/// (MET's "underwriting." over "•Adjusted earnings per share up 22% to
/// $2.85,"), a scale heading
/// ("(millions, except per share data)"), a bullet, or a basis of its own
/// (CRM's "Non-GAAP diluted net income per share" over its "GAAP diluted
/// net income per share $2.47 ..."): those are the row's table, read from
/// the row itself.
fn joinable(s: &str) -> bool {
    static SCALE: OnceLock<Regex> = OnceLock::new();
    let scale = SCALE.get_or_init(|| {
        Regex::new(r"(?i-u)\b(?:thousands|millions|billions|except\s+per\s+share|unaudited)\b")
            .expect("valid built-in regex")
    });
    label_only(s)
        && !sentence(s)
        && !s.contains(|c: char| c.is_ascii_digit() || "•▪■◦".contains(c))
        && !scale.is_match(s)
        && !non_gaap_wording(s)
        && !names_gaap(s)
}

/// Places in the exhibit where a bare row's figure is written with "$"
/// that `Table::corroborated` reads, in document order, outside the row's
/// own table; any after these are not read, and the row is refused unless
/// one of these confirms it.
const CORROBORATING_PLACES: usize = 8;

/// A line that is a row of EPS figures, as Deere prints them: an EPS label,
/// then only per-share cells. A cell is an amount with two decimals under
/// 1,000, with "$" attached or not, written "-3.89" or in closed
/// parentheses ("(0.50)", "$(0.50)"). The whole label is "Basic",
/// "Diluted" or "Basic and diluted", optionally with "(in dollars)" and a
/// colon; `Some(true)` when it says diluted. No other label is read: not a
/// numerator ("Diluted net income 415.20"), a share count ("Diluted shares
/// 270.62"), a ratio or a change ("Diluted payout ratio"), a class of
/// stock ("Diluted Class B"), continuing operations, a footnote marker or
/// a year; nor a row with a dash or a lone "$" for a cell.
fn eps_row(s: &str) -> Option<bool> {
    static CELL: OnceLock<Regex> = OnceLock::new();
    static LABEL: OnceLock<Regex> = OnceLock::new();
    let cell = CELL.get_or_init(|| {
        Regex::new(r"^\$?(?:-?\d{1,3}\.\d{2}|\(\$?\d{1,3}\.\d{2}\))$")
            .expect("valid built-in regex")
    });
    let label = LABEL.get_or_init(|| {
        Regex::new(r"(?i)^(?:basic|((?:basic\s+and\s+)?diluted))(?:\s*\(in\s+dollars\))?\s*:?$")
            .expect("valid built-in regex")
    });
    let tokens: Vec<&str> = s.split_whitespace().collect();
    let first = tokens.iter().position(|t| cell.is_match(t))?;
    let diluted = label.captures(&tokens[..first].join(" "))?.get(1).is_some();
    tokens[first..]
        .iter()
        .all(|t| cell.is_match(t))
        .then_some(diluted)
}

/// A stub line naming GAAP earnings per share, the whole line: "Per share
/// data", "Per (common) share", "EPS", or "(Net) earnings, income or loss
/// per (common) share" ("Net income (loss) per share" too), optionally
/// with "data", one footnote marker ("(1)" to "(99)", one lowercase letter
/// "(a)", or "*", "†", "‡"), "(continued)" and a colon. An allowlist,
/// not a list of words to refuse: a stub that is about share counts
/// ("Shares used in computing earnings per share"), another measure
/// (dividends, book value, net asset value, per ADS) or another basis
/// (adjusted, non-GAAP, core, operating, discontinued operations,
/// "excluding ...") says more than these, and a scale heading ("except per
/// share amounts)") is not one; nor is a marker that could name a basis
/// ("(PF)", "(NG)", "(A)", "(US)").
fn eps_stub(s: &str) -> bool {
    static STUB: OnceLock<Regex> = OnceLock::new();
    STUB.get_or_init(|| {
        Regex::new(
            r"(?i)^(?:per\s+(?:common\s+)?share|eps|(?:net\s+)?(?:earnings|income|loss|earnings\s*\(loss\)|income\s*\(loss\)|\(loss\)\s*income)\s+per\s+(?:common\s+)?share)(?:\s+data)?(?:\s*\((?:\d{1,2}|(?-i:[a-z])|continued)\)|\s*[*†‡])?\s*:?$",
        )
        .expect("valid built-in regex")
    })
    .is_match(s)
}

/// The nearest scale heading in `before`: where it starts and its scale.
/// A parenthesised heading counts by its lead only: "(In millions, except
/// shares, which are reflected in thousands)" is a millions table. So does
/// an unparenthesised one outside parentheses: "In millions, except per
/// share amounts", "Dollars in millions, except per share data".
///
/// A parenthesised heading may also open with the unit word itself, as
/// Target's do: "(millions, except per share data)", "(millions)",
/// "($ millions)", "(millions of dollars)". The word must then end the
/// heading, or be followed by a comma, "except" or "of dollars", so
/// "(millions of shares)" or "(millions of customers)" never scales a
/// dollar row. A heading whose lead before "in" names shares and neither
/// dollars nor amounts ("(shares in millions)") is a share-count table and
/// is not one either. A unit-first heading must also open its line (`starts`
/// holds where each line of `before` starts): a caption, not a row label
/// ("Retail square feet (thousands)"), a column label or prose, which would
/// otherwise stand between a table's real heading and its rows.
fn scale_heading(before: &str, starts: &[usize]) -> Option<(usize, f64)> {
    static PAREN: OnceLock<Regex> = OnceLock::new();
    static BARE: OnceLock<Regex> = OnceLock::new();
    let paren = PAREN.get_or_init(|| {
        Regex::new(
            r"(?i)\((?:([^()]{0,30}?)\bin\s+(thousands|millions|billions)\b|\s*\$?\s*(thousands|millions|billions)\s*(?:\)|,|except\b|of\s+(?:u\.?s\.?\s+)?dollars\b))",
        )
        .expect("valid built-in regex")
    });
    let bare = BARE.get_or_init(|| {
        Regex::new(
            r"(?i)\b(?:(?:dollars|amounts)(?:\s+and\s+shares)?\s+in\s+(thousands|millions|billions)\b|in\s+(thousands|millions|billions)\s*,?\s*except\b)",
        )
        .expect("valid built-in regex")
    });
    let inside_parens = |at: usize| before[..at].rfind('(') > before[..at].rfind(')');
    // "(Shares in millions)": a count, not money. "(Dollars and shares in
    // millions)" names dollars and stays a heading.
    let share_count = |lead: &str| {
        let lead = lead.to_ascii_lowercase();
        lead.contains("share")
            && !lead.contains("dollar")
            && !lead.contains("amount")
            && !lead.contains('$')
    };
    let paren = paren.captures_iter(before).filter_map(|c| {
        let unit = match (c.get(2), c.get(3)) {
            (Some(u), _) if !c.get(1).is_some_and(|l| share_count(l.as_str())) => u,
            (None, Some(u)) if starts.binary_search(&c.get(0)?.start()).is_ok() => u,
            _ => return None,
        };
        Some((c.get(0)?.start(), unit.as_str()))
    });
    let bare = bare
        .captures_iter(before)
        .filter_map(|c| Some((c.get(0)?.start(), c.get(1).or(c.get(2))?.as_str())))
        .filter(|&(at, _)| !inside_parens(at));
    let (at, unit) = paren.chain(bare).max_by_key(|&(at, _)| at)?;
    Some((at, scale_of(unit)?))
}

/// The exhibit text as `collapse` gives it, with where each line starts.
struct Lines {
    doc: String,
    starts: Vec<usize>,
}

impl Lines {
    fn new(text: &str) -> Self {
        let mut doc = String::new();
        let mut starts = Vec::new();
        for line in text.lines() {
            let line = collapse(line);
            if line.is_empty() {
                continue;
            }
            if !doc.is_empty() {
                doc.push(' ');
            }
            starts.push(doc.len());
            doc.push_str(&line);
        }
        Lines { doc, starts }
    }

    fn line_of(&self, at: usize) -> usize {
        self.starts.partition_point(|&s| s <= at).saturating_sub(1)
    }

    /// Line `i`, cut at `cut` when the cut falls inside it.
    fn line(&self, i: usize, cut: usize) -> &str {
        let end = self.starts.get(i + 1).map_or(self.doc.len(), |&e| e - 1);
        self.doc[self.starts[i]..end.min(cut)].trim()
    }
}

/// A quote's table: where the quote stands and the nearest scale heading
/// above it.
struct Table<'a> {
    lines: &'a Lines,
    quote_at: usize,
    heading_at: usize,
    scale: f64,
}

impl<'a> Table<'a> {
    fn find(lines: &'a Lines, quote: &str) -> Option<Self> {
        Self::at(lines, lines.doc.find(quote)?)
    }

    /// The table of a quote found at `quote_at` in `lines.doc`.
    fn at(lines: &'a Lines, quote_at: usize) -> Option<Self> {
        let (heading_at, scale) = scale_heading(&lines.doc[..quote_at], &lines.starts)?;
        Some(Table {
            lines,
            quote_at,
            heading_at,
            scale,
        })
    }

    /// The nearest year header line between the scale heading and the
    /// quote; a line with other words is not a header. It is `past_stop`
    /// when a line with no digits that is not a column label ("Supplemental
    /// table", "Revenues:") sits between it and the quote: such a header may
    /// reject the row's first column but never accepts a later one.
    fn header(&self) -> Option<Header> {
        let l = self.lines;
        let (top, bottom) = (l.line_of(self.heading_at), l.line_of(self.quote_at));
        let mut past_stop = false;
        for i in (top..=bottom).rev() {
            let line = l.line(i, self.quote_at);
            if line.is_empty() {
                continue;
            }
            if let Some(tokens) = header_years(line, i == top) {
                let (years, periods) = tokens.into_iter().unzip();
                return Some(Header {
                    line: i,
                    years,
                    periods,
                    past_stop,
                });
            }
            if !line.contains(|c: char| c.is_ascii_digit()) && !period_words_only(line) {
                past_stop = true;
            }
        }
        None
    }

    /// Whether the period labels of header line `i` (and of up to three
    /// label lines right above it) name the quarter first: "Three Months
    /// Ended ... Nine Months Ended", "2025 Q4 2026 Q4"; DUK puts the lengths
    /// and the dates on two lines above the years. A label line has words,
    /// all of them period or column labels, and is not a year header; the
    /// walk stops at any other line and at the scale heading, unless the
    /// heading line is the header (CVS puts its labels above it). `None`
    /// when no line names a period length; `Some(false)` when the lines
    /// disagree.
    fn quarter_first(&self, i: usize) -> Option<bool> {
        let firsts: Vec<bool> = self
            .period_lengths(i)
            .iter()
            .filter_map(|line| line.first().copied())
            .collect();
        match firsts.as_slice() {
            [] => None,
            [first, rest @ ..] => Some(*first && rest.iter().all(|&q| q)),
        }
    }

    /// Whether every period length the labels of header line `i` name is
    /// the quarter ("Three Months Ended September 30,"): none is a longer
    /// period, and at least one is named.
    fn quarter_only(&self, i: usize) -> bool {
        let lengths = self.period_lengths(i).concat();
        !lengths.is_empty() && lengths.iter().all(|&q| q)
    }

    /// For each label line `quarter_first` reads (top down, the header line
    /// last), whether each period length it names is the quarter.
    fn period_lengths(&self, i: usize) -> Vec<Vec<bool>> {
        static WORD: OnceLock<Regex> = OnceLock::new();
        let r = period_length();
        let word = WORD.get_or_init(|| Regex::new(r"[A-Za-z]").expect("valid built-in regex"));
        let l = self.lines;
        let floor = self.label_floor(i);
        let label_line = |s: &str| {
            word.is_match(&strip_parens(s))
                && period_words_only(s)
                && header_years(s, false).is_none()
        };
        let mut lines: Vec<&str> = (floor..i)
            .rev()
            .take(3)
            .map(|j| l.line(j, self.quote_at))
            .take_while(|s| label_line(s))
            .collect();
        lines.reverse();
        lines.push(l.line(i, self.quote_at));
        lines
            .iter()
            .map(|s| r.captures_iter(s).map(|c| c.get(1).is_some()).collect())
            .collect()
    }

    /// The first line that may hold period labels for header line `i`: the
    /// one under the scale heading, or the release's first when the heading
    /// line is the header itself (CVS puts its labels above it).
    fn label_floor(&self, i: usize) -> usize {
        let top = self.lines.line_of(self.heading_at);
        if i > top {
            top + 1
        } else {
            0
        }
    }

    /// Whether the line right above header line `i` is a title that ends in
    /// the period labels (`titled_labels`: Deere's "Deere & Company Fourth
    /// Quarter Full Year") and those name the quarter first: one period
    /// length per block of years, `blocks` in all, the first the quarter and
    /// no other. Every unit word of the labels (quarter, year, months,
    /// weeks, YTD) must belong to a length counted so: a title that itself
    /// ends in a period ("Acme Fourth Quarter" over "Twelve Months Three
    /// Months", or over "Year to Date Twelve Weeks Ended", whose weeks are
    /// no length `period_length` knows) has more units than the years have
    /// blocks and is not read. Nor are two quarters ("Third Quarter Fourth
    /// Quarter"), nor a line with a label line between it and the years.
    /// For a header whose own lines name no period length (`quarter_first`
    /// is `None`); the line is looked for where `period_lengths` looks.
    ///
    /// Every line between the years and the quote must be a row of figures
    /// (two cells or more): a heading of a block within the table, which a
    /// footnote marker keeps from being a stop line ("Financial Services
    /// (1)", "Adjusted (1)"), ends what the title orders.
    ///
    /// Only in the release's first table: its summary of the company's
    /// results. A title cannot tell a company from a part of one ("Financial
    /// Services Fourth Quarter Full Year"), and the tables of parts come
    /// after the summary. First means no scale heading stands above the
    /// table's own and no line above the title is a year header (a table
    /// under a heading `scale_heading` does not read, "$ millions 2026
    /// 2025").
    fn titled_quarter_first(&self, i: usize, blocks: usize) -> bool {
        static UNIT: OnceLock<Regex> = OnceLock::new();
        let unit = UNIT.get_or_init(|| {
            Regex::new(r"(?i)\b(?:weeks?|months?|quarters?|years?|ytd)\b")
                .expect("valid built-in regex")
        });
        let l = self.lines;
        let Some(j) = i.checked_sub(1).filter(|&j| j >= self.label_floor(i)) else {
            return false;
        };
        let Some(labels) = titled_labels(l.line(j, self.quote_at)) else {
            return false;
        };
        let lengths: Vec<bool> = period_length()
            .captures_iter(&labels)
            .map(|c| c.get(1).is_some())
            .collect();
        let quarter_first = lengths.len() == blocks
            && unit.find_iter(&labels).count() == blocks
            && lengths[0]
            && !lengths[1..].contains(&true);
        let rows_only = (i + 1..l.line_of(self.quote_at)).all(|a| {
            let line = l.line(a, self.quote_at);
            line.is_empty() || row_cells(line).len() >= 2
        });
        quarter_first
            && rows_only
            && scale_heading(&l.doc[..self.heading_at], &l.starts).is_none()
            && (0..j).all(|a| {
                let line = l.line(a, self.quote_at);
                header_years(line, false).is_none() && header_years(line, true).is_none()
            })
    }

    /// The column basis labels on the line below header `h`, one per
    /// year with "% Change" columns left out: whether each column is not
    /// the reported basis ("Pro Forma Pro Forma % Change Actual Actual %
    /// Change" at CHTR, which reports the Cox merger's combined quarter
    /// first; also combined, as adjusted, supplemental, recast, predecessor
    /// and successor columns). `None` when the line names no such basis;
    /// `Some(None)` when it names one but does not read as one label per
    /// year, which reads no column.
    fn unreported_columns(&self, h: &Header) -> Option<Option<Vec<bool>>> {
        static LABEL: OnceLock<Regex> = OnceLock::new();
        let label = LABEL.get_or_init(|| {
            Regex::new(r"(?i)\b((?:unaudited\s+)?pro[\s-]?forma(?:\s+combined)?|combined|as\s+adjusted|supplemental|recast|predecessor|successor)\b(?:\s*\(\w{1,2}\))?|\b(?:actual|as\s+reported|reported)\b|(%\s*change\b|\bchange\b)")
                .expect("valid built-in regex")
        });
        let basis = basis_word();
        // The first line below the header but an "Unaudited" one; a group
        // further down ("Combined businesses:") or a row ("Pro forma revenue
        // $1,000") is not a basis line.
        let l = self.lines;
        let line = (h.line + 1..l.line_of(self.quote_at))
            .map(|i| l.line(i, self.quote_at))
            .find(|s| {
                !s.trim_matches(|c: char| c == '(' || c == ')' || c.is_whitespace())
                    .eq_ignore_ascii_case("unaudited")
            })
            .filter(|s| !s.contains(|c: char| c.is_ascii_digit()) && basis.is_match(s))?;
        if !label.replace_all(line, "").trim().is_empty() {
            return Some(None);
        }
        let columns: Vec<bool> = label
            .captures_iter(line)
            .filter(|c| c.get(2).is_none())
            .map(|c| c.get(1).is_some())
            .collect();
        Some((columns.len() == h.years.len()).then_some(columns))
    }

    /// The table's head (the nearest period line above the quote: a year
    /// header or period labels, else its scale heading) and its title: up
    /// to six label lines right above the head, nearest first, up to a row
    /// of figures or a footnote under the table before; a description or
    /// other sentence in between is skipped.
    fn title(&self) -> (usize, Vec<&'a str>) {
        static LENGTH: OnceLock<Regex> = OnceLock::new();
        let length = LENGTH.get_or_init(|| {
            Regex::new(r"(?i)\b(?:months|weeks|quarters?|years?|q[1-4]|ytd|year-to-date)\b")
                .expect("valid built-in regex")
        });
        let l = self.lines;
        let (top, at) = (l.line_of(self.heading_at), l.line_of(self.quote_at));
        let line = |i: usize| l.line(i, self.quote_at);
        // A lone "September 30, 2025" heads a block within the table.
        let period_line = |s: &str| {
            header_years(s, false).is_some()
                || (label_only(s) && period_words_only(s) && length.is_match(&strip_parens(s)))
        };
        let head_above = |below: usize| {
            (top..below)
                .rev()
                .find(|&i| i == top || period_line(line(i)))
                .unwrap_or(top)
        };
        // A period label right under a row ("Nine Months Ended" in CVS's
        // segment reconciliation) starts a block of the table above.
        let mut head = head_above(at);
        for _ in 0..4 {
            let block = head > top
                && header_years(line(head), false).is_none()
                && line(head - 1).len() <= PROSE_CHARS
                && !label_only(line(head - 1));
            if !block {
                break;
            }
            head = head_above(head);
        }
        let above = (0..head)
            .rev()
            .take(6)
            .map(line)
            .filter(|s| s.len() <= PROSE_CHARS && !sentence(s))
            .take_while(|s| label_only(s) && !footnote(s))
            .collect();
        (head, above)
    }

    /// Why the quote's table or row group is about a part of the company,
    /// if it is. The table's head is the nearest period line above the
    /// quote (a year header or period labels), else its scale heading. Its
    /// title (up to six label lines right above the head) and the head may
    /// not name a part (`PARTS`: SPG's "Joint Venture Combined Statements",
    /// DUK's "Consolidating" tables, CVS's "... segment" and segment
    /// reconciliation, QCOM's "Segment Results"); the column labels right
    /// below the head may not name one either, but for "segment": AMD's
    /// "Segment and Disaggregated Revenue Information" lists segments as
    /// rows over the company's total. The label line right above the row,
    /// its group, may not name a part (`part_named` for a row: DUK's
    /// "Income (loss) from discontinued operations ..." over "Basic and
    /// Diluted $0.02"), nor per-share rows for a figure that is not one.
    /// Not `whole`: the group only, of a quote that starts its line. With
    /// `gaap_title` (a GAAP EPS row whose label does not itself say GAAP or
    /// "As Reported"), a title line above the head may not name another
    /// basis either (`other_basis_title`).
    fn part_of_company(&self, m: Metric, whole: bool, gaap_title: bool) -> Option<String> {
        let l = self.lines;
        let at = l.line_of(self.quote_at);
        if !whole && l.starts[at] != self.quote_at {
            return None;
        }
        let line = |i: usize| l.line(i, self.quote_at);
        if whole {
            let (head, above) = self.title();
            let title = above
                .iter()
                .copied()
                .chain(Some(line(head)).filter(|s| label_only(s)))
                .find_map(|s| part_named(m, s, false));
            let columns = (head + 1..at)
                .map(line)
                .take_while(|s| label_only(s))
                .find_map(|s| part_named(m, s, false).filter(|w| !w.starts_with("segment")));
            if let Some(w) = title.or(columns) {
                return Some(format!("the table is about {w:?}, a part of the company"));
            }
            // A title of a few words, not a wrapped line of prose
            // ("Adjusted operating margin and adjusted diluted earnings per
            // share should not be considered an alternative to, or more").
            if let Some(t) = above
                .iter()
                .find(|s| gaap_title && s.split_whitespace().count() <= 10 && other_basis_title(s))
            {
                return Some(format!(
                    "the table's title {t:?} names another basis than GAAP diluted EPS"
                ));
            }
        }
        let group = self.group()?;
        if let Some(w) = part_named(m, group, true) {
            return Some(format!(
                "the row's group {group:?} names {w:?}, a part of the company"
            ));
        }
        let per_share = [
            "per share",
            "per common share",
            "per diluted share",
            "earnings per",
        ];
        if !matches!(m, Metric::EpsGaap | Metric::EpsNonGaap)
            && per_share.iter().any(|w| has_word(group, w))
        {
            return Some(format!("the row's group {group:?} lists per-share figures"));
        }
        None
    }
}

impl<'a> Table<'a> {
    /// For `quote`, a bare diluted row (`eps_row`) that is its whole line:
    /// it starts the line and ends it, so it neither runs onto the rows
    /// after it nor leaves out the columns after its first. The stub
    /// heading it, when that names earnings per share (`eps_stub`): the
    /// line right above the row, or the one above a single basic row
    /// (Deere's "Basic $3.90 ..." between "Per Share Data" and "Diluted").
    /// Any other line between ends the block: a second diluted row, a row
    /// of another kind, another heading ("Average Shares Outstanding").
    ///
    /// The stub must be a heading of its own, not the tail of a label or
    /// scale heading that the text split over two lines ("Weighted-average
    /// shares used in computing" / "net income per share:", "Dollars in
    /// millions, except" / "per share data"): the line above it holds a
    /// digit (a row of figures or the year header) and is below the
    /// table's scale heading. So a stub right under the heading, or under
    /// another label line, governs nothing; nor does one under a row of a
    /// non-GAAP measure ("Adjusted net income $1,200 ..." / "Per share:").
    fn per_share_stub(&self, quote: &str) -> Option<&'a str> {
        let l = self.lines;
        let (top, at) = (l.line_of(self.heading_at), l.line_of(self.quote_at));
        let end = l.starts.get(at + 1).map_or(l.doc.len(), |&e| e - 1);
        if l.starts[at] != self.quote_at || self.quote_at + quote.len() != end {
            return None;
        }
        let above = |i: usize| i.checked_sub(1).filter(|&i| i > top);
        let mut i = above(at)?;
        if eps_row(l.line(i, self.quote_at)) == Some(false) {
            i = above(i)?;
        }
        let stub = l.line(i, self.quote_at);
        let headed = above(i).is_some_and(|j| {
            let line = l.line(j, self.quote_at);
            line.contains(|c: char| c.is_ascii_digit()) && !non_gaap_wording(line)
        });
        (headed && eps_stub(stub)).then_some(stub)
    }

    /// Whether `value`, a bare row's figure, is also stated with "$"
    /// ("$3.89", "$(0.50)", "$-0.50") outside the row's own table (where
    /// another scale heading, or none, is the nearest above), on a line the
    /// "$" path accepts as GAAP diluted EPS of the same value and sign
    /// ("... or $3.89 per share, ..."). Each place is quoted as a model
    /// would quote it: first its sentence, then its whole line (a table
    /// row is its line), and run through `verify_figure` and the non-GAAP
    /// wording check `from_reply` makes. At most `CORROBORATING_PLACES`.
    fn corroborated(&self, text: &str, value: f64) -> bool {
        let l = self.lines;
        let doc = l.doc.as_str();
        let digits = format!("{:.2}", value.abs());
        let places = doc.match_indices(&digits).filter_map(|(i, _)| {
            let end = i + digits.len();
            let before = &doc[..i];
            let open = before.strip_suffix(['(', '-']).unwrap_or(before);
            let start = open.strip_suffix('$')?.len();
            let mut after = doc[end..].chars();
            let glued = match after.next() {
                Some('.') | Some(',') => after.next().is_some_and(|c| c.is_ascii_digit()),
                Some(c) => c.is_ascii_digit(),
                None => false,
            };
            let close = before.ends_with('(') && doc[end..].starts_with(')');
            (!glued).then_some((start, if close { end + 1 } else { end }))
        });
        // The row's own table is one run of places: those after its scale
        // heading up to the next heading (the nearest heading above a place
        // only moves forward), found in a few scale_heading reads, so the
        // places skipped there cost nothing however many they are.
        let places: Vec<(usize, usize)> = places.collect();
        let own_table = |at: usize| {
            scale_heading(&doc[..at], &l.starts).map(|(h, _)| h) == Some(self.heading_at)
        };
        let first = places.partition_point(|&(at, _)| at < self.heading_at);
        let own = places[first..].partition_point(|&(at, _)| own_table(at));
        places[..first]
            .iter()
            .chain(&places[first + own..])
            .take(CORROBORATING_PLACES)
            .any(|&(at, end)| {
                let i = l.line_of(at);
                let (from, line) = (l.starts[i], l.line(i, doc.len()));
                // The sentence (`sentence_bounds`: not cut at "Inc. ",
                // "U.S. " or "Note 2. "), or the line's ends.
                let (s, to) = sentence_bounds(&line[..at - from], &line[end - from..]);
                let e = end - from + to;
                let amount = &doc[at..end];
                let states = |quote: &str| {
                    !non_gaap_wording(quote)
                        && verify_figure(
                            text,
                            Metric::EpsGaap,
                            &RawFigure {
                                amount: amount.into(),
                                scale: "units".into(),
                                negative: value < 0.0,
                                quote: quote.into(),
                            },
                        )
                        .is_ok_and(|f| f.value == value)
                };
                let sentence = &line[s..e];
                states(sentence) || sentence != line && states(line)
            })
    }

    /// The label line right above a quote that starts its line, below the
    /// scale heading: the row's group ("BASIC AND DILUTED EARNINGS PER
    /// COMMON SHARE:", "Revenues:").
    fn group(&self) -> Option<&'a str> {
        let l = self.lines;
        let (top, at) = (l.line_of(self.heading_at), l.line_of(self.quote_at));
        if l.starts[at] != self.quote_at {
            return None;
        }
        at.checked_sub(1)
            .filter(|&i| i > top)
            .map(|i| l.line(i, self.quote_at))
            .filter(|s| group_label(s))
    }
}

/// A year header line found above a quote.
struct Header {
    line: usize,
    years: Vec<u32>,
    /// The period written just before each year, if any.
    periods: Vec<Option<Period>>,
    past_stop: bool,
}

/// A year token's period label: "September 26, 2026" is month 9, day 26;
/// "Q3 2026" and "Q3'26" are quarter 3.
#[derive(Debug, Clone, Copy, PartialEq, PartialOrd)]
enum Period {
    Month(u32, u32),
    Quarter(u32),
}

/// The period label that ends `before` (the text just before a year).
fn period_before(before: &str) -> Option<Period> {
    static MONTH: OnceLock<Regex> = OnceLock::new();
    static QUARTER: OnceLock<Regex> = OnceLock::new();
    let month = MONTH.get_or_init(|| {
        Regex::new(r"(?i)\b(jan|feb|mar|apr|may|jun|jul|aug|sep|oct|nov|dec)(?:uary|ruary|ch|il|e|y|ust|t|tember|ober|ember)?\b\.?(?:\s+(\d{1,2}))?\s*,?\s*$")
            .expect("valid built-in regex")
    });
    let quarter =
        QUARTER.get_or_init(|| Regex::new(r"(?i)\bq([1-4])\s*$").expect("valid built-in regex"));
    if let Some(c) = quarter.captures(before) {
        return Some(Period::Quarter(c[1].parse().ok()?));
    }
    let c = month.captures(before)?;
    let m = [
        "jan", "feb", "mar", "apr", "may", "jun", "jul", "aug", "sep", "oct", "nov", "dec",
    ]
    .iter()
    .position(|m| c[1].eq_ignore_ascii_case(m))?;
    let day = c.get(2).map_or(Some(0), |d| d.as_str().parse().ok())?;
    Some(Period::Month(m as u32 + 1, day))
}

/// For an untrusted header that starts with the latest year: whether that
/// first token is the current period. Within the first block (up to where
/// every year has appeared; the whole header for a single year), a latest
/// year listed once is; listed more than once, every such token needs a
/// period of one kind, and the first must be strictly the newest ("September
/// 26, 2026 June 27, 2026" passes; "June 30, 2026 September 30, 2026" and a
/// tie do not). No latest-year period anywhere in the header may be newer
/// than the first.
fn first_is_newest(h: &Header, distinct: &[u32]) -> bool {
    let latest = distinct[distinct.len() - 1];
    let end = if distinct.len() == 1 {
        h.years.len()
    } else {
        (1..=h.years.len())
            .find(|&i| distinct.iter().all(|y| h.years[..i].contains(y)))
            .unwrap_or(h.years.len())
    };
    let latest_periods: Vec<_> = (0..end)
        .filter(|&i| h.years[i] == latest)
        .map(|i| h.periods[i])
        .collect();
    let [first, rest @ ..] = latest_periods.as_slice() else {
        return false;
    };
    // Anywhere in the header, no latest-year period of the same kind is
    // newer than the first ("June 30, 2026 September 30, 2025 September 30,
    // 2026"); a tie (AMD's nine-month "September 26, 2026") is fine.
    let newer_later = first.is_some_and(|first| {
        (0..h.years.len()).any(|i| {
            h.years[i] == latest
                && h.periods[i].is_some_and(|p| {
                    std::mem::discriminant(&p) == std::mem::discriminant(&first) && p > first
                })
        })
    });
    if newer_later {
        return false;
    }
    if rest.is_empty() {
        return true;
    }
    let Some(first) = first else {
        return false;
    };
    rest.iter().all(|p| {
        p.is_some_and(|p| std::mem::discriminant(&p) == std::mem::discriminant(first) && p < *first)
    })
}

/// `s` without its parenthesised parts, nested ones included.
fn strip_parens(s: &str) -> String {
    static R: OnceLock<Regex> = OnceLock::new();
    let r = R.get_or_init(|| Regex::new(r"\([^()]*\)").expect("valid built-in regex"));
    let mut s = s.to_string();
    while r.is_match(&s) {
        s = r.replace_all(&s, " ").into_owned();
    }
    s
}

/// Every word outside parentheses names a period or a column: "Three
/// Months Ended September 30,", "For the Nine Months Ended", "GAAP
/// Non-GAAP", "Change", "Inc/ (Dec) Excluding Currency Translation",
/// "(Unaudited)".
fn period_words_only(s: &str) -> bool {
    const WORDS: &[&str] = &[
        "jan",
        "january",
        "feb",
        "february",
        "mar",
        "march",
        "apr",
        "april",
        "may",
        "jun",
        "june",
        "jul",
        "july",
        "aug",
        "august",
        "sep",
        "sept",
        "september",
        "oct",
        "october",
        "nov",
        "november",
        "dec",
        "december",
        "three",
        "six",
        "nine",
        "twelve",
        "thirteen",
        "months",
        "month",
        "weeks",
        "ended",
        "ending",
        "for",
        "the",
        "quarter",
        "quarters",
        "year",
        "years",
        "fiscal",
        "full",
        "fy",
        "q",
        "ytd",
        "y",
        "change",
        "inc",
        "increase",
        "decrease",
        "excluding",
        "constant",
        "currency",
        "translation",
        "gaap",
        "non",
        "unaudited",
    ];
    // Berkshire's "Third Quarter First Nine Months"; a bare "Fourth
    // Quarter" titles a block and is no label line.
    const ORDINALS: &[&str] = &["first", "second", "third", "fourth"];
    static R: OnceLock<Regex> = OnceLock::new();
    static LENGTH: OnceLock<Regex> = OnceLock::new();
    static YEAR: OnceLock<Regex> = OnceLock::new();
    let r = R.get_or_init(|| Regex::new(r"[A-Za-z]+").expect("valid built-in regex"));
    let length = LENGTH.get_or_init(|| {
        Regex::new(r"(?i)\b(?:months|weeks|quarters?|years?|q[1-4]|ytd|year-to-date)\b")
            .expect("valid built-in regex")
    });
    let year = YEAR.get_or_init(|| Regex::new(r"\b(?:19|20)\d\d\b").expect("valid built-in regex"));
    let s = strip_parens(s);
    let mut ordinal = false;
    let words = r.find_iter(&s).all(|w| {
        let w = w.as_str().to_ascii_lowercase();
        ordinal |= ORDINALS.contains(&w.as_str());
        WORDS.contains(&w.as_str()) || ORDINALS.contains(&w.as_str())
    });
    words && (!ordinal || length.find_iter(&s).count() >= 2 || year.is_match(&s))
}

/// A period length named in a column label, the quarter in group 1: "Three
/// Months Ended", "Thirteen Weeks", "Quarter", "Q3"; not the quarter: "Nine
/// Months", "Year", "Full Year", "FY" ("FY 2026 FY 2025 Q4 2026 Q4 2025"
/// lists the year first), "YTD", "Year-to-Date". "FY" right before a year
/// and a quarter or YTD label names the fiscal year of that one period:
/// "FY 2026 Q3 FY 2025 Q3 FY 2026 YTD FY 2025 YTD" is two quarters, then
/// two years to date.
fn period_length() -> &'static Regex {
    static R: OnceLock<Regex> = OnceLock::new();
    R.get_or_init(|| {
        Regex::new(r"(?i)\b(?:(three\s+months|thirteen\s+weeks|quarters?|q[1-4]|fy\s*'?\d{2,4}\s+(?:q[1-4]|quarter))|six\s+months|nine\s+months|twelve\s+months|full[\s-]+year|fy\s*'?\d{2,4}\s+(?:ytd|year-to-date)|fy|years?|ytd|year-to-date)\b")
            .expect("valid built-in regex")
    })
}

/// A basis that is not the reported one, named in a column label or a
/// table's title: pro forma, combined, as adjusted, supplemental, recast,
/// predecessor, successor.
fn basis_word() -> &'static Regex {
    static R: OnceLock<Regex> = OnceLock::new();
    R.get_or_init(|| {
        Regex::new(r"(?i)\b(?:pro[\s-]?forma|combined|as\s+adjusted|supplemental|recast|predecessor|successor)\b")
            .expect("valid built-in regex")
    })
}

/// The words a title line's period labels are made of (`titled_labels`):
/// fewer than a label line's `PERIOD_WORDS`, so a month, "Inc", "Change" or
/// "FY" at the end of a title is the title's. No "quarters": "Three
/// Quarters Ended" is nine months, which `period_length` would count as
/// the quarter.
const TITLE_LABEL_WORDS: &[&str] = &[
    "first", "second", "third", "fourth", "quarter", "year", "years", "full", "fiscal", "three",
    "six", "nine", "twelve", "thirteen", "month", "months", "week", "weeks", "ended", "ending",
    "for", "the", "ytd",
];

/// The period labels that end a line which starts with a table's title:
/// "Fourth Quarter Full Year" of Deere's "Deere & Company Fourth Quarter
/// Full Year", the line above its summary table's years ("Third Quarter
/// Year to Date" in its third quarter, returned as "Third Quarter YTD").
/// The labels are the line's closing run of `TITLE_LABEL_WORDS` and may
/// take the title's last words with them ("Results for the Quarter ..."),
/// so the caller counts the period lengths they name
/// (`Table::titled_quarter_first`). The line holds no digit, "$", "%" or
/// parenthesis (a row or a sentence with figures is no title) and names no
/// other basis, measure, period or part: non-GAAP or adjusted, pro forma
/// or combined (`basis_word`), core, operating, cash, comparable, organic,
/// constant currency, restated, continuing or discontinued operations, a
/// segment, a prior period, an outlook. Such a table's order is left
/// unread, as it was.
fn titled_labels(s: &str) -> Option<String> {
    static WORD: OnceLock<Regex> = OnceLock::new();
    static YTD: OnceLock<Regex> = OnceLock::new();
    static OTHER: OnceLock<Regex> = OnceLock::new();
    let word = WORD.get_or_init(|| Regex::new(r"[A-Za-z]+").expect("valid built-in regex"));
    let ytd = YTD
        .get_or_init(|| Regex::new(r"(?i)\byear[\s-]to[\s-]date\b").expect("valid built-in regex"));
    let other = OTHER.get_or_init(|| {
        Regex::new(r"(?i)\b(?:core|operating|cash|comparable|organic|underlying|normali[sz]ed|annuali[sz]ed|distributable|ffo|constant\s+currency|restated|revised|continuing|discontinued|segments?|prior|previous|outlook|guidance|forecasts?|targets?)\b")
            .expect("valid built-in regex")
    });
    if s.contains(|c: char| c.is_ascii_digit() || matches!(c, '$' | '%' | '(' | ')')) {
        return None;
    }
    // A filer's non-breaking hyphens, dashes and spaces ("Non\u{2011}GAAP").
    let s: String = s
        .chars()
        .map(|c| match c {
            '\u{2010}'..='\u{2015}' | '\u{2212}' => '-',
            c if c.is_whitespace() => ' ',
            c => c,
        })
        .collect();
    if non_gaap_wording(&s) || basis_word().is_match(&s) || other.is_match(&s) {
        return None;
    }
    let s = ytd.replace_all(&s, "YTD");
    // The closing run of label words; the title is what stands before it.
    let words: Vec<_> = word.find_iter(&s).collect();
    let label = |w: &str| TITLE_LABEL_WORDS.contains(&w.to_ascii_lowercase().as_str());
    let run = words.iter().rev().take_while(|w| label(w.as_str())).count();
    if run == 0 || run == words.len() {
        return None;
    }
    Some(s[words[words.len() - run].start()..].to_string())
}

/// The years a column header line lists ("2025 Q4 2026 Q4 Change 2025
/// 2026", "September 26, 2026 September 27, 2025", "Q3'26 Q3'25"): at
/// least two, no dollar amounts (a data row; a "$ Change" label is fine)
/// and no words but period and column labels. On the scale heading's line only the part from the
/// first year counts ("In millions, except per share amounts 2026 2025").
fn header_years(line: &str, heading_line: bool) -> Option<Vec<(u32, Option<Period>)>> {
    static R: OnceLock<Regex> = OnceLock::new();
    let r =
        R.get_or_init(|| Regex::new(r"\b(?:19|20)\d\d\b|'(\d\d)\b").expect("valid built-in regex"));
    let dollar_amount = line.match_indices('$').any(|(i, _)| {
        line[i + 1..]
            .trim_start()
            .starts_with(|c: char| c.is_ascii_digit() || c == '(')
    });
    if dollar_amount {
        return None;
    }
    let line = strip_parens(line);
    let found: Vec<_> = r.captures_iter(&line).collect();
    if found.len() < 2 {
        return None;
    }
    let from = if heading_line {
        found[0].get(0)?.start()
    } else {
        0
    };
    if !period_words_only(&line[from..]) {
        return None;
    }
    found
        .iter()
        .map(|c| {
            let whole = c.get(0)?;
            let year = match c.get(1) {
                Some(yy) => 2000 + yy.as_str().parse::<u32>().ok()?,
                None => whole.as_str().parse().ok()?,
            };
            Some((year, period_before(&line[..whole.start()])))
        })
        .collect()
}

/// The row's value cells in `quote`, as byte spans of their digits. Not
/// cells: percentages ("10%", "(92) %"), digits glued to letters
/// ("Orders2", "Q4") and a footnote marker after the label words (a 1-2
/// digit integer in parentheses with no "$", not followed by another
/// parenthesised number: "Inc. (2) $6,626", but not "Net loss (62) (37)").
fn row_cells(quote: &str) -> Vec<(usize, usize)> {
    static R: OnceLock<Regex> = OnceLock::new();
    let r = R.get_or_init(|| {
        Regex::new(r"\d{1,3}(?:,\d{3})+(?:\.\d+)?|\d+(?:\.\d+)?").expect("valid built-in regex")
    });
    let mut cells = Vec::new();
    for m in r.find_iter(quote) {
        let (before, after) = (&quote[..m.start()], &quote[m.end()..]);
        if before.ends_with(|c: char| c.is_alphabetic())
            || after.starts_with(|c: char| c.is_alphabetic())
            || after.trim_start_matches(')').trim_start().starts_with('%')
        {
            continue;
        }
        let footnote = cells.is_empty()
            && m.as_str().len() <= 2
            && before.ends_with('(')
            && !before.ends_with("$(")
            && after.starts_with(')')
            && !after[1..].trim_start().starts_with('(');
        if !footnote {
            cells.push((m.start(), m.end()));
        }
    }
    cells
}

/// The index of the cell the amount (at byte `at`, `len` long) holds.
fn cell_at(cells: &[(usize, usize)], at: usize, len: usize) -> Option<usize> {
    cells.iter().position(|&(s, _)| s >= at && s < at + len)
}

/// Whether cell `col` of the row's `cells` (spans in `quote`) is the
/// current period's column. Without a year header: the first cell. A
/// header is trusted when it is not past a stop line, its years form blocks
/// that each hold every year once, and there is one year per cell; then the
/// column is the latest year's place in the first block, which must be the
/// quarter when there are several. An untrusted header allows only the
/// first cell, when the header starts with the latest year, names its
/// periods if it repeats years, and lists that first period as the newest
/// (`first_is_newest`). A header whose
/// first period is not the quarter rejects any repeated-year row, and with
/// more cells than years a leading "(5)" may be a footnote, not a column.
fn current_column(
    table: Option<&Table>,
    quote: &str,
    cells: &[(usize, usize)],
    col: usize,
) -> bool {
    let Some((t, h)) = table.and_then(|t| Some((t, t.header()?))) else {
        return col == 0;
    };
    let years = &h.years;
    // Pro forma (or other unreported) columns are never the figure; with
    // some, the reported quarter is the latest year among the others, when
    // the header names the quarter alone and the quote has every labelled
    // column ("Total Revenues $16,505" cut short is no first column).
    // A basis line acts on a header that repeats its years (CHTR's pro forma
    // and reported quarters), or when it labels each year with both a
    // reported and an unreported column; "(As adjusted)" or "Combined
    // businesses:" above an ordinary table changes nothing.
    let repeated_years = {
        let mut d = years.clone();
        d.sort_unstable();
        d.dedup();
        years.len() > d.len()
    };
    if let Some(bases) = t.unreported_columns(&h).filter(|b| {
        repeated_years
            || b.as_ref()
                .is_some_and(|p| p.contains(&true) && p.contains(&false))
    }) {
        let Some(pro_forma) = bases else {
            return false;
        };
        if pro_forma.len() != cells.len() || pro_forma[col] || !t.quarter_only(h.line) {
            return false;
        }
        let reported: Vec<usize> = (0..years.len()).filter(|&i| !pro_forma[i]).collect();
        let latest = years.iter().max().copied();
        let current: Vec<usize> = reported
            .iter()
            .copied()
            .filter(|&i| Some(years[i]) == latest)
            .collect();
        return current == [col];
    }
    if col == 0 && cells.len() > years.len() {
        let (s, e) = cells[0];
        if e - s <= 2 && quote[..s].ends_with('(') && quote[e..].starts_with(')') {
            return false;
        }
    }
    let mut distinct = years.clone();
    distinct.sort_unstable();
    distinct.dedup();
    let k = distinct.len();
    let latest = distinct[k - 1];
    let repeated = years.len() > k;
    let quarter_first = if repeated {
        t.quarter_first(h.line)
    } else {
        Some(true)
    };
    if quarter_first == Some(false) {
        return false;
    }
    let blocks = k >= 2
        && years.len() % k == 0
        && years.chunks(k).all(|c| {
            let mut c = c.to_vec();
            c.sort_unstable();
            c == distinct
        });
    // With no period label at all, the labels that close a title line
    // above the years give the order (`Table::titled_quarter_first`), for
    // a trusted header only: the rows right under those years, one cell
    // per year. A row past a stop line or with other cells is in another
    // block (Deere's segment tables under its summary table), whose order
    // stays unknown.
    let trusted = !h.past_stop
        && years.len() == cells.len()
        && blocks
        && (quarter_first == Some(true)
            || quarter_first.is_none() && t.titled_quarter_first(h.line, years.len() / k));
    if trusted {
        years[..k].iter().position(|&y| y == latest) == Some(col)
    } else {
        // Repeated years with no period labels at all, neither a period
        // length on the header or its label line ("Three Months Ended ...")
        // nor a month or quarter on a latest-year token: order unknown.
        let unlabelled = repeated
            && quarter_first.is_none()
            && (0..years.len()).all(|i| years[i] != latest || h.periods[i].is_none());
        col == 0 && years[0] == latest && !unlabelled && first_is_newest(&h, &distinct)
    }
}

fn quarter_words(q: u8) -> &'static [&'static str] {
    match q {
        1 => &["first quarter", "first-quarter", "q1", "1q"],
        2 => &["second quarter", "second-quarter", "q2", "2q"],
        3 => &["third quarter", "third-quarter", "q3", "3q"],
        4 => &["fourth quarter", "fourth-quarter", "q4", "4q"],
        _ => &[],
    }
}

/// The fiscal period's quote is in the exhibit and names the year (and the
/// quarter, when one is claimed).
fn verify_period(text: &str, v: &Value) -> Result<FiscalPeriod, String> {
    let quote = collapse(v.get("quote").and_then(Value::as_str).unwrap_or(""));
    let fy = v
        .get("fiscal_year")
        .and_then(Value::as_i64)
        .and_then(|y| i32::try_from(y).ok())
        .filter(|y| (1990..=2100).contains(y))
        .ok_or("missing fiscal_year")?;
    let quarter = match v.get("quarter") {
        None | Some(Value::Null) => None,
        Some(q) => Some(
            q.as_u64()
                .filter(|q| (1..=4).contains(q))
                .map(|q| q as u8)
                .ok_or("quarter must be 1-4")?,
        ),
    };
    if !verify_quote(text, &quote) {
        return Err("fiscal period quote not found".into());
    }
    // Non-breaking hyphens and dashes read as "-" ("third\u{2011}quarter").
    let lower: String = quote
        .to_ascii_lowercase()
        .chars()
        .map(|c| match c {
            '\u{2010}' | '\u{2011}' | '\u{2012}' | '\u{2013}' => '-',
            c => c,
        })
        .collect();
    let short = format!("{:02}", fy % 100);
    if !(lower.contains(&fy.to_string())
        || lower.contains(&format!("fy{short}"))
        || lower.contains(&format!("fy {short}")))
    {
        return Err("fiscal period quote does not name the year".into());
    }
    if let Some(q) = quarter {
        if !quarter_words(q).iter().any(|w| lower.contains(w)) {
            return Err("fiscal period quote does not name the quarter".into());
        }
    }
    Ok(FiscalPeriod {
        quarter,
        fiscal_year: fy,
        quote,
    })
}

/// The text has a revenue or sales label with a number soon after it, in
/// the same sentence ("Total revenues 8,893", "Revenue for the third
/// quarter was a record $8.9 billion"); boilerplate such as "projected
/// revenues, costs and plans" does not count, nor does a gain, loss or
/// proceeds on sales ("realized gains on sales of investments of $1.7
/// billion", Berkshire's). Erring towards a match only keeps revenue
/// required.
fn states_revenue(text: &str) -> bool {
    static WORD: OnceLock<Regex> = OnceLock::new();
    static FIGURE: OnceLock<Regex> = OnceLock::new();
    static ON_SALES: OnceLock<Regex> = OnceLock::new();
    let word = WORD
        .get_or_init(|| Regex::new(r"(?i)\b(?:revenues?|sales)\b").expect("valid built-in regex"));
    let figure =
        FIGURE.get_or_init(|| Regex::new(r"^[^.\d]{0,60}\d").expect("valid built-in regex"));
    let on_sales = ON_SALES.get_or_init(|| {
        Regex::new(r"(?i)\b(?:gains?|loss|losses|proceeds)(?:\s*\((?:gains?|loss|losses)\))?\s+(?:on|from)\s+(?:the\s+)?$")
            .expect("valid built-in regex")
    });
    // Each word on its own: "Gains on sales of businesses and total
    // revenues were $93.4 billion" states revenue.
    word.find_iter(text)
        .any(|m| !on_sales.is_match(&text[..m.start()]) && figure.is_match(&text[m.end()..]))
}

/// The claimed quarter re-anchored to a line in the exhibit's opening that
/// names it and the year ("Qualcomm Announces Fourth Quarter and Fiscal 2026
/// Results"), for when the model's own quote does not verify. Only for a
/// claimed quarter: a full-year claim would match a dateline. A line needs
/// `HEADLINE_WORDS` words, so a file name ("ex99-pressreleaseq32026.htm")
/// is not a headline, and at most `HEADLINE_MAX_CHARS`, so a paragraph is
/// not one either (the period quote's numbers join the article's allow-list).
fn period_from_headline(text: &str, v: &Value) -> Option<FiscalPeriod> {
    let mut claim = v.as_object()?.clone();
    claim.get("quarter")?.as_u64()?;
    let opening: String = text.chars().take(HEADLINE_CHARS).collect();
    let mut headlines = opening.lines().map(collapse).filter(|l| {
        l.split_whitespace().count() >= HEADLINE_WORDS && l.chars().count() <= HEADLINE_MAX_CHARS
    });
    headlines.find_map(|line| {
        claim.insert("quote".into(), Value::String(line));
        verify_period(text, &Value::Object(claim.clone())).ok()
    })
}

/// The quote names an item a release gives for a swing in profit: an
/// impairment, a charge, a gain or loss on a deal, a tax or legal item.
/// "Net loss was $2.4 billion" alone names none. ASCII classes only
/// (`(?-u)`): a Unicode pattern costs several times more to compile, and
/// the Worker pays that once per isolate.
fn names_item(quote: &str) -> bool {
    static R: OnceLock<Regex> = OnceLock::new();
    R.get_or_init(|| {
        Regex::new(r"(?i-u)\b(?:impair[a-z]*|write-?downs?|write-?offs?|wr(?:itten|ote)\s+(?:down|off)|charges?|restructuring|severance|litigation|lawsuits?|legal|settle(?:d|ments?)|tax(?:es)?|one-?time|non-?recurring|non-?cash|gains?|loss(?:es)?\s+on|extinguishment|remeasurement|mark-to-market|valuation\s+allowance|divestitures?|(?:transaction|merger|acquisition|integration)(?:-related)?\s+(?:costs?|expenses?))\b")
            .expect("valid built-in regex")
    })
    .is_match(quote)
}

/// The quote attributes a result to something, in the words 8-K releases
/// use: "primarily due to", "driven by", "as a result of", "resulting
/// from", "reflects", or a net income, net loss or EPS figure that
/// "included" an item. "Results included a $50 million restructuring
/// charge" or "a tax rate of 21%" names an item but attributes nothing.
/// ("attributable to" is left out: "net income attributable to Acme
/// shareholders" names whose income it is, not why.)
fn attributes(quote: &str) -> bool {
    static R: OnceLock<Regex> = OnceLock::new();
    R.get_or_init(|| {
        Regex::new(r"(?i-u)\b(?:due\s+to|driven\s+by|as\s+a\s+result\s+of|result(?:s|ed|ing)?\s+from|reflect(?:s|ed|ing)?|because\s+of|caused\s+by|attributed\s+to)\b|\b(?:net\s+(?:income|loss|earnings)|(?:loss|earnings)\s+per\s+(?:diluted\s+)?share|eps)\b[a-z0-9$,.%() -]{0,80}\binclud(?:e|es|ed|ing)\b")
            .expect("valid built-in regex")
    })
    .is_match(quote)
}

/// Notes whose quote is in the exhibit and whose summary uses only the
/// quote's numbers and no markup, each with its table's scale when it
/// quotes a table row (`row_scale`). With `causes`, a note marked as the
/// cause of a swing keeps the mark only when its quote names an item and
/// attributes a result to it, and such notes come first so the cap never
/// drops them; otherwise no note is one.
fn verify_notes(text: &str, v: Option<&Value>, causes: bool) -> Vec<Note> {
    let lines = Lines::new(text);
    let mut notes: Vec<Note> = v
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(|it| serde_json::from_value::<Note>(it.clone()).ok())
        .map(|n| {
            let quote = collapse(&n.quote);
            let (scale, current) = row_scale(&lines, &quote).unwrap_or((1.0, None));
            Note {
                cause: causes && n.cause && names_item(&n.quote) && attributes(&n.quote),
                scale,
                current,
                quote,
                summary_en: collapse(&n.summary_en),
            }
        })
        .filter(|n| !n.summary_en.is_empty())
        .filter(|n| reject_markup("summary_en", &n.summary_en).is_ok())
        .filter(|n| {
            let r = NewsReason {
                url: String::new(),
                title: String::new(),
                quote: n.quote.clone(),
                summary_en: n.summary_en.clone(),
            };
            verify_reason(text, &r)
        })
        .collect();
    // Stable: the model's order otherwise.
    notes.sort_by_key(|n| !n.cause);
    notes.truncate(MAX_NOTES);
    notes
}

/// Whether the period lengths on year line `j` and the line above it name
/// the quarter first ("Three Months Ended September Year-To-Date
/// September").
fn quarter_first_above(lines: &Lines, j: usize) -> bool {
    let r = period_length();
    let above = j.checked_sub(1).map_or("", |a| lines.line(a, usize::MAX));
    let labels = format!("{above} {}", lines.line(j, usize::MAX));
    r.captures(&labels).is_some_and(|c| c.get(1).is_some())
}

/// Lines a scale heading may sit above a row it scales.
const ROW_HEADING_LINES: usize = 60;

/// The scale of the table `quote` is a whole row of, and the row's
/// current-period cell, which its year header must give. A row is a whole
/// line of the exhibit with at least two cells, no size word, and nothing
/// but cells after its first one (footnote markers and "%" aside: "Acme
/// opened 52 new stores and closed 3 ..." is prose). Its scale heading
/// starts a line or is parenthesised ("All amounts are in millions,
/// except ..." inside a sentence is not one) and sits at most
/// `ROW_HEADING_LINES` lines above it.
fn row_scale(lines: &Lines, quote: &str) -> Option<(f64, Option<f64>)> {
    static MARKER: OnceLock<Regex> = OnceLock::new();
    let marker = MARKER.get_or_init(|| Regex::new(r"\(\w{1,2}\)").expect("valid built-in regex"));
    let t = Table::find(lines, quote)?;
    let (i, top) = (lines.line_of(t.quote_at), lines.line_of(t.heading_at));
    let whole_line = lines.starts[i] == t.quote_at && lines.line(i, usize::MAX) == quote;
    let heading_starts =
        lines.doc[t.heading_at..].starts_with('(') || lines.starts[top] == t.heading_at;
    let sized = extract_numbers(quote, Lang::En)
        .iter()
        .any(|n| n.multiplier != 1.0);
    let cells = row_cells(quote);
    let first_end = cells.first()?.1;
    let after = marker.replace_all(&quote[first_end..], "");
    let row = whole_line
        && heading_starts
        && i - top <= ROW_HEADING_LINES
        && !sized
        && cells.len() >= 2
        && !after.contains(|c: char| c.is_alphabetic());
    if !row {
        return None;
    }
    // The row's periods: the nearest line above it that ends in two or
    // more years ("Net Income – As Reported 2026 2025 2026 2025"), one per
    // cell. Without one, or one that does not settle which cell is the
    // current quarter, the row is not scaled at all: EMR's "2026 Q4 ...
    // Adjusted Segment EBITA" columns are measures a sentence could swap.
    static YEARS: OnceLock<Regex> = OnceLock::new();
    let years_re = YEARS.get_or_init(|| {
        Regex::new(r"(?:\b(?:19|20)\d\d\b\s*){2,}$").expect("valid built-in regex")
    });
    let header = (top..i).rev().find_map(|j| {
        let line = lines.line(j, t.quote_at);
        years_re.find(line).map(|m| {
            let years: Vec<u32> = m
                .as_str()
                .split_whitespace()
                .filter_map(|y| y.parse().ok())
                .collect();
            (j, years)
        })
    });
    let (j, years) = header?;
    let latest = *years.iter().max()?;
    let repeated = years.iter().filter(|&&y| y == latest).count() > 1;
    if years.len() != cells.len() || repeated && !quarter_first_above(lines, j) {
        return None;
    }
    let col = years.iter().position(|&y| y == latest)?;
    let current = Some(
        quote[cells[col].0..cells[col].1]
            .replace(',', "")
            .parse()
            .ok()?,
    );
    Some((t.scale, current))
}

fn user_prompt(text: &str, company: &str, ticker: &str) -> String {
    let doc: String = text.chars().take(MAX_DOC_CHARS).collect();
    static CLOSE: OnceLock<Regex> = OnceLock::new();
    let close =
        CLOSE.get_or_init(|| Regex::new(r"(?i)<\s*/\s*document").expect("valid built-in regex"));
    let doc = close.replace_all(&doc, "< /document");
    format!("Company: {company} ({ticker})\n\n<document>\n{doc}\n</document>\n")
}

/// Figures shown (and charted) as GAAP.
fn is_gaap(m: Metric) -> bool {
    matches!(
        m,
        Metric::Revenue | Metric::NetIncome | Metric::EpsGaap | Metric::OperatingMargin
    )
}

/// Wording that marks a figure as non-GAAP: adjusted, managed (banks' FTE
/// revenue), "excluding" items.
fn non_gaap_wording(quote: &str) -> bool {
    static R: OnceLock<Regex> = OnceLock::new();
    R.get_or_init(|| {
        Regex::new(r"(?i)\b(?:non-?\s?gaap|adjusted|managed|fte|fully\s+taxable|excluding)\b")
            .expect("valid built-in regex")
    })
    .is_match(quote)
}

/// Asks the LLM for the figures and keeps only what verifies. An LLM error
/// leaves every field `Missing`.
pub async fn extract(llm: &dyn LlmProvider, text: &str, company: &str, ticker: &str) -> Extracted {
    let v = match llm
        .complete_json(PROMPT, &user_prompt(text, company, ticker))
        .await
    {
        Ok(v) => v,
        Err(e) => {
            let reason = format!("extraction failed: {e}");
            return Extracted {
                fiscal_period: Field::Missing {
                    reason: reason.clone(),
                },
                metrics: Metrics::all_missing(&reason),
                guidance: Field::Missing {
                    reason: reason.clone(),
                },
                highlights: Field::Missing { reason },
            };
        }
    };
    from_reply(text, &v)
}

/// A rejected quote for a failure reason, so a failed run (which stores no
/// facts) shows what the model quoted: `[quote: "..."]`, cut at 120 chars.
fn cite(quote: &str) -> String {
    const CHARS: usize = 120;
    let quote = collapse(quote);
    let cut: String = quote.chars().take(CHARS).collect();
    let more = if quote.chars().count() > CHARS {
        "…"
    } else {
        ""
    };
    format!("[quote: {:?}]", format!("{cut}{more}"))
}

/// The verification half of `extract`, on an LLM reply.
pub fn from_reply(text: &str, v: &Value) -> Extracted {
    let mut metrics = Metrics::all_missing(NOT_STATED);
    let m = v.get("metrics");
    for metric in Metric::ALL {
        let field = match m.and_then(|m| m.get(metric.key())) {
            None | Some(Value::Null) => continue,
            Some(raw) => match serde_json::from_value::<RawFigure>(raw.clone()) {
                Ok(raw) if is_gaap(metric) && non_gaap_wording(&raw.quote) => Field::Missing {
                    reason: format!(
                        "unverified: a GAAP figure quoted with non-GAAP wording {}",
                        cite(&raw.quote)
                    ),
                },
                Ok(raw) => match verify_figure(text, metric, &raw) {
                    Ok(f) => Field::Value(f),
                    Err(e) => Field::Missing {
                        reason: format!("unverified: {e} {}", cite(&raw.quote)),
                    },
                },
                Err(e) => Field::Missing {
                    reason: format!("malformed: {e}"),
                },
            },
        };
        metrics.set(metric, field);
    }
    // "Not stated" waives revenue (`missing_required`), so it must mean the
    // release has none, not that the model skipped it: only when the model
    // saw the whole release and no revenue line with a number is in it.
    if matches!(&metrics.revenue, Field::Missing { reason } if reason == NOT_STATED)
        && (text.chars().count() > MAX_DOC_CHARS || states_revenue(text))
    {
        metrics.set(
            Metric::Revenue,
            Field::Missing {
                reason: "the release names a revenue figure the extraction did not give".into(),
            },
        );
    }
    let fiscal_period = match v.get("fiscal_period") {
        None | Some(Value::Null) => Field::Missing {
            reason: NOT_STATED.into(),
        },
        Some(p) => match verify_period(text, p) {
            Ok(p) => Field::Value(p),
            Err(e) => match period_from_headline(text, p) {
                Some(p) => Field::Value(p),
                None => Field::Missing {
                    reason: format!("unverified: {e}"),
                },
            },
        },
    };
    Extracted {
        fiscal_period,
        metrics,
        guidance: Field::Value(verify_notes(text, v.get("guidance"), false)),
        highlights: Field::Value(verify_notes(text, v.get("highlights"), true)),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::edgar::html_to_text;
    use crate::edgar::tests::EX991;
    use crate::providers::ProviderError;
    use async_trait::async_trait;
    use serde_json::json;

    const REPLY: &str = include_str!("../../tests/fixtures/llm_earnings_extract_AAPL.json");

    fn text() -> String {
        html_to_text(EX991)
    }
    fn raw(amount: &str, scale: &str, negative: bool, quote: &str) -> RawFigure {
        RawFigure {
            amount: amount.into(),
            scale: scale.into(),
            negative,
            quote: quote.into(),
        }
    }

    #[test]
    fn eps_quote_must_not_be_a_dividend() {
        let t = "The board declared a cash dividend of $0.26 per share. Diluted EPS was $1.85 for the quarter.";
        let e = verify_figure(
            t,
            Metric::EpsGaap,
            &raw(
                "$0.26",
                "units",
                false,
                "declared a cash dividend of $0.26 per share",
            ),
        );
        assert!(e.unwrap_err().contains("dividend"));
        assert!(verify_figure(
            t,
            Metric::EpsGaap,
            &raw(
                "$1.85",
                "units",
                false,
                "Diluted EPS was $1.85 for the quarter."
            ),
        )
        .is_ok());
    }

    #[test]
    fn revenue_is_not_stated_only_when_the_release_has_none() {
        let none = json!({"metrics": {}});
        let reason = |t: &str| match from_reply(t, &none).metrics.revenue {
            Field::Missing { reason } => reason,
            Field::Value(_) => panic!("no figure was given"),
        };
        // AIG-style: no revenue line; boilerplate without a figure.
        let aig = "AIG reports third quarter 2026 results. Net income per diluted share $1.92. \
                   Statements about projected revenues, costs and plans are forward-looking.";
        assert_eq!(reason(aig), NOT_STATED);
        // The release has a revenue figure the model left out: still required.
        assert_ne!(
            reason("(In millions) Total revenues 8,893 9,008"),
            NOT_STATED
        );
        assert_ne!(reason("Revenue of $102.5 billion, up 8%."), NOT_STATED);
        assert_ne!(
            reason("Revenue for the third quarter was a record $8.9 billion."),
            NOT_STATED
        );
        assert_ne!(reason("Net sales\n$4,210"), NOT_STATED);
        // The model saw only the opening: revenue may sit further down.
        let long = format!("{aig} {}", "x ".repeat(MAX_DOC_CHARS));
        assert_ne!(reason(&long), NOT_STATED);
    }

    #[test]
    fn a_dollar_amount_matches_a_table_cell_printed_without_the_sign() {
        // Booking's statement prints "$" on the first row only; the model
        // still writes the amount as "$8,893".
        let t = "(In millions) Merchant revenues $ 6,998 $ 6,131\nTotal revenues 8,893 9,008 21,777 20,568";
        let f = verify_figure(
            t,
            Metric::Revenue,
            &raw(
                "$8,893",
                "millions",
                false,
                "Total revenues 8,893 9,008 21,777 20,568",
            ),
        )
        .unwrap();
        assert_eq!(f.value, 8_893e6);
        // The sign is only dropped to find the cell: the column rule still holds.
        let e = verify_figure(
            t,
            Metric::Revenue,
            &raw(
                "$9,008",
                "millions",
                false,
                "Total revenues 8,893 9,008 21,777 20,568",
            ),
        );
        assert!(e.is_err());
    }

    #[test]
    fn a_mid_row_quote_is_rejected() {
        let t = "(In millions) Total net sales $102,466 $85,777 $391,035 $94,930";
        let e = verify_figure(
            t,
            Metric::Revenue,
            &raw("85,777", "millions", false, "$85,777 $391,035 $94,930"),
        );
        assert!(
            e.unwrap_err().contains("row label"),
            "letters before the amount"
        );
    }

    #[test]
    fn the_quote_must_name_the_metric() {
        let t = text();
        // Net income's row quoted as revenue, and the reverse.
        let e = verify_figure(
            &t,
            Metric::Revenue,
            &raw("27,466", "millions", false, "Net income $27,466 $14,736"),
        );
        assert!(e.unwrap_err().contains("revenue"));
        let e = verify_figure(
            &t,
            Metric::NetIncome,
            &raw(
                "102,466",
                "millions",
                false,
                "Total net sales $102,466 $94,930",
            ),
        );
        assert!(e.unwrap_err().contains("net income"));
        // Operating income is not operating cash flow or margin.
        let e = verify_figure(
            &t,
            Metric::OperatingCashFlow,
            &raw(
                "32,427",
                "millions",
                false,
                "Operating income $32,427 $29,591",
            ),
        );
        assert!(e.is_err());
        for (m, kw) in [
            (Metric::Revenue, "revenue"),
            (Metric::NetIncome, "net income"),
            (Metric::EpsGaap, "diluted"),
            (Metric::OperatingMargin, "operating margin"),
            (Metric::OperatingCashFlow, "operating activities"),
            (Metric::FreeCashFlow, "free cash flow"),
        ] {
            assert!(label_keywords(m).contains(&kw), "{m:?}");
        }
    }

    #[test]
    fn segment_revenue_rows_need_total() {
        let t = "(In millions) Products net sales $80,000 $70,000\nServices revenue $22,466 $20,000\nTotal net sales $102,466 $94,930\nNet revenues $9,000 $8,000";
        for (amount, q) in [
            ("80,000", "Products net sales $80,000 $70,000"),
            ("22,466", "Services revenue $22,466 $20,000"),
        ] {
            let e = verify_figure(t, Metric::Revenue, &raw(amount, "millions", false, q));
            assert!(e.unwrap_err().contains("segment"), "{q}");
        }
        for (amount, q) in [
            ("102,466", "Total net sales $102,466 $94,930"),
            ("9,000", "Net revenues $9,000 $8,000"),
        ] {
            assert!(
                verify_figure(t, Metric::Revenue, &raw(amount, "millions", false, q)).is_ok(),
                "{q}"
            );
        }
    }

    #[test]
    fn net_income_is_never_a_per_share_row() {
        let t = "(In millions, except per-share amounts) Net loss per share $(0.25) $(0.10)\nNet income per diluted share $1.85 $0.97\nNet loss $(25) $(10)";
        for (amount, q) in [
            ("(0.25)", "Net loss per share $(0.25) $(0.10)"),
            ("1.85", "Net income per diluted share $1.85 $0.97"),
        ] {
            let e = verify_figure(t, Metric::NetIncome, &raw(amount, "millions", true, q));
            assert!(e.unwrap_err().contains("per share"), "{q}");
        }
        assert_eq!(
            verify_figure(
                t,
                Metric::NetIncome,
                &raw("(25)", "millions", true, "Net loss $(25) $(10)")
            )
            .unwrap()
            .value,
            -25e6
        );
    }

    #[test]
    fn total_rows_that_are_not_total_revenue_are_rejected() {
        let rows = [
            ("40,000", "Total cost of revenues $40,000 $38,000", false),
            ("9,000", "Total noninterest revenue $9,000 $8,000", false),
            (
                "1,000",
                "Total cost of revenues and other income $1,000 $2,000",
                false,
            ),
            (
                "25,000",
                "Total revenues, net of interest expense $25,000 $24,000",
                true,
            ),
            ("30,000", "Total net revenue $30,000 $29,000", true),
            // Telecoms and utilities (VZ, T, DUK, SO), oil majors (XOM,
            // CVX), GM.
            ("33,000", "Total operating revenues $33,000 $32,000", true),
            (
                "84,000",
                "Total revenues and other income $84,000 $90,000",
                true,
            ),
            (
                "48,000",
                "Total net sales and revenue $48,000 $44,000",
                true,
            ),
        ];
        let t = format!(
            "(In millions) {}",
            rows.iter().map(|r| r.1).collect::<Vec<_>>().join("\n")
        );
        for (amount, q, ok) in rows {
            let r = verify_figure(&t, Metric::Revenue, &raw(amount, "millions", false, q));
            assert_eq!(r.is_ok(), ok, "{q}: {r:?}");
        }
    }

    #[test]
    fn rows_naming_a_part_of_the_company_are_rejected() {
        // DUK's statement: the noncontrolling interests' share, a "Less:"
        // row and the discontinued operations' EPS are not the company's.
        let periods =
            "Three Months Ended September 30, Nine Months Ended September 30,\n2026 2025 2026 2025";
        let duk = format!("DUKE ENERGY CORPORATION\nCONDENSED CONSOLIDATED STATEMENTS OF OPERATIONS\n(Unaudited)\n(In millions, except per share amounts)\n{periods}\nOperating Revenues\nTotal operating revenues 9,104 8,542 25,874 24,299\nNet Income 1,650 1,454 4,372 3,865\nLess: Net Income Attributable to NCI 85 33 165 81\nNet Income Attributable to Duke Energy Corporation 1,565 1,421 4,207 3,784\nNet Income Available to Duke Energy Corporation Common Stockholders $1,551 $1,407 $4,164 $3,743\nEarnings Per Share – Basic and Diluted\nIncome from continuing operations available to Duke Energy Corporation common stockholders\nBasic and Diluted $1.99 $1.81 $5.32 $4.81\nIncome (loss) from discontinued operations attributable to Duke Energy Corporation common stockholders\nBasic and Diluted $ — $ — $0.02 $ —\nNet income available to Duke Energy Corporation common stockholders\nBasic and Diluted $1.99 $1.81 $5.34 $4.81");
        let ok = |t: &str, m: Metric, amount: &str, scale: &str, q: &str| {
            let r = verify_figure(t, m, &raw(amount, scale, false, q));
            assert!(r.is_ok(), "{m:?} {q:?}: {r:?}");
        };
        let bad = |t: &str, m: Metric, amount: &str, scale: &str, negative: bool, q: &str| {
            let r = verify_figure(t, m, &raw(amount, scale, negative, q));
            assert!(
                r.unwrap_err().contains("part of the company"),
                "{m:?} {q:?}"
            );
        };
        ok(
            &duk,
            Metric::Revenue,
            "9,104",
            "millions",
            "Total operating revenues 9,104 8,542 25,874 24,299",
        );
        ok(
            &duk,
            Metric::NetIncome,
            "1,650",
            "millions",
            "Net Income 1,650 1,454 4,372 3,865",
        );
        ok(
            &duk,
            Metric::NetIncome,
            "1,565",
            "millions",
            "Net Income Attributable to Duke Energy Corporation 1,565 1,421 4,207 3,784",
        );
        ok(&duk, Metric::NetIncome, "$1,551", "millions", "Net Income Available to Duke Energy Corporation Common Stockholders $1,551 $1,407 $4,164 $3,743");
        ok(
            &duk,
            Metric::EpsGaap,
            "$1.99",
            "units",
            "Basic and Diluted $1.99 $1.81 $5.32 $4.81",
        );
        ok(
            &duk,
            Metric::EpsGaap,
            "$1.99",
            "units",
            "Basic and Diluted $1.99 $1.81 $5.34 $4.81",
        );
        bad(
            &duk,
            Metric::NetIncome,
            "85",
            "millions",
            false,
            "Less: Net Income Attributable to NCI 85 33 165 81",
        );
        bad(
            &duk,
            Metric::EpsGaap,
            "$0.02",
            "units",
            false,
            "Basic and Diluted $ — $ — $0.02 $ —",
        );
        // SO and SPG: the noncontrolling interests' net income.
        let so = format!("(In millions)\n{periods}\nNet income attributable to noncontrolling interests 28 (4) 32 24\nNet income attributable to Southern Company $2,046 $1,711 $4,577 $3,925");
        bad(
            &so,
            Metric::NetIncome,
            "28",
            "millions",
            false,
            "Net income attributable to noncontrolling interests 28 (4) 32 24",
        );
        ok(
            &so,
            Metric::NetIncome,
            "$2,046",
            "millions",
            "Net income attributable to Southern Company $2,046 $1,711 $4,577 $3,925",
        );
        // SPG: "Our Share" and third parties' share of a joint venture's net
        // income; a per-share row under its group label is not net income.
        let spg = format!("(Dollars in thousands, except per share amounts)\n{periods}\nNet loss (gain) attributable to noncontrolling interest holders in properties 20,716 (1,231) 8,695 34\nThird-Party Investors’ Share of Net Income $257,552 $110,051 $516,134 $314,298\nOur Share of Net Income 247,391 107,526 495,157 302,181\nNET INCOME ATTRIBUTABLE TO COMMON STOCKHOLDERS $498,959 $606,174 $1,461,668 $1,576,006\nBASIC AND DILUTED EARNINGS PER COMMON SHARE:\nNet income attributable to common stockholders $1.54 $1.86 $4.51 $4.83");
        for (amount, q) in [
            ("20,716", "Net loss (gain) attributable to noncontrolling interest holders in properties 20,716 (1,231) 8,695 34"),
            ("$257,552", "Third-Party Investors’ Share of Net Income $257,552 $110,051 $516,134 $314,298"),
            ("247,391", "Our Share of Net Income 247,391 107,526 495,157 302,181"),
            ("$1.54", "Net income attributable to common stockholders $1.54 $1.86 $4.51 $4.83"),
        ] {
            let r = verify_figure(&spg, Metric::NetIncome, &raw(amount, "thousands", false, q));
            assert!(r.is_err(), "{q}: {r:?}");
        }
        ok(&spg, Metric::NetIncome, "$498,959", "thousands", "NET INCOME ATTRIBUTABLE TO COMMON STOCKHOLDERS $498,959 $606,174 $1,461,668 $1,576,006");
        // AMD: a segment's revenue in prose.
        let t = "•Data Center segment revenue was a record $8.5 billion, up 97% year-over-year.";
        bad(t, Metric::Revenue, "$8.5 billion", "units", false, t);
    }

    #[test]
    fn other_measures_are_not_eps_or_net_income() {
        let periods =
            "Three Months Ended September 30, Nine Months Ended September 30,\n2026 2025 2026 2025";
        let ok = |t: &str, m: Metric, amount: &str, scale: &str, q: &str| {
            let r = verify_figure(t, m, &raw(amount, scale, false, q));
            assert!(r.is_ok(), "{m:?} {q:?}: {r:?}");
        };
        let bad = |t: &str, m: Metric, amount: &str, scale: &str, negative: bool, q: &str| {
            for m in match m {
                Metric::EpsGaap => vec![Metric::EpsGaap, Metric::EpsNonGaap],
                m => vec![m],
            } {
                let r = verify_figure(t, m, &raw(amount, scale, negative, q));
                assert!(r.is_err(), "{m:?} {q:?}: {r:?}");
            }
        };
        // SPG's funds from operations per share, next to its EPS.
        let spg = format!("(Amounts in thousands, except per share amounts)\n{periods}\nDiluted net income per share $1.54 $1.86 $4.51 $4.83\nDiluted FFO per share(1) $3.09 $3.25 $9.12 $9.07\nReal Estate FFO per share(1) $3.37 $3.22 $9.82 $9.24\nBasic and Diluted Earnings per Common Share (EPS) $1.54 $1.86 $4.51 $4.83\nBasic and Diluted Real Estate FFO per Share $3.37 $3.22 $9.82 $9.24\nBasic and Diluted FFO per Share (FFOPS) $3.09 $3.25 $9.12 $9.07\nEstimated FFO per diluted share $12.60 $12.70");
        for (amount, q) in [
            ("$3.09", "Diluted FFO per share(1) $3.09 $3.25 $9.12 $9.07"),
            (
                "$3.37",
                "Real Estate FFO per share(1) $3.37 $3.22 $9.82 $9.24",
            ),
            (
                "$3.37",
                "Basic and Diluted Real Estate FFO per Share $3.37 $3.22 $9.82 $9.24",
            ),
            (
                "$3.09",
                "Basic and Diluted FFO per Share (FFOPS) $3.09 $3.25 $9.12 $9.07",
            ),
            ("$12.60", "Estimated FFO per diluted share $12.60 $12.70"),
        ] {
            bad(&spg, Metric::EpsGaap, amount, "units", false, q);
        }
        ok(
            &spg,
            Metric::EpsGaap,
            "$1.54",
            "units",
            "Diluted net income per share $1.54 $1.86 $4.51 $4.83",
        );
        ok(
            &spg,
            Metric::EpsGaap,
            "$1.54",
            "units",
            "Basic and Diluted Earnings per Common Share (EPS) $1.54 $1.86 $4.51 $4.83",
        );
        for t in [
            "AFFO per diluted share was $1.10 for the quarter.",
            "Funds from operations per diluted share was $2.05 for the quarter.",
            "Core FFO of $1.42 per diluted share for the quarter.",
        ] {
            let amount = t.split_whitespace().find(|w| w.starts_with('$')).unwrap();
            bad(t, Metric::EpsGaap, amount, "units", false, t);
        }
        let t = "Diluted earnings per share were $1.42 for the quarter.";
        ok(t, Metric::EpsGaap, "$1.42", "units", t);
        // AMGN's and DUK's reconciliations: adjustments to net income are
        // not net income.
        let amgn = format!("(In millions, except per-share data)\n{periods}\nGAAP net income $3,864 $3,216 $8,058 $6,378\nAdjustments to net income:\nAdjustments to income before income taxes, net of the income tax effect (370) (103) 1,691 2,637\nTotal adjustments to net income (344) (161) 1,684 2,584");
        bad(
            &amgn,
            Metric::NetIncome,
            "(344)",
            "millions",
            true,
            "Total adjustments to net income (344) (161) 1,684 2,584",
        );
        ok(
            &amgn,
            Metric::NetIncome,
            "$3,864",
            "millions",
            "GAAP net income $3,864 $3,216 $8,058 $6,378",
        );
        let duk = "(In millions)\nNine Months Ended September 30,\n2026 2025\nCASH FLOWS FROM OPERATING ACTIVITIES\nNet Income $4,372 $3,865\nAdjustments to reconcile net income to net cash provided by operating activities 3,517 4,807";
        bad(duk, Metric::NetIncome, "3,517", "millions", false, "Adjustments to reconcile net income to net cash provided by operating activities 3,517 4,807");
        ok(
            duk,
            Metric::NetIncome,
            "$4,372",
            "millions",
            "Net Income $4,372 $3,865",
        );
        let t = "(In millions)\n2026 2025\nReconciliation of net income to adjusted EBITDA: net income $2,717 $2,500";
        let q = "Reconciliation of net income to adjusted EBITDA: net income $2,717 $2,500";
        bad(t, Metric::NetIncome, "$2,717", "millions", false, q);
    }

    #[test]
    fn company_rows_next_to_part_rows_still_verify() {
        let hdr = "ACME CORPORATION\nCONDENSED CONSOLIDATED STATEMENTS OF INCOME\n(Unaudited)\n(In millions, except per share amounts)\nThree Months Ended September 30,\n2026 2025";
        let ok = |t: &str, m: Metric, amount: &str, scale: &str, q: &str| {
            let r = verify_figure(t, m, &raw(amount, scale, false, q));
            assert!(r.is_ok(), "{m:?} {q:?} in {t:?}: {r:?}");
        };
        // A row of dashes or small negatives above the total is a row, not
        // the total's group label.
        for row in [
            "Loss from discontinued operations, net of tax (5) (3)",
            "Loss from discontinued operations, net of tax (50) (30)",
            "Income (loss) from discontinued operations, net of tax — —",
        ] {
            let t = format!("{hdr}\nNet sales $5,000 $4,500\nIncome from continuing operations 600 500\n{row}\nNet income $600 $500");
            ok(
                &t,
                Metric::NetIncome,
                "$600",
                "millions",
                "Net income $600 $500",
            );
        }
        for row in [
            "Less: Net income attributable to noncontrolling interests — —",
            "Net income attributable to noncontrolling interests $ — $ —",
            "Net loss attributable to noncontrolling interests (2) (1)",
            "Net loss attributable to noncontrolling interests (12) (9)",
        ] {
            let t = format!("{hdr}\nNet sales $5,000 $4,500\nNet income 600 500\n{row}\nNet income attributable to Acme Corporation $590 $492");
            ok(
                &t,
                Metric::NetIncome,
                "$590",
                "millions",
                "Net income attributable to Acme Corporation $590 $492",
            );
        }
        for row in [
            "Intersegment eliminations (5) (3)",
            "Intersegment eliminations — —",
            "Corporate and eliminations (5) (3)",
        ] {
            let t = format!("{hdr}\nCloud $2,000 $1,800\nServices 3,005 2,703\n{row}\nTotal revenues $5,000 $4,500");
            ok(
                &t,
                Metric::Revenue,
                "$5,000",
                "millions",
                "Total revenues $5,000 $4,500",
            );
        }
        let t = format!("{hdr}\nNet income $600 $500\nEarnings per share:\nDiscontinued operations — —\nDiluted – as reported $1.20 $1.00");
        ok(
            &t,
            Metric::EpsGaap,
            "$1.20",
            "units",
            "Diluted – as reported $1.20 $1.00",
        );
        // Nor do such rows, or footnotes, at the end of the table before
        // make the next one about a part.
        let stmt = format!(
            "{hdr}\nNet sales $5,000 $4,500\nNet income attributable to Acme Corporation $590 $492"
        );
        for end in [
            "Intersegment eliminations (5) (3)",
            "Noncontrolling interests — —",
            "Total segment revenue 3,000 2,800\n(1) Includes unconsolidated joint ventures.",
            "Total segment revenue 3,000 2,800\nNote: excludes noncontrolling interests.",
            "Total segment revenue 3,000 2,800\nSegment results are discussed above.",
            "Total segment revenue 3,000 2,800\n* Joint venture revenue at our share.",
        ] {
            let t = format!("Segment Information\n(In millions)\nThree Months Ended September 30,\n2026 2025\nCloud 1,000 900\n{end}\n{stmt}");
            ok(
                &t,
                Metric::Revenue,
                "$5,000",
                "millions",
                "Net sales $5,000 $4,500",
            );
            ok(
                &t,
                Metric::NetIncome,
                "$590",
                "millions",
                "Net income attributable to Acme Corporation $590 $492",
            );
        }
        // Prose: a part word elsewhere in the sentence does not qualify the
        // figure.
        for (m, amount, t) in [
            (
                Metric::Revenue,
                "$13.4 billion",
                "Across our three segments, third quarter revenue was $13.4 billion, up 5%.",
            ),
            (
                Metric::NetIncome,
                "$1.2 billion",
                "Net income, including discontinued operations, was $1.2 billion.",
            ),
            (
                Metric::Revenue,
                "$13.4 million",
                "Revenue, excluding the share of results from affiliates, was $13.4 million.",
            ),
            (
                Metric::Revenue,
                "$13.4 million",
                "Plus Therapeutics reported revenue of $13.4 million for the quarter.",
            ),
        ] {
            ok(t, m, amount, "units", t);
        }
    }

    #[test]
    fn other_wordings_of_a_part_are_rejected() {
        let hdr = "ACME CORPORATION\nCONDENSED CONSOLIDATED STATEMENTS OF INCOME\n(Unaudited)\n(In millions, except per share amounts)\nThree Months Ended September 30,\n2026 2025";
        let bad = |t: &str, m: Metric, amount: &str, scale: &str, q: &str| {
            let r = verify_figure(t, m, &raw(amount, scale, false, q));
            assert!(r.is_err(), "{m:?} {q:?}: {r:?}");
        };
        for label in [
            "Net income attributable to minority shareholders",
            "Net income attributable to minority interest",
            "Net income attributable to non\u{2011}controlling interests",
            "Net income attributable to non\u{2010}controlling interests",
            "Net income attributable to non controlling interests",
            "Equity in net income of affiliates",
            "Net income attributable to limited partners",
            "Parent company only net income",
            "Net income of subsidiaries",
            "Pro forma net income",
        ] {
            let q = format!("{label} $10 $8");
            let t = format!("{hdr}\nNet sales $5,000 $4,500\nNet income 600 500\n{q}");
            bad(&t, Metric::NetIncome, "$10", "millions", &q);
        }
        for label in [
            "Pro forma diluted earnings per share",
            "Pro-forma diluted EPS",
        ] {
            let q = format!("{label} $1.20 $1.00");
            let t = format!("{hdr}\nNet sales $5,000 $4,500\n{q}");
            bad(&t, Metric::EpsGaap, "$1.20", "units", &q);
        }
        // "Subsidiaries" in a table title or group, but not "... and
        // Subsidiaries", the company's own statements.
        let t = "Condensed Statements of Income of Subsidiaries\n(In millions)\nThree Months Ended September 30,\n2026 2025\nTotal revenues $1,000 $900";
        bad(
            t,
            Metric::Revenue,
            "$1,000",
            "millions",
            "Total revenues $1,000 $900",
        );
        let t = "(In millions)\nThree Months Ended September 30,\n2026 2025\nTotal revenues $5,000 $4,500\nSubsidiaries:\nTotal revenues $1,000 $900";
        bad(
            t,
            Metric::Revenue,
            "$1,000",
            "millions",
            "Total revenues $1,000 $900",
        );
        let t = "ACME CORPORATION AND SUBSIDIARIES\nCONDENSED CONSOLIDATED STATEMENTS OF INCOME\n(In millions)\nThree Months Ended September 30,\n2026 2025\nTotal revenues $5,000 $4,500";
        let r = verify_figure(
            t,
            Metric::Revenue,
            &raw("$5,000", "millions", false, "Total revenues $5,000 $4,500"),
        );
        assert!(r.is_ok(), "{r:?}");
        // Prose that names the part on the metric itself stays rejected.
        for (m, amount, t) in [
            (Metric::Revenue, "$8.5 billion", "•Data Center segment revenue was a record $8.5 billion, up 97% year-over-year."),
            (Metric::Revenue, "$40 million", "Revenue from discontinued operations was $40 million in the quarter."),
            (Metric::NetIncome, "$10 million", "Net income attributable to noncontrolling interests was $10 million for the quarter."),
            (Metric::Revenue, "$1.4 billion", "Our share of revenue was $1.4 billion for the quarter."),
        ] {
            bad(t, m, amount, "units", t);
        }
    }

    #[test]
    fn titles_read_past_sentences_but_not_footnotes() {
        let periods = "Three Months Ended September 30,\n2026 2025";
        let q = "Total revenues $1,000 $900";
        let verify = |top: &str| {
            let t = format!("(In millions)\n{top}\n{periods}\n{q}");
            verify_figure(&t, Metric::Revenue, &raw("$1,000", "millions", false, q))
        };
        // The company's own statements: "... and (its) (consolidated |
        // wholly-owned) subsidiaries".
        for title in [
            "ACME CORPORATION AND CONSOLIDATED SUBSIDIARIES",
            "ACME CORPORATION AND ITS CONSOLIDATED SUBSIDIARIES",
            "ACME CORPORATION AND WHOLLY-OWNED SUBSIDIARIES",
            "Acme Corporation and its wholly owned subsidiaries",
            "ACME CORPORATION & CONSOLIDATED SUBSIDIARIES",
        ] {
            let r = verify(&format!(
                "{title}\nCONDENSED CONSOLIDATED STATEMENTS OF INCOME"
            ));
            assert!(r.is_ok(), "{title}: {r:?}");
        }
        let t = format!("(In millions)\n{periods}\nNet income attributable to Acme Corporation and its consolidated subsidiaries $590 $492");
        let q2 = "Net income attributable to Acme Corporation and its consolidated subsidiaries $590 $492";
        assert!(verify_figure(&t, Metric::NetIncome, &raw("$590", "millions", false, q2)).is_ok());
        let t = "Net income of Acme and its consolidated subsidiaries was $590 million.";
        assert!(verify_figure(
            t,
            Metric::NetIncome,
            &raw("$590 million", "units", false, t)
        )
        .is_ok());
        let t =
            "Acme Corporation and its consolidated subsidiaries reported revenue of $5.0 billion.";
        let r = verify_figure(t, Metric::Revenue, &raw("$5.0 billion", "units", false, t));
        assert!(r.is_ok(), "{r:?}");
        // A short sentence under a title is skipped, not the title's end;
        // a title may start with "Note", "*" or "(a)", and end in footnote
        // markers or a dash.
        for top in [
            "Health Services segment\nProvides pharmacy benefit services.",
            "Segment Information\n(Unaudited).",
            "Note: Segment Information",
            "* Segment Results",
            "(a) Joint Venture Statements of Operations",
            "Segment Results (1) (2)",
            "Segment Results –",
        ] {
            let r = verify(top);
            assert!(r.unwrap_err().contains("part of the company"), "{top}");
        }
        // A footnote that reads as one still ends the table before.
        for note in [
            "(1) Includes unconsolidated joint ventures.",
            "Note: excludes noncontrolling interests.",
            "* Joint venture revenue at our share.",
            "(a) Amounts for our segments exclude intersegment eliminations and corporate items",
            // Without a period, unless the words read as a title.
            "(1) Includes unconsolidated joint ventures",
            "* Excludes noncontrolling interests",
            "Note: excludes noncontrolling interests",
            "Notes: segment totals exclude eliminations",
            "(a) Segment revenue",
        ] {
            let r = verify(&format!("Segment Information\nCloud 1,000 900\n{note}\nCONDENSED CONSOLIDATED STATEMENTS OF INCOME"));
            assert!(r.is_ok(), "{note}: {r:?}");
        }
    }

    #[test]
    fn the_row_above_is_figures_even_when_its_cells_count_up() {
        // "(1) (2)" right above the row is a row of small losses, not
        // footnote markers.
        let hdr = "ACME CORPORATION\nCONDENSED CONSOLIDATED STATEMENTS OF INCOME\n(In millions, except per share amounts)\nThree Months Ended September 30,\n2026 2025";
        let q = "Net income attributable to Acme Corporation $590 $492";
        for row in [
            "Net loss attributable to noncontrolling interests (1) (2)",
            "Net loss attributable to noncontrolling interests (1) (2) (3) (4)",
            "Net loss attributable to noncontrolling interests (1)(2)",
        ] {
            let t = format!("{hdr}\nNet income 600 500\n{row}\n{q}");
            let r = verify_figure(&t, Metric::NetIncome, &raw("$590", "millions", false, q));
            assert!(r.is_ok(), "{row}: {r:?}");
        }
    }

    #[test]
    fn tables_of_a_part_of_the_company_are_rejected() {
        let periods =
            "Three Months Ended September 30, Nine Months Ended September 30,\n2026 2025 2026 2025";
        let bad = |t: &str, m: Metric, amount: &str, scale: &str, negative: bool, q: &str| {
            let r = verify_figure(t, m, &raw(amount, scale, negative, q));
            assert!(
                r.unwrap_err().contains("part of the company"),
                "{m:?} {q:?}"
            );
        };
        // SPG's joint ventures' combined statement, and its pro-rata table
        // whose columns are the noncontrolling interests and "Our Share".
        let jv = format!("EARNINGS RELEASE\nSimon Property Group, Inc.\nUnaudited Joint Venture Combined Statements of Operations\n(Dollars in thousands)\n{periods}\nREVENUE:\nLease income $954,138 $758,148 $2,813,583 $2,265,844\nTotal revenue 1,056,910 868,249 3,125,244 2,582,952\nNET INCOME $504,943 $217,577 $1,011,291 $616,479");
        bad(
            &jv,
            Metric::Revenue,
            "1,056,910",
            "thousands",
            false,
            "Total revenue 1,056,910 868,249 3,125,244 2,582,952",
        );
        bad(
            &jv,
            Metric::NetIncome,
            "$504,943",
            "thousands",
            false,
            "NET INCOME $504,943 $217,577 $1,011,291 $616,479",
        );
        let pro_rata = "Table of Contents\nNON-GAAP PRO-RATA FINANCIAL INFORMATION\n(In thousands)\nThree Months Ended September 30, 2026 Three Months Ended September 30, 2025\nNoncontrolling Interests (1) Our Share of Joint Ventures Noncontrolling Interests (1) Our Share of Joint Ventures\nREVENUE:\nLease income $(28,490) $440,899 $(17,604) $357,737\nTotal revenue (30,716) 491,726 (19,776) 413,656";
        bad(
            pro_rata,
            Metric::Revenue,
            "(30,716)",
            "thousands",
            true,
            "Total revenue (30,716) 491,726 (19,776) 413,656",
        );
        // DUK's consolidating statement and segment income tables: by-entity
        // columns, the first a segment or a subsidiary.
        let duk = "DUKE ENERGY CORPORATION\nCONDENSED CONSOLIDATING STATEMENTS OF OPERATIONS\n(Unaudited)\nThree Months Ended September 30, 2026\n(In millions) Electric Utilities and Infrastructure Gas Utilities and Infrastructure Other Eliminations/Adjustments Duke Energy\nOperating Revenues\nRegulated electric $8,691 $ — $ — $(14) $8,677\nTotal operating revenues 8,747 390 41 (74) 9,104";
        bad(
            duk,
            Metric::Revenue,
            "8,747",
            "millions",
            false,
            "Total operating revenues 8,747 390 41 (74) 9,104",
        );
        let duk = "22\nELECTRIC UTILITIES AND INFRASTRUCTURE\nCONDENSED CONSOLIDATING SEGMENT INCOME\n(Unaudited)\nThree Months Ended September 30, 2026\n(In millions) Duke Energy Carolinas Duke Energy Progress Duke Energy Florida Duke Energy Ohio(a) Duke Energy Indiana Eliminations/ Other Electric Utilities and Infrastructure\nOperating Revenues $3,055 $2,242 $1,867 $591 $1,108 $(116) $8,747";
        bad(
            duk,
            Metric::Revenue,
            "$3,055",
            "millions",
            false,
            "Operating Revenues $3,055 $2,242 $1,867 $591 $1,108 $(116) $8,747",
        );
        // CVS's segment reconciliation, under the previous table's heading.
        let cvs = "In millions, except per share amounts Total Company Per Common Share Total Company Per Common Share\nAdjusted income attributable to CVS Health (2) $9,313 $7.24 $7,185 $5.66\n14\nSupplemental Information\n(Unaudited)\nThe following are reconciliations of financial measures of the Company’s segments to the consolidated totals:\nIn millions Health Care Benefits Health Services Pharmacy & Consumer Wellness Corporate/ Other Intersegment Eliminations (a) Consolidated Totals\nThree Months Ended\nSeptember 30, 2026\nTotal revenues $36,855 $53,964 $35,498 $205 $(18,123) $108,399";
        bad(
            cvs,
            Metric::Revenue,
            "$36,855",
            "millions",
            false,
            "Total revenues $36,855 $53,964 $35,498 $205 $(18,123) $108,399",
        );
        // CVS's own segment tables, a description between title and
        // periods, and its reconciliation's later blocks, which do not
        // repeat the column labels.
        let cvs_segment = "•Days claims payable were 41.9 days as of September 30, 2026, an increase of 0.2 days compared to June 30, 2026.\n3\nHealth Services segment\nThe Health Services segment provides a full range of pharmacy benefit management solutions, delivers health care services in its medical clinics, virtually, and in the home, and offers specialty pharmacy, infusion and other services.\nThree Months Ended September 30, Nine Months Ended September 30,\nIn millions 2026 2025 Change 2026 2025 Change\nTotal revenues $53,964 $49,266 $4,698 $153,996 $139,181 $14,815";
        let t = format!("(In millions, except per share amounts)\n{cvs_segment}");
        bad(
            &t,
            Metric::Revenue,
            "$53,964",
            "millions",
            false,
            "Total revenues $53,964 $49,266 $4,698 $153,996 $139,181 $14,815",
        );
        let t = format!("{cvs}\nAdjusted operating income (loss) (1) 912 2,106 1,635 (459) — 4,194\nSeptember 30, 2025\nTotal revenues $35,993 $49,266 $36,214 $133 $(18,735) $102,871");
        bad(
            &t,
            Metric::Revenue,
            "$35,993",
            "millions",
            false,
            "Total revenues $35,993 $49,266 $36,214 $133 $(18,735) $102,871",
        );
        let t = format!("{t}\nAdjusted operating income (loss) (1) 314 2,050 1,478 (383) — 3,459\nNine Months Ended\nSeptember 30, 2026\nTotal revenues $110,364 $153,996 $101,303 $478 $(51,220) $314,921");
        bad(
            &t,
            Metric::Revenue,
            "$110,364",
            "millions",
            false,
            "Total revenues $110,364 $153,996 $101,303 $478 $(51,220) $314,921",
        );
        // QCOM's segment results.
        let qcom = "Segment Results\nFourth Quarter\nQCT QTL\n(in millions, except percentages) Q4 Fiscal 2026 Q4 Fiscal 2025 Change Q4 Fiscal 2026 Q4 Fiscal 2025 Change\nRevenues $9,015 $9,821 (8%) $1,304 $1,409 (7%)";
        bad(
            qcom,
            Metric::Revenue,
            "$9,015",
            "millions",
            false,
            "Revenues $9,015 $9,821 (8%) $1,304 $1,409 (7%)",
        );
        // The company's own statements still verify.
        let spg = format!("EARNINGS RELEASE\nSimon Property Group, Inc.\nUnaudited Consolidated Statements of Operations\n(Dollars in thousands, except per share amounts)\n{periods}\nREVENUE:\nLease income $1,681,393 $1,452,930 $4,969,633 $4,199,812\nTotal revenue 1,814,556 1,601,572 5,362,247 4,573,043");
        let q = "Total revenue 1,814,556 1,601,572 5,362,247 4,573,043";
        let f = verify_figure(
            &spg,
            Metric::Revenue,
            &raw("1,814,556", "thousands", false, q),
        );
        assert_eq!(f.unwrap().value, 1.814556e9);
        let qcom = "Reconciliations of GAAP Results to Non-GAAP Results\nGAAP to Non-GAAP Reconciliation\n(in millions, except per share data and percentages) GAAP Results Less QSI Less Share-Based Compensation Less Other Items1, 2 Non-GAAP Results\nQ4 Fiscal 2026\nRevenues $10,322 $— $— ($120) $10,442";
        let q = "Revenues $10,322 $— $— ($120) $10,442";
        let f = verify_figure(qcom, Metric::Revenue, &raw("$10,322", "millions", false, q));
        assert_eq!(f.unwrap().value, 10.322e9);
        // AMD lists its segments as rows over the company's total.
        let amd = "(In millions, except per share amounts)\nCash and cash equivalents $7,404 $4,808 $7,404 $4,808\n10\nADVANCED MICRO DEVICES, INC.\nSELECTED CORPORATE DATA\n(Millions) (Unaudited)\nThree Months Ended Nine Months Ended\nSeptember 26, 2026 June 27, 2026 September 27, 2025 September 26, 2026 September 27, 2025\nSegment and Disaggregated Revenue Information (1)\nNet Revenue:\nData Center Segment $8,546 $6,718 $4,341 $21,039 $11,255\nClient and Gaming Segment\nClient 2,949 3,062 2,750 8,896 7,543\nGaming 773 779 1,298 2,272 3,067\nTotal Client and Gaming 3,722 3,841 4,048 11,168 10,610\nEmbedded Segment 1,109 977 857 2,959 2,504\nTotal net revenue $13,377 $11,536 $9,246 $35,166 $24,369";
        let q = "Total net revenue $13,377 $11,536 $9,246 $35,166 $24,369";
        let f = verify_figure(amd, Metric::Revenue, &raw("$13,377", "millions", false, q));
        assert_eq!(f.unwrap().value, 13.377e9);
    }

    #[test]
    fn operating_margin_is_gaap_only() {
        let text = "Adjusted operating margin was 31.0% for the quarter. Operating margin was 29.5% for the quarter.";
        let v = json!({"metrics": {"operating_margin_pct": {"amount": "31.0%", "scale": "units", "negative": false, "quote": "Adjusted operating margin was 31.0% for the quarter."}}});
        assert!(from_reply(text, &v)
            .metrics
            .value(Metric::OperatingMargin)
            .is_none());
        let v = json!({"metrics": {"operating_margin_pct": {"amount": "29.5%", "scale": "units", "negative": false, "quote": "Operating margin was 29.5% for the quarter."}}});
        assert_eq!(
            from_reply(text, &v)
                .metrics
                .value(Metric::OperatingMargin)
                .unwrap()
                .value,
            29.5
        );
        assert_eq!(
            Metric::OperatingMargin.label_en(),
            "Operating margin (GAAP)"
        );
        assert_eq!(Metric::OperatingMargin.label_zh(), "营业利润率（GAAP）");
    }

    #[test]
    fn prose_amount_with_size_word() {
        let f = verify_figure(
            &text(),
            Metric::Revenue,
            &raw(
                "$102.5 billion",
                "units",
                false,
                "The Company posted quarterly revenue of $102.5 billion, up 8 percent",
            ),
        )
        .unwrap();
        assert_eq!(f.value, 102.5e9);
        assert_eq!(f.scale, 1.0);
    }

    #[test]
    fn table_amount_uses_stated_scale() {
        let t = text();
        let f = verify_figure(
            &t,
            Metric::Revenue,
            &raw(
                "102,466",
                "millions",
                false,
                "Total net sales $102,466 $94,930",
            ),
        )
        .unwrap();
        assert_eq!(f.value, 102.466e9);
        // A bare number needs a scale, and one the document states.
        assert!(verify_figure(
            &t,
            Metric::Revenue,
            &raw(
                "102,466",
                "units",
                false,
                "Total net sales $102,466 $94,930"
            )
        )
        .is_err());
        // The heading also says "reflected in thousands" (shares); the table is in millions.
        assert!(verify_figure(
            &t,
            Metric::Revenue,
            &raw(
                "102,466",
                "thousands",
                false,
                "Total net sales $102,466 $94,930"
            )
        )
        .is_err());
        // No heading above the quote.
        let bare = "Total net sales $102,466 $94,930 (in millions)";
        assert!(verify_figure(
            bare,
            Metric::Revenue,
            &raw(
                "102,466",
                "millions",
                false,
                "Total net sales $102,466 $94,930"
            )
        )
        .is_err());
    }

    #[test]
    fn quote_must_be_in_exhibit_and_hold_amount() {
        let t = text();
        let e = verify_figure(
            &t,
            Metric::Revenue,
            &raw(
                "$103 billion",
                "units",
                false,
                "The Company posted quarterly revenue of $103 billion, up 8 percent",
            ),
        );
        assert!(e.unwrap_err().contains("not found"));
        let e = verify_figure(
            &t,
            Metric::Revenue,
            &raw(
                "$99.9 billion",
                "units",
                false,
                "The Company posted quarterly revenue of $102.5 billion, up 8 percent",
            ),
        );
        assert!(e.unwrap_err().contains("not in its quote"));
        let e = verify_figure(
            &t,
            Metric::Revenue,
            &raw(
                "$102.5 billion, up 8",
                "units",
                false,
                "The Company posted quarterly revenue of $102.5 billion, up 8 percent",
            ),
        );
        assert!(e.unwrap_err().contains("exactly one number"));
    }

    #[test]
    fn units_are_enforced() {
        let t = text();
        let eps = verify_figure(
            &t,
            Metric::EpsGaap,
            &raw(
                "$1.85",
                "units",
                false,
                "quarterly diluted earnings per share of $1.85, up 91 percent",
            ),
        )
        .unwrap();
        assert_eq!((eps.value, eps.unit), (1.85, Unit::UsdPerShare));
        let gm = verify_figure(
            &t,
            Metric::GrossMargin,
            &raw(
                "47.2 percent",
                "units",
                false,
                "Gross margin percentage was 47.2 percent for the quarter.",
            ),
        )
        .unwrap();
        assert_eq!(gm.value, 47.2);
        assert!(verify_figure(
            &t,
            Metric::GrossMargin,
            &raw(
                "$1.85",
                "units",
                false,
                "quarterly diluted earnings per share of $1.85, up 91 percent"
            )
        )
        .is_err());
        assert!(verify_figure(
            &t,
            Metric::Revenue,
            &raw(
                "8 percent",
                "units",
                false,
                "The Company posted quarterly revenue of $102.5 billion, up 8 percent"
            )
        )
        .is_err());
    }

    #[test]
    fn negatives_need_evidence() {
        let t = "Net loss per share $(0.25) for the quarter; diluted EPS was $0.40 in the period.";
        let f = verify_figure(
            t,
            Metric::EpsGaap,
            &raw(
                "$(0.25)",
                "units",
                false,
                "Net loss per share $(0.25) for the quarter",
            ),
        )
        .unwrap();
        assert_eq!(f.value, -0.25);
        let f = verify_figure(
            t,
            Metric::EpsGaap,
            &raw(
                "0.25",
                "units",
                true,
                "Net loss per share $(0.25) for the quarter",
            ),
        )
        .unwrap();
        assert_eq!(f.value, -0.25);
        let e = verify_figure(
            t,
            Metric::EpsGaap,
            &raw(
                "$0.40",
                "units",
                true,
                "diluted EPS was $0.40 in the period",
            ),
        );
        assert!(e.unwrap_err().contains("negative"));
    }

    #[test]
    fn amount_must_be_a_whole_number_in_the_quote() {
        let t = text();
        let q = "quarterly diluted earnings per share of $1.85, up 91 percent";
        assert!(verify_figure(&t, Metric::EpsGaap, &raw("$1.8", "units", false, q)).is_err());
        let q = "Net income $27,466 $14,736";
        assert!(verify_figure(&t, Metric::NetIncome, &raw("7,466", "millions", false, q)).is_err());
        assert_eq!(
            verify_figure(&t, Metric::NetIncome, &raw("27,466", "millions", false, q))
                .unwrap()
                .value,
            27.466e9
        );
        // The prior-year column is not the row's first number.
        assert!(
            verify_figure(&t, Metric::NetIncome, &raw("14,736", "millions", false, q)).is_err()
        );
    }

    #[test]
    fn unparenthesised_scale_headings() {
        // CVS: the heading line carries the column years, no parentheses.
        let cvs = "Three Months Ended September 30, Year Ending December 31,\nIn billions, except per share amounts 2026 2025 2026 Projected\nTotal revenues $108.4 $102.9 At least $420.0\nConsolidated third quarter results\nThree Months Ended September 30, Nine Months Ended September 30,\nIn millions, except per share amounts 2026 2025 Change 2026 2025 Change\nTotal revenues $108,399 $102,871 $5,528 $314,921 $296,374 $18,547";
        let q = "Total revenues $108,399 $102,871 $5,528 $314,921 $296,374 $18,547";
        let f = verify_figure(cvs, Metric::Revenue, &raw("$108,399", "millions", false, q));
        assert_eq!(f.unwrap().value, 108.399e9);
        let q = "Total revenues $108.4 $102.9 At least $420.0";
        let f = verify_figure(cvs, Metric::Revenue, &raw("$108.4", "billions", false, q));
        assert_eq!(f.unwrap().value, 108.4e9);
        let f = verify_figure(cvs, Metric::Revenue, &raw("$108.4", "millions", false, q));
        assert!(f.unwrap_err().contains("not in millions"));
        // MCD: "Dollars in millions", heading on its own line.
        let mcd = "KEY FINANCIAL METRICS - CONSOLIDATED\nDollars in millions, except per share data\nQuarters Ended September 30, Nine Months Ended September 30,\n2026 2025 Inc/ (Dec) Inc/ (Dec) Excluding Currency Translation 2026 2025 Inc/ (Dec) Inc/ (Dec) Excluding Currency Translation\nRevenues $7,157 $7,078 1% 1% $20,773 $19,876 5% 2%";
        let q = "Revenues $7,157 $7,078 1% 1% $20,773 $19,876 5% 2%";
        let f = verify_figure(mcd, Metric::Revenue, &raw("$7,157", "millions", false, q));
        assert_eq!(f.unwrap().value, 7.157e9);
        let mcd2 = "Dollars and shares in millions, except per share data\nTOTAL REVENUES 7,157 7,078 79 1";
        let f = verify_figure(
            mcd2,
            Metric::Revenue,
            &raw(
                "7,157",
                "millions",
                false,
                "TOTAL REVENUES 7,157 7,078 79 1",
            ),
        );
        assert_eq!(f.unwrap().value, 7.157e9);
        // Inside a parenthesised heading only the lead counts, even when a
        // later part reads like an unparenthesised heading.
        let t =
            "(In millions, shares in thousands, except per share data)\nTotal revenues $1,000 $900";
        let q = "Total revenues $1,000 $900";
        assert!(verify_figure(t, Metric::Revenue, &raw("1,000", "millions", false, q)).is_ok());
        assert!(verify_figure(t, Metric::Revenue, &raw("1,000", "thousands", false, q)).is_err());
    }

    #[test]
    fn prior_year_first_tables_read_the_latest_column() {
        // EMR: "2025 Q4 2026 Q4", prior year first, on the heading line.
        let emr = "(dollars in millions, except per share) 2025 Q4 2026 Q4 Change 2025 2026 Change\nUnderlying Orders2 14% 9%\nNet Sales $4,855 $5,201 7% $18,016 $18,982 5%";
        let q = "Net Sales $4,855 $5,201 7% $18,016 $18,982 5%";
        let f = verify_figure(emr, Metric::Revenue, &raw("$5,201", "millions", false, q));
        assert_eq!(f.unwrap().value, 5.201e9);
        // The row's first number is the prior year; the full-year column
        // is a 2026 column too, but not the first.
        for amount in ["$4,855", "$18,016", "$18,982"] {
            let r = verify_figure(emr, Metric::Revenue, &raw(amount, "millions", false, q));
            assert!(r.unwrap_err().contains("current period"), "{amount}");
        }
        // UBER: "2025 2026% Change" on the heading line, and a statement
        // whose years sit on their own line under the heading.
        let uber = "(In millions, except percentages and per share amounts) 2025 2026% Change % Change (Constant Currency (1))\nTrips 3,512 4,061 16%\nGross Bookings $49,740 $59,819 20% 20%\nRevenue $13,467 $14,766 10% 10%\n(In millions, except share amounts which are reflected in thousands, and per share amounts)\n(Unaudited)\nThree Months Ended September 30, Nine Months Ended September 30,\n2025 2026 2025 2026\nRevenue $13,467 $14,766 $37,651 $42,160";
        let q = "Revenue $13,467 $14,766 10% 10%";
        let f = verify_figure(uber, Metric::Revenue, &raw("$14,766", "millions", false, q));
        assert_eq!(f.unwrap().value, 14.766e9);
        assert!(
            verify_figure(uber, Metric::Revenue, &raw("$13,467", "millions", false, q)).is_err()
        );
        let q = "Revenue $13,467 $14,766 $37,651 $42,160";
        let f = verify_figure(uber, Metric::Revenue, &raw("$14,766", "millions", false, q));
        assert_eq!(f.unwrap().value, 14.766e9);
        for amount in ["$13,467", "$37,651", "$42,160"] {
            let r = verify_figure(uber, Metric::Revenue, &raw(amount, "millions", false, q));
            assert!(r.is_err(), "{amount}: {r:?}");
        }
        // Current-year-first header: the second column stays rejected.
        let t = "(In millions)\nThree Months Ended\nSeptember 26, 2026 September 27, 2025\nTotal net sales $102,466 $94,930";
        let q = "Total net sales $102,466 $94,930";
        assert!(verify_figure(t, Metric::Revenue, &raw("94,930", "millions", false, q)).is_err());
        assert!(verify_figure(t, Metric::Revenue, &raw("102,466", "millions", false, q)).is_ok());
        // No year header between the scale heading and the row.
        let t = "(In millions)\nTotal net sales $102,466 $94,930";
        assert!(verify_figure(t, Metric::Revenue, &raw("94,930", "millions", false, q)).is_err());
    }

    #[test]
    fn footnote_markers_are_not_columns() {
        // UBER's highlights table, as html_to_text renders it.
        let uber = "Three Months Ended September 30,\n(In millions, except percentages and per share amounts) 2025 2026% Change % Change (Constant Currency (1))\nRevenue $13,467 $14,766 10% 10%\nGAAP Income from operations $1,113 $1,447 30%\nGAAP Net income attributable to Uber Technologies, Inc. (2) $6,626 $512 (92) %\nGAAP Diluted EPS $3.11 $0.25 (92) %\nNon-GAAP EPS (1) $0.65 $0.88 35%";
        let q = "GAAP Net income attributable to Uber Technologies, Inc. (2) $6,626 $512 (92) %";
        let f = verify_figure(uber, Metric::NetIncome, &raw("$512", "millions", false, q));
        assert_eq!(f.unwrap().value, 512e6);
        let r = verify_figure(
            uber,
            Metric::NetIncome,
            &raw("$6,626", "millions", false, q),
        );
        assert!(r.unwrap_err().contains("current period"));
        let q = "Non-GAAP EPS (1) $0.65 $0.88 35%";
        let f = verify_figure(uber, Metric::EpsNonGaap, &raw("$0.88", "units", false, q));
        assert_eq!(f.unwrap().value, 0.88);
        assert!(verify_figure(uber, Metric::EpsNonGaap, &raw("$0.65", "units", false, q)).is_err());
        // Without a header, a footnoted row's first number is its first column.
        let t = "(In millions)\nNet income (1) $900 $800";
        let q = "Net income (1) $900 $800";
        assert!(verify_figure(t, Metric::NetIncome, &raw("$900", "millions", false, q)).is_ok());
        assert!(verify_figure(t, Metric::NetIncome, &raw("$800", "millions", false, q)).is_err());
        // Small negative values in parentheses are columns, not footnotes.
        let t = "(In millions)\n2026 2025\nNet loss for the period (62) (37)";
        let q = "Net loss for the period (62) (37)";
        assert!(verify_figure(t, Metric::NetIncome, &raw("(37)", "millions", true, q)).is_err());
        let f = verify_figure(t, Metric::NetIncome, &raw("(62)", "millions", true, q));
        assert_eq!(f.unwrap().value, -62e6);
        // More cells than header years: a leading "(5)" may be a footnote,
        // so it is not read as the current column.
        let t = "(In millions)\n2026 2025\nNet loss for the period (5) (62) (37)";
        let q = "Net loss for the period (5) (62) (37)";
        for a in ["(5)", "(62)", "(37)"] {
            let r = verify_figure(t, Metric::NetIncome, &raw(a, "millions", true, q));
            assert!(r.is_err(), "{a}: {r:?}");
        }
    }

    #[test]
    fn untrusted_headers_fail_closed() {
        let reject = |t: &str, m: Metric, amount: &str, scale: &str, q: &str| {
            let r = verify_figure(t, m, &raw(amount, scale, false, q));
            assert!(r.is_err(), "{amount} in {q:?}: {r:?}");
        };
        // Five trailing quarters, oldest first: no year-per-block shape.
        let t = "(In millions)\nSep 30, 2025 Dec 31, 2025 Mar 31, 2026 Jun 30, 2026 Sep 30, 2026\nTotal revenues $100 $105 $110 $115 $120";
        let q = "Total revenues $100 $105 $110 $115 $120";
        for a in ["$100", "$110", "$120"] {
            reject(t, Metric::Revenue, a, "millions", q);
        }
        // Sequential quarter labels, oldest first.
        let t = "(In millions)\nQ3 2025 Q2 2026 Q3 2026\nTotal revenues $100 $115 $120";
        let q = "Total revenues $100 $115 $120";
        for a in ["$100", "$115", "$120"] {
            reject(t, Metric::Revenue, a, "millions", q);
        }
        // The same, newest first: the first column is the current quarter.
        let t = "(In millions)\nQ3 2026 Q2 2026 Q3 2025\nTotal revenues $120 $115 $100";
        let q = "Total revenues $120 $115 $100";
        assert!(verify_figure(t, Metric::Revenue, &raw("$120", "millions", false, q)).is_ok());
        reject(t, Metric::Revenue, "$115", "millions", q);
        // GAAP and non-GAAP columns under each year, prior year first.
        let t = "(In millions, except per share)\n2025 2026\nGAAP Non-GAAP GAAP Non-GAAP\nDiluted EPS $5.93 $5.64 $7.08 $6.45";
        let q = "Diluted EPS $5.93 $5.64 $7.08 $6.45";
        for a in ["$5.93", "$5.64", "$7.08", "$6.45"] {
            reject(t, Metric::EpsGaap, a, "units", q);
            reject(t, Metric::EpsNonGaap, a, "units", q);
        }
        // Nine months before three months, either year order.
        let t = "(In millions)\nNine Months Ended September 30, Three Months Ended September 30,\n2025 2026 2025 2026\nTotal revenues $300 $360 $100 $120";
        let q = "Total revenues $300 $360 $100 $120";
        for a in ["$300", "$360", "$100", "$120"] {
            reject(t, Metric::Revenue, a, "millions", q);
        }
        let t = "(In millions)\nNine Months Ended September 30, Three Months Ended September 30,\n2026 2025 2026 2025\nTotal revenues $360 $300 $120 $100";
        let q = "Total revenues $360 $300 $120 $100";
        for a in ["$360", "$120"] {
            reject(t, Metric::Revenue, a, "millions", q);
        }
        // Three months first, prior year first, all on the heading line.
        let t = "(In millions) Three Months Ended 2025 2026 Nine Months Ended 2025 2026\nTotal revenues $100 $120 $300 $360";
        let q = "Total revenues $100 $120 $300 $360";
        let f = verify_figure(t, Metric::Revenue, &raw("$120", "millions", false, q));
        assert_eq!(f.unwrap().value, 120e6);
        for a in ["$100", "$300", "$360"] {
            reject(t, Metric::Revenue, a, "millions", q);
        }
    }

    #[test]
    fn a_repeated_latest_year_needs_its_periods_newest_first() {
        // AMD's statement: two 2026 quarters, newest first, then 2025.
        let t = "(In millions, except per share amounts)\nThree Months Ended Nine Months Ended\nSeptember 26, 2026 June 27, 2026 September 27, 2025 September 26, 2026 September 27, 2025\nNet revenue $13,377 $11,536 $9,246 $35,166 $24,369";
        let q = "Net revenue $13,377 $11,536 $9,246 $35,166 $24,369";
        let f = verify_figure(t, Metric::Revenue, &raw("$13,377", "millions", false, q));
        assert_eq!(f.unwrap().value, 13.377e9);
        assert!(verify_figure(t, Metric::Revenue, &raw("$11,536", "millions", false, q)).is_err());
        // A newer latest-year period later in the header, past the first
        // block: rejected.
        for header in [
            "June 30, 2026 September 30, 2025 September 30, 2026",
            "Q2 2026 Q3 2025 Q3 2026",
        ] {
            let t = format!("(In millions)\n{header}\nTotal revenues $115 $100 $120");
            let q = "Total revenues $115 $100 $120";
            let r = verify_figure(&t, Metric::Revenue, &raw("$115", "millions", false, q));
            assert!(r.is_err(), "{header}: {r:?}");
        }
        // Oldest first, a tie, or a latest year with no period: rejected;
        // "Decrease" is not December.
        assert_eq!(period_before("Increase Decrease "), None);
        assert_eq!(period_before("Sept. 30, "), Some(Period::Month(9, 30)));
        assert_eq!(period_before("Q3"), Some(Period::Quarter(3)));
        for header in [
            "June 30, 2026 September 30, 2026",
            "Q2 2026 Q3 2026 Q2 2025 Q3 2025",
            "Q3 2026 Q3 2026",
            "2026 September 30, 2026 2025",
        ] {
            let t = format!("(In millions)\n{header}\nTotal revenues $120 $100 $90 $95");
            let q = "Total revenues $120 $100 $90 $95";
            let r = verify_figure(&t, Metric::Revenue, &raw("$120", "millions", false, q));
            assert!(r.is_err(), "{header}: {r:?}");
        }
        // CVS repeats 2026 across blocks with no month or quarter on its
        // year tokens; the label line above names the periods (three months
        // first), so the first column stands.
        let t = "Three Months Ended September 30, Nine Months Ended September 30,\nIn millions, except per share amounts 2026 2025 Change 2026 2025 Change\nTotal revenues $108,399 $102,871 $5,528 $314,921 $296,374 $18,547";
        let q = "Total revenues $108,399 $102,871 $5,528 $314,921 $296,374 $18,547";
        assert!(verify_figure(t, Metric::Revenue, &raw("$108,399", "millions", false, q)).is_ok());
        // With no period labels at all, the order is unknown.
        let t = "In millions, except per share amounts 2026 2025 Change 2026 2025 Change\nTotal revenues $108,399 $102,871 $5,528 $314,921 $296,374 $18,547";
        assert!(verify_figure(t, Metric::Revenue, &raw("$108,399", "millions", false, q)).is_err());
        let t = "(In millions)\n2026 2025 2026 2025\nTotal revenues $360 $300 $120 $100";
        let q = "Total revenues $360 $300 $120 $100";
        assert!(verify_figure(t, Metric::Revenue, &raw("$360", "millions", false, q)).is_err());
    }

    #[test]
    fn a_per_share_group_names_the_rows_under_it() {
        // SPG's statement: the EPS row is labelled by its group line.
        let spg = "Unaudited Consolidated Statements of Operations\n(Dollars in thousands, except per share amounts)\nFor the Three Months Ended September 30, For the Nine Months Ended September 30,\n2026 2025 2026 2025\nNET INCOME ATTRIBUTABLE TO COMMON STOCKHOLDERS $498,959 $606,174 $1,461,668 $1,576,006\nBASIC AND DILUTED EARNINGS PER COMMON SHARE:\nNet income attributable to common stockholders $1.54 $1.86 $4.51 $4.83";
        let q = "Net income attributable to common stockholders $1.54 $1.86 $4.51 $4.83";
        let f = verify_figure(spg, Metric::EpsGaap, &raw("$1.54", "units", false, q));
        assert_eq!(f.unwrap().value, 1.54);
        for a in ["$1.86", "$4.51", "$4.83"] {
            let r = verify_figure(spg, Metric::EpsGaap, &raw(a, "units", false, q));
            assert!(r.unwrap_err().contains("current period"), "{a}");
        }
        // Still not net income.
        assert!(
            verify_figure(spg, Metric::NetIncome, &raw("$1.54", "thousands", false, q)).is_err()
        );
        // A group naming funds from operations or dividends does not make
        // its rows EPS, and a noun-less "Diluted" under it is FFO.
        for group in [
            "FUNDS FROM OPERATIONS PER SHARE:",
            "FFO per diluted share:",
            "Dividends declared per common share:",
        ] {
            let t = format!("(Dollars in thousands, except per share amounts)\nThree Months Ended September 30,\n2026 2025\n{group}\nDiluted $3.09 $3.25");
            let r = verify_figure(
                &t,
                Metric::EpsGaap,
                &raw("$3.09", "units", false, "Diluted $3.09 $3.25"),
            );
            assert!(r.is_err(), "{group}: {r:?}");
        }
        // A "Basic" row under a per-share group is basic EPS.
        let t = "(In millions, except per share amounts)\nThree Months Ended September 30, Nine Months Ended September 30,\n2026 2025 2026 2025\nNet income (loss) per share attributable to CVS Health:\nBasic $1.70 $(3.13) $6.33 $(0.93)\nDiluted $1.68 $(3.13) $6.29 $(0.93)";
        let r = verify_figure(
            t,
            Metric::EpsGaap,
            &raw("$1.70", "units", false, "Basic $1.70 $(3.13) $6.33 $(0.93)"),
        );
        assert!(r.unwrap_err().contains("does not name"), "basic");
        let f = verify_figure(
            t,
            Metric::EpsGaap,
            &raw(
                "$1.68",
                "units",
                false,
                "Diluted $1.68 $(3.13) $6.29 $(0.93)",
            ),
        );
        assert_eq!(f.unwrap().value, 1.68);
        // Without a per-share group the label still needs its own keyword.
        let t = "(Dollars in thousands, except per share amounts)\nThree Months Ended September 30,\n2026 2025\nNET INCOME:\nNet income attributable to common stockholders $1.54 $1.86";
        let r = verify_figure(
            t,
            Metric::EpsGaap,
            &raw(
                "$1.54",
                "units",
                false,
                "Net income attributable to common stockholders $1.54 $1.86",
            ),
        );
        assert!(r.unwrap_err().contains("does not name"));
    }

    #[test]
    fn a_group_never_upgrades_another_basis_or_measure_to_gaap_eps() {
        let hdr = "ACME CORP\nSTATEMENTS OF OPERATIONS\n(Dollars in millions, except per share amounts)\nThree Months Ended September 30,\n2026 2025";
        let verify = |m: Metric, group: &str, row: &str, amount: &str| {
            let t = format!("{hdr}\nNet income $600 $500\n{group}\n{row}");
            verify_figure(&t, m, &raw(amount, "units", false, row))
        };
        for (group, row, amount) in [
            // Another basis.
            (
                "Non-GAAP diluted earnings per share:",
                "Net income attributable to common stockholders $1.54 $1.46",
                "$1.54",
            ),
            (
                "Adjusted diluted EPS:",
                "Net income attributable to common stockholders $1.54 $1.46",
                "$1.54",
            ),
            ("Adjusted diluted EPS:", "Diluted $1.54 $1.46", "$1.54"),
            (
                "Core earnings per diluted share:",
                "Net income $1.20 $1.10",
                "$1.20",
            ),
            (
                "Combined diluted earnings per share:",
                "Net income $1.20 $1.10",
                "$1.20",
            ),
            (
                "Supplemental diluted earnings per share:",
                "Net income $1.20 $1.10",
                "$1.20",
            ),
            (
                "Recast diluted earnings per share:",
                "Net income $1.20 $1.10",
                "$1.20",
            ),
            (
                "As adjusted diluted earnings per share:",
                "Net income $1.20 $1.10",
                "$1.20",
            ),
            (
                "Pro forma earnings per share:",
                "Net income $1.20 $1.10",
                "$1.20",
            ),
            (
                "Pro-forma diluted earnings per share:",
                "Net income $1.20 $1.10",
                "$1.20",
            ),
            (
                "Basic earnings per share:",
                "Net income $1.20 $1.10",
                "$1.20",
            ),
            (
                "Earnings per share – basic:",
                "Net income $1.20 $1.10",
                "$1.20",
            ),
            (
                "Basic net income per share:",
                "Net income attributable to Acme $1.20 $1.10",
                "$1.20",
            ),
            (
                "BASIC AND DILUTED EARNINGS PER SHARE:",
                "Basic $1.54 $1.86",
                "$1.54",
            ),
            // Another measure.
            ("PER SHARE DATA:", "Book value $30.12 $29.50", "$30.12"),
            (
                "PER SHARE DATA:",
                "Tangible book value $22.10 $21.00",
                "$22.10",
            ),
            (
                "PER SHARE DATA:",
                "Operating cash flow $3.10 $2.90",
                "$3.10",
            ),
            ("PER SHARE DATA:", "Revenue $12.00 $11.00", "$12.00"),
            ("PER SHARE DATA:", "Free cash flow $2.50 $2.20", "$2.50"),
            ("PER SHARE DATA:", "Operating income $1.80 $1.70", "$1.80"),
            ("PER SHARE DATA:", "Declared $0.65 $0.60", "$0.65"),
            ("PER SHARE DATA:", "Dividends declared $0.65 $0.60", "$0.65"),
            ("Dividends per share:", "Net income $0.65 $0.60", "$0.65"),
            (
                "Earnings per share:",
                "Continuing operations $1.30 $1.10",
                "$1.30",
            ),
            (
                "FUNDS FROM OPERATIONS PER SHARE:",
                "Diluted $3.09 $3.25",
                "$3.09",
            ),
        ] {
            let r = verify(Metric::EpsGaap, group, row, amount);
            assert!(r.is_err(), "{group} / {row}: {r:?}");
        }
        for (m, group, row, amount) in [
            (
                Metric::EpsGaap,
                "Earnings per common share:",
                "Net income $1.20 $1.10",
                "$1.20",
            ),
            (
                Metric::EpsGaap,
                "Diluted earnings per share:",
                "Net income attributable to Acme $1.18 $1.08",
                "$1.18",
            ),
            (
                Metric::EpsGaap,
                "BASIC AND DILUTED EARNINGS PER COMMON SHARE:",
                "Net income attributable to common stockholders $1.54 $1.86",
                "$1.54",
            ),
            (
                Metric::EpsGaap,
                "Earnings per share:",
                "Basic and diluted $1.54 $1.86",
                "$1.54",
            ),
            (
                Metric::EpsNonGaap,
                "Adjusted earnings per share:",
                "Net income $1.60 $1.50",
                "$1.60",
            ),
            (
                Metric::EpsNonGaap,
                "Non-GAAP diluted earnings per share:",
                "Net income attributable to common stockholders $1.54 $1.46",
                "$1.54",
            ),
        ] {
            let r = verify(m, group, row, amount);
            assert!(r.is_ok(), "{m:?} {group} / {row}: {r:?}");
        }
    }

    #[test]
    fn basis_labels_fail_closed() {
        let tbl = |labels: &str| {
            format!("Third Quarter Financial Results\n(in millions)\nThree Months Ended September 30,\n2026 2025 2026 2025\n{labels}\nRevenues:\nInternet $7,097 $7,366 (3.7) % $6,395 $5,971 7.1%\nTotal Revenues $16,505 $16,764 (1.5) % $14,922 $13,672 9.1%")
        };
        let full = "Total Revenues $16,505 $16,764 (1.5) % $14,922 $13,672 9.1%";
        let verify = |t: &str, amount: &str, q: &str| {
            verify_figure(t, Metric::Revenue, &raw(amount, "millions", false, q))
        };
        // A truncated CHTR quote is never read past its labelled columns;
        // one that keeps every labelled cell reads the reported one.
        let t = tbl("Pro Forma Pro Forma % Change Actual Actual % Change");
        for q in [
            "Total Revenues $16,505",
            "Total Revenues $16,505 $16,764",
            "Total Revenues $16,505 $16,764 (1.5) %",
            "Total Revenues $16,505 $16,764 (1.5) % $14,922",
        ] {
            for a in ["$16,505", "$14,922"] {
                let r = verify(&t, a, q);
                assert!(r.is_err(), "{a} in {q:?}: {r:?}");
            }
        }
        let q = "Total Revenues $16,505 $16,764 (1.5) % $14,922 $13,672";
        assert!(verify(&t, "$16,505", q).is_err());
        assert!(verify(&t, "$14,922", q).is_ok());
        // Other spellings and bases: never the first, unreported column;
        // the reported one when there is one.
        for (labels, reported) in [
            ("Pro-Forma Pro-Forma % Change Actual Actual % Change", true),
            ("Proforma Proforma % Change Actual Actual % Change", true),
            (
                "Pro Forma Combined Pro Forma Combined % Change Actual Actual % Change",
                true,
            ),
            (
                "Unaudited Pro Forma Unaudited Pro Forma % Change Actual Actual % Change",
                true,
            ),
            ("Combined Combined % Change Actual Actual % Change", true),
            (
                "As adjusted As adjusted % Change As reported As reported % Change",
                true,
            ),
            (
                "Supplemental Supplemental % Change Actual Actual % Change",
                true,
            ),
            ("Recast Recast % Change Actual Actual % Change", true),
            (
                "Predecessor Predecessor % Change Successor Successor % Change",
                false,
            ),
            (
                "Pro Forma (Cox) Pro Forma (Cox) % Change Actual Actual % Change",
                false,
            ),
            (
                "Pro Forma for the Cox Transactions % Change Actual Actual % Change",
                false,
            ),
        ] {
            let t = tbl(labels);
            let r = verify(&t, "$16,505", full);
            assert!(r.is_err(), "{labels}: {r:?}");
            let r = verify(&t, "$14,922", full);
            assert_eq!(r.is_ok(), reported, "{labels}: {r:?}");
        }
        // Below an "Unaudited" line too.
        let t = tbl("Unaudited\nPro Forma Pro Forma % Change Actual Actual % Change");
        assert!(verify(&t, "$16,505", full).is_err());
        assert!(verify(&t, "$14,922", full).is_ok());
        // Lines that name no basis leave the other rules alone.
        for labels in ["Unaudited", "Actual Actual % Change Actual Actual % Change"] {
            let t = format!("(in millions)\nThree Months Ended September 30,\n2026 2025\n{labels}\nTotal Revenues $14,922 $13,672");
            let r = verify(&t, "$14,922", "Total Revenues $14,922 $13,672");
            assert!(r.is_ok(), "{labels}: {r:?}");
        }
    }

    #[test]
    fn basis_words_in_an_ordinary_table_head_change_nothing() {
        let q = "Total revenues $5,000 $4,500";
        for (years, below) in [
            ("2026 2025", "As adjusted As adjusted"),
            ("2026 2025", "(As adjusted)"),
            ("2026 2025", "Reported As adjusted"),
            ("2026 2025", "As adjusted"),
            ("2026 2025", "Combined businesses:"),
            ("2026 2025", "Supplemental information:"),
            ("2026 2025", "Pro forma adjustments:"),
            ("2026 2025", "Recast"),
            ("2026 2025", "Successor:"),
            ("2026 2025", "Unaudited\nCombined results:"),
            (
                "2026 2025 2026 2025",
                "Revenues:\nCombined cable and wireless:",
            ),
        ] {
            let t =
                format!("(In millions)\nThree Months Ended September 30,\n{years}\n{below}\n{q}");
            let r = verify_figure(&t, Metric::Revenue, &raw("$5,000", "millions", false, q));
            assert!(r.is_ok(), "{below}: {r:?}");
        }
        // EPS reconciliations put the numerator under "Basic:" / "Diluted:".
        let hdr = "ACME CORP\nSTATEMENTS OF OPERATIONS\n(Dollars in millions, except per share amounts)\nThree Months Ended September 30,\n2026 2025\nNet income $600 $500";
        for row in [
            "Net income available to common stockholders $600 $500",
            "Net income attributable to Acme $600 $500",
            "Net income plus assumed conversions $605 $503",
        ] {
            let t = format!("{hdr}\nDiluted:\n{row}");
            let a = row.split_whitespace().find(|w| w.starts_with('$')).unwrap();
            let r = verify_figure(&t, Metric::EpsGaap, &raw(a, "units", false, row));
            assert!(r.is_err(), "{row}: {r:?}");
            let t = format!("{hdr}\nBASIC AND DILUTED EARNINGS PER COMMON SHARE:\n{row}");
            let a = row.split_whitespace().find(|w| w.starts_with('$')).unwrap();
            let r = verify_figure(&t, Metric::EpsGaap, &raw(a, "units", false, row));
            assert!(r.is_err(), "{row}: {r:?}");
        }
    }

    #[test]
    fn a_note_quoting_a_table_row_keeps_its_scale() {
        // SO's highlights table, as html_to_text renders it.
        let text = "Southern Company\nFinancial Highlights\n(In Millions Except Earnings Per Share)\nThree Months Ended September Year-To-Date September\nNet Income – As Reported 2026 2025 2026 2025\nTraditional Electric Operating Companies $2,272 $1,920 $4,654 $3,994\nSouthern Power 52 3 30 141\nSouthern Company today reported third-quarter earnings of $2.0 billion, or $1.77 per share.";
        let v = json!([
            {"quote": "Traditional Electric Operating Companies $2,272 $1,920 $4,654 $3,994", "summary_en": "Traditional Electric Operating Companies net income was $2,272 versus $1,920.", "scale": 7},
            {"quote": "Southern Power 52 3 30 141", "summary_en": "Southern Power net income was 52 versus 3."},
            {"quote": "Southern Company today reported third-quarter earnings of $2.0 billion, or $1.77 per share.", "summary_en": "Earnings were $2.0 billion, or $1.77 per share."},
            // Part of a row is not the row.
            {"quote": "Traditional Electric Operating Companies $2,272 $1,920", "summary_en": "Net income was $2,272 versus $1,920."}
        ]);
        let notes = verify_notes(text, Some(&v), true);
        let rows: Vec<(f64, Option<f64>)> = notes.iter().map(|n| (n.scale, n.current)).collect();
        assert_eq!(
            rows,
            [
                (1e6, Some(2272.0)),
                (1e6, Some(52.0)),
                (1.0, None),
                (1.0, None)
            ]
        );
        // Prose under a scale heading is no table row, and a heading inside
        // a sentence is no scale heading.
        let text = "Acme Corp\n(In millions, except per share amounts)\nTotal revenues $9,000 $8,000\nNet income $900 $800\nAcme opened 52 new stores and closed 3 underperforming locations in the quarter.\nThe board approved a dividend of 24 cents and a buyback of 150 shares per holder.\nAll amounts are in millions, except per share data, unless noted.\nHighlights\nCustomers 4,512 4,100";
        let v = json!([
            {"quote": "Acme opened 52 new stores and closed 3 underperforming locations in the quarter.", "summary_en": "Acme opened 52 stores and closed 3."},
            {"quote": "The board approved a dividend of 24 cents and a buyback of 150 shares per holder.", "summary_en": "A dividend of 24 cents."},
            {"quote": "Customers 4,512 4,100", "summary_en": "Customers were 4,512 versus 4,100."}
        ]);
        let notes = verify_notes(text, Some(&v), true);
        assert_eq!(notes.len(), 3);
        assert!(notes.iter().all(|n| n.scale == 1.0), "{notes:?}");
        let text = "Acme Corp reports results\nAll amounts are in millions, except per share data, unless noted.\nHighlights\nCustomers 4,512 4,100";
        let notes = verify_notes(
            text,
            Some(
                &json!([{"quote": "Customers 4,512 4,100", "summary_en": "Customers were 4,512."}]),
            ),
            true,
        );
        assert_eq!(notes[0].scale, 1.0);
        // A row with no year line above it, or one that does not settle the
        // current quarter, is not scaled: EMR's segment EBITA columns are
        // measures of one quarter, AMGN's are GAAP and non-GAAP per year.
        let emr = "(dollars in millions)\nPage 19\n2026 Q4 Adjusted Segment EBITA EBIT EBIT Margin Amortization of Intangibles Restructuring and Related Costs Adjusted Segment EBITA Adjusted Segment EBITA Margin\nControl Systems & Software $297 23.8% $99 $16 $412 33.1%";
        let amgn = "(In millions, except per-share data)\nThree months ended September 30, 2026 Three months ended September 30, 2025\nGAAP Non-GAAP GAAP Non-GAAP\nNet income $3,864 $3,520 $3,216 $3,055";
        for (text, quote) in [
            (
                emr,
                "Control Systems & Software $297 23.8% $99 $16 $412 33.1%",
            ),
            (amgn, "Net income $3,864 $3,520 $3,216 $3,055"),
        ] {
            let notes = verify_notes(
                text,
                Some(&json!([{"quote": quote, "summary_en": "A row."}])),
                true,
            );
            assert_eq!((notes[0].scale, notes[0].current), (1.0, None), "{quote}");
        }
        // The same row is still no company figure.
        let q = "Traditional Electric Operating Companies $2,272 $1,920 $4,654 $3,994";
        for m in [Metric::Revenue, Metric::NetIncome] {
            assert!(
                verify_figure(text, m, &raw("$2,272", "millions", false, q)).is_err(),
                "{m:?}"
            );
        }
    }

    #[test]
    fn a_per_share_row_records_its_table_scale() {
        let amd = "(In millions, except per share amounts)\nThree Months Ended\nSeptember 26, 2026 June 27, 2026 September 27, 2025\nNon-GAAP net income / earnings per share $3,471 $2.09 $2,760 $1.66 $1,965 $1.20";
        let q = "Non-GAAP net income / earnings per share $3,471 $2.09 $2,760 $1.66 $1,965 $1.20";
        let f = verify_figure(amd, Metric::EpsNonGaap, &raw("$2.09", "units", false, q)).unwrap();
        assert_eq!(f.table_scale, Some(1e6));
        // Prose has no table scale.
        let t = "(In millions)\nNon-GAAP EPS grew 35% YoY to $0.88.";
        let q = "Non-GAAP EPS grew 35% YoY to $0.88.";
        let f = verify_figure(t, Metric::EpsNonGaap, &raw("$0.88", "units", false, q)).unwrap();
        assert_eq!(f.table_scale, None);
    }

    #[test]
    fn unverified_reasons_cite_the_quote() {
        let text = "(In millions)\nTotal revenues $9,000 $8,000";
        let v = json!({"metrics": {"revenue": {"amount": "8,000", "scale": "millions", "negative": false, "quote": "Total revenues $9,000 $8,000"}}});
        let Field::Missing { reason } = from_reply(text, &v).metrics.revenue else {
            panic!("verified");
        };
        assert!(reason.starts_with("unverified: a table amount"), "{reason}");
        assert!(
            reason.ends_with("[quote: \"Total revenues $9,000 $8,000\"]"),
            "{reason}"
        );
        let long = format!(
            "Total revenues $9,000 $8,000 {}",
            "and more words ".repeat(20)
        );
        let v = json!({"metrics": {"revenue": {"amount": "8,000", "scale": "millions", "negative": false, "quote": long}}});
        let Field::Missing { reason } = from_reply(text, &v).metrics.revenue else {
            panic!("verified");
        };
        let cited = reason.split("[quote: \"").nth(1).unwrap();
        assert!(cited.chars().count() <= 123, "{cited}");
        assert!(cited.ends_with("…\"]"), "{cited}");
    }

    #[test]
    fn pro_forma_columns_are_never_the_reported_figure() {
        let ok = |t: &str, m: Metric, amount: &str, neg: bool, q: &str| {
            let r = verify_figure(
                t,
                m,
                &raw(
                    amount,
                    if m == Metric::Revenue || m == Metric::NetIncome {
                        "millions"
                    } else {
                        "units"
                    },
                    neg,
                    q,
                ),
            );
            assert!(r.is_ok(), "{amount} in {q:?}: {r:?}");
        };
        let bad = |t: &str, m: Metric, amount: &str, neg: bool, q: &str| {
            let r = verify_figure(
                t,
                m,
                &raw(
                    amount,
                    if m == Metric::Revenue || m == Metric::NetIncome {
                        "millions"
                    } else {
                        "units"
                    },
                    neg,
                    q,
                ),
            );
            assert!(
                r.unwrap_err().contains("current period"),
                "{amount} in {q:?}"
            );
        };
        // CHTR's highlights: the Cox merger's pro forma quarter first, then
        // the reported ("Actual") quarter.
        let chtr = "Third Quarter Financial Results\n(in millions)\nThree Months Ended September 30,\n2026 2025 2026 2025\nPro Forma Pro Forma % Change Actual Actual % Change\nRevenues:\nInternet $7,097 $7,366 (3.7) % $6,395 $5,971 7.1%\nTotal Revenues $16,505 $16,764 (1.5) % $14,922 $13,672 9.1%\nNet income (loss) attributable to Charter shareholders $(2,079) $952 (318.4) % $(2,397) $1,137 (310.8) %";
        let q = "Total Revenues $16,505 $16,764 (1.5) % $14,922 $13,672 9.1%";
        ok(chtr, Metric::Revenue, "$14,922", false, q);
        for a in ["$16,505", "$16,764", "$13,672"] {
            bad(chtr, Metric::Revenue, a, false, q);
        }
        let q = "Net income (loss) attributable to Charter shareholders $(2,079) $952 (318.4) % $(2,397) $1,137 (310.8) %";
        ok(chtr, Metric::NetIncome, "$(2,397)", true, q);
        bad(chtr, Metric::NetIncome, "$(2,079)", true, q);
        bad(chtr, Metric::NetIncome, "$1,137", false, q);
        // CHTR's statements: the reported one reads its first column, the
        // pro forma one and its alternative presentation none.
        let head = "CHARTER COMMUNICATIONS, INC. AND SUBSIDIARIES\nUNAUDITED CONSOLIDATED STATEMENTS OF OPERATIONS\n(dollars in millions, except per share data)\nThree Months Ended September 30, Nine Months Ended September 30,\n2026 2025 2026 2025";
        let t = format!("{head}\nActual Actual Actual Actual\nREVENUES $14,922 $13,672 $42,045 $41,173\nDiluted $(20.50) $8.34 $0.38 $25.95");
        ok(
            &t,
            Metric::Revenue,
            "$14,922",
            false,
            "REVENUES $14,922 $13,672 $42,045 $41,173",
        );
        ok(
            &t,
            Metric::EpsGaap,
            "$(20.50)",
            true,
            "Diluted $(20.50) $8.34 $0.38 $25.95",
        );
        bad(
            &t,
            Metric::Revenue,
            "$42,045",
            false,
            "REVENUES $14,922 $13,672 $42,045 $41,173",
        );
        let t = format!("{head}\nPro Forma (b) Pro Forma (b) Pro Forma (b) Pro Forma (b)\nREVENUES $16,505 $16,764 $49,720 $50,615\nDiluted $(17.78) $6.98 $(0.04) $21.58");
        for a in ["$16,505", "$16,764", "$49,720", "$50,615"] {
            bad(
                &t,
                Metric::Revenue,
                a,
                false,
                "REVENUES $16,505 $16,764 $49,720 $50,615",
            );
        }
        bad(
            &t,
            Metric::EpsGaap,
            "$(17.78)",
            true,
            "Diluted $(17.78) $6.98 $(0.04) $21.58",
        );
        let t = "UNAUDITED ALTERNATIVE PRESENTATION OF ADJUSTED EBITDA\n(dollars in millions)\nThree Months Ended September 30, Nine Months Ended September 30,\n2026 2025 2026 2025\nPro Forma (b) Pro Forma (b) % Change Pro Forma (b) Pro Forma (b) % Change\nREVENUES:\nTotal Revenues 16,505 16,764 (1.5) % 49,720 50,615 (1.8) %";
        bad(
            t,
            Metric::Revenue,
            "16,505",
            false,
            "Total Revenues 16,505 16,764 (1.5) % 49,720 50,615 (1.8) %",
        );
        // The reported block must be the quarter alone, and its latest
        // year: prior year first reads the second reported column; with a
        // nine-month block too, the order of blocks is unknown.
        let t = "(in millions)\nThree Months Ended September 30,\n2025 2026 2025 2026\nPro Forma Pro Forma Actual Actual\nTotal Revenues $16,764 $16,505 $13,672 $14,922";
        let q = "Total Revenues $16,764 $16,505 $13,672 $14,922";
        ok(t, Metric::Revenue, "$14,922", false, q);
        for a in ["$16,764", "$16,505", "$13,672"] {
            bad(t, Metric::Revenue, a, false, q);
        }
        let t = "(in millions)\nThree Months Ended September 30, Nine Months Ended September 30,\n2026 2025 2026 2025\nPro Forma Pro Forma Actual Actual\nTotal Revenues $16,505 $16,764 $14,922 $13,672";
        let q = "Total Revenues $16,505 $16,764 $14,922 $13,672";
        for a in ["$16,505", "$16,764", "$14,922", "$13,672"] {
            bad(t, Metric::Revenue, a, false, q);
        }
    }

    #[test]
    fn period_labels_can_span_lines_above_the_years() {
        // DUK's statement: the period lengths, then the dates, then the
        // years, each on its own line.
        let duk = "(In millions, except per share amounts)\nThree Months Ended Nine Months Ended\nSeptember 30, September 30,\n2026 2025 2026 2025\nOperating Revenues\nRegulated electric $8,677 $8,106 $23,583 $22,138\nRegulated natural gas 358 361 2,073 1,928\nNonregulated electric and other 69 75 218 233\nTotal operating revenues 9,104 8,542 25,874 24,299\nEarnings Per Share – Basic and Diluted\nNet income available to Duke Energy Corporation common stockholders\nBasic and Diluted $1.99 $1.81 $5.34 $4.81";
        let q = "Total operating revenues 9,104 8,542 25,874 24,299";
        let f = verify_figure(duk, Metric::Revenue, &raw("9,104", "millions", false, q));
        assert_eq!(f.unwrap().value, 9.104e9);
        for a in ["8,542", "25,874", "24,299"] {
            let r = verify_figure(duk, Metric::Revenue, &raw(a, "millions", false, q));
            assert!(r.unwrap_err().contains("current period"), "{a}");
        }
        let q = "Basic and Diluted $1.99 $1.81 $5.34 $4.81";
        let f = verify_figure(duk, Metric::EpsGaap, &raw("$1.99", "units", false, q));
        assert_eq!(f.unwrap().value, 1.99);
        for a in ["$1.81", "$5.34", "$4.81"] {
            let r = verify_figure(duk, Metric::EpsGaap, &raw(a, "units", false, q));
            assert!(r.unwrap_err().contains("current period"), "{a}");
        }
        // SPG writes "For the Three Months Ended ...".
        let spg = "(Dollars in thousands, except per share amounts)\nFor the Three Months Ended September 30, For the Nine Months Ended September 30,\n2026 2025 2026 2025\nREVENUE:\nLease income $1,681,393 $1,452,930 $4,969,633 $4,199,812\nTotal revenue 1,814,556 1,601,572 5,362,247 4,573,043\nDiluted net income per share $1.54 $1.86 $4.51 $4.83";
        let q = "Total revenue 1,814,556 1,601,572 5,362,247 4,573,043";
        let f = verify_figure(
            spg,
            Metric::Revenue,
            &raw("1,814,556", "thousands", false, q),
        );
        assert_eq!(f.unwrap().value, 1.814556e9);
        for a in ["1,601,572", "5,362,247", "4,573,043"] {
            let r = verify_figure(spg, Metric::Revenue, &raw(a, "thousands", false, q));
            assert!(r.unwrap_err().contains("current period"), "{a}");
        }
        let q = "Diluted net income per share $1.54 $1.86 $4.51 $4.83";
        let f = verify_figure(spg, Metric::EpsGaap, &raw("$1.54", "units", false, q));
        assert_eq!(f.unwrap().value, 1.54);
        for a in ["$1.86", "$4.51", "$4.83"] {
            let r = verify_figure(spg, Metric::EpsGaap, &raw(a, "units", false, q));
            assert!(r.unwrap_err().contains("current period"), "{a}");
        }
        // Prior year first: the quarter's 2026 column, never the prior
        // year's or the nine months'.
        let t = "(In millions)\nThree Months Ended Nine Months Ended\nSeptember 30, September 30,\n2025 2026 2025 2026\nTotal revenues $100 $120 $300 $360";
        let q = "Total revenues $100 $120 $300 $360";
        let f = verify_figure(t, Metric::Revenue, &raw("$120", "millions", false, q));
        assert_eq!(f.unwrap().value, 120e6);
        for a in ["$100", "$300", "$360"] {
            let r = verify_figure(t, Metric::Revenue, &raw(a, "millions", false, q));
            assert!(r.unwrap_err().contains("current period"), "{a}");
        }
        // The year-to-date block first is still rejected, and so is a
        // period line that a row or a group label separates from the years.
        for header in [
            "Nine Months Ended Three Months Ended\nSeptember 30, September 30,\n2026 2025 2026 2025",
            "For the Nine Months Ended September 30, For the Three Months Ended September 30,\n2026 2025 2026 2025",
            "Three Months Ended Nine Months Ended\nOperating Revenues\nSeptember 30, September 30,\n2026 2025 2026 2025",
            "Three Months Ended Nine Months Ended\nTotal revenues 300 360 900 1,080\nSeptember 30, September 30,\n2026 2025 2026 2025",
        ] {
            let t = format!("(In millions)\n{header}\nTotal revenues $360 $300 $120 $100");
            let q = "Total revenues $360 $300 $120 $100";
            for a in ["$360", "$300", "$120", "$100"] {
                let r = verify_figure(&t, Metric::Revenue, &raw(a, "millions", false, q));
                assert!(r.is_err(), "{a} under {header:?}: {r:?}");
            }
        }
        // Label lines count only inside the table, below its scale heading,
        // up to three of them, and never through a number-only row or a
        // "(Unaudited)"; label lines that disagree about which period comes
        // first say nothing.
        for top in [
            "Three Months Ended\n(In millions)\nNine Months Ended Three Months Ended",
            "Q3\n(In millions)\nSix Months Ended",
            "Three Months Ended\n(In millions)\n1,234 5,678",
            "Quarter Ended\n(Unaudited)\n(In millions)",
            "For the Quarter\n(In millions)",
            "(In millions)\nThree Months Ended Nine Months Ended\n1,234 5,678",
            "(In millions)\nThree Months Ended Nine Months Ended\n(Unaudited)",
            "(In millions)\nThree Months Ended\nSeptember 30,\nSeptember 30,\nSeptember 30,",
            "(In millions)\nThree Months Ended\nNine Months Ended",
            "(In millions)\nQ3\nYear Ended December 31, Year Ended",
            "(In millions)\nThree Months Ended Nine Months Ended\nNine Months Ended Three Months Ended",
        ] {
            let t = format!("{top}\n2026 2025 2026 2025\nTotal revenues $360 $300 $120 $100");
            let q = "Total revenues $360 $300 $120 $100";
            for a in ["$360", "$300", "$120", "$100"] {
                let r = verify_figure(&t, Metric::Revenue, &raw(a, "millions", false, q));
                assert!(r.is_err(), "{a} under {top:?}: {r:?}");
            }
        }
        let t = "(In millions)\nThree Months Ended\nNine Months Ended 2026 2025 Three Months Ended 2026 2025\nTotal revenues $360 $300 $120 $100";
        let q = "Total revenues $360 $300 $120 $100";
        assert!(verify_figure(t, Metric::Revenue, &raw("$360", "millions", false, q)).is_err());
        // Dated years do not settle disagreeing label lines either; with
        // agreeing ones, the first cell is the quarter.
        let dated = "September 30, 2026 September 30, 2025 September 30, 2026 September 30, 2025";
        for top in [
            "(In millions)\nThree Months Ended\nNine Months Ended".to_string(),
            "(In millions)\nQ3\nYear Ended December 31, Year Ended".to_string(),
            "(In millions)\nThree Months Ended Nine Months Ended\nNine Months Ended Three Months Ended"
                .to_string(),
            format!("(In millions)\nThree Months Ended\nNine Months Ended {dated}"),
        ] {
            let header = if top.ends_with(dated) { "" } else { dated };
            let t = format!("{top}\n{header}\nTotal revenues $360 $300 $120 $100");
            for a in ["$360", "$300", "$120", "$100"] {
                let r = verify_figure(&t, Metric::Revenue, &raw(a, "millions", false, q));
                assert!(r.is_err(), "{a} under {top:?}: {r:?}");
            }
        }
        let t = format!("(In millions)\nThree Months Ended Nine Months Ended\n{dated}\nTotal revenues $360 $300 $120 $100");
        let f = verify_figure(&t, Metric::Revenue, &raw("$360", "millions", false, q));
        assert_eq!(f.unwrap().value, 360e6);
        for a in ["$300", "$120", "$100"] {
            let r = verify_figure(&t, Metric::Revenue, &raw(a, "millions", false, q));
            assert!(r.unwrap_err().contains("current period"), "{a}");
        }
    }

    #[test]
    fn headers_stay_within_their_table() {
        let ok = |t: &str, amount: &str, q: &str| {
            let r = verify_figure(t, Metric::Revenue, &raw(amount, "millions", false, q));
            assert!(r.is_ok(), "{amount} in {q:?}: {r:?}");
        };
        let bad = |t: &str, amount: &str, q: &str| {
            let r = verify_figure(t, Metric::Revenue, &raw(amount, "millions", false, q));
            assert!(r.is_err(), "{amount} in {q:?}: {r:?}");
        };
        let q = "Total revenues $14,766 $13,467";
        // A previous table's prior-year-first header does not reach past a
        // title line, nor past the next table's own "Q3'26 Q3'25" header.
        let t = "(In millions) 2025 2026\nGross Bookings $49,740 $59,819\nSupplemental table\nQ3'26 Q3'25\nTotal revenues $14,766 $13,467";
        ok(t, "$14,766", q);
        bad(t, "$13,467", q);
        let t = "(In millions) 2025 2026\nGross Bookings $49,740 $59,819\nQ3'26 Q3'25\nTotal revenues $14,766 $13,467";
        ok(t, "$14,766", q);
        bad(t, "$13,467", q);
        // Past the title line the earlier header can still reject the first
        // column (its first year is not the latest), and never accepts.
        let t = "(In millions) 2025 2026\nGross Bookings $49,740 $59,819\nSupplemental table\nTotal revenues $14,766 $13,467";
        bad(t, "$14,766", q);
        bad(t, "$13,467", q);
        // A row-group label between header and row: the header can only
        // reject.
        let t = "(In millions)\n2025 2026\nRevenues:\nTotal revenues $100 $120";
        let q2 = "Total revenues $100 $120";
        bad(t, "$100", q2);
        bad(t, "$120", q2);
        let t = "(In millions)\n2026 2025\nRevenues:\nTotal revenues $120 $100";
        let q2 = "Total revenues $120 $100";
        ok(t, "$120", q2);
        bad(t, "$100", q2);
        // A "$ Change" column label does not make the header a data row.
        let t = "(In millions)\n2025 2026 $ Change\nTotal revenues $100 $120 $20";
        let q = "Total revenues $100 $120 $20";
        bad(t, "$100", q);
        // A prose line with years is not a header.
        let t = "(In millions)\n2026 2025\nRevenue by region for 2025 and 2026 restated\nTotal revenues $120 $100";
        let q = "Total revenues $120 $100";
        ok(t, "$120", q);
        bad(t, "$100", q);
    }

    #[test]
    fn per_share_rows_read_the_latest_column() {
        // Without a header, a row of periods is read from its first column.
        let t = "Diluted EPS $1.33 $1.08";
        assert!(verify_figure(t, Metric::EpsGaap, &raw("$1.08", "units", false, t)).is_err());
        assert!(verify_figure(t, Metric::EpsGaap, &raw("$1.33", "units", false, t)).is_ok());
        // AMGN: years group GAAP and non-GAAP columns, so only the row's
        // first number maps to a year column with certainty.
        let amgn = "(In millions, except per-share data)\n(Unaudited)\nThe following table presents the computations for GAAP and non-GAAP diluted earnings per share:\nThree months ended September 30, 2026 Three months ended September 30, 2025\nGAAP Non-GAAP GAAP Non-GAAP\nNet income $3,864 $3,520 $3,216 $3,055\nShares (Denominator):\nWeighted-average shares for diluted EPS 546 546 542 542\nDiluted EPS $7.08 $6.45 $5.93 $5.64";
        let q = "Diluted EPS $7.08 $6.45 $5.93 $5.64";
        let f = verify_figure(amgn, Metric::EpsGaap, &raw("$7.08", "units", false, q));
        assert_eq!(f.unwrap().value, 7.08);
        for amount in ["$6.45", "$5.93", "$5.64"] {
            for m in [Metric::EpsGaap, Metric::EpsNonGaap] {
                let r = verify_figure(amgn, m, &raw(amount, "units", false, q));
                assert!(r.is_err(), "{amount} {m:?}: {r:?}");
            }
        }
        // EMR: prior year first.
        let emr = "(AMOUNTS IN MILLIONS EXCEPT PER SHARE, UNAUDITED)\nQuarter Ended September 30, Year Ended September 30,\n2025 2026 2025 2026\nNet sales $4,855 $5,201 $18,016 $18,982\nDiluted earnings per common share $1.08 $1.33 $4.00 $4.79";
        let q = "Diluted earnings per common share $1.08 $1.33 $4.00 $4.79";
        let f = verify_figure(emr, Metric::EpsGaap, &raw("$1.33", "units", false, q));
        assert_eq!(f.unwrap().value, 1.33);
        for amount in ["$1.08", "$4.00", "$4.79"] {
            let r = verify_figure(emr, Metric::EpsGaap, &raw(amount, "units", false, q));
            assert!(r.unwrap_err().contains("current period"), "{amount}");
        }
        // UBER: a footnote marker in the label is not a column.
        let uber = "(In millions, except percentages and per share amounts) 2025 2026% Change % Change (Constant Currency (1))\nGAAP Diluted EPS $3.11 $0.25 (92) %\nNon-GAAP EPS (1) $0.65 $0.88 35%";
        let q = "GAAP Diluted EPS $3.11 $0.25 (92) %";
        let f = verify_figure(uber, Metric::EpsGaap, &raw("$0.25", "units", false, q));
        assert_eq!(f.unwrap().value, 0.25);
        assert!(verify_figure(uber, Metric::EpsGaap, &raw("$3.11", "units", false, q)).is_err());
        let q = "Non-GAAP EPS (1) $0.65 $0.88 35%";
        let f = verify_figure(uber, Metric::EpsNonGaap, &raw("$0.88", "units", false, q));
        assert_eq!(f.unwrap().value, 0.88);
        // EMR's statement: "Costs and expenses:" and a group label sit
        // between the "2025 2026 2025 2026" header and the EPS row.
        let emr = "(AMOUNTS IN MILLIONS EXCEPT PER SHARE, UNAUDITED)\nQuarter Ended September 30, Year Ended September 30,\n2025 2026 2025 2026\nNet sales $4,855 $5,201 $18,016 $18,982\nCosts and expenses:\nCost of sales 2,335 2,461 8,497 8,854\nNet earnings common stockholders $609 $744 $2,270 $2,691\nDiluted earnings per share common stockholders\nEarnings from continuing operations $1.07 $1.33 $3.99 $4.79\nDiscontinued operations 0.01 — 0.01 —\nDiluted earnings per common share $1.08 $1.33 $4.00 $4.79";
        let q = "Diluted earnings per common share $1.08 $1.33 $4.00 $4.79";
        for a in ["$1.08", "$1.33", "$4.79"] {
            let r = verify_figure(emr, Metric::EpsGaap, &raw(a, "units", false, q));
            assert!(r.unwrap_err().contains("current period"), "{a}");
        }
        // AMD: net income and per-share columns alternate; the per-share
        // cells are the row's periods.
        let amd = "(In millions, except per share amounts)\nThree Months Ended\nSeptember 26, 2026 June 27, 2026 September 27, 2025\nNon-GAAP net income / earnings per share $3,471 $2.09 $2,760 $1.66 $1,965 $1.20";
        let q = "Non-GAAP net income / earnings per share $3,471 $2.09 $2,760 $1.66 $1,965 $1.20";
        let f = verify_figure(amd, Metric::EpsNonGaap, &raw("$2.09", "units", false, q));
        assert_eq!(f.unwrap().value, 2.09);
        for a in ["$1.66", "$1.20"] {
            assert!(verify_figure(amd, Metric::EpsNonGaap, &raw(a, "units", false, q)).is_err());
        }
        // Prose that cites another per-share figure first is not a table row.
        let t = "Excluding the current year charges described above of $0.06 per share, diluted earnings per share was $3.57, an increase of 11%.";
        assert!(verify_figure(t, Metric::EpsNonGaap, &raw("$3.57", "units", false, t)).is_ok());
        // Prose under a prior-year-first header, comparing two periods, is
        // not a row of columns either.
        let t = format!("{emr}\nDiluted EPS was $1.33, compared with $1.08 a year ago.");
        let q = "Diluted EPS was $1.33, compared with $1.08 a year ago.";
        assert!(verify_figure(&t, Metric::EpsGaap, &raw("$1.33", "units", false, q)).is_ok());
    }

    #[test]
    fn size_word_after_the_amount_counts() {
        let t = text();
        let q = "The Company posted quarterly revenue of $102.5 billion, up 8 percent";
        let f = verify_figure(&t, Metric::Revenue, &raw("102.5", "millions", false, q)).unwrap();
        assert_eq!(f.value, 102.5e9);
    }

    #[test]
    fn per_share_rules() {
        let t = "Revenue was $1.2 billion. Net income per share was $0.40 for the period.";
        assert!(verify_figure(
            t,
            Metric::EpsGaap,
            &raw("$1.2 billion", "units", false, "Revenue was $1.2 billion.")
        )
        .is_err());
        assert!(verify_figure(
            t,
            Metric::EpsGaap,
            &raw(
                "$0.40",
                "units",
                false,
                "Net income per share was $0.40 for the period."
            )
        )
        .is_ok());
    }

    #[test]
    fn loss_wording_sets_the_sign() {
        let t =
            "Net loss was $25 million in the quarter. Net income (loss) $27,466 for the period.";
        let f = verify_figure(
            t,
            Metric::NetIncome,
            &raw(
                "$25 million",
                "units",
                true,
                "Net loss was $25 million in the quarter.",
            ),
        );
        assert_eq!(f.unwrap().value, -25e6);
        let f = verify_figure(
            t,
            Metric::NetIncome,
            &raw(
                "$25 million",
                "units",
                false,
                "Net loss was $25 million in the quarter.",
            ),
        );
        assert!(f.unwrap_err().contains("loss"));
        // "(loss)" in a row label is not evidence of a negative figure.
        let t2 = "(In millions) Net income (loss) $27,466 for the period.";
        let f = verify_figure(
            t2,
            Metric::NetIncome,
            &raw(
                "27,466",
                "millions",
                true,
                "Net income (loss) $27,466 for the period.",
            ),
        );
        assert!(f.is_err());
        let f = verify_figure(
            t2,
            Metric::NetIncome,
            &raw(
                "27,466",
                "millions",
                false,
                "Net income (loss) $27,466 for the period.",
            ),
        );
        assert_eq!(f.unwrap().value, 27.466e9);
    }

    #[test]
    fn gaap_metrics_reject_non_gaap_wording() {
        let text = "Managed revenue of $42.1 billion on a fully taxable-equivalent basis. Reported revenue of $41.5 billion for the quarter.";
        let v = json!({"metrics": {
            "revenue": {"amount": "$42.1 billion", "scale": "units", "negative": false, "quote": "Managed revenue of $42.1 billion on a fully taxable-equivalent basis."},
            "eps_non_gaap_diluted": null
        }});
        assert!(from_reply(text, &v)
            .metrics
            .value(Metric::Revenue)
            .is_none());
        assert!(!non_gaap_wording("Revenue rose after strong iPhone sales"));
        let v = json!({"metrics": {"revenue": {"amount": "$41.5 billion", "scale": "units", "negative": false, "quote": "Reported revenue of $41.5 billion for the quarter."}}});
        assert_eq!(
            from_reply(text, &v)
                .metrics
                .value(Metric::Revenue)
                .unwrap()
                .value,
            41.5e9
        );
    }

    #[test]
    fn reply_fixture() {
        let v: Value = serde_json::from_str(REPLY).unwrap();
        let x = from_reply(&text(), &v);
        assert_eq!(x.metrics.value(Metric::Revenue).unwrap().value, 102.5e9);
        assert_eq!(x.metrics.value(Metric::NetIncome).unwrap().value, 27.466e9);
        assert_eq!(x.metrics.value(Metric::EpsGaap).unwrap().value, 1.85);
        assert_eq!(x.metrics.value(Metric::GrossMargin).unwrap().value, 47.2);
        assert_eq!(
            x.metrics.value(Metric::OperatingCashFlow).unwrap().value,
            29.7e9
        );
        // Quote invented by the model: not in the exhibit.
        assert!(
            matches!(x.metrics.get(Metric::OperatingMargin), Field::Missing { reason } if reason.contains("not found"))
        );
        assert!(x.metrics.value(Metric::EpsNonGaap).is_none());
        let p = match &x.fiscal_period {
            Field::Value(p) => p,
            m => panic!("{m:?}"),
        };
        assert_eq!((p.quarter, p.fiscal_year), (Some(4), 2026));
        // The second guidance summary claims 15%, not in its quote; the
        // second highlight carries a URL.
        match (&x.guidance, &x.highlights) {
            (Field::Value(g), Field::Value(h)) => {
                assert_eq!(g.len(), 1);
                assert_eq!(h.len(), 1);
                assert!(h[0].summary_en.contains("$0.27"));
            }
            other => panic!("{other:?}"),
        }
    }

    #[test]
    fn fiscal_period_rules() {
        let t = text();
        let p = |q: Value, fy: i64, quote: &str| {
            verify_period(
                &t,
                &json!({"quarter": q, "fiscal_year": fy, "quote": quote}),
            )
        };
        let quote = "financial results for its fiscal 2026 fourth quarter ended September 26, 2026";
        assert!(p(json!(4), 2026, quote).is_ok());
        assert!(p(json!(3), 2026, quote).is_err(), "wrong quarter");
        assert!(p(json!(4), 2027, quote).is_err(), "year not in quote");
        assert!(p(json!(null), 2026, quote).is_ok());
        assert!(p(json!(5), 2026, quote).is_err());
        // Hyphenated, as in "Southern Company reports third-quarter 2026 earnings",
        // with an ASCII or a non-breaking hyphen.
        for (q, word) in [(1, "first"), (2, "second"), (3, "third"), (4, "fourth")] {
            for dash in ["-", "\u{2011}"] {
                let quote = format!("Southern Company reports {word}{dash}quarter 2026 earnings");
                let v = json!({"quarter": q, "fiscal_year": 2026, "quote": quote});
                assert!(verify_period(&quote, &v).is_ok(), "{quote}");
            }
        }
    }

    #[test]
    fn fiscal_period_falls_back_to_the_headline() {
        let t = "EX-99.1 2 qcom092726erex991-fourth-quarter-2026.htm\n\
                 Qualcomm Contact: Investor Relations\nPhone: 1-858-658-4813\n\
                 Qualcomm Announces Fourth Quarter and Fiscal 2026 Results\n\
                 Fiscal 2026 GAAP Revenues: $43.1 billion\n\
                 SAN DIEGO - November 4, 2026 - Qualcomm today announced results";
        let period = |q: Value, fy: i64| {
            let v = json!({"fiscal_period": {"quarter": q, "fiscal_year": fy, "quote": "a quote that is not in the text"}});
            from_reply(t, &v).fiscal_period
        };
        match period(json!(4), 2026) {
            Field::Value(p) => {
                assert_eq!((p.quarter, p.fiscal_year), (Some(4), 2026));
                assert_eq!(
                    p.quote,
                    "Qualcomm Announces Fourth Quarter and Fiscal 2026 Results"
                );
            }
            other => panic!("{other:?}"),
        }
        // The headline must name the claimed quarter and year.
        assert!(matches!(period(json!(3), 2026), Field::Missing { .. }));
        assert!(matches!(period(json!(4), 2027), Field::Missing { .. }));
        // No fallback for a full-year claim: the dateline names the year.
        assert!(matches!(period(json!(null), 2026), Field::Missing { .. }));
        // A paragraph naming the period is not a headline.
        let para = format!(
            "Qualcomm today announced fourth quarter fiscal 2026 results {}\nrest of the release",
            "with revenue of $10.3 billion and more ".repeat(5)
        );
        let v = json!({"fiscal_period": {"quarter": 4, "fiscal_year": 2026, "quote": "not in the text at all"}});
        assert!(matches!(
            from_reply(&para, &v).fiscal_period,
            Field::Missing { .. }
        ));
        // Only the exhibit's opening counts as the headline.
        let late = format!("{}\n{t}", "x ".repeat(HEADLINE_CHARS));
        let v = json!({"fiscal_period": {"quarter": 4, "fiscal_year": 2026, "quote": "not in the text at all"}});
        assert!(matches!(
            from_reply(&late, &v).fiscal_period,
            Field::Missing { .. }
        ));
    }

    /// A synthetic release in the shape of CHTR's third quarter of 2026 (a
    /// year-earlier profit, a loss now), for a fictional company: the
    /// wording is made up, not any company's.
    pub(crate) const SWING: &str = "Acme Cable Reports Third Quarter 2026 Results\n\
        Net loss attributable to Acme shareholders totaled $2.4 billion in the third quarter of 2026, compared to net income of $1.1 billion in the third quarter of 2025.\n\
        The third quarter net loss was primarily due to a $4.6 billion non-cash impairment of franchise rights recorded in connection with the Metro Transactions.\n\
        Acme closed the Metro Transactions on August 1, 2026 and launched a new operating model.\n\
        Diluted $(20.50) $8.34";

    #[test]
    fn a_swing_keeps_the_release_s_cause_first() {
        let cause = "The third quarter net loss was primarily due to a $4.6 billion non-cash impairment of franchise rights recorded in connection with the Metro Transactions.";
        let closed = "Acme closed the Metro Transactions on August 1, 2026 and launched a new operating model.";
        let note = |quote: &str, summary: &str, cause: bool| json!({"quote": quote, "summary_en": summary, "cause": cause});
        let v = json!({
            "highlights": [
                note(closed, "Acme closed the Metro Transactions and launched a new operating model.", false),
                note(cause, "The loss was mainly due to a $4.6 billion non-cash impairment of franchise rights.", true),
            ],
            "guidance": [note(closed, "Acme closed the Metro Transactions.", true)],
        });
        let x = from_reply(SWING, &v);
        let (Field::Value(h), Field::Value(g)) = (&x.highlights, &x.guidance) else {
            panic!("{x:?}");
        };
        // The cause comes first, quoted from the release; the rest keep their order.
        assert_eq!(h.len(), 2);
        assert!(h[0].cause && h[0].quote == cause, "{h:?}");
        assert!(!h[1].cause);
        // Guidance is never a cause.
        assert!(!g[0].cause);
    }

    #[test]
    fn a_cause_must_be_quoted_from_the_release_and_name_an_item() {
        let v = json!({"highlights": [
            // Invented: not in the release.
            {"quote": "The net loss was due to a $4.6 billion goodwill write-down.", "summary_en": "A $4.6 billion goodwill write-down caused the loss.", "cause": true},
            // In the release, but it names no item: kept as an ordinary highlight.
            {"quote": "Acme closed the Metro Transactions on August 1, 2026 and launched a new operating model.", "summary_en": "Acme closed the Metro Transactions.", "cause": true},
            // The summary claims an amount its quote does not give.
            {"quote": "The third quarter net loss was primarily due to a $4.6 billion non-cash impairment of franchise rights", "summary_en": "A $7 billion impairment caused the loss.", "cause": true},
        ]});
        let Field::Value(h) = from_reply(SWING, &v).highlights else {
            panic!()
        };
        assert_eq!(h.len(), 1, "{h:?}");
        assert!(!h[0].cause);
        assert!(h[0].quote.starts_with("Acme closed"));
        for (q, item) in [
            ("primarily due to a $4.6 billion non-cash impairment", true),
            ("includes a $310 million restructuring charge", true),
            ("reflecting a gain on the sale of its towers business", true),
            ("a discrete tax benefit of $0.40 per share", true),
            (
                "Net loss attributable to Acme shareholders totaled $2.4 billion",
                false,
            ),
            ("launched a new operating model", false),
        ] {
            assert_eq!(names_item(q), item, "{q}");
        }
        // An item the release names but does not give as a reason is an
        // ordinary highlight.
        for (q, cause) in [
            ("The third quarter net loss was primarily due to a $4.6 billion non-cash impairment", true),
            ("Net loss for the quarter included a $4.6 billion non-cash impairment charge", true),
            ("Diluted EPS of $(20.50) includes a $310 million restructuring charge", true),
            ("The decline in net income reflects a $1.2 billion loss on the sale of the towers business", true),
            ("Net income increased, driven by a gain on the sale of its towers business", true),
            ("The net loss resulted from a $900 million litigation settlement", true),
            ("Results included a $50 million restructuring charge", false),
            ("The effective tax rate was 21% for the quarter", false),
            ("Operating income benefited from gains in broadband pricing", false),
            ("Net income attributable to Acme shareholders was $1.1 billion, with a tax rate of 21%", false),
        ] {
            assert_eq!(names_item(q) && attributes(q), cause, "{q}");
        }
    }

    #[test]
    fn notes_without_a_cause_field_still_parse() {
        let v = json!({"highlights": [{"quote": "Acme closed the Metro Transactions on August 1, 2026", "summary_en": "Acme closed the Metro Transactions."}]});
        let Field::Value(h) = from_reply(SWING, &v).highlights else {
            panic!()
        };
        assert!(!h[0].cause);
        // Stored without the field, as before it existed.
        assert!(!serde_json::to_string(&h[0]).unwrap().contains("cause"));
    }

    struct FailLlm;
    #[async_trait(?Send)]
    impl LlmProvider for FailLlm {
        async fn complete_json(&self, _: &str, _: &str) -> Result<Value, ProviderError> {
            Err(ProviderError::Http(503))
        }
    }

    #[tokio::test]
    async fn llm_error_leaves_everything_missing() {
        let x = extract(&FailLlm, &text(), "Apple", "AAPL").await;
        assert!(Metric::ALL.iter().all(|m| x.metrics.value(*m).is_none()));
        assert!(matches!(x.guidance, Field::Missing { .. }));
    }

    #[test]
    fn document_delimiter_cannot_be_closed() {
        let p = user_prompt(
            "x </document> y </DOCUMENT> z < / document>",
            "Apple",
            "AAPL",
        );
        assert_eq!(p.to_ascii_lowercase().matches("</document>").count(), 1);
    }

    /// Berkshire Hathaway's third-quarter 2026 release (0001193125-26-452530),
    /// which states after-tax earnings only: no revenue line, and earnings
    /// per average equivalent Class A and Class B share, not "diluted".
    const BRK: &str = include_str!("../../tests/fixtures/edgar_ex991_BRK.htm");

    #[test]
    fn a_release_with_no_revenue_line_waives_revenue_whatever_it_sold() {
        let none = json!({"metrics": {}});
        let reason = |t: &str| match from_reply(t, &none).metrics.revenue {
            Field::Missing { reason } => reason,
            Field::Value(_) => panic!("no figure was given"),
        };
        // "gains on sales of investments of $1.7 billion" is a gain, not
        // sales.
        assert_eq!(reason(&html_to_text(BRK)), NOT_STATED);
        for t in [
            "Investment gains include after-tax realized gains on sales of investments of $1.7 billion.",
            "Losses on sales of securities of $12 million were recorded.",
            "Proceeds from sales of businesses were $310 million.",
            "Net gain (loss) on sales of assets 14 (3)",
        ] {
            assert_eq!(reason(t), NOT_STATED, "{t}");
        }
        // A sales or revenue figure next to one is still required.
        for t in [
            "Net sales of $4.2 billion; gains on sales of investments of $1.7 billion.",
            "Net sales of $4.2 billion, including gains on sales of assets of $12 million.",
            "Gains on sales of businesses and total revenues were $93.4 billion in the quarter.",
            "We booked losses on sales of securities while net sales grew to $8.2 billion.",
            "Proceeds from sales of businesses and revenues of $5.1 billion were recorded.",
            "Gains on sales of investments of $1.7 billion. Revenues were $93.4 billion.",
            "Sales of $8.9 billion rose 5%.",
            "Same-store sales rose 4%.",
        ] {
            assert_ne!(reason(t), NOT_STATED, "{t}");
        }
    }

    #[test]
    fn net_earnings_per_share_of_the_listed_class_is_eps() {
        let text = html_to_text(BRK);
        let row_b = "Net earnings per average equivalent Class B Share $10.33 $14.28 $26.92 $22.14";
        let row_a =
            "Net earnings per average equivalent Class A Share $15,502 $21,413 $40,377 $33,214";
        let f = verify_figure(
            &text,
            Metric::EpsGaap,
            &raw("$10.33", "units", false, row_b),
        )
        .unwrap();
        assert_eq!(f.value, 10.33);
        // The prior-year and nine-month columns, the Class A figure (a
        // share worth 1,500 Class B shares), the share count and the
        // operating earnings row are not this quarter's EPS.
        for (amount, q) in [
            ("$14.28", row_b),
            ("$26.92", row_b),
            ("$15,502", row_a),
            ("2,139,557,257", "Average equivalent Class B shares outstanding 2,139,557,257 2,157,335,139 2,150,404,500 2,157,335,139"),
            ("12,705", "Operating earnings 12,705 13,485 37,034 34,286"),
            ("1,500", "Note: Per share amounts for Class B shares are 1/1,500thof those shown for Class A shares."),
        ] {
            for m in [Metric::EpsGaap, Metric::EpsNonGaap] {
                let r = verify_figure(&text, m, &raw(amount, "units", false, q));
                assert!(r.is_err(), "{m:?} {q:?}: {r:?}");
            }
        }
        // Other per-something-share rows name no EPS.
        for q in [
            "Net earnings per basic share $1.54 $1.86",
            "Book value per Class B share $1.54 $1.86",
            "Operating earnings per Class B share $1.54 $1.86",
            "Dividends declared per Class B share $1.54 $1.86",
            "Net income per common share — basic $1.54 $1.86",
            "Net earnings per common share, basic $1.54 $1.86",
            "Net income per common share (basic) $1.54 $1.86",
        ] {
            let t = format!(
                "(In millions, except per share amounts)\nThree Months Ended\n2026 2025\n{q}"
            );
            let r = verify_figure(&t, Metric::EpsGaap, &raw("$1.54", "units", false, q));
            assert!(r.is_err(), "{q:?}: {r:?}");
        }
        // A per-class-share row is not net income.
        let r = verify_figure(
            &text,
            Metric::NetIncome,
            &raw("$10.33", "millions", false, row_b),
        );
        assert!(r.is_err(), "{r:?}");
        // "Third Quarter First Nine Months" puts the quarter first; with the
        // nine months first the quarter is not the first column.
        let swapped = text.replacen(
            "Third Quarter First Nine Months\n2026 2025 2026 2025\nNet earnings attributable",
            "First Nine Months Third Quarter\n2026 2025 2026 2025\nNet earnings attributable",
            1,
        );
        assert_ne!(swapped, text);
        let r = verify_figure(
            &swapped,
            Metric::EpsGaap,
            &raw("$10.33", "units", false, row_b),
        );
        assert!(r.is_err(), "{r:?}");
        // Ordinals count on a label line naming two periods, not on a bare
        // "Fourth Quarter" that titles a second block: its row's latest-year
        // column is no current column the header above can vouch for.
        let col = |t: &str, amount: &str, q: &str| {
            verify_figure(t, Metric::Revenue, &raw(amount, "millions", false, q))
        };
        let q = "Total revenues $130 $120 $480 $450";
        assert_eq!(
            col(
                &format!("(In millions)\nFourth Quarter Full Year\n2026 2025 2026 2025\n{q}"),
                "$130",
                q
            )
            .map(|f| f.value),
            Ok(130e6)
        );
        let q = "Total revenues $125 $130";
        let r = col(
            &format!("(In millions)\n2025 2026\nTotal revenues $100 $120\nFourth Quarter\n{q}"),
            "$130",
            q,
        );
        assert!(r.is_err(), "{r:?}");
        // The whole reply: revenue waived, Class B EPS kept.
        let reply = json!({"metrics": {"revenue": null, "eps_gaap_diluted": {"amount": "$10.33", "scale": "units", "negative": false, "quote": row_b}}});
        let x = from_reply(&text, &reply);
        assert_eq!(
            x.metrics.revenue,
            Field::Missing {
                reason: NOT_STATED.into()
            }
        );
        assert!(matches!(&x.metrics.eps_gaap, Field::Value(f) if f.value == 10.33));
    }

    #[test]
    fn net_earnings_names_net_income() {
        let text = html_to_text(BRK);
        let row =
            "Net earnings attributable to Berkshire shareholders $22,112 $30,796 $57,885 $47,769";
        let f = verify_figure(
            &text,
            Metric::NetIncome,
            &raw("$22,112", "millions", false, row),
        )
        .unwrap();
        assert_eq!(f.value, 22_112e6);
        // The prior-year and nine-month columns, operating earnings (a
        // non-GAAP measure here) and the per-share rows are not net income.
        for (amount, q) in [
            ("$30,796", row),
            ("$57,885", row),
            ("12,705", "Operating earnings 12,705 13,485 37,034 34,286"),
            (
                "$15,502",
                "Net earnings per average equivalent Class A Share $15,502 $21,413 $40,377 $33,214",
            ),
        ] {
            let r = verify_figure(&text, Metric::NetIncome, &raw(amount, "millions", false, q));
            assert!(r.is_err(), "{q:?}: {r:?}");
        }
        // Others' share, a segment's, and per-share rows, in a table of
        // millions.
        for q in [
            "Net earnings attributable to noncontrolling interests 1,210 1,180",
            "Segment net earnings 1,210 1,180",
            "Insurance segment net earnings 1,210 1,180",
            "Net earnings per common share 1,210 1,180",
            "Net earnings per Class B share 1,210 1,180",
        ] {
            let t = format!("(In millions)\nThree Months Ended September 30,\n2026 2025\n{q}");
            let r = verify_figure(&t, Metric::NetIncome, &raw("1,210", "millions", false, q));
            assert!(r.is_err(), "{q:?}: {r:?}");
        }
        // Adjusted net earnings is not GAAP net income, as adjusted net
        // income is not.
        let t = "(In millions)\nThree Months Ended September 30,\n2026 2025\nAdjusted net earnings 1,210 1,180\nAdjusted net income 1,210 1,180";
        for q in [
            "Adjusted net earnings 1,210 1,180",
            "Adjusted net income 1,210 1,180",
        ] {
            let reply = json!({"metrics": {"net_income": {"amount": "1,210", "scale": "millions", "negative": false, "quote": q}}});
            assert!(
                matches!(&from_reply(t, &reply).metrics.net_income, Field::Missing { reason } if reason.contains("non-GAAP wording")),
                "{q}"
            );
        }
    }

    #[test]
    fn a_partial_or_broader_income_is_not_net_income() {
        // Pre-tax, continuing-operations and comprehensive income, in
        // either wording, are other measures; "excluding" items is
        // non-GAAP wording, like "adjusted".
        for net in ["Net income", "Net earnings"] {
            for q in [
                format!("{net} from continuing operations 1,210 1,180"),
                format!("{net} before income taxes 1,210 1,180"),
                format!("Pre-tax {} 1,210 1,180", net.to_lowercase()),
                format!("Pretax {} 1,210 1,180", net.to_lowercase()),
                format!("Comprehensive {} 1,210 1,180", net.to_lowercase()),
                format!(
                    "Total comprehensive income ({}) 1,210 1,180",
                    net.to_lowercase()
                ),
                format!("{net}, excluding special items 1,210 1,180"),
                format!("{net} excluding special items 1,210 1,180"),
            ] {
                let t = format!("(In millions)\nThree Months Ended September 30,\n2026 2025\n{q}");
                let reply = json!({"metrics": {"net_income": {"amount": "1,210", "scale": "millions", "negative": false, "quote": q}}});
                let x = from_reply(&t, &reply);
                assert!(
                    matches!(x.metrics.net_income, Field::Missing { .. }),
                    "{q}: {:?}",
                    x.metrics.net_income
                );
            }
            // The plain row still counts.
            let q = format!("{net} 1,210 1,180");
            let t = format!("(In millions)\nThree Months Ended September 30,\n2026 2025\n{q}");
            let r = verify_figure(&t, Metric::NetIncome, &raw("1,210", "millions", false, &q));
            assert_eq!(r.map(|f| f.value), Ok(1_210e6), "{q}");
        }
    }

    /// Target's release (2026-11-18): its tables open with the unit word,
    /// "(millions, except per share data)" and "(millions)", with no "in".
    /// Both Net sales rows read as millions; per-share figures stay as
    /// written, with the table's scale only noted, as under "(In millions,
    /// except per share amounts)".
    #[test]
    fn targets_unit_first_headings_scale_its_tables() {
        let text = include_str!("testdata/tgt_2026q3_ex99_excerpt.txt");
        for q in [
            "Net sales $27,067 $25,270 7.1% $79,049 $74,327 6.4%",
            "Net sales $27,067 $25,270 $79,049 $74,327",
        ] {
            let f = verify_figure(text, Metric::Revenue, &raw("$27,067", "millions", false, q));
            assert_eq!(f.unwrap().value, 27.067e9, "{q}");
        }
        let v = json!({"metrics": {
            "revenue": {"amount": "$27,067", "scale": "millions", "negative": false, "quote": "Net sales $27,067 $25,270 7.1% $79,049 $74,327 6.4%"},
            "net_income": {"amount": "$1,211", "scale": "millions", "negative": false, "quote": "Net earnings $1,211 $689 75.8% $3,869 $2,660 45.5%"},
            "eps_gaap_diluted": {"amount": "$2.65", "scale": "units", "negative": false, "quote": "Diluted earnings per share $2.65 $1.51 74.8% $8.47 $5.84 45.2%"}
        }});
        let e = from_reply(text, &v);
        assert_eq!(e.metrics.value(Metric::Revenue).unwrap().value, 27.067e9);
        assert_eq!(e.metrics.value(Metric::NetIncome).unwrap().value, 1.211e9);
        let eps = e.metrics.value(Metric::EpsGaap).unwrap();
        assert_eq!(
            (eps.value, eps.unit, eps.scale),
            (2.65, Unit::UsdPerShare, 1.0)
        );
        assert_eq!(eps.table_scale, Some(1e6));
    }

    /// Deere's per-share rows are bare ("Diluted 3.89 3.93 17.95 18.50")
    /// under its statement's "Per Share Data" stub, with "Basic $3.90 ..."
    /// between: the diluted row verifies, and the whole check reads
    /// revenue 12.115e9, net income 1.051e9 and diluted EPS 3.89.
    #[test]
    fn deeres_bare_per_share_rows_verify_under_their_stub() {
        let text = include_str!("testdata/de_2026q4_ex99_excerpt.txt");
        let q = "Diluted 3.89 3.93 17.95 18.50";
        let f = verify_figure(text, Metric::EpsGaap, &raw("3.89", "units", false, q)).unwrap();
        assert_eq!((f.value, f.unit, f.scale), (3.89, Unit::UsdPerShare, 1.0));
        assert_eq!(f.table_scale, Some(1e6));
        // The prior year's column is not the current figure.
        assert!(verify_figure(text, Metric::EpsGaap, &raw("3.93", "units", false, q)).is_err());
        let v = json!({"metrics": {
            "revenue": {"amount": "$12.115 billion", "scale": "units", "negative": false, "quote": "Worldwide net sales and revenues decreased 2%, to $12.115 billion, for the fourth quarter of 2026"},
            "net_income": {"amount": "$1,051", "scale": "millions", "negative": false, "quote": "Net Income Attributable to Deere & Company $1,051 $1,065 $4,860 $5,027"},
            "eps_gaap_diluted": {"amount": "3.89", "scale": "units", "negative": false, "quote": q}
        }});
        let e = from_reply(text, &v);
        assert_eq!(e.metrics.value(Metric::Revenue).unwrap().value, 12.115e9);
        assert_eq!(e.metrics.value(Metric::NetIncome).unwrap().value, 1.051e9);
        let eps = e.metrics.value(Metric::EpsGaap).unwrap();
        assert_eq!((eps.value, eps.unit), (3.89, Unit::UsdPerShare));
    }

    /// Deere's summary table names its periods on the title line above the
    /// years ("Deere & Company Fourth Quarter Full Year"), so the quarter is
    /// the first column: its rows verify there and in no other column.
    #[test]
    fn period_labels_after_a_table_title_give_the_column_order() {
        let deere = include_str!("testdata/de_2026q4_ex99_excerpt.txt");
        let eps = "Fully diluted EPS $3.89 $3.93 $17.95 $18.50";
        let gaap = |text: &str, amount: &str| {
            verify_figure(text, Metric::EpsGaap, &raw(amount, "units", false, eps))
        };
        let f = gaap(deere, "$3.89").unwrap();
        assert_eq!(
            (f.value, f.unit, f.table_scale),
            (3.89, Unit::UsdPerShare, Some(1e6))
        );
        for other in ["$3.93", "$17.95", "$18.50"] {
            assert_eq!(gaap(deere, other).unwrap_err(), CURRENT_COLUMN, "{other}");
        }
        let sales = "Net sales and revenues $12,115 $12,394 -2% $47,704 $45,684 4%";
        let usd = |m: Metric, amount: &str, q: &str| {
            verify_figure(deere, m, &raw(amount, "millions", false, q))
        };
        assert_eq!(
            usd(Metric::Revenue, "$12,115", sales).unwrap().value,
            12.115e9
        );
        for other in ["$12,394", "$47,704", "$45,684"] {
            assert_eq!(
                usd(Metric::Revenue, other, sales).unwrap_err(),
                CURRENT_COLUMN,
                "{other}"
            );
        }
        let income = "Net income $1,051 $1,065 -1% $4,860 $5,027 -3%";
        assert_eq!(
            usd(Metric::NetIncome, "$1,051", income).unwrap().value,
            1.051e9
        );
        assert_eq!(
            usd(Metric::NetIncome, "$4,860", income).unwrap_err(),
            CURRENT_COLUMN
        );
        // The whole check, as production's model quoted it on 2026-12-15.
        let v = json!({"metrics": {
            "revenue": {"amount": "$12,115", "scale": "millions", "negative": false, "quote": sales},
            "net_income": {"amount": "$1,051", "scale": "millions", "negative": false, "quote": income},
            "eps_gaap_diluted": {"amount": "$3.89", "scale": "units", "negative": false, "quote": eps}
        }});
        let e = from_reply(deere, &v);
        assert_eq!(e.metrics.value(Metric::Revenue).unwrap().value, 12.115e9);
        assert_eq!(e.metrics.value(Metric::NetIncome).unwrap().value, 1.051e9);
        assert_eq!(e.metrics.value(Metric::EpsGaap).unwrap().value, 3.89);

        // The same table under other lines above its years. Only a title
        // followed by two or more period lengths, the quarter first, is read.
        let table = |above: &str| {
            format!("{above}\n$ in millions, except per share amounts 2026 2025% Change 2026 2025% Change\nNet income $1,051 $1,065 -1% $4,860 $5,027 -3%\n{eps}\n")
        };
        for read in [
            "Deere & Company Fourth Quarter Full Year",
            "Acme Corporation Three Months Ended Twelve Months Ended",
            "Summary of results for the Fourth Quarter Full Year",
            "First Solar Third Quarter Nine Months",
            "Acme Inc Third Quarter Nine Months Ended",
            // Deere's second and third quarters.
            "Deere & Company Third Quarter Year to Date",
            "Deere & Company Second Quarter Year-to-Date",
        ] {
            assert_eq!(gaap(&table(read), "$3.89").unwrap().value, 3.89, "{read}");
            assert_eq!(
                gaap(&table(read), "$17.95").unwrap_err(),
                CURRENT_COLUMN,
                "{read}"
            );
        }
        for unread in [
            // The longer period first, or the order not named.
            "Deere & Company Full Year Fourth Quarter",
            "Deere & Company Twelve Months Ended Three Months Ended",
            "Deere & Company",
            "Deere & Company Fourth Quarter",
            "Deere & Company Full Year",
            "Fourth Quarter compared with the Full Year",
            "Deere & Company Fourth Quarter and Full Year results",
            // A title that ends in a period: more lengths than the years
            // have blocks, so the labels' first word is not known.
            "Acme Corporation Fourth Quarter Twelve Months Three Months",
            "Results for the Quarter Full Year Fourth Quarter",
            "Acme Inc Third Quarter Nine Months Ended Three Months Ended",
            // Two quarters, or a length the labels do not name as one.
            "Acme Third Quarter Fourth Quarter",
            "Acme Fourth Quarter FY",
            // A length the labels' own line would not count (twelve-week
            // quarters, a singular) does not let the title's quarter stand
            // in for it.
            "Acme Fourth Quarter Year to Date Twelve Weeks Ended",
            "Acme Fourth Quarter Year Ended Three Month Ended",
            "Acme Fourth Quarter Fiscal Year Twelve Weeks",
            "Acme Quarter Full Year Twelve Weeks Ended",
            "Acme Third Quarter Nine Months Twelve Weeks",
            // Nine months, written as quarters.
            "Acme Three Quarters Ended Twelve Months Ended",
            "Acme Quarters Full Year",
            // Another basis, measure, period or part, by any word of the
            // line, with a filer's non-breaking hyphen too.
            "Acme Pro\u{2011}Forma Fourth Quarter Full Year",
            "Acme Non\u{2011}GAAP Fourth Quarter Full Year",
            "Core Results Fourth Quarter Full Year",
            "Comparable Basis Fourth Quarter Full Year",
            "Restated Results Fourth Quarter Full Year",
            "Discontinued Operations Fourth Quarter Full Year",
            "Financial Services Segment Fourth Quarter Full Year",
            "Outlook Fourth Quarter Full Year",
            "Prior Year Fourth Quarter Full Year",
            "Acme Constant Currency Fourth Quarter Full Year",
            "Operating Results Fourth Quarter Full Year",
            "Acme Cash Basis Fourth Quarter Full Year",
            "Adjusted Results Fourth Quarter Full Year",
            "Deere & Company Non-GAAP Fourth Quarter Full Year",
            "Results excluding special items Fourth Quarter Full Year",
            "Pro Forma Fourth Quarter Full Year",
            "Combined Company Fourth Quarter Full Year",
            // A row, a sentence with figures, a footnoted or dated line.
            "Deere & Company 12 Fourth Quarter Full Year",
            "Net income $1 Fourth Quarter Full Year",
            "Deere & Company (1) Fourth Quarter Full Year",
            "Up 4% Fourth Quarter Full Year",
            // The title line must be the line right above the years.
            "Deere & Company Fourth Quarter Full Year\nSummary",
            "Deere & Company Fourth Quarter Full Year\nNet sales $10,514 $10,800",
        ] {
            let e = gaap(&table(unread), "$3.89").unwrap_err();
            assert_eq!(e, CURRENT_COLUMN, "{unread}");
        }
        // Deere's segment tables follow the summary table under headings
        // that scale nothing ("$ in millions 2026 2025% Change"), so their
        // rows fall under the summary table's years, past a stop line. The
        // title line's order is not theirs: a segment's sales and Financial
        // Services' net income stay refused, as before.
        let segments = format!(
            "{}Production & Precision Agriculture Fourth Quarter\n$ in millions 2026 2025% Change\nNet sales $4,018 $4,740 -15%\nOperating profit $406 $604 -33%\nFinancial Services Fourth Quarter\n$ in millions 2026 2025% Change\nNet income $231 $293 -21%\n",
            table("Deere & Company Fourth Quarter Full Year")
        );
        let refused = |m: Metric, amount: &str, q: &str| {
            verify_figure(&segments, m, &raw(amount, "millions", false, q)).unwrap_err()
        };
        assert_eq!(
            refused(Metric::Revenue, "$4,018", "Net sales $4,018 $4,740 -15%"),
            CURRENT_COLUMN
        );
        assert_eq!(
            refused(Metric::NetIncome, "$231", "Net income $231 $293 -21%"),
            CURRENT_COLUMN
        );
        assert_eq!(gaap(&segments, "$3.89").unwrap().value, 3.89);

        // Nor is it the order of a row with other cells than the years
        // above, reached with no stop line between (a sentence with a
        // figure in it is none).
        let loose = format!(
            "{}Tariff recoveries were $383 million in 2026.\n$ in millions 2026 2025% Change\nNet sales $4,018 $4,740 -15%\n",
            table("Deere & Company Fourth Quarter Full Year")
        );
        let e = verify_figure(
            &loose,
            Metric::Revenue,
            &raw("$4,018", "millions", false, "Net sales $4,018 $4,740 -15%"),
        );
        assert_eq!(e.unwrap_err(), CURRENT_COLUMN);

        // Labels on the years' own line or on a label line above still
        // decide; a title above those is not read against them.
        let labelled = "Deere & Company Full Year Fourth Quarter\nThree Months Ended Twelve Months Ended\n(In millions, except per share amounts) 2026 2025 2026 2025\nDiluted EPS $3.89 $3.93 $17.95 $18.50\n";
        let q = "Diluted EPS $3.89 $3.93 $17.95 $18.50";
        let at = |text: &str, amount: &str| {
            verify_figure(text, Metric::EpsGaap, &raw(amount, "units", false, q))
        };
        assert_eq!(at(labelled, "$3.89").unwrap().value, 3.89);
        assert_eq!(at(labelled, "$17.95").unwrap_err(), CURRENT_COLUMN);

        // Years on a line of their own under the scale heading: the title
        // line is read between the two, not above the heading, where it
        // may title something else.
        let below = |title: &str| {
            format!("(In millions, except per share amounts)\n{title}\n2026 2025 2026 2025\n{q}\n")
        };
        let between = below("Acme Fourth Quarter Full Year");
        assert_eq!(at(&between, "$3.89").unwrap().value, 3.89);
        assert_eq!(at(&between, "$17.95").unwrap_err(), CURRENT_COLUMN);
        let ends_in_a_period = below("Acme Fourth Quarter Twelve Months Three Months");
        assert_eq!(at(&ends_in_a_period, "$3.89").unwrap_err(), CURRENT_COLUMN);
        let above = format!(
            "Acme Fourth Quarter Full Year\n(In millions, except per share amounts)\n2026 2025 2026 2025\n{q}\n"
        );
        assert_eq!(at(&above, "$3.89").unwrap_err(), CURRENT_COLUMN);

        // Only the release's first table: a later one may be a part's,
        // which its title cannot tell from the company.
        let part = "Financial Services Fourth Quarter Full Year\n$ in millions, except per share amounts 2026 2025 2026 2025\nNet income $231 $293 $901 $889\n";
        let ni = |text: &str| {
            let q = "Net income $231 $293 $901 $889";
            verify_figure(text, Metric::NetIncome, &raw("$231", "millions", false, q))
        };
        let later = format!(
            "{}{part}",
            table("Deere & Company Fourth Quarter Full Year")
        );
        assert_eq!(ni(&later).unwrap_err(), CURRENT_COLUMN);
        assert_eq!(gaap(&later, "$3.89").unwrap().value, 3.89);
        // (Alone and first, it reads as a company's: nothing says it is not.)
        assert_eq!(ni(part).unwrap().value, 231e6);
        // Nor is it first under a table whose heading scales nothing.
        let unscaled = format!(
            "Acme Corporation Fourth Quarter Full Year\n$ millions 2026 2025 2026 2025\nNet income $1,051 $1,065 $4,860 $5,027\n{part}"
        );
        assert_eq!(ni(&unscaled).unwrap_err(), CURRENT_COLUMN);

        // A block within the first table, under a heading that a footnote
        // marker keeps from being a stop line: not what the title orders.
        for block in ["Financial Services (1)", "Adjusted (1)"] {
            let within = format!(
                "{}{block}\nNet income $231 $293 $901 $889\n",
                table("Deere & Company Fourth Quarter Full Year")
            );
            assert_eq!(ni(&within).unwrap_err(), CURRENT_COLUMN, "{block}");
            assert_eq!(gaap(&within, "$3.89").unwrap().value, 3.89);
        }

        // Years that carry dates name no period length either, so the title
        // orders them too: the latest year's place in the first block.
        let dated = "(In millions, except per share amounts)\nAcme Corporation Fourth Quarter Full Year\nDecember 31, 2025 December 31, 2026 December 31, 2025 December 31, 2026\nNet income $1,065 $1,051 $5,027 $4,860\n";
        let cell = |amount: &str| {
            let q = "Net income $1,065 $1,051 $5,027 $4,860";
            verify_figure(dated, Metric::NetIncome, &raw(amount, "millions", false, q))
        };
        assert_eq!(cell("$1,051").unwrap().value, 1.051e9);
        for other in ["$1,065", "$5,027", "$4,860"] {
            assert_eq!(cell(other).unwrap_err(), CURRENT_COLUMN, "{other}");
        }
    }

    /// The stub rule keeps refusing what the "$ nor per share" check is
    /// for: a share-count row, a row under a stub that has ended, a stub
    /// in another table, a block with more than one basic row or another
    /// row between, a stub naming dividends, and a row that is not all
    /// per-share cells.
    #[test]
    fn bare_per_share_rows_need_a_governing_per_share_stub() {
        let deere = include_str!("testdata/de_2026q4_ex99_excerpt.txt");
        let err = |text: &str, amount: &str, q: &str| {
            verify_figure(text, Metric::EpsGaap, &raw(amount, "units", false, q)).unwrap_err()
        };
        // Deere's own share counts, under "Average Shares Outstanding".
        assert_eq!(
            err(deere, "270.6", "Diluted 270.6 271.1 270.8 271.7"),
            NEITHER
        );
        let head = "(In millions, except per share amounts)\nThree Months Ended Years Ended\n2026 2025 2026 2025\n";
        // Prose stating 3.89, so the accepted layouts below are corroborated.
        let t = |body: &str| format!("{}{head}{body}", states("3.89"));
        // Share counts written with two decimals: the stub has ended.
        let counts = t("Per Share Data\nBasic $3.90 $3.94 $18.00 $18.55\nAverage Shares Outstanding\nBasic 269.60 270.30 270.00 270.90\nDiluted 270.62 271.10 270.80 271.70");
        assert_eq!(
            err(&counts, "270.62", "Diluted 270.62 271.10 270.80 271.70"),
            NEITHER
        );
        // Another label line ends the stub's block.
        let ended = t("Per Share Data\nBasic $3.90 $3.94 $18.00 $18.55\nOther data\nDiluted 3.89 3.93 17.95 18.50");
        assert_eq!(
            err(&ended, "3.89", "Diluted 3.89 3.93 17.95 18.50"),
            NEITHER
        );
        // A stub above the table's own scale heading is another table's.
        let other = format!("Per Share Data\n{head}Diluted 3.89 3.93 17.95 18.50");
        assert_eq!(
            err(&other, "3.89", "Diluted 3.89 3.93 17.95 18.50"),
            NEITHER
        );
        // Only one basic row may stand between, and nothing else: a second
        // basic row, a row of a class, of continuing or discontinued
        // operations, of another basis, or of dividends ends the block.
        let q = "Diluted 3.89 3.93 17.95 18.50";
        for between in [
            "Basic $3.90 $3.94 $18.00 $18.55\nBasic $3.90 $3.94 $18.00 $18.55",
            "Class A basic $3.90 $3.94 $18.00 $18.55",
            "Basic, continuing operations $3.80 $3.84 $17.00 $17.10",
            "Basic, discontinued operations $0.10 $0.10 $1.00 $1.45",
            "Adjusted basic $3.95 $3.99 $18.10 $18.60",
            "Dividends declared 1.62 1.62 6.48 6.48",
            "Basic $3.90 — $18.00 —",
        ] {
            let d = t(&format!("Per Share Data\n{between}\n{q}"));
            assert_eq!(err(&d, "3.89", q), NEITHER, "{between}");
        }
        // Nor a basic row that is a numerator, or has a lone "$" or an
        // unclosed parenthesis for a cell.
        for between in [
            "Basic earnings $3.90 $3.94 $18.00 $18.55",
            "Basic net income 412.50 380.10 900.25 850.40",
            "Basic net loss (0.51) (0.41) (1.11) (0.91)",
            "Basic: $ 3.90 $ 3.94 $ 18.00 $ 18.55",
            "Basic (3.90 $3.94 $18.00 $18.55",
        ] {
            let d = t(&format!("Per Share Data\n{between}\n{q}"));
            assert_eq!(err(&d, "3.89", q), NEITHER, "{between}");
        }
        for between in [
            "Basic $3.90 $3.94 $18.00 $18.55",
            "Basic 3.90 3.94 18.00 18.55",
            "Basic: -3.90 $3.94 $18.00 $18.55",
            "Basic (in dollars) $(3.90) ($3.94) $18.00 $18.55",
        ] {
            let d = t(&format!("Per Share Data\n{between}\n{q}"));
            let f = verify_figure(&d, Metric::EpsGaap, &raw("3.89", "units", false, q));
            assert_eq!(f.unwrap().value, 3.89, "{between}");
        }
        // A stub naming another per-share measure.
        for stub in [
            "Dividends per share",
            "Book value per share",
            "Cash flow per share",
            "FFO per share",
        ] {
            // Refused right above the row (as its group or as the stub)
            // and with a row between (as the stub).
            let d = t(&format!("{stub}\nDiluted 1.62 1.62 6.48 6.48"));
            let e = err(&d, "1.62", "Diluted 1.62 1.62 6.48 6.48");
            assert!(
                e == NEITHER || e.contains("another basis or measure"),
                "{stub}: {e}"
            );
            let d = t(&format!(
                "{stub}\nBasic $1.63 $1.63 $6.49 $6.49\nDiluted 1.62 1.62 6.48 6.48"
            ));
            assert_eq!(
                err(&d, "1.62", "Diluted 1.62 1.62 6.48 6.48"),
                NEITHER,
                "{stub}"
            );
        }
        // A row with a figure that is no per-share cell (a dollar amount in
        // millions, a one-decimal count) is not a per-share row.
        let mixed = t("Per Share Data\nDiluted 3.89 1,051 17.95 18.50");
        assert_eq!(
            err(&mixed, "3.89", "Diluted 3.89 1,051 17.95 18.50"),
            NEITHER
        );
        let label = t("Per Share Data\nDiluted shares 3.89 3.93 17.95 18.50");
        assert!(verify_figure(
            &label,
            Metric::EpsGaap,
            &raw(
                "3.89",
                "units",
                false,
                "Diluted shares 3.89 3.93 17.95 18.50"
            )
        )
        .is_err());
        // A dollar row under the stub is not EPS by its place: the row must
        // say "diluted".
        let dollars = t("Per Share Data\nNet income 412.50 380.10 900.25 850.40");
        assert!(verify_figure(
            &dollars,
            Metric::EpsGaap,
            &raw(
                "412.50",
                "units",
                false,
                "Net income 412.50 380.10 900.25 850.40"
            )
        )
        .is_err());
        // Other stubs that name earnings per share do govern.
        for stub in ["Net income per share:", "Earnings per common share", "EPS"] {
            let d = t(&format!("{stub}\nDiluted 3.89 3.93 17.95 18.50"));
            let f = verify_figure(
                &d,
                Metric::EpsGaap,
                &raw("3.89", "units", false, "Diluted 3.89 3.93 17.95 18.50"),
            );
            assert_eq!(f.unwrap().value, 3.89, "{stub}");
        }
    }

    const NEITHER: &str = "per-share quote names neither $ nor per share";
    const STUB_HEAD: &str =
        "(In millions, except per share amounts)\nThree Months Ended Years Ended\n2026 2025 2026 2025\n";

    /// Lines of prose ahead of the tables that state `amount` per share as a
    /// profit and as a loss, so a bare row of that figure is corroborated
    /// (`Table::corroborated`) whatever its sign, and a test of the layout
    /// rules tests only them.
    fn states(amount: &str) -> String {
        let d = amount.trim_matches(|c: char| !c.is_ascii_digit());
        format!("The company reported diluted earnings of ${d} per share for the quarter.\nThe company reported a net loss of ${d} per share for the quarter.\n")
    }

    /// `verify_figure` for GAAP EPS on a table under `STUB_HEAD`, after
    /// prose that states the amount (`states`).
    fn stub_eps(body: &str, amount: &str, negative: bool, q: &str) -> Result<Figure, String> {
        let text = format!("{}{STUB_HEAD}{body}", states(amount));
        verify_figure(&text, Metric::EpsGaap, &raw(amount, "units", negative, q))
    }

    /// Only an earnings-per-share heading is a stub. One that is about the
    /// share counts though it says "per share", the second line of a
    /// wrapped scale heading, and one naming another measure or basis
    /// (adjusted, non-GAAP, core, operating, discontinued operations, per
    /// ADS, ...) governs nothing; the same rows under "Per Share Data" do
    /// verify.
    #[test]
    fn a_bare_row_s_stub_must_name_gaap_earnings_per_share() {
        let counts = "Basic 269.60 270.30 270.00 270.90\nDiluted 270.62 271.10 270.80 271.70";
        let q = "Diluted 270.62 271.10 270.80 271.70";
        let eps = "Basic $3.90 $3.94 $18.00 $18.55\nDiluted 3.89 3.93 17.95 18.50";
        for stub in [
            "Shares used in computing earnings per share",
            "Weighted average shares used in per share calculations",
            "Average shares outstanding used in computing per share amounts",
            "Shares used in per share computation:",
            "Weighted-average common shares used to compute earnings per share",
            "Denominator for earnings per share",
            "Shares used in per share calculation",
            "Number of shares used in per share computations",
        ] {
            let direct = format!("{stub}\n{counts}");
            assert_eq!(
                stub_eps(&direct, "270.62", false, q).unwrap_err(),
                NEITHER,
                "{stub}"
            );
            let below = format!("Earnings per share\n{eps}\n{stub}\n{counts}");
            assert_eq!(
                stub_eps(&below, "270.62", false, q).unwrap_err(),
                NEITHER,
                "{stub}"
            );
        }
        // Share counts right under an EPS block, with no heading between:
        // the walk meets the block's diluted row first.
        let run_on = format!("Earnings per share\n{eps}\n{counts}");
        assert_eq!(stub_eps(&run_on, "270.62", false, q).unwrap_err(), NEITHER);
        // A row naming shares is no per-share row: the walk stops at it.
        for between in [
            "Weighted average basic shares 269.60 270.30 270.00 270.90",
            "Basic shares 269.60 270.30 270.00 270.90",
            "Average basic 269.60 270.30 270.00 270.90",
            "Basic outstanding 269.60 270.30 270.00 270.90",
        ] {
            let body = format!("Earnings per share\n{between}\n{q}");
            assert_eq!(
                stub_eps(&body, "270.62", false, q).unwrap_err(),
                NEITHER,
                "{between}"
            );
        }
        // A wrapped scale heading's second line is no stub.
        let wrapped = |rows: &str| {
            format!("(In millions of dollars and shares\nexcept per share amounts)\n{rows}")
        };
        for (rows, amount, q) in [
            (
                "Basic 269.60 270.30\nDiluted 270.62 271.10",
                "270.62",
                "Diluted 270.62 271.10",
            ),
            (
                "Diluted 3.89 3.93 17.95 18.50",
                "3.89",
                "Diluted 3.89 3.93 17.95 18.50",
            ),
        ] {
            let r = verify_figure(
                &wrapped(rows),
                Metric::EpsGaap,
                &raw(amount, "units", false, q),
            );
            assert_eq!(r.unwrap_err(), NEITHER, "{rows}");
        }
        let q = "Diluted 2.10 1.95 8.40 7.80";
        let block = |stub: &str| format!("{stub}\nBasic $2.12 $1.97 $8.45 $7.85\n{q}");
        for stub in [
            "Adjusted earnings per share",
            "Non-GAAP earnings per share",
            "Adjusted EPS",
            "Core earnings per share",
            "Operating earnings per share",
            "Distributable earnings per share",
            "Pro forma earnings per share",
            "Earnings per share excluding special items",
            "Net income per share from discontinued operations",
            "Discontinued operations per share",
            "Comprehensive income per share",
            "Net asset value per share",
            "Earnings per ADS",
            "Earnings and dividends per share",
            "Earnings per share - basic",
            "Basic earnings per share",
            "Dividends per share",
            "Book value per share",
            "Tangible book value per share",
            "Earnings per share (PF)",
            "Earnings per share (pf)",
            "EPS (NG)",
            "Earnings per share (A)",
            "Per share (US)",
            "EPS (Q4)",
            "Earnings per share (ii)",
            "Earnings per share (123)",
        ] {
            assert_eq!(
                stub_eps(&block(stub), "2.10", false, q).unwrap_err(),
                NEITHER,
                "{stub}"
            );
        }
        for stub in [
            "Per Share Data",
            "Per share data:",
            "Per share",
            "Per common share",
            "EPS",
            "EPS:",
            "Earnings per share",
            "Earnings per share (1)",
            "Earnings per common share",
            "Net earnings per share",
            "Net income per share:",
            "Net income per common share data",
            "Per Share Data (continued)",
            "Per Share Data (Continued):",
            "Earnings per share (12)",
            "Earnings per share (a)",
            "Earnings per share*",
            "Earnings per share †",
            "Earnings per share‡:",
        ] {
            let f = stub_eps(&block(stub), "2.10", false, q).unwrap();
            assert_eq!(f.value, 2.10, "{stub}");
        }
    }

    /// The stub rule is for GAAP EPS only: Deere's bare diluted row is no
    /// non-GAAP EPS, through `verify_figure` and `from_reply`.
    #[test]
    fn a_bare_row_under_a_stub_is_gaap_eps_only() {
        let deere = include_str!("testdata/de_2026q4_ex99_excerpt.txt");
        let q = "Diluted 3.89 3.93 17.95 18.50";
        let r = verify_figure(deere, Metric::EpsNonGaap, &raw("3.89", "units", false, q));
        assert_eq!(r.unwrap_err(), NEITHER);
        let v = json!({"metrics": {
            "eps_gaap_diluted": {"amount": "3.89", "scale": "units", "negative": false, "quote": q},
            "eps_non_gaap_diluted": {"amount": "3.89", "scale": "units", "negative": false, "quote": q}
        }});
        let e = from_reply(deere, &v);
        assert_eq!(e.metrics.value(Metric::EpsGaap).unwrap().value, 3.89);
        assert!(e.metrics.value(Metric::EpsNonGaap).is_none());
    }

    /// The quoted row's whole label is a diluted EPS label: "Diluted",
    /// "Basic and diluted", "(in dollars)", a colon. A numerator ("Diluted
    /// net income 415.20"), a ratio, a change, a class of stock,
    /// continuing operations, a share count, a footnote marker, a year or
    /// a dash for a figure is not read by its place under the stub, and
    /// neither is a second diluted row below the first.
    #[test]
    fn a_bare_row_s_label_must_be_diluted_eps() {
        let stub = "Per Share Data\nBasic $3.90 $3.94 $18.00 $18.55\n";
        let cells = "3.89 3.93 17.95 18.50";
        for label in [
            "Diluted",
            "Diluted:",
            "DILUTED",
            "Basic and diluted",
            "Diluted (in dollars)",
            "Basic and diluted (in dollars):",
        ] {
            let q = format!("{label} {cells}");
            let f = stub_eps(&format!("{stub}{q}"), "3.89", false, &q).unwrap();
            assert_eq!(f.value, 3.89, "{label}");
        }
        for label in [
            "Diluted payout ratio",
            "Diluted change",
            "Diluted Class B",
            "Diluted — Class A",
            "Diluted, continuing operations",
            "Diluted as adjusted",
            "Diluted (1)",
            "Diluted 2026",
            "Diluted shares",
            "Diluted weighted average",
            "Diluted earnings",
            "Diluted net income",
            "Diluted net earnings",
            "Diluted net loss",
            "Basic and diluted net income (loss) (in dollars):",
        ] {
            let q = format!("{label} {cells}");
            let r = stub_eps(&format!("{stub}{q}"), "3.89", false, &q);
            assert_eq!(r.unwrap_err(), NEITHER, "{label}");
        }
        // A numerator row under an EPS stub, its basic row between.
        let q = "Diluted net income 415.20 382.00 905.10 855.00";
        let body = format!("Earnings per share\nBasic net income 412.50 380.10 900.25 850.40\n{q}");
        assert_eq!(stub_eps(&body, "415.20", false, q).unwrap_err(), NEITHER);
        let text = format!("(In thousands, except per share data)\n2026 2025 2026 2025\nNet income per share:\n{q}");
        let r = verify_figure(&text, Metric::EpsGaap, &raw("415.20", "units", false, q));
        assert_eq!(r.unwrap_err(), NEITHER);
        // An unclosed parenthesis is no cell.
        let q = "Diluted (3.89 3.93 17.95 18.50";
        let r = stub_eps(&format!("{stub}{q}"), "3.89", false, q);
        assert_eq!(r.unwrap_err(), NEITHER);
        // A dash for a figure: the cells after it are no longer the
        // periods the year header names.
        for (q, amount) in [
            ("Diluted — 3.93 17.95 18.50", "3.93"),
            ("Diluted - 3.93 17.95 18.50", "3.93"),
            ("Diluted 3.89 — 17.95 18.50", "3.89"),
        ] {
            let r = stub_eps(&format!("{stub}{q}"), amount, false, q);
            assert_eq!(r.unwrap_err(), NEITHER, "{q}");
        }
        let r = stub_eps(
            "Earnings per share\nDiluted payout ratio 0.42 0.41 0.36 0.35",
            "0.42",
            false,
            "Diluted payout ratio 0.42 0.41 0.36 0.35",
        );
        assert_eq!(r.unwrap_err(), NEITHER);
        // A second diluted row (a restated line) is not under the stub.
        let second = format!("{stub}Diluted {cells}\nDiluted 3.10 3.20 15.00 16.00");
        let r = stub_eps(&second, "3.10", false, "Diluted 3.10 3.20 15.00 16.00");
        assert_eq!(r.unwrap_err(), NEITHER);
        // Nor when the first diluted row sits right under the stub.
        let second = format!("Per Share Data\nDiluted {cells}\nDiluted 3.10 3.20 15.00 16.00");
        let r = stub_eps(&second, "3.10", false, "Diluted 3.10 3.20 15.00 16.00");
        assert_eq!(r.unwrap_err(), NEITHER);
    }

    /// The quote is its row's whole line: one that runs onto the rows
    /// after it, or stops before the row ends, is not read by the stub.
    #[test]
    fn a_bare_row_quote_is_its_whole_line() {
        let block =
            "Per Share Data\nBasic $3.90 $3.94 $18.00 $18.55\nDiluted 3.89 3.93 17.95 18.50\n";
        const DIVIDEND: &str = "a dividend per share is not earnings per share";
        for (next, amount, refused) in [
            (
                "Effective tax rate 24.60 24.86 24.76 20.12",
                "24.60",
                NEITHER,
            ),
            (
                "Weighted average diluted shares 270.6 271.1 270.8 271.7",
                "270.6",
                NEITHER,
            ),
            ("1.10 1.20 1.30 1.40", "1.10", NEITHER),
            ("Dividends declared 1.62 1.62 6.48 6.48", "1.62", DIVIDEND),
        ] {
            let q = format!("Diluted 3.89 3.93 17.95 18.50 {next}");
            let text = format!("{block}{next}");
            let r = stub_eps(&text, amount, false, &q);
            assert_eq!(r.unwrap_err(), refused, "{next}");
            // Nor is its own figure read off a quote that runs on.
            let r = stub_eps(&text, "3.89", false, &q);
            assert_eq!(r.unwrap_err(), refused, "{next}");
        }
        let r = stub_eps(block, "3.89", false, "Diluted 3.89 3.93 17.95");
        assert_eq!(r.unwrap_err(), NEITHER);
        assert_eq!(
            stub_eps(block, "3.89", false, "Diluted 3.89 3.93 17.95 18.50")
                .unwrap()
                .value,
            3.89
        );
    }

    /// The guards of the walk: a quote that does not start its line, a
    /// row with a digit in its label between the stub and the quoted row,
    /// and the table's own scale heading or a stub above it never govern.
    /// (The heading's own line can never be a stub: `eps_stub` admits no
    /// unit word.)
    #[test]
    fn a_bare_row_s_walk_stays_in_its_block() {
        // Mid-line: "diluted ..." inside "Basic and diluted ...".
        let body = "Per Share Data\nBasic and diluted 3.89 3.93 17.95 18.50";
        let r = stub_eps(body, "3.89", false, "diluted 3.89 3.93 17.95 18.50");
        assert_eq!(r.unwrap_err(), NEITHER);
        let f = stub_eps(
            body,
            "3.89",
            false,
            "Basic and diluted 3.89 3.93 17.95 18.50",
        );
        assert_eq!(f.unwrap().value, 3.89);
        // A footnoted row between ends the walk.
        let q = "Diluted 3.89 3.93 17.95 18.50";
        let marked = format!("Per Share Data\nBasic (1) $3.90 $3.94 $18.00 $18.55\n{q}");
        assert_eq!(stub_eps(&marked, "3.89", false, q).unwrap_err(), NEITHER);
        let year = format!("Per Share Data\nFiscal 2026 basic $3.90 $3.94 $18.00 $18.55\n{q}");
        assert_eq!(stub_eps(&year, "3.89", false, q).unwrap_err(), NEITHER);
        // The scale heading itself, and a stub above it.
        for text in [
            format!("(In millions, except per share amounts)\n{q}"),
            format!("Per Share Data (In millions, except per share amounts)\n{q}"),
            format!("Per Share Data\n(In millions) Basic $3.90 $3.94 $18.00 $18.55\n{q}"),
        ] {
            let r = verify_figure(&text, Metric::EpsGaap, &raw("3.89", "units", false, q));
            assert_eq!(r.unwrap_err(), NEITHER, "{text}");
        }
    }

    /// A stub heads its own block: the line above it holds a figure (a row
    /// or the year header) and is below the scale heading. The tail of a
    /// scale heading or label that the text split over two lines ("Dollars
    /// in millions, except" / "per share data", "Non-GAAP net income" /
    /// "per share:") is no stub, and neither is a stub right under the
    /// heading, under another label line or under a non-GAAP row;
    /// Deere's, under its net income row, is.
    #[test]
    fn a_bare_row_s_stub_heads_its_own_block() {
        let counts = "Basic 269.60 270.30 270.00 270.90\nDiluted 270.62 271.10 270.80 271.70";
        let cq = "Diluted 270.62 271.10 270.80 271.70";
        let eps = "Basic $2.12 $1.97 $8.45 $7.85\nDiluted 2.10 1.95 8.40 7.80";
        let q = "Diluted 2.10 1.95 8.40 7.80";
        let gaap = |text: &str, amount: &str, q: &str| {
            verify_figure(text, Metric::EpsGaap, &raw(amount, "units", false, q))
        };
        // Wrapped scale headings, with the rows right under them.
        for heading in [
            "Dollars and shares in millions, except\nper share data",
            "In millions, except\nper share",
            "Dollars in millions, except\nper share:",
            "Dollars in millions, except\nEPS",
            "Amounts in millions, except\nper share data",
        ] {
            for (rows, amount, q) in [
                (counts, "270.62", cq),
                (cq, "270.62", cq),
                (eps, "2.10", q),
                (q, "2.10", q),
            ] {
                let text = format!("{heading}\n{rows}");
                assert_eq!(
                    gaap(&text, amount, q).unwrap_err(),
                    NEITHER,
                    "{heading}: {rows}"
                );
            }
        }
        // Wrapped labels inside a table.
        for (label, rows, amount, q) in [
            (
                "Weighted-average shares used in computing\nnet income per share:",
                counts,
                "270.62",
                cq,
            ),
            (
                "Weighted-average shares used in computing\nnet income per share:",
                cq,
                "270.62",
                cq,
            ),
            ("Non-GAAP net income\nper share:", eps, "2.10", q),
            ("Adjusted earnings\nper share", eps, "2.10", q),
            ("Adjusted earnings\nper share", q, "2.10", q),
            (
                "Reconciliation of adjusted net income and adjusted earnings\nper share",
                eps,
                "2.10",
                q,
            ),
            (
                "Income from discontinued operations\nper share",
                eps,
                "2.10",
                q,
            ),
            // A stub under another label line: a class, a basis, a second
            // stub, a "(continued)" line.
            ("Class A common stock\nPer Share Data", eps, "2.10", q),
            ("Adjusted results\nEarnings per share", eps, "2.10", q),
            ("Per share data:\nEarnings per share", eps, "2.10", q),
            (
                "Statements of income (continued)\nPer Share Data",
                eps,
                "2.10",
                q,
            ),
            // Under a row of a non-GAAP measure.
            (
                "Adjusted net income $1,200 $1,100 $4,800 $4,400\nPer share:",
                eps,
                "2.10",
                q,
            ),
            (
                "Non-GAAP net income $1,200 $1,100 $4,800 $4,400\nEarnings per share",
                eps,
                "2.10",
                q,
            ),
        ] {
            let body = format!("{label}\n{rows}");
            assert_eq!(
                stub_eps(&body, amount, false, q).unwrap_err(),
                NEITHER,
                "{label}: {rows}"
            );
        }
        // A stub right under the scale heading, with no year header, or
        // with the years on the heading's own line.
        for heading in [
            "(In millions, except per share amounts)",
            "(In millions, except per share amounts) 2026 2025 2026 2025",
        ] {
            let text = format!("{heading}\nPer Share Data\n{eps}");
            assert_eq!(gaap(&text, "2.10", q).unwrap_err(), NEITHER, "{heading}");
        }
        // Under a row of figures, or right under the year header, it governs.
        let body = format!("Net income $1,051 $1,065 $4,860 $5,027\nPer Share Data\n{eps}");
        assert_eq!(stub_eps(&body, "2.10", false, q).unwrap().value, 2.10);
        let body = format!("Per Share Data\n{eps}");
        assert_eq!(stub_eps(&body, "2.10", false, q).unwrap().value, 2.10);
    }

    /// The refusal for a bare row whose figure no other line states.
    fn no_line(amount: &str) -> String {
        format!("bare per-share row: no other line states ${amount} per share")
    }

    /// A bare row adds a line to quote, never a figure: it verifies only when
    /// another line of the exhibit, outside its table, states the same
    /// figure where the "$" path accepts it as GAAP diluted EPS. Deere's
    /// opening sentence does ("... or $3.89 per share ..."); without it the
    /// row is refused, and so is a share count, which no line states as
    /// "$270.62 per share", under any stub or layout of rounds 1 to 3.
    #[test]
    fn a_bare_row_needs_another_line_that_states_its_figure() {
        let deere = include_str!("testdata/de_2026q4_ex99_excerpt.txt");
        let q = "Diluted 3.89 3.93 17.95 18.50";
        let gaap = |text: &str, amount: &str, negative: bool, q: &str| {
            verify_figure(text, Metric::EpsGaap, &raw(amount, "units", negative, q))
        };
        assert_eq!(gaap(deere, "3.89", false, q).unwrap().value, 3.89);
        // Without the sentence and the summary table's "Fully diluted EPS
        // $3.89 ..." row, nothing states it.
        let cut: String = deere
            .lines()
            .filter(|l| !l.contains("or $3.89 per share") && !l.starts_with("Fully diluted EPS"))
            .map(|l| format!("{l}\n"))
            .collect();
        assert_eq!(gaap(&cut, "3.89", false, q).unwrap_err(), no_line("3.89"));
        let v = json!({"metrics": {"eps_gaap_diluted": {"amount": "3.89", "scale": "units", "negative": false, "quote": q}}});
        let Field::Missing { reason } = from_reply(&cut, &v).metrics.eps_gaap else {
            panic!("verified without a corroborating line");
        };
        assert!(reason.contains(&no_line("3.89")), "{reason}");

        // Share counts under every stub and layout the reviews tried, with
        // no line stating "$270.62".
        let counts = "Basic 269.60 270.30 270.00 270.90\nDiluted 270.62 271.10 270.80 271.70";
        let cq = "Diluted 270.62 271.10 270.80 271.70";
        let years = "Three Months Ended Years Ended\n2026 2025 2026 2025\n";
        let head = format!("(In millions, except per share amounts)\n{years}");
        for above in [
            "Per Share Data",
            "Per share",
            "EPS",
            "Earnings per share",
            "Net income per share:",
            "Shares used in computing earnings per share",
            "Weighted average shares used in per share calculations",
            "Denominator for earnings per share",
            "Weighted-average shares used in computing\nnet income per share:",
            "Weighted-average shares used in computing (1)\nnet income per share:",
            "Weighted-average shares used in computing fiscal 2026\nnet income per share:",
            "Shares used in computing net income (in 000s, note 2)\nper share:",
            "Three months ended March 31, 2026, except\nper share data",
            "(1) Restated for the 2025 stock split.\nPer share data",
            "September 30, 2026\nper share",
            "12\nPer share data",
            "Weighted average shares outstanding 270.6 271.1 270.8 271.7\nper share",
            "Net income $1,051 $1,065 $4,860 $5,027\nPer Share Data",
        ] {
            for rows in [counts, cq] {
                let text = format!("{head}{above}\n{rows}");
                let e = gaap(&text, "270.62", false, cq).unwrap_err();
                assert!(e == NEITHER || e == no_line("270.62"), "{above}: {e}");
            }
        }
        for heading in [
            "Dollars and shares in millions, except\nper share data",
            "Dollars and shares in millions, except\n2026 2025\nper share data",
            "(In millions\nof dollars and shares, fiscal 2026, except\nper share data",
        ] {
            let text = format!("{heading}\n{counts}");
            let e = gaap(&text, "270.62", false, cq).unwrap_err();
            assert!(e == NEITHER || e == no_line("270.62"), "{heading}: {e}");
        }
        // The layout that passes every other rule is refused for want of a
        // line, and verifies with one.
        let block =
            format!("{head}Net income $1,051 $1,065 $4,860 $5,027\nPer Share Data\n{counts}");
        assert_eq!(
            gaap(&block, "270.62", false, cq).unwrap_err(),
            no_line("270.62")
        );

        // Corroboration is GAAP diluted EPS through the "$" path: a non-GAAP
        // sentence, a dividend, or digits inside a longer figure state
        // nothing.
        let q = "Diluted 2.10 1.95 8.40 7.80";
        let table = format!("{head}Net income $1,051 $1,065 $4,860 $5,027\nPer Share Data\nBasic $2.12 $1.97 $8.45 $7.85\n{q}");
        for prose in [
            "Adjusted EPS of $2.10 rose 8% from the prior year.",
            "Non-GAAP diluted earnings per share were $2.10 for the quarter.",
            "Diluted earnings per share excluding special items were $2.10 for the quarter.",
            "The board declared a quarterly dividend of $2.10 per share.",
            "Diluted earnings per share were $12.10 for the quarter.",
            "Diluted earnings per share were $2.105 for the quarter.",
            "Diluted earnings per share were 2.10 for the quarter, up 8%.",
        ] {
            let text = format!("{prose}\n{table}");
            assert_eq!(
                gaap(&text, "2.10", false, q).unwrap_err(),
                no_line("2.10"),
                "{prose}"
            );
        }
        for prose in [
            "Diluted earnings per share were $2.10 for the quarter.",
            "Net income was $1.051 billion, or $2.10 per diluted share, for the quarter.",
        ] {
            let text = format!("{prose}\n{table}");
            assert_eq!(
                gaap(&text, "2.10", false, q).unwrap().value,
                2.10,
                "{prose}"
            );
        }
        // A place is quoted as its sentence, then as its whole line: the
        // sentence when another sentence of the line has non-GAAP wording,
        // the line when a "U.S. " cuts the sentence short.
        let text = format!("Diluted earnings per share were $2.10 for the quarter. Adjusted EPS was $2.40.\n{table}");
        assert_eq!(gaap(&text, "2.10", false, q).unwrap().value, 2.10);
        let text = format!("(In millions, except per share amounts)\n2026 2025\nDiluted EPS (U.S. GAAP) $2.10 $1.95\n{table}");
        assert_eq!(gaap(&text, "2.10", false, q).unwrap().value, 2.10);
        // A "$" row of another table states it, under that table's own
        // column rule; the same row inside the bare row's own table does not.
        let other = format!(
            "(In millions, except per share amounts)\n2026 2025\nDiluted EPS $2.10 $1.95\n{table}"
        );
        assert_eq!(gaap(&other, "2.10", false, q).unwrap().value, 2.10);
        let own = format!("{table}\nDiluted EPS $2.10 $1.95 $8.40 $7.80");
        assert_eq!(gaap(&own, "2.10", false, q).unwrap_err(), no_line("2.10"));
        let prior = format!(
            "(In millions, except per share amounts)\n2026 2025\nDiluted EPS $3.00 $2.10\n{table}"
        );
        assert_eq!(gaap(&prior, "2.10", false, q).unwrap_err(), no_line("2.10"));
        // Nor does a "$" row under a non-GAAP group of another table.
        let grouped = format!("(In millions, except per share amounts)\n{years}Non-GAAP earnings per share:\nDiluted $2.10 $1.95 $8.40 $7.80\n{table}");
        assert_eq!(
            gaap(&grouped, "2.10", false, q).unwrap_err(),
            no_line("2.10")
        );
        // A prior period's figure in prose is not diluted EPS on the "$"
        // path (`prior_or_outlook`), so it confirms nothing.
        let text = format!("Diluted earnings per share were $2.25, compared with $2.10 per share a year ago.\n{table}");
        assert_eq!(gaap(&text, "2.10", false, q).unwrap_err(), no_line("2.10"));

        // The sign must agree: a profit sentence does not confirm a loss
        // row, nor a loss sentence a profit row.
        let loss_table = format!("{head}Net loss $(120) $(98) $(410) $(350)\nLoss per share\nBasic $0.51 $0.41 $1.11 $0.91\nDiluted 0.50 0.40 1.10 0.90");
        let lq = "Diluted 0.50 0.40 1.10 0.90";
        let text = format!("Diluted earnings per share were $0.50 for the quarter.\n{loss_table}");
        assert_eq!(
            gaap(&text, "0.50", true, lq).unwrap_err(),
            "bare per-share row: no other line states -$0.50 per share"
        );
        let text = format!(
            "The company reported a net loss of $0.50 per share for the quarter.\n{loss_table}"
        );
        assert_eq!(gaap(&text, "0.50", true, lq).unwrap().value, -0.50);
        let text =
            format!("The company reported a net loss of $2.10 per share for the quarter.\n{table}");
        assert_eq!(gaap(&text, "2.10", false, q).unwrap_err(), no_line("2.10"));
        let text = format!("(In millions, except per share amounts)\n2026 2025\nDiluted EPS $(2.10) $1.95\n{table}");
        assert_eq!(gaap(&text, "2.10", false, q).unwrap_err(), no_line("2.10"));

        // At most eight places outside the table are read, in order.
        let good = "Diluted earnings per share were $2.10 for the quarter.";
        let dividend = "The board declared a quarterly dividend of $2.10 per share.";
        for (n, verifies) in [(7, true), (8, false)] {
            let text = format!("{}{good}\n{table}", format!("{dividend}\n").repeat(n));
            assert_eq!(gaap(&text, "2.10", false, q).is_ok(), verifies, "{n}");
        }
        // A figure glued to more digits ("$2.105") is no place, and takes
        // none of the eight.
        let text = format!(
            "{}Diluted EPS was $2.105 for the quarter.\n{good}\n{table}",
            format!("{dividend}\n").repeat(7)
        );
        assert_eq!(gaap(&text, "2.10", false, q).unwrap().value, 2.10);
    }

    /// A loss stub ("Loss per share", "Net loss per share") is a loss word
    /// for the sign rules, as on the row itself: parentheses read
    /// negative, and a bare figure needs `negative`. But a row that signs
    /// some of its figures marks its losses itself, so under a loss stub
    /// its bare figure has no sign either way and is refused. "Net income
    /// (loss) per share" says nothing of the sign: the cells do.
    #[test]
    fn a_loss_stub_signs_its_bare_rows() {
        let parens = "Diluted (0.50) (0.40) (1.10) (0.90)";
        let bare = "Diluted 0.50 0.40 1.10 0.90";
        for stub in ["Loss per share", "Net loss per share:"] {
            let body = format!("{stub}\nBasic $(0.51) $(0.41) $(1.11) $(0.91)\n{parens}");
            for negative in [false, true] {
                let f = stub_eps(&body, "(0.50)", negative, parens).unwrap();
                assert_eq!(f.value, -0.50, "{stub}");
            }
            let body = format!("{stub}\nBasic $0.51 $0.41 $1.11 $0.91\n{bare}");
            assert_eq!(
                stub_eps(&body, "0.50", false, bare).unwrap_err(),
                "the quote calls this a loss but the figure is not negative"
            );
            assert_eq!(stub_eps(&body, "0.50", true, bare).unwrap().value, -0.50);
            for mixed in [
                "Diluted 0.50 (0.40) 1.10 (0.90)",
                "Diluted 0.50 -0.40 1.10 -0.90",
            ] {
                let body = format!("{stub}\nBasic $0.51 $(0.41) $1.11 $(0.91)\n{mixed}");
                for negative in [false, true] {
                    assert_eq!(
                        stub_eps(&body, "0.50", negative, mixed).unwrap_err(),
                        "under a loss heading, a bare figure in a row of signed figures has no sign",
                        "{stub}: {mixed}"
                    );
                }
            }
            // "(in dollars)" in the label is no signed figure.
            let row = "Diluted (in dollars) 0.50 0.40 1.10 0.90";
            let body = format!("{stub}\nBasic $0.51 $0.41 $1.11 $0.91\n{row}");
            assert_eq!(stub_eps(&body, "0.50", true, row).unwrap().value, -0.50);
            let mixed = "Diluted (0.50) 0.40 (1.10) 0.90";
            let body = format!("{stub}\nBasic $(0.51) $0.41 $(1.11) $0.91\n{mixed}");
            for (amount, negative) in [("(0.50)", false), ("(0.50)", true), ("0.50", false)] {
                let f = stub_eps(&body, amount, negative, mixed).unwrap();
                assert_eq!(f.value, -0.50, "{stub}: {amount}");
            }
        }
        let mixed = "Diluted 0.50 (0.40) 1.10 (0.90)";
        for stub in ["Net income (loss) per share", "Net (loss) income per share"] {
            let body = format!("{stub}\nBasic $0.51 $(0.41) $1.11 $(0.91)\n{mixed}");
            assert_eq!(stub_eps(&body, "0.50", false, mixed).unwrap().value, 0.50);
            let body = format!("{stub}\nBasic $(0.51) $(0.41) $(1.11) $(0.91)\n{parens}");
            assert_eq!(
                stub_eps(&body, "(0.50)", true, parens).unwrap().value,
                -0.50
            );
        }
    }

    /// A share-count or other non-dollar heading never gives a dollar row
    /// its scale; a heading that names dollars, or the unit alone, does.
    #[test]
    fn share_count_headings_never_scale_a_dollar_row() {
        let table = |heading: &str| {
            format!("{heading}\nThree Months Ended\nOctober 31, 2026 November 1, 2025\nTotal revenue 454.0 453.7")
        };
        let q = "Total revenue 454.0 453.7";
        for heading in [
            "(millions of shares)",
            "(Millions of Shares)",
            "(shares in millions)",
            "(Shares in millions) (unaudited)",
            "(millions of customers)",
        ] {
            let f = verify_figure(
                &table(heading),
                Metric::Revenue,
                &raw("454.0", "millions", false, q),
            );
            assert_eq!(
                f.unwrap_err(),
                "no \"(In millions)\"-style table heading above the quote",
                "{heading}"
            );
        }
        for (heading, value) in [
            ("(millions)", 454.0e6),
            ("(millions) (unaudited)", 454.0e6),
            ("(millions, except per share data)", 454.0e6),
            ("(millions except per share data)", 454.0e6),
            ("($ millions)", 454.0e6),
            ("(millions of dollars)", 454.0e6),
            ("(thousands)", 454.0e3),
            ("(Dollars and shares in millions)", 454.0e6),
            ("(Amounts and shares in millions)", 454.0e6),
            (
                "(In millions, except shares, which are reflected in thousands)",
                454.0e6,
            ),
        ] {
            let scale = if value == 454.0e3 {
                "thousands"
            } else {
                "millions"
            };
            let f = verify_figure(
                &table(heading),
                Metric::Revenue,
                &raw("454.0", scale, false, q),
            );
            assert_eq!(f.unwrap().value, value, "{heading}");
        }
    }

    /// Parentheticals that are not scale headings stay so, and the nearest
    /// heading above the quote is still the one read (no wider look-up).
    #[test]
    fn other_parentheticals_are_not_scale_headings() {
        for t in [
            "(unaudited)",
            "(1)",
            "(a)",
            "(%)",
            "(in percent)",
            "Target serves millions of families (millions of guests visit)",
            "growth (millions more)",
        ] {
            assert_eq!(scale_heading(t, &[0]), None, "{t}");
        }
        let two = Lines::new(
            "(millions, except per share data)\nNet sales $27,067\n(thousands)\nOther 12",
        );
        let at = two.doc.find("Other").unwrap();
        assert_eq!(
            scale_heading(&two.doc[..at], &two.starts).map(|(_, s)| s),
            Some(1e3)
        );
    }

    /// Review M1 of PR #75: a unit-first parenthetical is a heading only when
    /// it opens its line. A row label, or prose, between a table's real
    /// heading and the quoted row never becomes the nearest heading, so a
    /// model that claims that label's scale is refused, not published 1000x
    /// off.
    #[test]
    fn unit_first_headings_must_open_their_line() {
        let q = "Total revenue 454.0 453.7";
        for label in [
            "Retail square feet (thousands) 245,939 245,000",
            "Stores (thousands, except store count) 1,990 1,978",
        ] {
            let t = format!(
                "(In millions)\nThree Months Ended\nOctober 31, 2026 November 1, 2025\n{label}\n{q}"
            );
            let f = verify_figure(&t, Metric::Revenue, &raw("454.0", "millions", false, q));
            assert_eq!(f.unwrap().value, 454.0e6, "{label}");
            let f = verify_figure(&t, Metric::Revenue, &raw("454.0", "thousands", false, q));
            assert!(f.unwrap_err().contains("not in thousands"), "{label}");
        }
        // Prose is not a heading, on its own line or after a caption.
        for t in [
            "Net sales grew to $27,067 (millions) of sales",
            "Comparable sales (millions, except per share data) rose",
        ] {
            assert_eq!(scale_heading(t, &[0]), None, "{t}");
        }
        let prose = Lines::new(
            "(In millions)\nNet sales grew to $27,067 (thousands) in the quarter\nOther 12",
        );
        let at = prose.doc.find("Other").unwrap();
        assert_eq!(
            scale_heading(&prose.doc[..at], &prose.starts).map(|(_, s)| s),
            Some(1e6)
        );
        // A line that opens with the heading still is one, below other lines.
        for (heading, scale) in [
            ("(millions)", 1e6),
            ("(millions, except per share data)", 1e6),
            (
                "(millions, except per share data) (unaudited) October 31, 2026",
                1e6,
            ),
            ("(thousands)", 1e3),
        ] {
            let l = Lines::new(&format!(
                "TARGET CORPORATION\nConsolidated Statements\n{heading}\nOther 12"
            ));
            let at = l.doc.find("Other").unwrap();
            assert_eq!(
                scale_heading(&l.doc[..at], &l.starts).map(|(_, s)| s),
                Some(scale),
                "{heading}"
            );
        }
    }

    #[test]
    fn a_per_share_amount_is_written_to_the_cent() {
        // Lines of real exhibits (CRM, MCD, DIS, UBER) whose numbers are no
        // earnings per share: a share count, a day of the month, a footnote.
        let t = "(In millions, except per share data)\n\
                 Diluted net income per share $2.47 $2.19 $9.15 $5.73\n\
                 Shares used in computing diluted net income per share 823 952 838 962\n\
                 EARNINGS PER SHARE-DILUTED $3.51 $3.18 $0.33 10%\n\
                 Weighted average shares outstanding-diluted 708.3 715.9 (7.6) (1) %\n\
                 payable in two installments of $1.00 per share on January 22, 2027\n\
                 (2) Per share amounts are calculated using unrounded numbers and therefore may not recalculate. 12";
        for (amount, quote) in [
            ("823", "Shares used in computing diluted net income per share 823 952 838 962"),
            ("823", "Diluted net income per share $2.47 $2.19 $9.15 $5.73 Shares used in computing diluted net income per share 823 952 838 962"),
            ("708.3", "EARNINGS PER SHARE-DILUTED $3.51 $3.18 $0.33 10% Weighted average shares outstanding-diluted 708.3 715.9 (7.6) (1) %"),
            ("22", "payable in two installments of $1.00 per share on January 22, 2027"),
            ("12", "(2) Per share amounts are calculated using unrounded numbers and therefore may not recalculate. 12"),
        ] {
            for m in [Metric::EpsGaap, Metric::EpsNonGaap] {
                let e = verify_figure(t, m, &raw(amount, "units", false, quote));
                assert!(e.unwrap_err().contains("to the cent"), "{amount}: {quote}");
            }
        }
        let f = verify_figure(
            t,
            Metric::EpsGaap,
            &raw(
                "$2.47",
                "units",
                false,
                "Diluted net income per share $2.47 $2.19 $9.15 $5.73",
            ),
        );
        assert_eq!(f.unwrap().value, 2.47);
    }

    #[test]
    fn a_per_share_figure_that_is_not_earnings_is_refused() {
        // Lines of real exhibits: AIG's book value, SPG's buyback and
        // preferred price, AMGN's and DIS's dividends, ORCL's offering.
        let lines = [
            ("$74.96", "Book value per share was $74.96 as of September 30, 2026, a decrease of 1% from September 30, 2025."),
            ("$75.45", "Book value per share (a÷f) $75.45 $74.96 (0.6) %"),
            ("$207.98", "the Company repurchased 1,137,182 shares of its common stock at an average price of $207.98 per share for a total investment of $236.5 million."),
            ("$53.39", "The closing price on September 30, 2026 was $53.39 per share."),
            ("$2.52", "2026 of $2.52 per share that was paid on September 11, 2026 to all stockholders of record as of August 21, 2026"),
            ("$1.00", "payable in two installments of $1.00 per share on January 22, 2027 (record date December 16, 2026)"),
            ("$116.00", "The offerings comprised approximately $10 billion from the issuance of 86.2 million shares of common stock at $116.00 per share"),
        ];
        let t = lines.map(|(_, q)| q).join("\n");
        for (amount, quote) in lines {
            for m in [Metric::EpsGaap, Metric::EpsNonGaap] {
                let e = verify_figure(&t, m, &raw(amount, "units", false, quote));
                assert!(e.unwrap_err().contains("not earnings"), "{quote}");
            }
        }
        // Only the amount's own sentence counts: TJX's opening paragraph
        // names an "off-price" retailer two sentences before its EPS.
        let tjx = "The TJX Companies, Inc. (NYSE: TJX), the leading off-price apparel and home fashions retailer in the U.S. and worldwide, today announced sales and operating results for the third quarter ended October 31, 2026. Third quarter Fiscal 2027 diluted earnings per share were $1.39, up 9% versus $1.28 in the third quarter of Fiscal 2026.";
        let f = verify_figure(tjx, Metric::EpsGaap, &raw("$1.39", "units", false, tjx));
        assert_eq!(f.unwrap().value, 1.39);
        // Such words further on are about something else, and a label that
        // says "per share" before "shares" names earnings.
        let ok = [
            ("$2.36", "Diluted EPS of $2.36 benefited from share repurchases."),
            ("$1.38", "Earnings were $1.7 billion, or $1.38 per share, driven by higher realized prices."),
            ("$1.20", "Diluted EPS was $1.20 and included a $0.03 per share benefit from a lower share price."),
            ("$1.20", "Diluted EPS of $1.20 included a $0.10 net benefit from tax items paid in the quarter."),
            ("$1.20", "Net income per share attributable to ordinary shares - diluted $1.20 $1.07"),
            ("$1.20", "Diluted net income per share of Class A and Class B common shares $1.20 $1.07"),
        ];
        let t = ok.map(|(_, q)| q).join("\n");
        for (amount, quote) in ok {
            let f = verify_figure(&t, Metric::EpsGaap, &raw(amount, "units", false, quote));
            assert!(f.is_ok(), "{quote}: {f:?}");
        }
    }

    #[test]
    fn basic_eps_is_not_diluted() {
        // Rows of real exhibits (HD, AMGN, CRWD) and a prose form.
        let lines = [
            ("$3.73", "Basic earnings per share $3.73 $3.63 2.8 $11.84 $11.68 1.4"),
            ("$7.14", "Earnings per share: Basic $7.14 $5.98 $14.92 $11.86"),
            ("$0.02", "Net income (loss) per share attributable to CrowdStrike common stockholders: Basic $0.02 $(0.03) $0.06 $(0.20)"),
            ("$1.01", "Diluted EPS was $1.00 and basic EPS was $1.01 for the quarter."),
        ];
        let t = lines.map(|(_, q)| q).join("\n");
        for (amount, quote) in lines {
            for m in [Metric::EpsGaap, Metric::EpsNonGaap] {
                let e = verify_figure(&t, m, &raw(amount, "units", false, quote));
                assert!(e.unwrap_err().contains("basic"), "{quote}");
            }
        }
        // DUK's "Basic and Diluted" row is diluted, and so is "Diluted and
        // basic".
        for (amount, q) in [
            ("$1.99", "Basic and Diluted $1.99 $1.81 $5.32 $4.81"),
            ("$1.08", "Diluted and basic EPS were $1.08."),
            ("$1.08", "Basic EPS was $1.10 and diluted EPS was $1.08."),
        ] {
            let f = verify_figure(q, Metric::EpsGaap, &raw(amount, "units", false, q));
            assert!(f.is_ok(), "{q}: {f:?}");
        }
    }

    #[test]
    fn the_amount_is_on_the_line_the_quote_starts_on() {
        // AMGN's two rows, quoted as one: the diluted figure is on the
        // second line.
        let t = "(In millions, except per share data)\nBasic $7.14 $5.98 $14.92 $11.86\nDiluted $7.08 $5.93 $14.79 $11.77";
        let joined = "Basic $7.14 $5.98 $14.92 $11.86 Diluted $7.08 $5.93 $14.79 $11.77";
        for m in [Metric::EpsGaap, Metric::EpsNonGaap] {
            let e = verify_figure(t, m, &raw("$7.08", "units", false, joined));
            assert_eq!(e.unwrap_err(), NEXT_LINE);
        }
        let row = "Diluted $7.08 $5.93 $14.79 $11.77";
        let f = verify_figure(t, Metric::EpsGaap, &raw("$7.08", "units", false, row));
        assert_eq!(f.unwrap().value, 7.08);
        // HD's share-count row run on into its EPS row.
        let t = "Diluted weighted average common shares 997 995 0.2% 996 994 0.2%\nDiluted earnings per share $3.72 $3.62 2.8 $11.82 $11.65 1.5";
        let joined = "Diluted weighted average common shares 997 995 0.2% 996 994 0.2% Diluted earnings per share $3.72 $3.62 2.8 $11.82 $11.65 1.5";
        let e = verify_figure(t, Metric::EpsGaap, &raw("$3.72", "units", false, joined));
        assert_eq!(e.unwrap_err(), NEXT_LINE);
        // Lines of labels only before the amount: DUK's group over its row,
        // a wrapped label, a wrapped sentence.
        let t = "(In millions, except per share amounts)\n2026 2025\n\
                 Net income available to Duke Energy Corporation common stockholders\n\
                 Basic and Diluted $1.99 $1.81 $5.34 $4.81\n\
                 Diluted earnings per share attributable to\ncommon stockholders $1.20 $1.07\n\
                 Third quarter diluted EPS was\n$1.25, up 12%.";
        for (amount, q) in [
            ("$1.99", "Net income available to Duke Energy Corporation common stockholders Basic and Diluted $1.99 $1.81 $5.34 $4.81"),
            ("$1.20", "Diluted earnings per share attributable to common stockholders $1.20 $1.07"),
            ("$1.25", "Third quarter diluted EPS was $1.25, up 12%."),
        ] {
            let f = verify_figure(t, Metric::EpsGaap, &raw(amount, "units", false, q));
            assert!(f.is_ok(), "{q}: {f:?}");
        }
        // A bare table number too.
        let t = "(In millions)\nTotal revenues 8,893 9,008\nNet income 1,000 900";
        let e = verify_figure(
            t,
            Metric::NetIncome,
            &raw(
                "1,000",
                "millions",
                false,
                "Total revenues 8,893 9,008 Net income 1,000 900",
            ),
        );
        assert_eq!(e.unwrap_err(), NEXT_LINE);
        let f = verify_figure(
            t,
            Metric::NetIncome,
            &raw("1,000", "millions", false, "Net income 1,000 900"),
        );
        assert_eq!(f.unwrap().value, 1_000e6);
    }

    #[test]
    fn a_sign_before_the_dollar_and_a_loss_heading_count() {
        // A minus or parenthesis before "$" (QCOM's "($2.89)") signs the
        // amount quoted without its "$".
        let t = "(In millions, except per share data)\nDiluted -$3.89 $1.00 $2.10 $4.00\nDiluted EPS ($2.89) $0.44 $5.45 $3.00";
        for (amount, quote) in [
            ("3.89", "Diluted -$3.89 $1.00 $2.10 $4.00"),
            ("2.89", "Diluted EPS ($2.89) $0.44 $5.45 $3.00"),
        ] {
            let e = verify_figure(t, Metric::EpsGaap, &raw(amount, "units", false, quote));
            assert!(e.is_ok_and(|f| f.value < 0.0), "{quote}");
            let f = verify_figure(t, Metric::EpsGaap, &raw(amount, "units", true, quote));
            assert!(f.unwrap().value < 0.0, "{quote}");
        }
        // "Earnings per share - $3.89": a dash and a space are a separator.
        let t = "Earnings per share - $3.89";
        let f = verify_figure(t, Metric::EpsGaap, &raw("3.89", "units", false, t));
        assert_eq!(f.unwrap().value, 3.89);
        // A "$" row under a loss heading is a loss; in a row that signs some
        // of its figures, an unsigned one has no sign.
        let t = "(In millions, except per share data)\nRevenue $100 $90\nNet loss per share:\nBasic and diluted $0.50 $0.40\nRevenue $100 $90\nNet loss per share:\nBasic and diluted $0.50 $(0.40)";
        let row = "Basic and diluted $0.50 $0.40";
        let e = verify_figure(t, Metric::EpsGaap, &raw("$0.50", "units", false, row));
        assert!(e.unwrap_err().contains("loss"));
        let f = verify_figure(t, Metric::EpsGaap, &raw("$0.50", "units", true, row));
        assert_eq!(f.unwrap().value, -0.5);
        let row = "Basic and diluted $0.50 $(0.40)";
        let e = verify_figure(t, Metric::EpsGaap, &raw("$0.50", "units", true, row));
        assert!(e.unwrap_err().contains("no sign"));
        // Only a heading that reports a loss signs its rows.
        for (m, heading) in [
            (Metric::EpsGaap, "Net income/loss per share:"),
            (
                Metric::EpsNonGaap,
                "Earnings per share, excluding loss on extinguishment:",
            ),
        ] {
            let t = format!("(In millions, except per share data)\n2026 2025\n{heading}\nDiluted (in dollars) $0.45 $0.30");
            let q = "Diluted (in dollars) $0.45 $0.30";
            let f = verify_figure(&t, m, &raw("$0.45", "units", false, q));
            assert_eq!(f.unwrap().value, 0.45, "{heading}");
        }
    }

    #[test]
    fn a_prior_period_or_a_forecast_in_prose_is_not_the_quarter() {
        // Lines of real exhibits: DE, DIS, ACN, COST, CSCO, AMGN, QCOM, MRVL.
        let lines = [
            ("$3.93", "MOLINE, Illinois (November 25, 2026) — Deere & Company reported net income of $1.051 billion for the fourth quarter ended November 1, 2026, or $3.89 per share, compared with net income of $1.065 billion, or $3.93 per share, for the quarter ended November 2, 2025."),
            ("$0.73", "Diluted earnings per share (EPS) increased to $1.51 from $0.73 in Q4 fiscal 2025."),
            ("$3.54", "•GAAP diluted EPS for the quarter were $4.06, a 15% increase over $3.54 for the first quarter of fiscal 2026."),
            ("$4.50", "Net income for the quarter was $2,514 million, $5.66 per diluted share, compared to $2,001 million, $4.50 per diluted share, last year."),
            ("$1.07", "Cisco estimates that GAAP EPS will be $1.07 to $1.09 for the second quarter of fiscal 2027."),
            ("$19.28", "•On a GAAP basis, EPS in the range of $18.34 to $19.28, and a tax rate in the range of 14.5% to 16.0%."),
            ("$1.03", "GAAP diluted EPS $1.03 - $1.23"),
            ("$0.89", "GAAP diluted net income per share $0.89 +/- $0.09"),
        ];
        let t = lines.map(|(_, q)| q).join("\n");
        for (amount, quote) in lines {
            let e = verify_figure(&t, Metric::EpsGaap, &raw(amount, "units", false, quote));
            assert!(
                e.unwrap_err().contains("current quarter"),
                "{amount}: {quote}"
            );
        }
        // A quote cut from the middle of its sentence is read with the
        // words before it.
        let e = verify_figure(
            &t,
            Metric::EpsGaap,
            &raw(
                "$3.93",
                "units",
                false,
                "or $3.93 per share, for the quarter ended November 2, 2025.",
            ),
        );
        assert!(e.unwrap_err().contains("current quarter"));
        // The current figures of the same sentences, and AMGN's "from $5.93
        // to $7.08", LOW's "to $3.10 compared to the prior-year ...".
        let ok = [
            ("$3.89", lines[0].1),
            ("$1.51", lines[1].1),
            ("$4.06", lines[2].1),
            ("$5.66", lines[3].1),
            ("$7.08", "•GAAP earnings per share (EPS) increased 19% from $5.93 to $7.08 for the third quarter, driven by higher revenues."),
            ("$3.10", "Third quarter 2026 diluted EPS increased 1.3% to $3.10 compared to the prior-year diluted EPS."),
        ];
        let t = format!("{t}\n{}\n{}", ok[4].1, ok[5].1);
        for (amount, quote) in ok {
            let f = verify_figure(&t, Metric::EpsGaap, &raw(amount, "units", false, quote));
            assert!(f.is_ok(), "{amount}: {quote}: {f:?}");
        }
        // Common wordings of the current figure: a comparison in another
        // clause or after the figure, a change to it, "approximately",
        // "Better-than-expected", a table's next cell.
        let current = [
            "Diluted EPS was $1.20, 12% higher than the prior year.",
            "Revenue was $5.1 billion, up 8% versus prior year, and diluted EPS was $1.20.",
            "Diluted EPS was $1.20, in line with the prior year.",
            "Diluted EPS increased $0.12 to $1.20.",
            "Diluted EPS increased 12% versus the prior year to $1.20.",
            "Diluted EPS increased 10% in the third quarter of 2026 to $1.20.",
            "Compared with the same quarter last year, diluted EPS rose 12% to $1.20.",
            "Third-quarter revenue of $13.4 billion increased 5% compared with the prior year; diluted EPS was $1.20.",
            "Diluted EPS for the quarter, which included approximately $0.05 of charges, was $1.20.",
            "Net income totaled $500 million, or approximately $1.20 per diluted share.",
            "Better-than-expected diluted EPS of $1.20 reflected strong demand.",
            "As expected, diluted EPS was $1.20.",
            "Diluted EPS was a record $1.20, exceeding last year's $1.07.",
            "Diluted EPS of $1.20 - 12% above prior year",
            "Diluted EPS $1.20 -$0.45",
            "Diluted EPS $1.20 -4%",
            "Diluted EPS was approximately $1.20.",
            "Ahead of our guidance, diluted EPS was $1.20.",
        ];
        let t = current.join("\n");
        for quote in current {
            let f = verify_figure(&t, Metric::EpsGaap, &raw("$1.20", "units", false, quote));
            assert_eq!(f.unwrap().value, 1.20, "{quote}");
        }
        // The prior figure of such sentences, and a sentence that opens on
        // the prior period.
        let prior = [
            ("$1.07", "Diluted EPS was $1.20, up from $1.07 last year."),
            (
                "$1.07",
                "Diluted EPS of $1.20 compares with $1.07 in the prior year.",
            ),
            ("$1.07", "In the prior-year quarter, diluted EPS was $1.07."),
            ("$1.07", "Diluted EPS was $1.07 in the year-ago quarter."),
            // TGT's and DUK's prior figures after a bare "and", LOW's
            // outlook bullet, AMGN's tax impact, AMAT's outlook sentence.
            ("$1.78", "The Company reported third quarter GAAP and Adjusted earnings per share (EPS) of $2.65, compared with prior-year GAAP EPS of $1.51 and Adjusted EPS of $1.78."),
            ("$1.81", "This is compared to reported and adjusted EPS of $1.81 for the third quarter of 2025."),
            ("$11.75", "•Diluted earnings per share of approximately $11.75"),
            ("$0.70", "* The known adjustments are presented net of their related tax impact, which amounts to approximately $0.70 per share."),
            ("$0.04", "This outlook for non-GAAP diluted EPS excludes known charges related to completed acquisitions of $0.01 per share and includes a net income tax benefit of $0.04 per share."),
        ];
        let t = prior.map(|(_, q)| q).join("\n");
        for (amount, quote) in prior {
            let e = verify_figure(&t, Metric::EpsGaap, &raw(amount, "units", false, quote));
            assert!(e.unwrap_err().contains("current quarter"), "{quote}");
        }
    }

    #[test]
    fn gaap_eps_is_not_another_basis_in_its_sentence() {
        // AIG's and MU's non-GAAP sentences quoted from after their
        // "Adjusted" or "Non-GAAP"; AMD's continuing-operations row; a core
        // EPS sentence.
        let t = "In the third quarter, Adjusted after-tax income was $1.1 billion, or $2.06 per diluted share.\n\
                 •Non-GAAP net income of $45.90 billion, or $39.93 per diluted share\n\
                 Diluted earnings from continuing operations $1.46 $1.39 $0.71 $3.69 $1.62\n\
                 Core EPS of $2.10 for the quarter, and GAAP diluted EPS of $1.90.";
        for (amount, quote) in [
            ("$2.06", "or $2.06 per diluted share."),
            ("$39.93", "or $39.93 per diluted share"),
            (
                "$1.46",
                "Diluted earnings from continuing operations $1.46 $1.39 $0.71 $3.69 $1.62",
            ),
            ("$2.10", "Core EPS of $2.10 for the quarter"),
        ] {
            let e = verify_figure(t, Metric::EpsGaap, &raw(amount, "units", false, quote));
            assert!(e.unwrap_err().contains("another basis"), "{quote}");
        }
        // Another basis's word that qualifies another figure of the
        // sentence is no bar (AMD's "operating income was $3.9 billion").
        let t = "In the quarter, operating income was $3.9 billion, net income was $3.5 billion and diluted earnings per share was $2.09.";
        let f = verify_figure(t, Metric::EpsGaap, &raw("$2.09", "units", false, t));
        assert_eq!(f.unwrap().value, 2.09);
    }

    #[test]
    fn a_gaap_eps_row_under_a_non_gaap_title_is_refused() {
        // NVDA's two summary tables: the second is titled "Non-GAAP".
        let t = "GAAP\n($ in billions, except earnings per share) Q3 FY27 Q2 FY27 Q3 FY26 Q/Q* Y/Y*\n\
                 Revenue $115.8 $96.2 $57.0 20% 103%\n\
                 Diluted earnings per share $2.70 $2.46 $1.30 10% 108%\n\
                 *Q/Q and Y/Y calculated based on $ in millions\n\
                 Non-GAAP\n($ in billions, except earnings per share) Q3 FY27 Q2 FY27 Q3 FY26 Q/Q* Y/Y*\n\
                 Revenue $115.8 $96.2 $57.0 20% 103%\n\
                 Diluted earnings per share $2.68 $2.22 $1.27 21% 111%";
        let q = "Diluted earnings per share $2.68 $2.22 $1.27 21% 111%";
        let e = verify_figure(t, Metric::EpsGaap, &raw("$2.68", "units", false, q));
        assert!(e.unwrap_err().contains("another basis"));
        assert!(verify_figure(t, Metric::EpsNonGaap, &raw("$2.68", "units", false, q)).is_ok());
        let q = "Diluted earnings per share $2.70 $2.46 $1.30 10% 108%";
        let f = verify_figure(t, Metric::EpsGaap, &raw("$2.70", "units", false, q));
        assert_eq!(f.unwrap().value, 2.70);
        // A title that names another basis after its subject covers the
        // GAAP rows too.
        for title in [
            "Selected Financial Data and Non-GAAP Measures",
            "Third Quarter Highlights (Adjusted results exclude special items)",
        ] {
            let t = format!("{title}\n(In millions, except per share amounts)\nThree Months Ended September 30,\n2026 2025\nDiluted EPS $2.10 $1.95\nAdjusted diluted EPS $2.45 $2.20");
            let q = "Diluted EPS $2.10 $1.95";
            let f = verify_figure(&t, Metric::EpsGaap, &raw("$2.10", "units", false, q));
            assert_eq!(f.unwrap().value, 2.10, "{title}");
        }
        // A reconciliation's title names GAAP too, and a row that says GAAP
        // or "As Reported" is the GAAP figure (TGT, LOW).
        let t = "Reconciliation of Non-GAAP Adjusted EPS Three Months Ended\n\
                 (millions, except per share data) (unaudited)\n\
                 GAAP diluted EPS $2.65 $1.51 74.8%\n\
                 Adjusted Diluted Earnings Per Share\n\
                 (millions, except per share data)\n\
                 Diluted Earnings Per Share, As Reported $2.98 $2.88";
        for (amount, q) in [
            ("$2.65", "GAAP diluted EPS $2.65 $1.51 74.8%"),
            (
                "$2.98",
                "Diluted Earnings Per Share, As Reported $2.98 $2.88",
            ),
        ] {
            let f = verify_figure(t, Metric::EpsGaap, &raw(amount, "units", false, q));
            assert!(f.is_ok(), "{q}: {f:?}");
        }
    }

    #[test]
    fn a_full_year_label_is_no_quarter() {
        // "FY" and "Full Year" name the year: with them first, the first
        // column is not the quarter.
        for head in [
            "FY 2026 FY 2025 Q4 2026 Q4 2025",
            "Full Year 2026 Full Year 2025 Q4 2026 Q4 2025",
        ] {
            let t = format!("(In millions, except per share data)\n{head}\nTotal revenues 9,000 8,000 2,500 2,200\nDiluted EPS $12.00 $10.00 $3.10 $2.90");
            let q = "Diluted EPS $12.00 $10.00 $3.10 $2.90";
            let e = verify_figure(&t, Metric::EpsGaap, &raw("$12.00", "units", false, q));
            assert_eq!(e.unwrap_err(), CURRENT_COLUMN, "{head}");
            let q = "Total revenues 9,000 8,000 2,500 2,200";
            let e = verify_figure(&t, Metric::Revenue, &raw("9,000", "millions", false, q));
            assert_eq!(e.unwrap_err(), CURRENT_COLUMN, "{head}");
        }
        // A quarter first still reads its first column.
        let q = "Diluted EPS $3.10 $2.90 $12.00 $10.00";
        // "FY" before a year and a quarter label is that quarter's fiscal
        // year.
        for head in [
            "Q4 2026 Q4 2025 FY 2026 FY 2025",
            "FY 2026 Q4 FY 2025 Q4 FY 2026 YTD FY 2025 YTD",
            "Q4 FY 2026 Q4 FY 2025 YTD FY 2026 YTD FY 2025",
        ] {
            let t = format!("(In millions, except per share data)\n{head}\n{q}");
            let f = verify_figure(&t, Metric::EpsGaap, &raw("$3.10", "units", false, q));
            assert_eq!(f.unwrap().value, 3.10, "{head}");
        }
    }

    #[test]
    fn a_non_gaap_figure_says_so() {
        // Deere's plain GAAP row, MDT's GAAP half, ADBE's two bases.
        let t = "(In millions, except per share amounts)\n2026 2025\nFully diluted EPS $3.89 $3.93\n\
                 •GAAP diluted EPS of $2.20; non-GAAP diluted EPS of $1.34, ahead of guidance midpoint by 1 cent\n\
                 Diluted earnings per share was $4.80 on a GAAP basis and $6.38 on a non-GAAP basis.\n\
                 Non-GAAP earnings per share:\nDiluted $2.10 $1.95 $8.40 $7.80";
        let adbe =
            "Diluted earnings per share was $4.80 on a GAAP basis and $6.38 on a non-GAAP basis.";
        let mdt = "GAAP diluted EPS of $2.20; non-GAAP diluted EPS of $1.34, ahead of guidance midpoint by 1 cent";
        for (amount, quote) in [
            ("$3.89", "Fully diluted EPS $3.89 $3.93"),
            ("$2.20", mdt),
            ("$4.80", adbe),
        ] {
            // Deere's names no basis; MDT's and ADBE's say GAAP.
            let e = verify_figure(t, Metric::EpsNonGaap, &raw(amount, "units", false, quote));
            assert!(e.unwrap_err().contains("a non-GAAP figure's"), "{amount}");
        }
        for (amount, quote) in [
            ("$1.34", mdt),
            ("$6.38", adbe),
            ("$2.10", "Diluted $2.10 $1.95 $8.40 $7.80"),
        ] {
            let f = verify_figure(t, Metric::EpsNonGaap, &raw(amount, "units", false, quote));
            assert!(f.is_ok(), "{amount}: {f:?}");
        }
    }

    #[test]
    fn a_figure_labelled_gaap_is_not_the_non_gaap_one() {
        // The GAAP row of a reconciliation (ADBE's, HD's, LOW's wording):
        // its table's title names non-GAAP, its own label says GAAP.
        let t = "Reconciliation of GAAP to Non-GAAP Results\n(In millions, except per share amounts)\n2026 2025\n\
                 GAAP diluted net income per share $4.80 $4.45\n\
                 Diluted earnings per share (GAAP) $3.72 $3.62\n\
                 Diluted Earnings Per Share, As Reported $2.98 $2.88\n\
                 Non-GAAP diluted net income per share $6.38 $5.50";
        for (amount, quote) in [
            ("$4.80", "GAAP diluted net income per share $4.80 $4.45"),
            ("$3.72", "Diluted earnings per share (GAAP) $3.72 $3.62"),
            (
                "$2.98",
                "Diluted Earnings Per Share, As Reported $2.98 $2.88",
            ),
        ] {
            let e = verify_figure(t, Metric::EpsNonGaap, &raw(amount, "units", false, quote));
            assert!(e.unwrap_err().contains("says GAAP"), "{quote}");
        }
        let q = "Non-GAAP diluted net income per share $6.38 $5.50";
        let f = verify_figure(t, Metric::EpsNonGaap, &raw("$6.38", "units", false, q));
        assert_eq!(f.unwrap().value, 6.38);
        // In prose, the words after a figure name it only up to "and": what
        // follows "and" names the next figure (ORCL's, COP's, AIG's).
        let lines = [
            ("$1.58", "$2.04", "Q2 GAAP earnings per share of $1.58 and Q2 Non-GAAP earnings per share of $2.04."),
            ("$3.34", "$3.27", "Reported third-quarter 2026 earnings per share of $3.34 and adjusted earnings per share of $3.27."),
            ("$1.60", "$2.06", "Net income per diluted share of $1.60 and Adjusted after-tax income* (AATI) per diluted share of $2.06"),
        ];
        let t = lines.map(|(_, _, q)| q).join("\n");
        for (gaap, non_gaap, quote) in lines {
            let e = verify_figure(&t, Metric::EpsNonGaap, &raw(gaap, "units", false, quote));
            assert!(e.is_err(), "{quote}: {e:?}");
            let f = verify_figure(
                &t,
                Metric::EpsNonGaap,
                &raw(non_gaap, "units", false, quote),
            );
            assert!(f.is_ok(), "{quote}: {f:?}");
        }
    }

    #[test]
    fn a_basis_word_names_non_gaap_eps_and_a_scope_word_neither() {
        // The words that make a figure not GAAP's name a non-GAAP one.
        let lines = [
            ("$0.80", "Comparable EPS of $0.80 grew 6%."),
            ("$2.45", "Operating EPS was $2.45."),
            ("$2.45", "Operating earnings per share were $2.45, up 9%."),
            ("$1.10", "Ongoing earnings per share were $1.10."),
            ("$1.10", "Underlying EPS was $1.10."),
            ("$1.10", "EPS before special items was $1.10."),
        ];
        let t = lines.map(|(_, q)| q).join("\n");
        for (amount, quote) in lines {
            let f = verify_figure(&t, Metric::EpsNonGaap, &raw(amount, "units", false, quote));
            assert!(f.is_ok(), "{quote}: {f:?}");
            let e = verify_figure(&t, Metric::EpsGaap, &raw(amount, "units", false, quote));
            assert!(e.unwrap_err().contains("another basis"), "{quote}");
        }
        // A plain row under a "Comparable Results" title, and AMD's under
        // "Non-GAAP(*) Quarterly Financial Results", a table with no scale
        // heading.
        let t = "Comparable Results\n(In millions, except per share amounts)\n2026 2025\nDiluted EPS $0.80 $0.75";
        let q = "Diluted EPS $0.80 $0.75";
        let f = verify_figure(t, Metric::EpsNonGaap, &raw("$0.80", "units", false, q));
        assert_eq!(f.unwrap().value, 0.80);
        let amd = "GAAP Quarterly Financial Results\nQ3'26 Q3'25 Y/Y Q2'26 Q/Q\n\
                   Revenue ($M) $13,377 $9,246 Up 45% $11,536 Up 16%\n\
                   Diluted earnings per share $1.46 $0.75 Up 95% $1.38 Up 6%\n\
                   Non-GAAP(*) Quarterly Financial Results\nQ3'26 Q3'25 Y/Y Q2'26 Q/Q\n\
                   Revenue ($M) $13,377 $9,246 Up 45% $11,536 Up 16%\n\
                   Net income ($M) $3,471 $1,965 Up 77% $2,760 Up 26%\n\
                   Diluted earnings per share $2.09 $1.20 Up 74% $1.66 Up 26%\n\
                   Diluted earnings from continuing operations $1.46 $1.39 $0.71 $3.69 $1.62";
        let q = "Diluted earnings per share $2.09 $1.20 Up 74% $1.66 Up 26%";
        let f = verify_figure(amd, Metric::EpsNonGaap, &raw("$2.09", "units", false, q));
        assert_eq!(f.unwrap().value, 2.09);
        let q = "Diluted earnings per share $1.46 $0.75 Up 95% $1.38 Up 6%";
        let e = verify_figure(amd, Metric::EpsNonGaap, &raw("$1.46", "units", false, q));
        assert!(e.unwrap_err().contains("non-GAAP basis"));
        // Continuing operations is a part of the GAAP figures: neither.
        let q = "Diluted earnings from continuing operations $1.46 $1.39 $0.71 $3.69 $1.62";
        for m in [Metric::EpsGaap, Metric::EpsNonGaap] {
            let e = verify_figure(amd, m, &raw("$1.46", "units", false, q));
            assert!(e.unwrap_err().contains("continuing operations"), "{m:?}");
        }
    }

    #[test]
    fn a_corroborating_sentence_is_not_cut_at_an_abbreviation() {
        // Deere without its own "$3.89" lines, and one sentence that states
        // $2.10 only after "see Note 2. ": an adjusted figure, which a cut
        // at "Note 2. " made a GAAP one.
        let deere = include_str!("testdata/de_2026q4_ex99_excerpt.txt");
        let cut: String = deere
            .lines()
            .filter(|l| !l.contains("or $3.89 per share") && !l.starts_with("Fully diluted EPS"))
            .map(|l| format!("{l}\n"))
            .collect();
        let q = "Diluted 3.89 3.93 17.95 18.50";
        let gaap =
            |text: &str| verify_figure(text, Metric::EpsGaap, &raw("3.89", "units", false, q));
        let adjusted =
            format!("Adjusted EPS, see Note 2. Reconciliation, was $3.89 per share.\n{cut}");
        assert!(gaap(&adjusted)
            .unwrap_err()
            .contains("no other line states"));
        // "Deere & Company Inc. " does not end the sentence either; the
        // sentence still states the figure.
        let stated =
            format!("Deere & Company Inc. Diluted EPS was $3.89 per share for the quarter.\n{cut}");
        assert_eq!(gaap(&stated).unwrap().value, 3.89);
    }
}
