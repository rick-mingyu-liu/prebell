//! What changed between two reports: sentences, units and the brief (design
//! section 4). A fixed rule over the stored paragraphs: the same reports
//! give the same brief, byte for byte.

use std::cmp::Reverse;
use std::collections::{HashMap, HashSet};
use std::ops::Range;

use chrono::Datelike;

use super::brief::{
    Brief, Kind, LeftOut, LeftOutSection, ReportFacts, ReportText, Run, Section, Unit,
};
use super::text::is_closer;
use crate::track::fiscal::Report;

/// `Brief::v`.
pub const VERSION: u32 = 1;
/// Characters of runs and context over all units of a brief, at most.
pub const BRIEF_MAX_CHARS: usize = 160_000;
/// Characters one part of a brief may take in the first pass.
pub const SECTION_MAX_CHARS: usize = 40_000;
/// Characters kept for the `figures` units, at most, before the parts' second
/// pass.
pub const FIGURES_MAX_CHARS: usize = 16_000;
/// A longer run is cut at a sentence end.
pub const RUN_MAX_CHARS: usize = 6_000;
/// Word overlap from which an earlier sentence is a sentence's earlier
/// wording.
pub const REWORDED_OVERLAP: f64 = 0.6;
/// From this overlap on, a reworded sentence may be barely changed.
pub const LIGHT_OVERLAP: f64 = 0.9;
/// Each piece of a unit's context is cut to this many characters.
pub const CONTEXT_MAX_CHARS: usize = 300;
/// A list item's lead-in is looked for over this many paragraphs before it,
/// each at most this long.
const LEAD_IN_PARAGRAPHS: usize = 20;
const LEAD_IN_PASSED_CHARS: usize = 400;

/// A full stop after one of these does not end a sentence, nor one after a
/// single capital letter (which covers "U.S.").
const ABBREVIATIONS: &[&str] = &[
    "Inc", "Corp", "Ltd", "Co", "Pte", "No", "Nos", "v", "vs", "al", "e.g", "i.e", "etc", "Mr",
    "Mrs", "Ms", "Dr", "Jr", "Sr", "St", "approx", "Rev", "Cir", "Sec", "Art", "Ex", "Vol", "Dept",
    "Del", "Ch", "Pub", "Empl", "Ret", "Sys", "Con", "Res", "Jan", "Feb", "Mar", "Apr", "Jun",
    "Jul", "Aug", "Sep", "Sept", "Oct", "Nov", "Dec",
];

/// One of these among the words that differ is never a barely changed
/// sentence. "n't" is the word "t" in a key.
const NEGATIONS: [&str; 10] = [
    "not", "no", "never", "none", "nor", "cannot", "without", "neither", "unable", "t",
];

/// The full stop at the end of `before` belongs to an abbreviation.
fn is_abbreviation(before: &str) -> bool {
    let word = before.strip_suffix('.').unwrap_or(before);
    let word = word
        .rsplit(char::is_whitespace)
        .next()
        .unwrap_or_default()
        .trim_start_matches(|c: char| !c.is_alphanumeric());
    let mut back = word.chars().rev();
    let initial = back.next().is_some_and(char::is_uppercase)
        && back.next().is_none_or(|c| !c.is_alphanumeric());
    initial || ABBREVIATIONS.contains(&word)
}

/// A paragraph's sentences, in order: slices of it, one space apart.
fn sentences(paragraph: &str) -> Vec<&str> {
    let mut out = Vec::new();
    let mut from = 0;
    for (i, mark) in paragraph.match_indices(['.', '?', '!']) {
        let end = i + mark.len();
        let after = paragraph[end..].trim_start_matches(is_closer);
        let Some(next) = after.strip_prefix(' ') else {
            continue;
        };
        let starts = next.starts_with(|c: char| {
            c.is_uppercase() || matches!(c, '“' | '‘' | '"' | '\'' | '(' | '[' | '•')
        });
        if !starts || (mark == "." && is_abbreviation(&paragraph[from..end])) {
            continue;
        }
        let stop = paragraph.len() - after.len();
        out.push(&paragraph[from..stop]);
        from = stop + 1;
    }
    if from < paragraph.len() {
        out.push(&paragraph[from..]);
    }
    out
}

const MONTHS: [&str; 12] = [
    "january",
    "february",
    "march",
    "april",
    "may",
    "june",
    "july",
    "august",
    "september",
    "october",
    "november",
    "december",
];

const LENGTHS: [&str; 4] = ["three", "six", "nine", "twelve"];
const ORDINALS: [&str; 4] = ["first", "second", "third", "fourth"];

fn is_one_of(word: &str, of: &[&str]) -> bool {
    of.iter().any(|w| w.eq_ignore_ascii_case(word))
}

