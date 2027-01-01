//! What changed between two reports: sentences, units and the brief (design
//! section 4). A fixed rule over the stored paragraphs: the same reports
//! give the same brief, byte for byte.

use std::cell::OnceCell;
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
/// Characters over all units of a brief, at most, as the writer's prompt
/// carries them (`Unit::sent_chars`); every share below counts the same way.
pub const BRIEF_MAX_CHARS: usize = 180_000;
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
/// From this many words on, a sentence that stands word for word inside
/// another text is known there.
pub const CONTAIN_MIN_WORDS: usize = 6;
/// From this overlap on, a reworded sentence may be barely changed.
pub const LIGHT_OVERLAP: f64 = 0.9;
/// Each piece of a unit's context is cut to this many characters.
pub const CONTEXT_MAX_CHARS: usize = 300;
/// A list item's lead-in is looked for over this many paragraphs before it,
/// each at most this long.
const LEAD_IN_PARAGRAPHS: usize = 20;
const LEAD_IN_PASSED_CHARS: usize = 400;

/// Copies of one masked sentence a report is searched for, and places a
/// sentence's rarest word is looked up in: no real report comes near either,
/// and a made-up one cannot make the work grow with its square.
const COPIES_MAX: usize = 100;
const PLACES_MAX: usize = 2_000;

/// A full stop after one of these does not end a sentence, nor one after an
/// initial: a capital letter that is a word of its own or follows a full stop
/// or "&" ("J.", "U.S.", not "10-Q.").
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
        && back.next().is_none_or(|c| matches!(c, '.' | '&'));
    initial || ABBREVIATIONS.contains(&word)
}

