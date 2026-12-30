//! A report's document as lines, sections and prose paragraphs (design
//! section 3). No pattern is compiled here beyond those `notice::text` uses:
//! this runs in a message that already spends most of its CPU on them.

use std::collections::HashMap;

use super::brief::Section;
use crate::track::fiscal::Report;
use crate::track::notice;

/// The rules of this file, stored with each read
/// (`tracked_report_reads.rule_version`): a row under another version counts
/// as not tried, so a corrected rule reads the document again.
pub const TEXT_VERSION: &str = "report-text/v1";
/// `mda` and `notes` with fewer characters of prose than this are missing: a
/// pointer to another place is not the section.
pub const SECTION_MIN_CHARS: usize = 2_000;
/// A line shorter than this is not prose.
const PROSE_MIN_CHARS: usize = 40;
/// A prose line that does not end like a sentence is at least this long (or
/// a bullet): shorter ones are headings.
const UNENDED_MIN_CHARS: usize = 120;
/// An item or part heading is at most this long.
const HEADING_MAX_CHARS: usize = 120;
/// A running header or footer is at most this long and stands in the
/// document at least `FURNITURE_MIN_TIMES` times.
const FURNITURE_MAX_CHARS: usize = 120;
const FURNITURE_MIN_TIMES: usize = 3;
/// The share of words (against figures and signs) in a line of prose that
/// ends like a sentence, and in one that does not.
const WORDS_MIN: f64 = 0.55;
const WORDS_MIN_UNENDED: f64 = 0.7;

/// Characters that may close a sentence after its mark.
pub(super) fn is_closer(c: char) -> bool {
    matches!(c, '"' | '\'' | '”' | '’' | ')' | ']')
}

/// The line ends in one of `marks`, closing quotes and brackets aside.
fn ends_in(line: &str, marks: &[char]) -> bool {
    line.trim_end_matches(is_closer).ends_with(marks)
}

/// Closing punctuation: the paragraph (or the item of a list) is complete.
fn is_ended(line: &str) -> bool {
    ends_in(line, &['.', '?', '!', ':', ';'])
}

/// "word", "company’s", "third-party", "(the", "and/or"; not "$1.2", "2026",
/// "—" or "10-Q".
fn is_word(token: &str) -> bool {
    let t = token.trim_matches(|c: char| !c.is_alphanumeric());
    !t.is_empty()
        && t.chars()
            .all(|c| c.is_alphabetic() || matches!(c, '\'' | '’' | '-' | '‑' | '/' | '&' | '.'))
}

/// A line's tokens, counted.
#[derive(Debug, Clone, Copy, PartialEq, Default)]
struct Tokens {
    all: usize,
    /// `is_word`.
    words: usize,
    /// That start in lower case.
    lower: usize,
    is_last_word: bool,
}

impl Tokens {
    fn of(line: &str) -> Tokens {
        let mut out = Tokens::default();
        for t in line.split_whitespace() {
            #[cfg(test)]
            crate::work::tick();
            out.all += 1;
            out.is_last_word = is_word(t);
            out.words += usize::from(out.is_last_word);
            out.lower += usize::from(t.starts_with(char::is_lowercase));
        }
        out
    }

    /// Those of the line with `next` put after it; `one_word` when the first
    /// token of `next` ends the last one here ("third-" and "party"), which is
    /// then a word when both are. So a paragraph made of many lines is not
    /// counted again for each.
    fn join(&mut self, next: &str, one_word: bool) {
        let mut n = Tokens::of(next);
        if let Some(first) = next.split_whitespace().next().filter(|_| one_word) {
            let (before, after) = (self.is_last_word, is_word(first));
            self.words -= usize::from(before);
            n.words -= usize::from(after);
            n.words += usize::from(before && after);
            n.lower -= usize::from(first.starts_with(char::is_lowercase));
            if n.all == 1 {
                n.is_last_word = before && after;
            }
            n.all -= 1;
        }
        self.all += n.all;
        self.words += n.words;
        self.lower += n.lower;
        self.is_last_word = n.is_last_word;
    }