/// Something a masked key has `#` for, as written.
#[derive(Debug, Clone, Copy, PartialEq)]
enum Item<'a> {
    Month(&'a str),
    /// Before "quarter".
    Ordinal(&'a str),
    /// Before "months".
    Length(&'a str),
    Figure(&'a str),
    /// A figure right after "note", "item" or "page".
    Reference(&'a str),
}

/// What a sentence is compared by (rule 2).
struct Keyed<'a> {
    key: String,
    /// The key with `#` for each of `items`.
    masked: String,
    /// In order.
    items: Vec<Item<'a>>,
}

fn keyed(sentence: &str) -> Keyed<'_> {
    let mut key = String::with_capacity(sentence.len());
    let mut masked = String::with_capacity(sentence.len());
    let mut items: Vec<Item> = Vec::new();
    // The word before, when only spaces or marks stand between: where it
    // starts in `masked`, and itself.
    let mut before: Option<(usize, &str)> = None;
    let mut rest = sentence;
    loop {
        rest = rest.trim_start_matches(|c: char| !c.is_alphanumeric());
        if rest.is_empty() {
            return Keyed { key, masked, items };
        }
        let end = rest
            .find(|c: char| !c.is_alphanumeric())
            .unwrap_or(rest.len());
        let mut word = &rest[..end];
        let has_digit = word.bytes().any(|b| b.is_ascii_digit());
        if !key.is_empty() {
            key.push(' ');
            masked.push(' ');
        }
        let start = masked.len();
        if has_digit {
            let is_reference = before.is_some_and(|(_, w)| is_one_of(w, &["note", "item", "page"]));
            word = with_figures(rest, is_reference, &mut key, &mut masked, &mut items);
            before = None;
        } else {
            let from = key.len();
            if word.is_ascii() {
                key.push_str(word);
                key[from..].make_ascii_lowercase();
            } else {
                key.extend(word.chars().flat_map(char::to_lowercase));
            }
            let dated = before.and_then(|(at, w)| {
                if word.eq_ignore_ascii_case("quarter") && is_one_of(w, &ORDINALS) {
                    Some((at, Item::Ordinal(w)))
                } else if word.eq_ignore_ascii_case("months") && is_one_of(w, &LENGTHS) {
                    Some((at, Item::Length(w)))
                } else {
                    None
                }
            });
            if let Some((at, item)) = dated {
                masked.truncate(at);
                masked.push_str("# ");
                items.push(item);
            }
            if is_one_of(word, &MONTHS) {
                masked.push('#');
                items.push(Item::Month(word));
            } else {
                masked.push_str(&key[from..]);
            }
            before = Some((start, word));
        }
        rest = &rest[word.len()..];
    }
}

/// A word with figures in it ("26", "$1,234.5", "H20", "10.5x") at the start
/// of `rest`, taken whole: its inner commas and points belong to a figure.
fn with_figures<'a>(
    rest: &'a str,
    is_reference: bool,
    key: &mut String,
    masked: &mut String,
    items: &mut Vec<Item<'a>>,
) -> &'a str {
    let b = rest.as_bytes();
    let mut i = 0;
    while let Some(c) = rest[i..].chars().next().filter(|c| c.is_alphanumeric()) {
        if !c.is_ascii_digit() {
            key.extend(c.to_lowercase());
            masked.extend(c.to_lowercase());
            i += c.len_utf8();
            continue;
        }
        // A digit, then digits, commas and points up to the last digit.
        let run = b[i..]
            .iter()
            .take_while(|b| b.is_ascii_digit() || matches!(b, b',' | b'.'))
            .count();
        let figure = rest[i..i + run].trim_end_matches([',', '.']);
        let mut parts = figure.split([',', '.']).filter(|p| !p.is_empty());
        key.push_str(parts.next().unwrap_or_default());
        for p in parts {
            key.push(' ');
            key.push_str(p);
        }
        masked.push('#');
        items.push(if is_reference && i == 0 {
            Item::Reference(figure)
        } else {
            Item::Figure(figure)
        });
        i += figure.len();
    }
    &rest[..i]
}

/// A report's own period, as its sentences write it.
struct Calendar {
    month: &'static str,
    day: String,
    year: i32,
    /// 1 to 4; `None` for a 10-Q whose year's start is not known.
    quarter: Option<usize>,
}

impl Calendar {
    /// `annuals`: the 10-Ks of the baseline, whose period ends a 10-Q's
    /// quarter is counted from.
    fn of(r: &ReportFacts, annuals: &[&ReportFacts]) -> Calendar {
        let quarter = match r.report {
            Report::Annual => Some(4),
            Report::Quarterly => annuals
                .iter()
                .map(|a| (r.period - a.period).num_days())
                .filter(|days| *days > 0)
                .min()
                // 13 weeks each, a few days more or less.
                .map(|days| (days as usize + 45) / 91)
                .filter(|q| (1..=3).contains(q)),
        };
        Calendar {
            month: MONTHS[r.period.month0() as usize],
            day: r.period.day().to_string(),
            year: r.period.year(),
            quarter,
        }
    }

    fn is_own(&self, word: &str, of: &[&str; 4]) -> bool {
        self.quarter
            .is_some_and(|q| word.eq_ignore_ascii_case(of[q - 1]))
    }
}

/// A figure that can be a year.
fn year(figure: &str) -> Option<i32> {
    figure
        .parse()
        .ok()
        .filter(|y| figure.len() == 4 && (1900..2100).contains(y))
}