/// A paragraph's sentences, in order: slices of it, one space apart.
pub(super) fn sentences(paragraph: &str) -> Vec<&str> {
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
pub(super) enum Item<'a> {
    Month(&'a str),
    /// Before "quarter".
    Ordinal(&'a str),
    /// Before "months".
    Length(&'a str),
    Figure(&'a str),
    /// A figure right after a month: its day, or its year ("May 2026").
    AfterMonth(&'a str),
    /// A figure right after "note", "item" or "page".
    Reference(&'a str),
}

/// What a sentence is compared by (rule 2).
pub(super) struct Keyed<'a> {
    pub(super) key: String,
    /// The key with `#` for each of `items`.
    pub(super) masked: String,
    /// In order.
    pub(super) items: Vec<Item<'a>>,
}

pub(super) fn keyed(sentence: &str) -> Keyed<'_> {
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
            let first = items.len();
            word = with_figures(rest, is_reference, &mut key, &mut masked, &mut items);
            let is_after_month = rest.starts_with(|c: char| c.is_ascii_digit())
                && before.is_some_and(|(_, w)| is_one_of(w, &MONTHS));
            if let (true, Item::Figure(f)) = (is_after_month, items[first]) {
                items[first] = Item::AfterMonth(f);
            }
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
pub(super) struct Calendar {
    month: &'static str,
    day: String,
    year: i32,
    /// 1 to 4; `None` for a 10-Q whose year's start is not known.
    quarter: Option<usize>,
}

impl Calendar {
    /// `annuals`: the 10-Ks of the baseline, whose period ends a 10-Q's
    /// quarter is counted from.
    pub(super) fn of(r: &ReportFacts, annuals: &[&ReportFacts]) -> Calendar {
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
pub(super) fn is_redated(new: Item, now: &Calendar, old: Item, then: &Calendar) -> bool {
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
        (Item::AfterMonth(n), Item::AfterMonth(o)) => {
            (n == now.day && o == then.day) || is_same_figure(n, now, o, then)
        }
        (Item::Figure(n) | Item::AfterMonth(n), Item::Figure(o) | Item::AfterMonth(o)) => {
            is_same_figure(n, now, o, then)
        }
        _ => false,
    }
}

/// The same figure, or a year that moved as the two periods' years did.
fn is_same_figure(new: &str, now: &Calendar, old: &str, then: &Calendar) -> bool {
    new == old
        || year(new)
            .zip(year(old))
            .is_some_and(|(n, o)| n - o == now.year - then.year && n <= now.year + 1)
}

/// `old` may be shown as the earlier form of `new`, a sentence with the same
/// masked key: their quarters and period lengths stand to each other as the
/// two reports do, so nine months are never put beside three. Or nothing else
/// differs: then the quarter or the length is itself what changed.
fn is_earlier_form(new: &[Item], now: &Calendar, old: &[Item], then: &Calendar) -> bool {
    let (mut period, mut rest) = (true, true);
    for (n, o) in new.iter().zip(old) {
        if !is_redated(*n, now, *o, then) {
            match n {
                Item::Ordinal(_) | Item::Length(_) => period = false,
                _ => rest = false,
            }
        }
    }
    period || rest
}

/// The dates of `old` are those of `new` one report earlier.
fn has_its_dates(new: &[Item], now: &Calendar, old: &[Item], then: &Calendar) -> bool {
    new.iter().zip(old).all(|(n, o)| {
        let is_date = match n {
            Item::Month(_) | Item::AfterMonth(_) => true,
            Item::Figure(f) => year(f).is_some(),
            _ => false,
        };
        !is_date || is_redated(*n, now, *o, then)
    })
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
    /// By paragraph, once asked for: `is_legal`.
    legal: Vec<OnceCell<bool>>,
}

impl<'a> Prose<'a> {
    fn of(report: &'a ReportText, compared: &[Section], annuals: &[&ReportFacts]) -> Prose<'a> {
        let mut out = Prose {
            accession: &report.facts.accession,
            calendar: Calendar::of(&report.facts, annuals),
            sentences: Vec::new(),
            paragraphs: Vec::new(),
            legal: Vec::new(),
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
                out.legal.push(OnceCell::new());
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
            // The sentences and the spaces between them, counted no further
            // than needed.
            let mut chars = 0;
            for t in self.texts(p) {
                chars += t.chars().take(LEAD_IN_PASSED_CHARS + 1).count() + 1;
                if chars > LEAD_IN_PASSED_CHARS + 1 {
                    return None;
                }
            }
        }
        None
    }

    /// The paragraph is about a legal matter (rule 8).
    fn is_legal(&self, paragraph: usize) -> bool {
        *self.legal[paragraph].get_or_init(|| {
            self.sentences[self.paragraphs[paragraph].1.clone()]
                .iter()
                .any(|s| {
                    #[cfg(test)]
                    crate::work::tick();
                    is_legal(&s.keyed.key)
                })
        })
    }

    /// Adds the keys of the paragraphs of `section` (of all without one) to
    /// `out`, a line each.
    fn write_keys(&self, section: Option<Section>, out: &mut String) {
        for (s, range) in &self.paragraphs {
            if section.is_some_and(|only| only != *s) {
                continue;
            }
            for i in range.clone().filter(|i| !self.key(*i).is_empty()) {
                out.push_str(self.key(i));
                out.push(' ');
            }
            out.pop();
            out.push('\n');
        }
    }
}

/// The words of `keys` (one space or line end apart) with their places.
fn placed_words(keys: &str) -> impl Iterator<Item = (usize, &[u8])> {
    let mut at = 0;
    keys.as_bytes()
        .split(|b| matches!(b, b' ' | b'\n'))
        .map(move |w| {
            let start = at;
            at += w.len() + 1;
            (start, w)
        })
}

/// A sentence long enough to be known by its words alone.
fn is_long(key: &str) -> bool {
    key.split(' ').nth(CONTAIN_MIN_WORDS - 1).is_some()
}

/// Calls `hit` with each of `keys` (by its place) and where it stands in
/// `text`, on word boundaries and inside one line, until it says `false` for
/// that key. Only the places of a key's rarest word are looked at.
fn find_keys(text: &str, keys: &[&str], mut hit: impl FnMut(usize, usize) -> bool) {
    const SLOTS: usize = 1 << 14;
    if text.is_empty() || keys.is_empty() {
        return;
    }
    // Words that share a slot only add places to look at.
    let slot = |w: &[u8]| {
        let h = w
            .iter()
            .fold(0u32, |h, b| h.wrapping_mul(0x0100_0193) ^ u32::from(*b));
        (h ^ (h >> 15)) as usize % SLOTS
    };
    let mut times = vec![0u32; SLOTS];
    placed_words(text).for_each(|(_, w)| times[slot(w)] += 1);
    // Each key's rarest word: its slot and its place in the key.
    let rarest: Vec<Option<(usize, usize)>> = keys
        .iter()
        .map(|k| {
            let (at, s) = placed_words(k)
                .map(|(at, w)| (at, slot(w)))
                .min_by_key(|(_, s)| times[*s])?;
            (times[s] > 0).then_some((s, at))
        })
        .collect();
    let mut places: Vec<Option<Vec<usize>>> = vec![None; SLOTS];
    for (s, _) in rarest.iter().flatten() {
        places[*s].get_or_insert_default();
    }
    for (at, w) in placed_words(text) {
        if let Some(p) = &mut places[slot(w)] {
            if p.len() < PLACES_MAX {
                p.push(at);
            }
        }
    }
    let bytes = text.as_bytes();
    let is_edge = |b: Option<&u8>| b.is_none_or(|b| matches!(b, b' ' | b'\n'));
    for (k, found) in rarest.iter().enumerate() {
        let Some((s, in_key)) = found else { continue };
        for at in places[*s].iter().flatten() {
            #[cfg(test)]
            crate::work::tick();
            let Some(start) = at.checked_sub(*in_key) else {
                continue;
            };
            let is_here = bytes[start..].starts_with(keys[k].as_bytes())
                && is_edge(start.checked_sub(1).map(|b| &bytes[b]))
                && is_edge(bytes.get(start + keys[k].len()));
            if is_here && !hit(k, start) {
                break;
            }
        }
    }
}

/// Which of `of` (sentences) stand word for word inside a line of `text`.
fn still_standing(text: &str, of: Vec<usize>, prose: &Prose) -> Vec<usize> {
    let of: Vec<usize> = of.into_iter().filter(|i| is_long(prose.key(*i))).collect();
    let keys: Vec<&str> = of.iter().map(|i| prose.key(*i)).collect();
    let mut out = Vec::new();
    find_keys(text, &keys, |k, _| {
        out.push(of[k]);
        false
    });
    out
}

/// Rule 5's contained pairs: for each candidate the places in `pool` of the
/// sentences that contain it or that it contains.
fn contained(
    new: &Prose,
    candidates: &[usize],
    report: &Prose,
    pool: &[usize],
) -> HashMap<usize, Vec<usize>> {
    // More than one candidate can use.
    const EACH_MAX: usize = 50;
    let keys_of = |prose: &Prose, of: &[usize]| {
        let mut text = String::new();
        let mut starts = Vec::with_capacity(of.len());
        for i in of {
            starts.push(text.len());
            text.push_str(prose.key(*i));
            text.push('\n');
        }
        (text, starts)
    };
    let mut out: HashMap<usize, Vec<usize>> = HashMap::new();
    let mut find = |inner: (&Prose, &[usize]), outer: (&Prose, &[usize]), is_new_inner: bool| {
        let (text, starts) = keys_of(outer.0, outer.1);
        let long: Vec<usize> = (0..inner.1.len())
            .filter(|i| is_long(inner.0.key(inner.1[*i])))
            .collect();
        let keys: Vec<&str> = long.iter().map(|i| inner.0.key(inner.1[*i])).collect();
        let mut hits = vec![0; keys.len()];
        find_keys(&text, &keys, |k, at| {
            let whole = starts.partition_point(|s| *s <= at) - 1;
            let (c, p) = if is_new_inner {
                (long[k], whole)
            } else {
                (whole, long[k])
            };
            out.entry(candidates[c]).or_default().push(p);
            hits[k] += 1;
            hits[k] < EACH_MAX
        });
    };
    find((new, candidates), (report, pool), true);
    find((report, pool), (new, candidates), false);
    out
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

/// Rule 5 for one section: gives each candidate its earlier wording from
/// `pool`, sentences of the baseline's report `r`, each to one candidate at
/// most when `once`: the one with the highest overlap of those that contain
/// it or that it contains, unless one that is barely different has a higher;
/// without any, the one with the highest overlap. Two sentences that share
/// 60% of all their words share at least 60% of each one's own, so, with the
/// words of both in one order, they share a word among the first 40% (and
/// one more) of each.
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
    let contained = contained(new, candidates, report, pool);
    let mut used = vec![false; pool.len()];
    let mut scored_for = vec![usize::MAX; pool.len()];
    for &c in candidates {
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
        let mut score = |i: usize, least: f64| {
            #[cfg(test)]
            crate::work::tick();
            let shared = shared(&known, &pool_words[i]);
            let either = all + pool_words[i].len() - shared;
            if (shared as f64) < either as f64 * least - 1e-9 {
                return;
            }
            // The higher overlap; the earlier sentence on a tie.
            let better = best.is_none_or(|(s, e, at)| {
                let (this, that) = (shared * e, s * either);
                this > that || (this == that && i < at)
            });
            if better {
                best = Some((shared, either, i));
            }
        };
        // Meta made one sentence of two, and only the first is the one it
        // extended: another must be nearly the same to go before it.
        let mut least = REWORDED_OVERLAP;
        for &i in contained.get(&c).into_iter().flatten() {
            if !used[i] && scored_for[i] != c {
                scored_for[i] = c;
                score(i, 0.0);
                least = LIGHT_OVERLAP;
            }
        }
        for w in &known[..look_up.min(known.len())] {
            for &i in &index[*w] {
                if !used[i] && scored_for[i] != c {
                    scored_for[i] = c;
                    score(i, least);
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

/// The words of two keys differ in at most 10%.
fn is_nearly(a: &str, b: &str) -> bool {
    let words = |key| -> HashSet<&str> { str::split(key, ' ').collect() };
    let (x, y) = (words(a), words(b));
    let shared = x.intersection(&y).count();
    let either = x.len() + y.len() - shared;
    shared as f64 >= either as f64 * LIGHT_OVERLAP - 1e-9
}

/// `is_nearly`, and the two differ in no figure and no negation (each
/// counted, so a second "not" is a difference).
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
    is_nearly(a, b) && telling(a) == telling(b)
}

/// Sentences joined by a space, cut at a sentence end at `RUN_MAX_CHARS`: the
/// text, how many of them it has, and the characters of what was dropped.
fn joined(sentences: &[Sentence]) -> (String, usize, usize) {
    let mut out = String::new();
    let mut chars = 0;
    for (n, s) in sentences.iter().map(|s| s.text).enumerate() {
        let more = s.chars().count() + usize::from(n > 0);
        if chars + more > RUN_MAX_CHARS {
            let mut kept = n;
            if n == 0 {
                // One sentence over the cap: its whole words.
                out.push_str(head(s, RUN_MAX_CHARS));
                kept = 1;
            }
            let all: usize = sentences.iter().map(|s| s.text.chars().count()).sum();
            let in_out = out.chars().count() - (kept - 1);
            return (out, kept, all - in_out);
        }
        if n > 0 {
            out.push(' ');
        }
        out.push_str(s);
        chars += more;
    }
    (out, sentences.len(), 0)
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
    /// `Unit::sent_chars`.
    chars: usize,
    /// What its cut runs dropped.
    dropped: usize,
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
    dropped: usize,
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
            dropped: 0,
        }
    }

    /// The sentences `of` a paragraph that begins at sentence `start`, as one
    /// run with the sentence before it, and those its cut dropped.
    fn run(&mut self, report: &Prose, start: usize, of: Range<usize>) -> (Run, Range<usize>) {
        let (text, kept, dropped) = joined(&report.sentences[of.clone()]);
        self.dropped += dropped;
        let after = (of.start > start)
            .then(|| head(report.sentences[of.start - 1].text, CONTEXT_MAX_CHARS).to_string());
        let run = Run {
            text,
            after,
            from: None,
        };
        (run, of.start + kept..of.end)
    }

    /// The sentences of `paragraph` in `report` that are `picked`, as runs
    /// of neighbours, and those of them that a cut dropped.
    fn runs(
        &mut self,
        report: &Prose,
        paragraph: usize,
        picked: impl Fn(usize) -> bool,
    ) -> (Vec<Run>, HashSet<usize>) {
        let range = report.paragraphs[paragraph].1.clone();
        let mut out = Vec::new();
        let mut lost = HashSet::new();
        let mut i = range.start;
        while i < range.end {
            #[cfg(test)]
            crate::work::tick();
            let from = i;
            while i < range.end && picked(i) {
                i += 1;
            }
            if i == from {
                i += 1;
                continue;
            }
            let (run, dropped) = self.run(report, range.start, from..i);
            out.push(run);
            lost.extend(dropped);
        }
        (out, lost)
    }

    /// An earlier wording or form: sentence `s` of the baseline's report `r`.
    fn earlier(&mut self, baseline: &[Prose], r: usize, s: usize) {
        let (text, _, dropped) = joined(&baseline[r].sentences[s..s + 1]);
        self.dropped += dropped;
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
        let unit = Unit {
            id: 0,
            section,
            kind,
            now: self.now,
            earlier: self.earlier,
            gone: self.gone,
            context,
            cut: self.dropped > 0,
        };
        Draft {
            part: PARTS
                .iter()
                .position(|p| *p == (section, in_notes))
                .unwrap_or(REST_OF_NOTES),
            turn,
            chars: unit.sent_chars(),
            dropped: self.dropped,
            unit,
        }
    }
}

/// The baseline's sentences by masked key: (report, sentence), in order, at
/// most `COPIES_MAX` a report.
type Earlier<'a> = HashMap<&'a str, Vec<(usize, usize)>>;

/// Something about a new sentence's items and an older one's, each with its
/// report's calendar.
type ItemTest = fn(&[Item], &Calendar, &[Item], &Calendar) -> bool;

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
        let is_added = |labels: &[Label]| -> Vec<usize> {
            let left = candidates.iter().copied();
            left.filter(|i| labels[*i] == Label::Added).collect()
        };
        for (r, report) in baseline.iter().enumerate() {
            let left = is_added(&labels);
            if left.is_empty() {
                break;
            }
            // Not one that still stands in the new report: it was not
            // replaced.
            let pool: Vec<usize> = (0..report.sentences.len())
                .filter(|i| is_gone[r][*i] && report.section_of(*i) == section)
                .collect();
            reword(new, &left, (r, report), &pool, r == 0, &mut labels);
        }
        // One whose words still stand, however the sentences were split.
        let left = is_added(&labels);
        if !left.is_empty() {
            let mut before = String::new();
            for p in baseline {
                p.write_keys(Some(section), &mut before);
            }
            for i in still_standing(&before, left, new) {
                labels[i] = Label::Same;
            }
        }
    }
    labels
}

/// Rule 4 in a 10-K: which of `left`, sentences of the previous 10-K, a 10-Q
/// between the two already gave the wording the new report has. The new
/// sentence is then `same` and never looks for its earlier wording.
fn reworded_between(new: &Prose, previous: &Prose, labels: &[Label], left: &[usize]) -> Vec<usize> {
    let of_previous: HashSet<&str> = previous
        .sentences
        .iter()
        .flat_map(|s| [s.keyed.key.as_str(), s.keyed.masked.as_str()])
        .collect();
    let is_from_between = |i: &usize| {
        let s = &new.sentences[*i].keyed;
        labels[*i] == Label::Same
            && !of_previous.contains(s.key.as_str())
            && !of_previous.contains(s.masked.as_str())
    };
    let pool: Vec<usize> = (0..labels.len()).filter(is_from_between).collect();
    let mut found = vec![Label::Added; previous.sentences.len()];
    for section in Section::ALL {
        let of = |prose: &Prose, all: &[usize]| -> Vec<usize> {
            let is_here = |i: &usize| prose.section_of(*i) == section;
            all.iter().copied().filter(is_here).collect()
        };
        let (left, pool) = (of(previous, left), of(new, &pool));
        reword(previous, &left, (0, new), &pool, true, &mut found);
    }
    let is_found = |i: &usize| found[*i] != Label::Added;
    left.iter().copied().filter(is_found).collect()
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
        // By paragraph: the sentences it shares.
        let mut shares: HashMap<usize, usize> = HashMap::new();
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
                #[cfg(test)]
                crate::work::tick();
                let p = previous.sentences[*s].paragraph;
                // In order, so a paragraph that has it twice counts once.
                if last == Some(p) || taken[p] || previous.paragraphs[p].0 != *section {
                    continue;
                }
                last = Some(p);
                *shares.entry(p).or_default() += 1;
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

/// How many sentences of the new paragraph `range` each paragraph of the
/// baseline has, by key or masked key: by (report, paragraph).
fn shares(
    new: &Prose,
    range: Range<usize>,
    baseline: &[Prose],
    earlier: &Earlier,
) -> HashMap<(usize, usize), usize> {
    let mut out: HashMap<(usize, usize), usize> = HashMap::new();
    for i in range {
        let copies = earlier.get(new.sentences[i].keyed.masked.as_str());
        let mut last = None;
        for &(r, s) in copies.into_iter().flatten() {
            #[cfg(test)]
            crate::work::tick();
            let at = (r, baseline[r].sentences[s].paragraph);
            // In order, so a paragraph that has it twice counts once.
            if last != Some(at) {
                last = Some(at);
                *out.entry(at).or_default() += 1;
            }
        }
    }
    out
}

/// Rules 3 to 7: every unit, in the order of the reports. `baseline` has the
/// previous report first, then the others, newest first; `elsewhere` is the
/// new report's sections that are not compared.
fn units(
    new: &Prose,
    elsewhere: &Prose,
    baseline: &[Prose],
    like: bool,
    report: Report,
) -> Vec<Draft> {
    let previous = &baseline[0];
    let mut earlier: Earlier = HashMap::new();
    for (r, p) in baseline.iter().enumerate() {
        for (i, s) in p.sentences.iter().enumerate() {
            let copies = earlier.entry(&s.keyed.masked).or_default();
            let is_full = copies.len() >= COPIES_MAX && copies[copies.len() - COPIES_MAX].0 == r;
            if !is_full {
                copies.push((r, i));
            }
        }
    }
    let whole = || new.sentences.iter().chain(&elsewhere.sentences);
    let now_keys: HashSet<&str> = whole().map(|s| s.keyed.key.as_str()).collect();
    let now_masked: HashSet<&str> = whole().map(|s| s.keyed.masked.as_str()).collect();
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
    let left: Vec<usize> = (0..removed.len()).filter(|i| removed[*i]).collect();
    if !left.is_empty() {
        let mut now = String::new();
        new.write_keys(None, &mut now);
        elsewhere.write_keys(None, &mut now);
        for i in still_standing(&now, left, previous) {
            removed[i] = false;
        }
    }
    if report == Report::Annual {
        let left: Vec<usize> = (0..removed.len()).filter(|i| removed[*i]).collect();
        for i in reworded_between(new, previous, &labels, &left) {
            removed[i] = false;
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
            let lost;
            (m.now, lost) = m.runs(new, p, is_changed);
            let mut is_all_light = gone.is_empty();
            let mut is_reworded = false;
            for &i in &changed {
                match labels[i] {
                    Label::Reworded(r, s) => {
                        if !lost.contains(&i) {
                            m.earlier(baseline, r, s);
                        }
                        is_reworded = true;
                        is_all_light &= is_light(new.key(i), baseline[r].key(s));
                    }
                    _ => is_all_light = false,
                }
            }
            if let Some(c) = counterpart {
                m.gone = m.runs(previous, *c, |i| removed[i]).0;
            }
            let kind = if !is_reworded && counterpart.is_none() {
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
        let shares = OnceCell::new();
        // By paragraph of the baseline: its first sentence is this one's,
        // figures and a word or two aside.
        let mut begins_alike: HashMap<(usize, usize), bool> = HashMap::new();
        for i in range.clone().filter(|i| labels[*i] == Label::Figures) {
            if *section == Section::Notes && legal_now.contains(new.key(i)) {
                continue;
            }
            // In the newest report that has it, of those that fit the period:
            // the one whose paragraph shares the most sentences with this one
            // (Tesla gives the same sentence for its regulatory credits and
            // for its energy contracts), then this section first, then the
            // one with the sentence's own dates a report earlier, and one
            // that stands word for word in the new report last. Each is shown
            // once; when none is left, none is.
            let all = &earlier[new.sentences[i].keyed.masked.as_str()];
            let newest = all.first().map(|o| o.0);
            let items = &new.sentences[i].keyed.items;
            let with_items = |test: ItemTest, &(r, o): &(usize, usize)| {
                #[cfg(test)]
                crate::work::tick();
                let then = &baseline[r];
                let old = &then.sentences[o].keyed.items;
                test(items, &new.calendar, old, &then.calendar)
            };
            let mut old: Vec<(usize, usize)> = all
                .iter()
                .copied()
                .filter(|o| Some(o.0) == newest && !shown.contains(o))
                .filter(|o| with_items(is_earlier_form, o))
                .collect();
            let shares =
                shares.get_or_init(|| self::shares(new, range.clone(), baseline, &earlier));
            let paragraph = |&(r, o): &(usize, usize)| (r, baseline[r].sentences[o].paragraph);
            let shared = |o: &(usize, usize)| shares.get(&paragraph(o)).copied().unwrap_or(0);
            // With a date the calendar does not explain, only from the same
            // paragraph: one officer's trading plan ends on another day than
            // another's, and is not that plan moved. The same is one that
            // shares a second sentence or begins alike.
            old.retain(|o| {
                with_items(has_its_dates, o)
                    || shared(o) > 1
                    || *begins_alike.entry(paragraph(o)).or_insert_with(|| {
                        let (r, p) = paragraph(o);
                        let first = baseline[r].paragraphs[p].1.start;
                        let first = &baseline[r].sentences[first].keyed.masked;
                        is_nearly(&new.sentences[range.start].keyed.masked, first)
                    })
            });
            old.sort_by_key(|&(r, o)| {
                let is_here = baseline[r].section_of(o) == *section;
                let stands = now_keys.contains(baseline[r].key(o));
                let has_dates = with_items(has_its_dates, &(r, o));
                (Reverse(shared(&(r, o))), !is_here, !has_dates, stands, o)
            });
            let mut m = Maker::new(new, p);
            let run = m.run(new, range.start, i..i + 1).0;
            m.now.push(run);
            if let Some(&(r, o)) = old.first() {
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
        m.gone = m.runs(previous, p, |i| removed[i]).0;
        out.push(m.draft(Kind::Removed, Turn::Removed));
    }
    out
}

/// Rule 8: the brief's units, numbered, their characters, what did not fit
/// (whole units, and what was cut from a run), and the numbers of the units in the legal part of `notes`.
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
    let mut cut_away: Vec<(Section, usize)> = Vec::new();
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
            if let Some(d) = slot.take() {
                cut_away.push((d.unit.section, d.dropped));
                units.push(Unit { id, ..d.unit });
            }
        }
    }
    let mut left = LeftOut::default();
    for section in Section::ALL {
        let of: Vec<&Draft> = drafts
            .iter()
            .flatten()
            .filter(|d| d.unit.section == section)
            .collect();
        let cut: usize = cut_away
            .iter()
            .filter(|c| c.0 == section)
            .map(|c| c.1)
            .sum();
        let whole: usize = of.iter().map(|d| d.chars + d.dropped).sum();
        let (units, chars) = (of.len() as u32, (whole + cut) as u32);
        if chars == 0 {
            continue;
        }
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
/// `baseline_missing` names each compared section an older report lacks
/// ("accession: section"); the caller adds the reports it could not read.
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
    let baseline_missing = others
        .iter()
        .flat_map(|r| {
            let lacks = compared.iter().filter(|s| r.section(**s).is_none());
            lacks.map(|s| format!("{}: {}", r.facts.accession, s.key()))
        })
        .collect();
    let like_for_like = new.facts.report == previous.facts.report;
    let drafts = units(
        &Prose::of(new, &compared, &annuals),
        &Prose::of(new, &missing, &annuals),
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
        baseline_missing,
        chars: chars as u32,
    };
    (brief, legal_notes)
}

#[cfg(test)]
mod tests;