    fn share(&self, of: usize) -> f64 {
        if self.all == 0 {
            0.0
        } else {
            of as f64 / self.all as f64
        }
    }

    fn words_share(&self) -> f64 {
        self.share(self.words)
    }
}

fn at_least(line: &str, chars: usize) -> bool {
    line.chars().nth(chars - 1).is_some()
}

/// A line that reads as sentences, not as a heading or a table row. In full:
///
/// 1. it has at least `PROSE_MIN_CHARS` (40) characters;
/// 2. a line that ends in `.`, `?`, `!`, `:` or `;` (closing quotes and
///    brackets aside) is prose when at least `WORDS_MIN` (55%) of its tokens
///    are words (`is_word`): a sentence that lists three years' amounts is
///    62% words in the reports checked, and no table row there ends so;
/// 3. any other line is prose only when it is a bullet or has at least
///    `UNENDED_MIN_CHARS` (120) characters, its last token is a word (a
///    cash-flow row ends in a figure or "—", a contents line in its page),
///    at least `WORDS_MIN_UNENDED` (70%) of its tokens are words, and at
///    least half of them start in lower case (a table's column heads are in
///    title case).
fn is_prose(line: &str) -> bool {
    at_least(line, PROSE_MIN_CHARS) && is_prose_of(line, &Tokens::of(line))
}

/// `is_prose` for a line of 40 characters and more whose tokens are counted.
fn is_prose_of(line: &str, t: &Tokens) -> bool {
    if is_ended(line) {
        return t.words_share() >= WORDS_MIN;
    }
    (line.starts_with('•') || at_least(line, UNENDED_MIN_CHARS))
        && t.is_last_word
        && t.words_share() >= WORDS_MIN_UNENDED
        && t.share(t.lower) >= 0.5
}

/// A line of digits only.
fn is_page_number(line: &str) -> bool {
    !line.is_empty() && line.bytes().all(|b| b.is_ascii_digit())
}

/// A line that, repeated, is a running header or footer. A heading never is,
/// nor a short answer ("None.", the whole of some items).
fn may_be_furniture(line: &str) -> bool {
    !at_least(line, FURNITURE_MAX_CHARS + 1)
        && Heading::of(line).is_none()
        && (at_least(line, PROSE_MIN_CHARS) || !ends_in(line, &['.', '?', '!']))
}

/// The document's lines (`notice::text`: one a paragraph or table row)
/// without page furniture, a paragraph split by a page break made whole. A
/// line continues the prose line before it, when that one has no closing
/// punctuation, if it starts in lower case, or if furniture stood between
/// the two and it is itself prose and not a bullet.
pub fn lines(html: &str) -> Vec<String> {
    join_lines(&notice::text(html))
}

/// `lines` from text already made.
pub fn join_lines(text: &str) -> Vec<String> {
    let mut times: HashMap<&str, usize> = HashMap::new();
    for l in text.lines().filter(|l| may_be_furniture(l)) {
        *times.entry(l).or_default() += 1;
    }
    let mut out: Vec<String> = Vec::new();
    // The tokens of the last line of `out`, once counted.
    let mut counted: Option<Tokens> = None;
    let mut after_furniture = false;
    for l in text.lines() {
        if is_page_number(l) || times.get(l).is_some_and(|n| *n >= FURNITURE_MIN_TIMES) {
            after_furniture = true;
            continue;
        }
        let is_lower =
            l.starts_with(char::is_lowercase) && Tokens::of(l).words_share() >= WORDS_MIN;
        let is_next = after_furniture && !l.starts_with('•') && is_prose(l);
        after_furniture = false;
        let half = out
            .last_mut()
            .filter(|b| (is_lower || is_next) && is_half(b));
        if let Some(before) = half {
            let t = counted.get_or_insert_with(|| Tokens::of(before));
            if (is_lower && is_split(t)) || (is_next && is_prose_of(before, t)) {
                // "third-" and "party" were one word.
                let one_word = before.ends_with('-');
                if !one_word {
                    before.push(' ');
                }
                before.push_str(l);
                t.join(l, one_word);
                continue;
            }
        }
        out.push(l.to_string());
        counted = None;
    }
    out
}