/// The calendar explains why `new` stands where `old` stood (rule 3).
fn is_redated(new: Item, now: &Calendar, old: Item, then: &Calendar) -> bool {
    match (new, old) {
        (Item::Month(n), Item::Month(o)) => {
            n.eq_ignore_ascii_case(o)
                || (n.eq_ignore_ascii_case(now.month) && o.eq_ignore_ascii_case(then.month))
        }
        (Item::Ordinal(n), Item::Ordinal(o)) => {
            n.eq_ignore_ascii_case(o) || (now.is_own(n, &ORDINALS) && then.is_own(o, &ORDINALS))
        }
        (Item::Length(n), Item::Length(o)) => {
            n.eq_ignore_ascii_case(o) || (now.is_own(n, &LENGTHS) && then.is_own(o, &LENGTHS))
        }
        (Item::Reference(_), Item::Reference(_)) => true,
        (Item::Figure(n), Item::Figure(o)) => {
            n == o
                || (n == now.day && o == then.day)
                || year(n)
                    .zip(year(o))
                    .is_some_and(|(n, o)| n - o == now.year - then.year && n <= now.year + 1)
        }
        _ => false,
    }
}

struct Sentence<'a> {
    text: &'a str,
    keyed: Keyed<'a>,
    /// Its paragraph's place in `Prose::paragraphs`.
    paragraph: usize,
}

/// A report's compared sections as sentences, in `Section::ALL`'s order.
struct Prose<'a> {
    accession: &'a str,
    calendar: Calendar,
    sentences: Vec<Sentence<'a>>,
    paragraphs: Vec<(Section, Range<usize>)>,
}

impl<'a> Prose<'a> {
    fn of(report: &'a ReportText, compared: &[Section], annuals: &[&ReportFacts]) -> Prose<'a> {
        let mut out = Prose {
            accession: &report.facts.accession,
            calendar: Calendar::of(&report.facts, annuals),
            sentences: Vec::new(),
            paragraphs: Vec::new(),
        };
        for &section in compared {
            for p in report.section(section).unwrap_or_default() {
                let from = out.sentences.len();
                for text in sentences(p) {
                    out.sentences.push(Sentence {
                        text,
                        keyed: keyed(text),
                        paragraph: out.paragraphs.len(),
                    });
                }
                out.paragraphs.push((section, from..out.sentences.len()));
            }
        }
        out
    }

    fn section_of(&self, sentence: usize) -> Section {
        self.paragraphs[self.sentences[sentence].paragraph].0
    }

    fn key(&self, sentence: usize) -> &str {
        &self.sentences[sentence].keyed.key
    }

    /// The paragraph's sentences as slices.
    fn texts(&self, paragraph: usize) -> impl DoubleEndedIterator<Item = &'a str> + '_ {
        self.sentences[self.paragraphs[paragraph].1.clone()]
            .iter()
            .map(|s| s.text)
    }

    /// The last sentence of the paragraph with a colon at its end that opens
    /// the list `paragraph` is an item of. Tables are not stored, so a
    /// paragraph after "as follows:" and its table looks like an item: only
    /// one that is marked as an item is taken for one.
    fn lead_in(&self, paragraph: usize) -> Option<&'a str> {
        let section = self.paragraphs[paragraph].0;
        if !self.texts(paragraph).next().is_some_and(is_list_item) {
            return None;
        }
        for p in (0..paragraph).rev().take(LEAD_IN_PARAGRAPHS) {
            if self.paragraphs[p].0 != section {
                return None;
            }
            let last = self.texts(p).next_back()?;
            if last.ends_with(':') {
                return Some(last);
            }
            // The sentences and the spaces between them.
            let chars: usize = self.texts(p).map(|t| t.chars().count() + 1).sum();
            if chars > LEAD_IN_PASSED_CHARS + 1 {
                return None;
            }
        }
        None
    }

    /// The paragraph is about a legal matter (rule 8).
    fn is_legal(&self, paragraph: usize) -> bool {
        self.sentences[self.paragraphs[paragraph].1.clone()]
            .iter()
            .any(|s| is_legal(&s.keyed.key))
    }
}

/// A word of `key` starts with `phrase`, or several words from there do:
/// "lawsuit" finds "lawsuits", "indict" finds "indictment".
fn has(key: &str, phrase: &str) -> bool {
    key.match_indices(phrase)
        .any(|(i, _)| i == 0 || key.as_bytes()[i - 1] == b' ')
}

/// Rule 8's words for a legal matter, in one sentence's key.
fn is_legal(key: &str) -> bool {
    let any = |phrases: &[&str]| phrases.iter().any(|p| has(key, p));
    any(&[
        "lawsuit",
        "litigation",
        "plaintiff",
        "defendant",
        "complaint",
        "class action",
        "subpoena",
        "indict",
        "jury",
        "verdict",
        "legal proceeding",
        "derivative action",
        "derivative suit",
        "derivative claim",
        "derivative complaint",
        "district court",
        "superior court",
        "supreme court",
        "court of",
        "appeals court",
        "chancery",
        "tax court",
        "opened an investigation",
    ]) || (any(&["derivative"]) && any(&["shareholder", "stockholder", "purported", "putative"]))
        || (any(&["investigat", "inquiry", "inquiries"]) && any(&["government", "regulatory"]))
}

