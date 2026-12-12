//! A late-filing notice (Form 12b-25, filed as `NT 10-Q` or `NT 10-K`) read
//! by code from its plain text (`text`): the period the late
//! report covers, whether the company says it will file within the
//! extension (Part II's box), whether it expects a significant change in
//! results (Part IV (3)), and its stated reason (Part III), word for word.
//!
//! Whatever is not in a shape these patterns know stays `None`: nothing is
//! guessed. The shapes are checked on five real notices
//! (`tests/fixtures/edgar_track_nt10q_*.htm`).

use std::sync::OnceLock;

use chrono::NaiveDate;
use regex::Regex;

use crate::edgar::html_to_text;

/// Characters of Part III kept at most.
pub const REASON_MAX_CHARS: usize = 6000;
/// The form's own instruction under the Part III heading is at most this
/// long; a longer match is not the instruction and nothing is dropped.
const INSTRUCTION_MAX_CHARS: usize = 400;

/// Bytes of a notice's document read at most (the five real ones here are
/// 23 to 45 KB).
pub const MAX_BYTES: usize = 512 * 1024;

/// Named entities filer software writes that `html_to_text` leaves as
/// written (it decodes numeric ones and the XML five).
const NAMED: &[(&str, &str)] = &[
    ("&ndash;", "–"),
    ("&mdash;", "—"),
    ("&lsquo;", "‘"),
    ("&rsquo;", "’"),
    ("&ldquo;", "“"),
    ("&rdquo;", "”"),
    ("&bull;", "•"),
    ("&middot;", "·"),
    ("&hellip;", "…"),
    ("&sect;", "§"),
    ("&reg;", "®"),
    ("&trade;", "™"),
    ("&copy;", "©"),
];

/// A notice's HTML as plain text, one line per paragraph or table row. A
/// line break in the source is not a line break in the document, so the
/// source's whitespace is collapsed first.
pub fn text(html: &str) -> String {
    let one_line = html.split_whitespace().collect::<Vec<_>>().join(" ");
    let mut out = html_to_text(&one_line);
    for (name, c) in NAMED {
        if out.contains(name) {
            out = out.replace(name, c);
        }
    }
    // A bullet glued to its text ("•NVIDIA did not ...") gets its space.
    if out.contains('•') {
        out = out.replace('•', "• ").replace("•  ", "• ");
    }
    out
}

/// What a notice states.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct Notice {
    pub period_end: Option<NaiveDate>,
    pub seeks_extension: Option<bool>,
    pub change_expected: Option<bool>,
    pub reason: Option<String>,
    /// Part III was longer than `REASON_MAX_CHARS`.
    pub reason_cut: bool,
}

impl Notice {
    /// Nothing was read.
    pub fn is_empty(&self) -> bool {
        self.period_end.is_none()
            && self.seeks_extension.is_none()
            && self.change_expected.is_none()
            && self.reason.is_none()
    }
}

/// The report an `NT` form code says is late (`NT 10-Q` -> `10-Q`).
pub fn late_form(form: &str) -> Option<&str> {
    form.strip_prefix("NT ").filter(|f| !f.is_empty())
}

fn re(p: &str) -> Regex {
    Regex::new(p).expect("valid built-in pattern")
}

/// A checked box, an empty box, and the words beside them.
const CHECKED: &str = r"[☒☑]|\[\s*[xX]\s*\]";
const EMPTY: &str = r"[☐□]|\[\s*\]";

fn month(name: &str) -> Option<u32> {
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
    let n = name.trim_end_matches('.').to_ascii_lowercase();
    if n.len() < 3 {
        return None;
    }
    MONTHS
        .iter()
        .position(|m| {
            *m == n || (n.len() == 3 && m.starts_with(&n)) || (n == "sept" && *m == "september")
        })
        .map(|i| i as u32 + 1)
}