/// May be the first half of a split paragraph: not ended, and not an item or
/// part heading. Whatever the second half starts with, it is one when it is
/// prose (a title of a few words also has no closing punctuation).
fn is_half(line: &str) -> bool {
    at_least(line, PROSE_MIN_CHARS) && !is_ended(line) && Heading::of(line).is_none()
}

/// Mostly words, enough for a half that goes on in lower case.
fn is_split(t: &Tokens) -> bool {
    t.words_share() >= WORDS_MIN_UNENDED
}

/// A `Part <roman>` or `Item <n>` heading.
#[derive(Debug, Clone, Copy, PartialEq)]
enum Heading {
    /// 1 to 4.
    Part(u8),
    /// The item's number and its letter in upper case, if any.
    Item(u8, Option<u8>),
}

/// `word` and the space after it, in any case, taken off the line.
fn after_word<'a>(line: &'a str, word: &str) -> Option<&'a str> {
    let head = line.get(..word.len())?;
    let rest = &line[word.len()..];
    (head.eq_ignore_ascii_case(word) && rest.starts_with(char::is_whitespace))
        .then(|| rest.trim_start())
}

/// What follows a heading's number: nothing, a mark or a title. A sentence
/// that opens with a cross-reference ("Item 1A of this report", "Part II,
/// Item 7") is not a heading.
fn is_title(rest: &str) -> bool {
    let rest = rest.trim_start();
    rest.chars()
        .next()
        .is_none_or(|c| matches!(c, '.' | ':' | '-' | '–' | '—' | '[') || c.is_uppercase())
}

impl Heading {
    fn of(line: &str) -> Option<Heading> {
        // The first letter settles nearly every line.
        if !line.starts_with(['i', 'I', 'p', 'P']) || at_least(line, HEADING_MAX_CHARS + 1) {
            return None;
        }
        if let Some(rest) = after_word(line, "part") {
            let end = rest
                .find(|c: char| !c.is_ascii_alphabetic())
                .unwrap_or(rest.len());
            let part = ["I", "II", "III", "IV"]
                .iter()
                .position(|r| rest[..end].eq_ignore_ascii_case(r))?;
            return is_title(&rest[end..]).then_some(Heading::Part(part as u8 + 1));
        }
        let rest = after_word(line, "item")?;
        let digits = rest.bytes().take_while(u8::is_ascii_digit).count();
        let number: u8 = rest[..digits].parse().ok()?;
        let rest = &rest[digits..];
        let mut next = rest.bytes();
        let letter = next
            .next()
            .filter(u8::is_ascii_alphabetic)
            .filter(|_| !next.next().is_some_and(|b| b.is_ascii_alphanumeric()));
        let rest = &rest[usize::from(letter.is_some())..];
        is_title(rest).then_some(Heading::Item(
            number,
            letter.map(|b| b.to_ascii_uppercase()),
        ))
    }
}

/// The items that hold a section, the first that has it. A 10-Q numbers its
/// items by part; a 10-K's numbers are its own, so its part is not asked for.
fn items(s: Section, report: Report) -> &'static [(Option<u8>, u8, Option<u8>)] {
    match (report, s) {
        (Report::Quarterly, Section::Mda) => &[(Some(1), 2, None)],
        (Report::Quarterly, Section::Risks) => &[(Some(2), 1, Some(b'A'))],
        (Report::Quarterly, Section::Legal) => &[(Some(2), 1, None)],
        (Report::Quarterly, Section::Controls) => &[(Some(1), 4, None)],
        (Report::Quarterly, Section::Market) => &[(Some(1), 3, None)],
        (Report::Quarterly, Section::Other) => &[(Some(2), 5, None)],
        (Report::Quarterly, Section::Notes) => &[(Some(1), 1, None)],
        (Report::Annual, Section::Mda) => &[(None, 7, None)],
        (Report::Annual, Section::Risks) => &[(None, 1, Some(b'A'))],
        (Report::Annual, Section::Legal) => &[(None, 3, None)],
        (Report::Annual, Section::Controls) => &[(None, 9, Some(b'A'))],
        (Report::Annual, Section::Market) => &[(None, 7, Some(b'A'))],
        (Report::Annual, Section::Other) => &[(None, 9, Some(b'B'))],
        // Item 8 may only point to the statements under Item 15.
        (Report::Annual, Section::Notes) => &[(None, 8, None), (None, 15, None)],
    }
}