/// "• our ability to ...", "– ...", "(a) ...", "(iv) ..." or a line that
/// starts in lower case; not "(1) Includes ...", a table's footnote.
fn is_list_item(first: &str) -> bool {
    first.starts_with(|c: char| {
        matches!(c, '•' | '◦' | '▪' | '·' | '-' | '–' | '—') || c.is_lowercase()
    }) || first
        .strip_prefix('(')
        .is_some_and(|r| r.starts_with(|c: char| c.is_ascii_lowercase()))
}

/// The whole words of `s` within `max` characters.
fn head(s: &str, max: usize) -> &str {
    match s.char_indices().nth(max) {
        None => s,
        // The space may be the character right after the last that fits.
        Some((end, ' ')) => &s[..end],
        Some((end, _)) => &s[..s[..end].rfind(' ').unwrap_or(end)],
    }
}

/// What rules 3 and 5 make of a sentence of the new report.
#[derive(Debug, Clone, Copy, PartialEq)]
enum Label {
    Same,
    Figures,
    Added,
    /// With its earlier wording: a report of the baseline and a sentence.
    Reworded(usize, usize),
}

/// Rule 5 for one section: gives each candidate still `Added` its earlier
/// wording from `pool`, sentences of the baseline's report `r`, each to one
/// candidate at most when `once`. Two sentences that share 60% of all their
/// words share at least 60% of each one's own, so, with the words of both in
/// one order, they share a word among the first 40% (and one more) of each.
/// Only those are indexed and looked up, rarest first, and only the
/// sentences they lead to are scored: the result is that of scoring all.
fn reword(
    new: &Prose,
    candidates: &[usize],
    (r, report): (usize, &Prose),
    pool: &[usize],
    once: bool,
    labels: &mut [Label],
) {
    if candidates.is_empty() || pool.is_empty() {
        return;
    }
    // Words as numbers in the order they are met, then as ranks: the
    // fewest pool sentences first.
    let mut numbers: HashMap<&str, usize> = HashMap::new();
    let mut in_pool: Vec<usize> = Vec::new();
    let pool_words: Vec<Vec<usize>> = pool
        .iter()
        .map(|&s| {
            let mut words: Vec<usize> = report
                .key(s)
                .split(' ')
                .map(|w| {
                    let next = numbers.len();
                    *numbers.entry(w).or_insert(next)
                })
                .collect();
            words.sort_unstable();
            words.dedup();
            in_pool.resize(numbers.len(), 0);
            for w in &words {
                in_pool[*w] += 1;
            }
            words
        })
        .collect();
    let mut order: Vec<usize> = (0..in_pool.len()).collect();
    order.sort_by_key(|w| (in_pool[*w], *w));
    let mut rank = vec![0usize; order.len()];
    for (r, w) in order.iter().enumerate() {
        rank[*w] = r;
    }
    let ranked = |words: Vec<usize>| {
        let mut r: Vec<usize> = words.into_iter().map(|w| rank[w]).collect();
        r.sort_unstable();
        r
    };
    let pool_words: Vec<Vec<usize>> = pool_words.into_iter().map(ranked).collect();
    // A hair less, so that a product just over a whole number is that number.
    let needed = |words: usize| (words as f64 * REWORDED_OVERLAP - 1e-9).ceil() as usize;
    let mut index: Vec<Vec<usize>> = vec![Vec::new(); order.len()];
    for (i, words) in pool_words.iter().enumerate() {
        for w in &words[..words.len() + 1 - needed(words.len()).max(1)] {
            index[*w].push(i);
        }
    }
    let mut used = vec![false; pool.len()];
    let mut scored_for = vec![usize::MAX; pool.len()];
    for &c in candidates {
        if labels[c] != Label::Added {
            continue;
        }
        // The words the pool does not have come first in the order.
        let mut known: Vec<usize> = Vec::new();
        let mut unknown: Vec<&str> = Vec::new();
        for w in new.key(c).split(' ') {
            match numbers.get(w) {
                Some(n) => known.push(rank[*n]),
                None => unknown.push(w),
            }
        }
        known.sort_unstable();
        known.dedup();
        unknown.sort_unstable();
        unknown.dedup();
        let all = known.len() + unknown.len();
        let look_up = (all + 1 - needed(all).max(1)).saturating_sub(unknown.len());
        // (shared, either, place in the pool)
        let mut best: Option<(usize, usize, usize)> = None;
        for w in &known[..look_up.min(known.len())] {
            for &i in &index[*w] {
                if used[i] || scored_for[i] == c {
                    continue;
                }
                scored_for[i] = c;
                let shared = shared(&known, &pool_words[i]);
                let either = all + pool_words[i].len() - shared;
                if shared < needed(either) {
                    continue;
                }
                // The higher overlap; the earlier sentence on a tie.
                let better = best.is_none_or(|(s, e, at)| {
                    let (this, that) = (shared * e, s * either);
                    this > that || (this == that && i < at)
                });
                if better {
                    best = Some((shared, either, i));
                }
            }
        }
        if let Some((_, _, i)) = best {
            used[i] = once;
            labels[c] = Label::Reworded(r, pool[i]);
        }
    }
}