/// "For Period Ended: October 25, 2026" (or 10/25/2026).
fn period_end(head: &str) -> Option<NaiveDate> {
    static WORDS: OnceLock<Regex> = OnceLock::new();
    static DIGITS: OnceLock<Regex> = OnceLock::new();
    let words = WORDS.get_or_init(|| {
        re(r"(?i)For\s+(?:the\s+)?Period\s+Ended\s*:?\s*([A-Za-z]{3,9}\.?)\s+(\d{1,2})\s*,\s*(\d{4})")
    });
    let digits = DIGITS.get_or_init(|| {
        re(r"(?i)For\s+(?:the\s+)?Period\s+Ended\s*:?\s*(\d{1,2})/(\d{1,2})/(\d{4})\b")
    });
    if let Some(c) = words.captures(head) {
        return NaiveDate::from_ymd_opt(c[3].parse().ok()?, month(&c[1])?, c[2].parse().ok()?);
    }
    let c = digits.captures(head)?;
    NaiveDate::from_ymd_opt(c[3].parse().ok()?, c[1].parse().ok()?, c[2].parse().ok()?)
}

/// Part II has one box for (a), (b) and (c) together.
fn seeks_extension(part2: &str) -> Option<bool> {
    static C: OnceLock<Regex> = OnceLock::new();
    static E: OnceLock<Regex> = OnceLock::new();
    if C.get_or_init(|| re(CHECKED)).is_match(part2) {
        Some(true)
    } else if E.get_or_init(|| re(EMPTY)).is_match(part2) {
        Some(false)
    } else {
        None
    }
}

#[derive(Debug, Clone, Copy, PartialEq)]
enum Tok {
    Checked,
    Empty,
    Yes,
    No,
}

/// Part IV (3): the Yes and No boxes after the question, in either layout
/// ("Yes ☒ No ☐" or "☒ Yes ☐ No"). Exactly one must be checked.
fn change_expected(part4: &str) -> Option<bool> {
    static Q: OnceLock<Regex> = OnceLock::new();
    static T: OnceLock<Regex> = OnceLock::new();
    let q = Q.get_or_init(|| re(r"(?i)\(\s*3\s*\)\s*Is\s+it\s+anticipated"));
    let t = T.get_or_init(|| {
        re(&format!(
            r"(?P<c>{CHECKED})|(?P<e>{EMPTY})|(?P<y>\bYes\b)|(?P<n>\bNo\b)"
        ))
    });
    let after = &part4[q.find(part4)?.end()..];
    let toks: Vec<Tok> = t
        .captures_iter(after)
        .take(4)
        .map(|c| {
            if c.name("c").is_some() {
                Tok::Checked
            } else if c.name("e").is_some() {
                Tok::Empty
            } else if c.name("y").is_some() {
                Tok::Yes
            } else {
                Tok::No
            }
        })
        .collect();
    let (yes, no) = match toks[..] {
        [Tok::Yes, a, Tok::No, b] | [a, Tok::Yes, b, Tok::No] => (a, b),
        _ => return None,
    };
    match (yes, no) {
        (Tok::Checked, Tok::Empty) => Some(true),
        (Tok::Empty, Tok::Checked) => Some(false),
        _ => None,
    }
}

/// Part III without the form's instruction and without the forward-looking
/// statements notice, at most `REASON_MAX_CHARS` characters of whole lines.
fn reason(part3: &str) -> (Option<String>, bool) {
    static INSTR: OnceLock<Regex> = OnceLock::new();
    static NOTICE: OnceLock<Regex> = OnceLock::new();
    let instr = INSTR.get_or_init(|| {
        re(r"(?is)^\s*State\s+below\s+in\s+reasonable\s+detail.*?period\.?(?:\s*\(Attach\s+extra\s+sheets\s+if\s+needed\.?\))?")
    });
    let notice = NOTICE.get_or_init(|| re(r"(?i)forward[-\s]looking\s+statements?"));
    let body = match instr.find(part3) {
        Some(m) if m.as_str().chars().count() <= INSTRUCTION_MAX_CHARS => &part3[m.end()..],
        _ => part3,
    };
    let mut lines: Vec<&str> = Vec::new();
    for line in body.lines().map(str::trim) {
        if line.is_empty() || line.chars().all(|c| c.is_ascii_digit()) {
            continue;
        }
        // A heading such as "Cautionary Notice Regarding Forward-Looking
        // Statements": the boilerplate after it is not the reason.
        if line.chars().count() <= 120 && !line.ends_with('.') && notice.is_match(line) {
            break;
        }
        lines.push(line);
    }
    clip(lines.into_iter(), REASON_MAX_CHARS)
}