/// A report's prose by section.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct Sections {
    /// Each section found with its prose paragraphs, in `Section::ALL`'s
    /// order. One that only says "None." is found, and empty.
    pub found: Vec<(Section, Vec<String>)>,
    pub missing: Vec<Section>,
    /// Characters of prose over all sections (`tracked_report_reads.chars`).
    pub chars: usize,
}

impl Sections {
    /// The document had the shape the rule knows: `mda` and one more section.
    pub fn is_readable(&self) -> bool {
        self.found.len() >= 2 && self.found.iter().any(|(s, _)| *s == Section::Mda)
    }
}

/// Characters of all paragraphs.
pub fn chars(paragraphs: &[String]) -> usize {
    paragraphs.iter().map(|p| p.chars().count()).sum()
}

/// The headings of `lines`: (line, part, heading), in order. One identical to
/// the part or item in force is left out: "PART I" at the top of every page
/// opens nothing.
fn headings(lines: &[String]) -> Vec<(usize, u8, Heading)> {
    let mut out = Vec::new();
    let (mut part, mut item) = (0, None);
    for (i, l) in lines.iter().enumerate() {
        let Some(h) = Heading::of(l) else { continue };
        match h {
            Heading::Part(p) if p == part => continue,
            Heading::Part(p) => (part, item) = (p, None),
            Heading::Item(..) if item == Some(h) => continue,
            Heading::Item(..) => item = Some(h),
        }
        out.push((i, part, h));
    }
    out
}

/// The whole of an item with nothing to say: "None.", "Not applicable.".
fn is_short_answer(line: &str) -> bool {
    let mut words = line
        .split(|c: char| !c.is_alphanumeric())
        .filter(|w| !w.is_empty())
        .map(str::to_ascii_lowercase);
    match words.next().as_deref() {
        Some("none") => true,
        Some("not") => words.next().as_deref() == Some("applicable"),
        Some("n") => words.next().as_deref() == Some("a"),
        _ => false,
    }
}

/// The sections of a report's `lines`: each runs from the last heading of
/// its item (a contents page lists them first) to the next heading. A heading
/// with nothing under it is a contents line, not a section, and one with
/// neither prose nor a short answer under it may be: its section is missing.
pub fn sections(lines: &[String], report: Report) -> Sections {
    let heads = headings(lines);
    let prose = |(in_part, number, letter): (Option<u8>, u8, Option<u8>)| {
        let at = heads.iter().rposition(|(_, p, h)| {
            *h == Heading::Item(number, letter) && in_part.is_none_or(|want| want == *p)
        })?;
        let from = heads[at].0 + 1;
        let to = heads.get(at + 1).map_or(lines.len(), |h| h.0);
        let under = lines.get(from..to)?;
        let prose: Vec<String> = under.iter().filter(|l| is_prose(l)).cloned().collect();
        (!prose.is_empty() || under.iter().any(|l| is_short_answer(l))).then_some(prose)
    };
    let mut out = Sections::default();
    for s in Section::ALL {
        let min = match s {
            Section::Mda | Section::Notes => SECTION_MIN_CHARS,
            _ => 0,
        };
        let hit = items(s, report)
            .iter()
            .filter_map(|item| prose(*item))
            .find(|p| chars(p) >= min);
        match hit {
            Some(p) => {
                out.chars += chars(&p);
                out.found.push((s, p));
            }
            None => out.missing.push(s),
        }
    }
    out
}

/// The lines of a document cut at the read cap, up to its last heading: the
/// section still open at the cut is incomplete and is left without a line,
/// so `sections` reports it missing.
pub fn before_cut(mut lines: Vec<String>) -> Vec<String> {
    let last = headings(&lines).last().map(|h| h.0);
    lines.truncate(last.map_or(0, |i| i + 1));
    lines
}

#[cfg(test)]
mod tests;