/// How many numbers two sorted lists share.
fn shared(a: &[usize], b: &[usize]) -> usize {
    let (mut i, mut j, mut n) = (0, 0, 0);
    while i < a.len() && j < b.len() {
        match a[i].cmp(&b[j]) {
            std::cmp::Ordering::Less => i += 1,
            std::cmp::Ordering::Greater => j += 1,
            std::cmp::Ordering::Equal => {
                i += 1;
                j += 1;
                n += 1;
            }
        }
    }
    n
}

/// The words of two keys differ in at most 10%, and in no figure and no
/// negation (each counted, so a second "not" is a difference).
fn is_light(a: &str, b: &str) -> bool {
    let telling = |key: &str| {
        let mut w: Vec<String> = key
            .split(' ')
            .filter(|w| NEGATIONS.contains(w) || w.bytes().any(|b| b.is_ascii_digit()))
            .map(String::from)
            .collect();
        w.sort_unstable();
        w
    };
    let words = |key| -> HashSet<&str> { str::split(key, ' ').collect() };
    let (x, y) = (words(a), words(b));
    let shared = x.intersection(&y).count();
    let either = x.len() + y.len() - shared;
    shared as f64 >= either as f64 * LIGHT_OVERLAP - 1e-9 && telling(a) == telling(b)
}

/// Sentences joined by a space, cut at a sentence end at `RUN_MAX_CHARS`.
fn joined<'a>(sentences: impl Iterator<Item = &'a str>, cut: &mut bool) -> String {
    let mut out = String::new();
    let mut chars = 0;
    for s in sentences {
        let more = s.chars().count() + usize::from(!out.is_empty());
        if chars + more > RUN_MAX_CHARS {
            *cut = true;
            if out.is_empty() {
                // One sentence over the cap: its whole words.
                out.push_str(head(s, RUN_MAX_CHARS));
            }
            break;
        }
        if !out.is_empty() {
            out.push(' ');
        }
        out.push_str(s);
        chars += more;
    }
    out
}

/// The parts a brief is filled in, in order: `notes` has two, the legal one
/// (`true`) and the rest.
const PARTS: [(Section, bool); 8] = [
    (Section::Controls, false),
    (Section::Legal, false),
    (Section::Notes, true),
    (Section::Risks, false),
    (Section::Other, false),
    (Section::Mda, false),
    (Section::Market, false),
    (Section::Notes, false),
];
/// The place of the legal part of `notes` in `PARTS`.
const LEGAL_NOTES: usize = 2;
const REST_OF_NOTES: usize = PARTS.len() - 1;

/// Where a unit stands inside its part.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum Turn {
    Full,
    Light,
    Removed,
}

/// A unit before it has a number.
struct Draft {
    /// Its place in `PARTS`.
    part: usize,
    turn: Turn,
    unit: Unit,
    chars: usize,
}

/// A unit being put together, about one paragraph of its own report (the
/// new one; for a `removed` unit the previous one).
struct Maker<'p, 'a> {
    of: &'p Prose<'a>,
    paragraph: usize,
    /// The paragraph's first sentence.
    first: &'a str,
    now: Vec<Run>,
    earlier: Vec<Run>,
    gone: Vec<Run>,
    cut: bool,
}

impl<'p, 'a> Maker<'p, 'a> {
    fn new(of: &'p Prose<'a>, paragraph: usize) -> Self {
        Maker {
            of,
            paragraph,
            first: of.texts(paragraph).next().unwrap_or_default(),
            now: Vec::new(),
            earlier: Vec::new(),
            gone: Vec::new(),
            cut: false,
        }
    }

    /// The sentences of `paragraph` in `report` that are `picked`, as runs
    /// of neighbours, each with the sentence before it.
    fn runs(
        &mut self,
        report: &Prose,
        paragraph: usize,
        picked: impl Fn(usize) -> bool,
    ) -> Vec<Run> {
        let range = report.paragraphs[paragraph].1.clone();
        let mut out = Vec::new();
        let mut i = range.start;
        while i < range.end {
            let from = i;
            while i < range.end && picked(i) {
                i += 1;
            }
            if i == from {
                i += 1;
                continue;
            }
            let texts = report.sentences[from..i].iter().map(|s| s.text);
            out.push(Run {
                text: joined(texts, &mut self.cut),
                after: (from > range.start)
                    .then(|| head(report.sentences[from - 1].text, CONTEXT_MAX_CHARS).to_string()),
                from: None,
            });
        }
        out
    }

    /// An earlier wording or form: sentence `s` of the baseline's report `r`.
    fn earlier(&mut self, baseline: &[Prose], r: usize, s: usize) {
        let text = joined(
            std::iter::once(baseline[r].sentences[s].text),
            &mut self.cut,
        );
        self.earlier.push(Run {
            text,
            after: None,
            from: (r > 0).then(|| baseline[r].accession.to_string()),
        });
    }