/// The lines joined by `\n`, whole lines only, at most `max` characters;
/// `true` when lines were left out. A first line longer than `max` gives
/// its whole sentences.
pub(crate) fn clip<'a>(lines: impl Iterator<Item = &'a str>, max: usize) -> (Option<String>, bool) {
    let mut out = String::new();
    let mut cut = false;
    for line in lines {
        let extra = line.chars().count() + usize::from(!out.is_empty());
        if out.chars().count() + extra > max {
            cut = true;
            if out.is_empty() {
                let head: String = line.chars().take(max).collect();
                if let Some(end) = head.rfind(". ") {
                    out.push_str(&head[..=end]);
                }
            }
            break;
        }
        if !out.is_empty() {
            out.push('\n');
        }
        out.push_str(line);
    }
    if out.is_empty() {
        (None, false)
    } else {
        (Some(out), cut)
    }
}

/// Reads a notice's plain text. A document that does not name Form 12b-25,
/// or lacks a part, leaves that part's fields `None`.
pub fn read(text: &str) -> Notice {
    static P2: OnceLock<Regex> = OnceLock::new();
    static P3: OnceLock<Regex> = OnceLock::new();
    static P4: OnceLock<Regex> = OnceLock::new();
    static FORM: OnceLock<Regex> = OnceLock::new();
    let dash = r"\s*[-–—:.]*\s*";
    let p2 = P2.get_or_init(|| re(&format!(r"(?i)PART\s+II{dash}RULES?\s+12b-25")));
    let p3 = P3.get_or_init(|| re(&format!(r"(?i)PART\s+III{dash}NARRATIVE")));
    let p4 = P4.get_or_init(|| re(&format!(r"(?i)PART\s+IV{dash}OTHER\s+INFORMATION")));
    let form = FORM.get_or_init(|| re(r"(?i)\b12b-25\b"));
    if !form.is_match(text) {
        return Notice::default();
    }
    let (m2, m3, m4) = (p2.find(text), p3.find(text), p4.find(text));
    let mut out = Notice::default();
    // The period is in the form's head, before Part II (or III).
    let head_end = m2.or(m3).map_or(text.len(), |m| m.start());
    out.period_end = period_end(&text[..head_end]);
    if let (Some(a), Some(b)) = (m2, m3) {
        if a.end() <= b.start() {
            out.seeks_extension = seeks_extension(&text[a.end()..b.start()]);
        }
    }
    if let (Some(a), Some(b)) = (m3, m4) {
        if a.end() <= b.start() {
            (out.reason, out.reason_cut) = reason(&text[a.end()..b.start()]);
        }
    }
    if let Some(a) = m4 {
        out.change_expected = change_expected(&text[a.end()..]);
    }
    out
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    pub(crate) const NVDA: &str = include_str!("../../tests/fixtures/edgar_track_nt10q_nvda.htm");
    const CARMART: &str = include_str!("../../tests/fixtures/edgar_track_nt10q_carmart.htm");
    const MAGMAGNA: &str = include_str!("../../tests/fixtures/edgar_track_nt10q_magmagna.htm");
    const OCEAN: &str = include_str!("../../tests/fixtures/edgar_track_nt10q_oceanpower.htm");
    const HUCKLEBERRY: &str =
        include_str!("../../tests/fixtures/edgar_track_nt10q_huckleberry.htm");

    fn d(s: &str) -> Option<NaiveDate> {
        Some(s.parse().unwrap())
    }
    fn notice(html: &str) -> Notice {
        read(&text(html))
    }

    #[test]
    fn nvidias_notice_of_2026_12_04() {
        let n = notice(NVDA);
        assert_eq!(n.period_end, d("2026-10-25"));
        assert_eq!(n.seeks_extension, Some(true));
        assert_eq!(n.change_expected, Some(true));
        let reason = n.reason.unwrap();
        assert!(
            reason.starts_with(
                "NVIDIA Corporation, or NVIDIA, is unable to file its Quarterly Report on Form 10-Q \
                 for the quarterly period ended October 25, 2026, by the prescribed due date"
            ),
            "{reason}"
        );
        // The form's instruction and the forward-looking notice are not the reason.
        assert!(!reason.contains("State below in reasonable detail"));
        assert!(!reason.contains("Forward-Looking Statements"));
        assert!(!reason.contains("safe harbor"));
        // Whole lines of the filing, each found in its text word for word.
        let all = text(NVDA);
        for line in reason.lines() {
            assert!(all.lines().any(|l| l == line), "{line}");
        }
        // All of Part III fits: 19 paragraphs and bullets, to its last sentence.
        assert!(!n.reason_cut);
        assert_eq!(reason.lines().count(), 19);
        assert!(reason.chars().count() > 4000 && reason.chars().count() <= REASON_MAX_CHARS);
        assert!(reason.contains("commenced an independent investigation"));
        assert!(reason
            .contains("• NVIDIA did not design and maintain an effective control environment"));
        assert!(reason.ends_with("and intends to file its Form 10-Q within the extension period."));
    }

    #[test]
    fn a_box_left_empty_is_no_extension() {
        // America's Car-Mart, filed during its chapter 11 case: Part II's
        // box is empty, and it expects a significant change.
        let n = notice(CARMART);
        assert_eq!(n.period_end, d("2026-10-31"));
        assert_eq!(n.seeks_extension, Some(false));
        assert_eq!(n.change_expected, Some(true));
        let reason = n.reason.unwrap();
        assert!(
            reason.starts_with("America’s Car-Mart, Inc. (the “Company”) is unable to file"),
            "{reason}"
        );
    }

    #[test]
    fn boxes_before_and_after_their_words() {
        // Mag Magna: "Yes ☐ No ☒" under (3), the box on its own line in Part II.
        let n = notice(MAGMAGNA);
        assert_eq!(n.period_end, d("2026-10-31"));
        assert_eq!(n.seeks_extension, Some(true));
        assert_eq!(n.change_expected, Some(false));
        let reason = n.reason.unwrap();
        assert!(reason.starts_with("Registrant’s Form 10-Q"), "{reason}");
        assert!(!n.reason_cut);
        // Huckleberry.ai: "☒ Yes ☐ No".
        let n = notice(HUCKLEBERRY);
        assert_eq!(n.period_end, d("2026-10-31"));
        assert_eq!(n.seeks_extension, Some(true));
        assert_eq!(n.change_expected, Some(true));
        assert!(n
            .reason
            .unwrap()
            .starts_with("Huckleberry.ai, Inc. (formerly known as Domo, Inc.)"));
    }

    #[test]
    fn headings_broken_across_lines() {
        // Ocean Power Technologies: "PART\nII &mdash; RULES", "For\nPeriod
        // Ended:", and a paragraph broken over several source lines.
        let n = notice(OCEAN);
        assert_eq!(n.period_end, d("2026-10-31"));
        assert_eq!(n.seeks_extension, Some(true));
        assert!(n.change_expected.is_some());
        assert_eq!(
            n.reason.as_deref(),
            Some(
                "The Registrant’s Quarterly Report on Form 10-Q for the quarter ended October 31, \
                 2026 (the “10-Q”) cannot be filed within the prescribed period without unreasonable \
                 effort or expense because management requires additional time to compile and verify \
                 the data required to be included in the 10-Q. The 10-Q will be filed no later than \
                 the fifth calendar day following the prescribed due date."
            )
        );
        assert!(!n.reason_cut);
    }

    #[test]
    fn nothing_is_guessed() {
        assert!(read("").is_empty());
        // Not a Form 12b-25 at all.
        assert!(read("PART III - NARRATIVE\nWe are late.\nPART IV - OTHER INFORMATION").is_empty());
        // A 12b-25 with no boxes and no date: only the reason is read.
        let n = read(
            "FORM 12b-25\nFor Period Ended: soon\nPART II - RULES 12b-25(b) AND (c)\n(a) text\n\
             PART III - NARRATIVE\nState below in reasonable detail why the report could not be \
             filed within the prescribed time period.\nThe audit is not finished.\n3\n\
             PART IV - OTHER INFORMATION\n(3) Is it anticipated that any significant change \
             will be reflected? Yes No",
        );
        assert_eq!(n.period_end, None);
        assert_eq!(n.seeks_extension, None);
        assert_eq!(n.change_expected, None);
        assert_eq!(n.reason.as_deref(), Some("The audit is not finished."));
        assert!(!n.is_empty());
        // Both boxes checked, or neither: no answer.
        for boxes in ["Yes ☒ No ☒", "☐ Yes ☐ No", "Yes ☒"] {
            let n = read(&format!(
                "Form 12b-25\nPART IV - OTHER INFORMATION\n(3) Is it anticipated that x? {boxes}"
            ));
            assert_eq!(n.change_expected, None, "{boxes}");
        }
    }

    #[test]
    fn dates_in_other_shapes() {
        let at = |s: &str| read(&format!("Form 12b-25\n{s}\nPART III - NARRATIVE")).period_end;
        assert_eq!(at("For Period Ended: Sept. 30, 2026"), d("2026-09-30"));
        assert_eq!(at("For the Period Ended: Dec 31, 2026"), d("2026-12-31"));
        assert_eq!(at("For Period Ended 12/31/2026"), d("2026-12-31"));
        assert_eq!(at("For Period Ended: February 30, 2026"), None);
        assert_eq!(at("For Period Ended: Octember 3, 2026"), None);
    }

    #[test]
    fn a_long_reason_is_cut_at_a_line_end() {
        let line = "The company needs more time to finish its financial statements. ".repeat(20);
        let line = line.trim();
        let part3: String = (0..10).map(|_| format!("{line}\n")).collect();
        let n = read(&format!(
            "Form 12b-25\nPART III - NARRATIVE\n{part3}PART IV - OTHER INFORMATION"
        ));
        let reason = n.reason.unwrap();
        assert!(n.reason_cut);
        assert!(reason.chars().count() <= REASON_MAX_CHARS);
        assert!(reason.lines().all(|l| l == line));
        assert_eq!(reason.lines().count(), 4);
        // One line longer than the cap: its whole sentences.
        let one = "A sentence of words that says very little. ".repeat(200);
        let n = read(&format!(
            "Form 12b-25\nPART III - NARRATIVE\n{}\nPART IV - OTHER INFORMATION",
            one.trim()
        ));
        let reason = n.reason.unwrap();
        assert!(n.reason_cut);
        assert!(reason.ends_with("very little."));
        assert!(reason.chars().count() <= REASON_MAX_CHARS);
    }

    #[test]
    fn the_late_report_is_the_form_codes() {
        assert_eq!(late_form("NT 10-Q"), Some("10-Q"));
        assert_eq!(late_form("NT 10-K"), Some("10-K"));
        assert_eq!(late_form("10-Q"), None);
    }
}