    fn draft(mut self, kind: Kind, turn: Turn) -> Draft {
        let section = self.of.paragraphs[self.paragraph].0;
        let is_shown = |r: &Run| r.text.starts_with(self.first);
        let first = (!self.now.iter().chain(&self.gone).any(is_shown))
            .then(|| head(self.first, CONTEXT_MAX_CHARS));
        for r in self.now.iter_mut().chain(&mut self.gone) {
            if r.after.as_deref() == first {
                r.after = None;
            }
        }
        let lead_in = self.of.lead_in(self.paragraph);
        let context: Vec<&str> = lead_in
            .map(|s| head(s, CONTEXT_MAX_CHARS))
            .into_iter()
            .chain(first)
            .collect();
        let context = (!context.is_empty()).then(|| context.join(" "));
        let in_notes = section == Section::Notes && self.of.is_legal(self.paragraph);
        let runs = self.now.iter().chain(&self.earlier).chain(&self.gone);
        Draft {
            part: PARTS
                .iter()
                .position(|p| *p == (section, in_notes))
                .unwrap_or(REST_OF_NOTES),
            turn,
            chars: runs
                .flat_map(|r| std::iter::once(&r.text).chain(&r.after))
                .chain(&context)
                .map(|t| t.chars().count())
                .sum(),
            unit: Unit {
                id: 0,
                section,
                kind,
                now: self.now,
                earlier: self.earlier,
                gone: self.gone,
                context,
                cut: self.cut,
            },
        }
    }
}

/// The baseline's sentences by masked key: (report, sentence), in order.
type Earlier<'a> = HashMap<&'a str, Vec<(usize, usize)>>;

/// Rules 3 and 5: what each sentence of the new report is.
fn labels(new: &Prose, baseline: &[Prose], earlier: &Earlier, is_gone: &[Vec<bool>]) -> Vec<Label> {
    let known: HashSet<&str> = baseline
        .iter()
        .flat_map(|p| p.sentences.iter().map(|s| s.keyed.key.as_str()))
        .collect();
    let mut labels: Vec<Label> = new
        .sentences
        .iter()
        .map(|Sentence { keyed: s, .. }| {
            if known.contains(s.key.as_str()) {
                return Label::Same;
            }
            let Some(old) = earlier.get(s.masked.as_str()) else {
                return Label::Added;
            };
            let is_same = old.iter().any(|&(r, o)| {
                let then = &baseline[r];
                let pairs = s.items.iter().zip(&then.sentences[o].keyed.items);
                pairs
                    .into_iter()
                    .all(|(n, o)| is_redated(*n, &new.calendar, *o, &then.calendar))
            });
            if is_same {
                Label::Same
            } else {
                Label::Figures
            }
        })
        .collect();
    for section in Section::ALL {
        let candidates: Vec<usize> = (0..labels.len())
            .filter(|i| labels[*i] == Label::Added && new.section_of(*i) == section)
            .collect();
        for (r, report) in baseline.iter().enumerate() {
            if candidates.iter().all(|i| labels[*i] != Label::Added) {
                break;
            }
            // Not one that still stands in the new report: it was not
            // replaced.
            let pool: Vec<usize> = (0..report.sentences.len())
                .filter(|i| is_gone[r][*i] && report.section_of(*i) == section)
                .collect();
            reword(new, &candidates, (r, report), &pool, r == 0, &mut labels);
        }
    }
    labels
}

/// Rule 6: each new paragraph's counterpart, a paragraph of the previous
/// report.
fn counterparts(
    new: &Prose,
    previous: &Prose,
    earlier: &Earlier,
    labels: &[Label],
) -> Vec<Option<usize>> {
    let mut taken = vec![false; previous.paragraphs.len()];
    let mut out = Vec::with_capacity(new.paragraphs.len());
    for (section, range) in &new.paragraphs {
        // (paragraph, sentences it shares).
        let mut shares: Vec<(usize, usize)> = Vec::new();
        for i in range.clone() {
            let one;
            let pairs: &[(usize, usize)] = match labels[i] {
                Label::Reworded(r, s) => {
                    one = [(r, s)];
                    &one
                }
                _ => earlier
                    .get(new.sentences[i].keyed.masked.as_str())
                    .map_or(&[], Vec::as_slice),
            };
            let mut last = None;
            for (_, s) in pairs.iter().take_while(|(r, _)| *r == 0) {
                let p = previous.sentences[*s].paragraph;
                // In order, so a paragraph that has it twice counts once.
                if last == Some(p) || taken[p] || previous.paragraphs[p].0 != *section {
                    continue;
                }
                last = Some(p);
                match shares.iter_mut().find(|(q, _)| *q == p) {
                    Some((_, n)) => *n += 1,
                    None => shares.push((p, 1)),
                }
            }
        }
        let best = shares
            .into_iter()
            .max_by_key(|(p, n)| (*n, Reverse(*p)))
            .map(|(p, _)| p);
        if let Some(p) = best {
            taken[p] = true;
        }
        out.push(best);
    }
    out
}

/// Rules 3 to 7: every unit, in the order of the reports. `baseline` has the
/// previous report first, then the others, newest first.
fn units(new: &Prose, baseline: &[Prose], like: bool, report: Report) -> Vec<Draft> {
    let previous = &baseline[0];
    let mut earlier: Earlier = HashMap::new();
    for (r, p) in baseline.iter().enumerate() {
        for (i, s) in p.sentences.iter().enumerate() {
            earlier.entry(&s.keyed.masked).or_default().push((r, i));
        }
    }
    let now_keys: HashSet<&str> = new.sentences.iter().map(|s| s.keyed.key.as_str()).collect();
    let now_masked: HashSet<&str> = new
        .sentences
        .iter()
        .map(|s| s.keyed.masked.as_str())
        .collect();
    // By report: the sentences the new report does not have.
    let is_gone: Vec<Vec<bool>> = baseline
        .iter()
        .map(|p| {
            p.sentences
                .iter()
                .map(|Sentence { keyed: s, .. }| {
                    !now_keys.contains(s.key.as_str()) && !now_masked.contains(s.masked.as_str())
                })
                .collect()
        })
        .collect();
    let labels = labels(new, baseline, &earlier, &is_gone);

    // Rule 4, less the earlier wordings.
    let mut removed: Vec<bool> = (0..previous.sentences.len())
        .map(|i| {
            let is_list = report == Report::Quarterly && previous.section_of(i) == Section::Risks;
            is_gone[0][i] && like && !is_list
        })
        .collect();
    for l in &labels {
        if let Label::Reworded(0, s) = l {
            removed[*s] = false;
        }
    }
    let counterparts = counterparts(new, previous, &earlier, &labels);

    let mut out: Vec<Draft> = Vec::new();
    // Earlier forms already shown beside a `figures` sentence.
    let mut shown: HashSet<(usize, usize)> = HashSet::new();
    // Every one of these stands in a unit of `legal`: Meta repeats them in
    // its notes.
    let legal_now: HashSet<&str> = (0..labels.len())
        .filter(|i| labels[*i] != Label::Same && new.section_of(*i) == Section::Legal)
        .map(|i| new.key(i))
        .collect();
    let legal_gone: HashSet<&str> = (0..removed.len())
        .filter(|i| removed[*i] && previous.section_of(*i) == Section::Legal)
        .map(|i| previous.key(i))
        .collect();
    let is_changed = |i: usize| matches!(labels[i], Label::Added | Label::Reworded(..));
    for (p, ((section, range), counterpart)) in new.paragraphs.iter().zip(&counterparts).enumerate()
    {
        let changed: Vec<usize> = range.clone().filter(|i| is_changed(*i)).collect();
        let gone: Vec<usize> = counterpart
            .map(|c| previous.paragraphs[c].1.clone())
            .into_iter()
            .flatten()
            .filter(|i| removed[*i])
            .collect();
        let is_repeat = *section == Section::Notes
            && changed.iter().all(|i| legal_now.contains(new.key(*i)))
            && gone.iter().all(|i| legal_gone.contains(previous.key(*i)));
        if !(changed.is_empty() && gone.is_empty()) && !is_repeat {
            let mut m = Maker::new(new, p);
            m.now = m.runs(new, p, is_changed);
            let mut is_all_light = gone.is_empty();
            for &i in &changed {
                match labels[i] {
                    Label::Reworded(r, s) => {
                        m.earlier(baseline, r, s);
                        is_all_light &= is_light(new.key(i), baseline[r].key(s));
                    }
                    _ => is_all_light = false,
                }
            }
            if let Some(c) = counterpart {
                m.gone = m.runs(previous, *c, |i| removed[i]);
            }
            let kind = if m.earlier.is_empty() && counterpart.is_none() {
                Kind::New
            } else {
                Kind::Changed
            };
            out.push(m.draft(
                kind,
                if is_all_light {
                    Turn::Light
                } else {
                    Turn::Full
                },
            ));
        }
        for i in range.clone().filter(|i| labels[*i] == Label::Figures) {
            if *section == Section::Notes && legal_now.contains(new.key(i)) {
                continue;
            }
            // In the newest report that has it: this section first, and one
            // that stands word for word in the new report last. When all were
            // shown, the last again.
            let all = &earlier[new.sentences[i].keyed.masked.as_str()];
            let newest = all.first().map(|o| o.0);
            let mut old: Vec<(usize, usize)> = all
                .iter()
                .copied()
                .filter(|o| Some(o.0) == newest)
                .collect();
            old.sort_by_key(|&(r, o)| {
                let is_here = baseline[r].section_of(o) == *section;
                (!is_here, now_keys.contains(baseline[r].key(o)), o)
            });
            let mut m = Maker::new(new, p);
            m.now = m.runs(new, p, |s| s == i);
            if let Some(&(r, o)) = old.iter().find(|o| !shown.contains(o)).or(old.last()) {
                shown.insert((r, o));
                m.earlier(baseline, r, o);
            }
            out.push(m.draft(Kind::Figures, Turn::Full));
        }
    }
    let mut is_counterpart = vec![false; previous.paragraphs.len()];
    counterparts
        .iter()
        .flatten()
        .for_each(|c| is_counterpart[*c] = true);
    for (p, (section, range)) in previous.paragraphs.iter().enumerate() {
        let gone: Vec<usize> = range.clone().filter(|i| removed[*i]).collect();
        if is_counterpart[p] || gone.is_empty() {
            continue;
        }
        if *section == Section::Notes && gone.iter().all(|i| legal_gone.contains(previous.key(*i)))
        {
            continue;
        }
        let mut m = Maker::new(previous, p);
        m.gone = m.runs(previous, p, |i| removed[i]);
        out.push(m.draft(Kind::Removed, Turn::Removed));
    }
    out
}

/// Rule 8: the brief's units, numbered, their characters, what did not fit,
/// and the numbers of the units in the legal part of `notes`.
fn fill(mut drafts: Vec<Draft>) -> (Vec<Unit>, usize, LeftOut, Vec<u32>) {
    // Stable: inside a turn the order of the reports stays.
    drafts.sort_by_key(|d| (d.unit.kind == Kind::Figures, d.part, d.turn));
    let mut drafts: Vec<Option<Draft>> = drafts.into_iter().map(Some).collect();
    let mut units: Vec<Unit> = Vec::new();
    let mut legal_notes = Vec::new();
    let mut chars = 0;
    let mut in_part = [0usize; PARTS.len()];
    let is_figures = |d: &Draft| d.unit.kind == Kind::Figures;
    let of_figures = drafts.iter().flatten().filter(|d| is_figures(d));
    let share = of_figures
        .map(|d| d.chars)
        .sum::<usize>()
        .min(FIGURES_MAX_CHARS);
    let mut in_figures = 0;
    // First every part but the general notes, each up to its cap and all
    // short of the figures' share; then the figures, up to it; then all that
    // is left in the drafts' order, which ends in the general notes and the
    // figures.
    for pass in 1..=3 {
        for slot in &mut drafts {
            let Some(d) = slot else { continue };
            let (is_out, ceiling) = match pass {
                1 => (
                    is_figures(d)
                        || d.part == REST_OF_NOTES
                        || in_part[d.part] + d.chars > SECTION_MAX_CHARS,
                    BRIEF_MAX_CHARS - share,
                ),
                2 => (
                    !is_figures(d) || in_figures + d.chars > share,
                    BRIEF_MAX_CHARS,
                ),
                _ => (false, BRIEF_MAX_CHARS),
            };
            if is_out || chars + d.chars > ceiling {
                continue;
            }
            if is_figures(d) {
                in_figures += d.chars;
            } else {
                in_part[d.part] += d.chars;
            }
            chars += d.chars;
            let id = units.len() as u32 + 1;
            if d.part == LEGAL_NOTES {
                legal_notes.push(id);
            }
            units.extend(slot.take().map(|d| Unit { id, ..d.unit }));
        }
    }
    let mut left = LeftOut::default();
    for section in Section::ALL {
        let of: Vec<&Draft> = drafts
            .iter()
            .flatten()
            .filter(|d| d.unit.section == section)
            .collect();
        if of.is_empty() {
            continue;
        }
        let (units, chars) = (of.len() as u32, of.iter().map(|d| d.chars as u32).sum());
        left.units += units;
        left.chars += chars;
        left.sections.push(LeftOutSection {
            section,
            units,
            chars,
        });
    }
    (units, chars, left, legal_notes)
}

/// What changed in `new` against `previous`, a sentence being new only when
/// `others`, the rest of the baseline in any order, do not have it either.
/// `baseline_missing` is left empty: only the caller knows which reports it
/// could not read.
pub fn brief(new: &ReportText, previous: &ReportText, others: &[ReportText]) -> Brief {
    build(new, previous, others).0
}

/// The ids of the units that `brief`, given the same reports, puts in the
/// legal part of `notes`. For reporting only: the brief does not say it, and
/// a unit alone cannot, since the whole paragraph decides. The brief is built
/// again, so the two cannot disagree.
pub fn legal_notes(new: &ReportText, previous: &ReportText, others: &[ReportText]) -> Vec<u32> {
    build(new, previous, others).1
}

fn build(new: &ReportText, previous: &ReportText, others: &[ReportText]) -> (Brief, Vec<u32>) {
    let (compared, missing): (Vec<Section>, Vec<Section>) = Section::ALL
        .into_iter()
        .partition(|s| new.section(*s).is_some() && previous.section(*s).is_some());
    let mut others: Vec<&ReportText> = others.iter().collect();
    others.sort_by_key(|r| Reverse(r.facts.period));
    let baseline: Vec<&ReportText> = std::iter::once(previous)
        .chain(others.iter().copied())
        .collect();
    let annuals: Vec<&ReportFacts> = baseline
        .iter()
        .map(|r| &r.facts)
        .filter(|f| f.report == Report::Annual)
        .collect();
    let prose: Vec<Prose> = baseline
        .iter()
        .map(|r| Prose::of(r, &compared, &annuals))
        .collect();
    let like_for_like = new.facts.report == previous.facts.report;
    let drafts = units(
        &Prose::of(new, &compared, &annuals),
        &prose,
        like_for_like,
        new.facts.report,
    );
    let (units, chars, left_out, legal_notes) = fill(drafts);
    let brief = Brief {
        v: VERSION,
        new: new.facts.clone(),
        previous: previous.facts.clone(),
        others: others.iter().map(|r| r.facts.clone()).collect(),
        like_for_like,
        units,
        left_out,
        missing,
        baseline_missing: Vec::new(),
        chars: chars as u32,
    };
    (brief, legal_notes)
}

#[cfg(test)]
mod tests;
