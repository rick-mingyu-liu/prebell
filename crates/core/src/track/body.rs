//! An 8-K's own words, read by code from its plain text (`notice::text`):
//! its item sections, from the first "Item N.NN" heading to the signature,
//! without the exhibit list (Item 9.01) and without a forward-looking
//! statements notice. Kept word for word and shown as the company's
//! statement; nothing is summarised or reworded.

use std::sync::OnceLock;

use regex::Regex;

use super::notice::{clip, is_notice_heading};

/// Characters of an 8-K's item text kept (the four real ones here are 760
/// to 2,800).
pub const BODY_MAX_CHARS: usize = 6000;
/// An 8-K filed longer ago than this is listed without its text.
pub const BODY_DAYS: i64 = 120;

/// What was read: `None` when the document has no item heading, or no
/// item but its exhibit list.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct Body {
    pub text: Option<String>,
    /// The filing's items have more than `text`: it ran past
    /// `BODY_MAX_CHARS` and was cut, or lines between a forward-looking
    /// statements heading and a later item heading were left out.
    pub cut: bool,
}

fn re(p: &str) -> Regex {
    Regex::new(p).expect("valid built-in pattern")
}

/// True for the forms whose text is read.
pub fn is_read(form: &str) -> bool {
    matches!(form, "8-K" | "8-K/A")
}

/// True when EDGAR's item list ("5.02,9.01") names an item with text to
/// read: one other than the exhibit list. A filing with no item listed, or
/// only Item 9.01 (an amendment that adds financial statements), has none.
pub fn has_text(items: &str) -> bool {
    items
        .split(',')
        .map(str::trim)
        .any(|i| !i.is_empty() && i != "9.01")
}

pub fn read(text: &str) -> Body {
    static ITEM: OnceLock<Regex> = OnceLock::new();
    static EXHIBITS: OnceLock<Regex> = OnceLock::new();
    static END: OnceLock<Regex> = OnceLock::new();
    // "Item 5.02. Departure of ...", "Item 8.01 Other Events.", "ITEM 2.03".
    let item = ITEM.get_or_init(|| re(r"(?i)^Item\s+[1-9]\.[0-9]{2}(?:[\s.:]|$)"));
    let exhibits = EXHIBITS.get_or_init(|| re(r"(?i)^Item\s+9\.01(?:[\s.:]|$)"));
    let end = END.get_or_init(|| {
        re(r"(?i)^(?:SIGNATURES?[.:]?$|/s/|Pursuant\s+to\s+the\s+requirements\s+of\s+the\s+(?:Securities\s+)?Exchange\s+Act)")
    });
    let mut lines: Vec<&str> = Vec::new();
    let mut started = false;
    // Inside Item 9.01, or after a forward-looking statements heading: left
    // out until the next item heading.
    let mut skipping = false;
    // Lines left out since a forward-looking statements heading. A notice
    // that closes the items (before the signature or the exhibit list) is
    // boilerplate; one with another item after it sits mid-document, where
    // what it took with it cannot be told from the notice, so the text is
    // marked as not whole.
    let mut after_notice = 0;
    let mut left_out = false;
    for line in text.lines().map(str::trim) {
        if line.is_empty() || line.chars().all(|c| c.is_ascii_digit()) {
            continue;
        }
        if item.is_match(line) {
            started = true;
            left_out |= after_notice > 1 && !exhibits.is_match(line);
            after_notice = 0;
            skipping = exhibits.is_match(line);
        } else if !started {
            continue;
        } else if end.is_match(line) {
            break;
        } else if !skipping && is_notice_heading(line) {
            skipping = true;
            after_notice = 1;
        } else if after_notice > 0 {
            after_notice += 1;
        }
        if !skipping {
            lines.push(line);
        }
    }
    // A heading with nothing under it is not a text.
    if !lines.iter().any(|l| !item.is_match(l)) {
        return Body::default();
    }
    let (text, cut) = clip(lines.into_iter(), BODY_MAX_CHARS);
    Body {
        text,
        cut: cut || left_out,
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use crate::track::notice::text;

    pub(crate) const NVDA_502: &str =
        include_str!("../../tests/fixtures/edgar_track_8k_nvda_502.htm");
    const NVDA_502_EXHIBIT: &str =
        include_str!("../../tests/fixtures/edgar_track_8k_nvda_502_exhibit.htm");
    const SPCX_203: &str = include_str!("../../tests/fixtures/edgar_track_8k_spcx_203.htm");
    const TSLA_801: &str = include_str!("../../tests/fixtures/edgar_track_8k_tsla_801.htm");

    fn body(html: &str) -> Body {
        read(&text(html))
    }

    #[test]
    fn an_items_text_runs_from_its_heading_to_the_signature() {
        let b = body(TSLA_801);
        let t = b.text.unwrap();
        assert!(!b.cut);
        let lines: Vec<&str> = t.lines().collect();
        assert_eq!(lines[0], "Item 8.01 Other Events.");
        assert!(
            lines[1].starts_with("As previously disclosed, the Board of Directors of Tesla, Inc.")
        );
        // Nothing of the cover page before it or the signature block after.
        assert!(!t.contains("Commission File Number"));
        assert!(!t.to_lowercase().contains("signature"));
        assert!(!t.contains("Pursuant to the requirements"));
        // Every line is a line of the document, word for word.
        let all = text(TSLA_801);
        for line in &lines {
            assert!(all.lines().any(|l| l.trim() == *line), "{line}");
        }
    }

    #[test]
    fn the_exhibit_list_is_left_out() {
        let t = body(NVDA_502_EXHIBIT).text.unwrap();
        assert!(t.starts_with("Item 5.02. Departure of Directors or Certain Officers"));
        assert!(
            t.contains("reinstated Jen-Hsun Huang as NVIDIA’s President, Chief Executive Officer")
        );
        assert!(t.ends_with(
            "A copy of the press release announcing the above is attached as Exhibit 99.1 to this Current Report on Form 8-K."
        ));
        assert!(!t.contains("Item 9.01"));
        assert!(!t.contains("Exhibits"));
    }

    #[test]
    fn real_8ks_fit_whole() {
        for (html, start, min) in [
            (NVDA_502, "Item 5.02. Departure of Directors", 2000),
            (
                SPCX_203,
                "Item 2.03. Creation of a Direct Financial Obligation",
                1500,
            ),
        ] {
            let b = body(html);
            let t = b.text.unwrap();
            assert!(t.starts_with(start), "{}", &t[..60]);
            assert!(!b.cut);
            assert!(
                t.chars().count() >= min && t.chars().count() <= BODY_MAX_CHARS,
                "{}",
                t.len()
            );
        }
    }

    #[test]
    fn a_document_without_an_item_gives_nothing() {
        assert_eq!(read("Please see the attached.\nSIGNATURE"), Body::default());
        assert_eq!(read(""), Body::default());
        // A heading and nothing under it.
        assert_eq!(read("Item 8.01 Other Events.\nSIGNATURES"), Body::default());
        // Only the exhibit list.
        assert_eq!(
            read("Item 9.01 Financial Statements and Exhibits.\n(d) Exhibits\nSIGNATURES"),
            Body::default()
        );
    }

    #[test]
    fn only_an_item_with_text_is_worth_a_read() {
        assert!(has_text("5.02"));
        assert!(has_text("2.02,9.01"));
        assert!(has_text("9.01, 8.01"));
        assert!(!has_text("9.01"));
        assert!(!has_text(""));
        assert!(!has_text(" , "));
    }

    #[test]
    fn the_signature_block_is_never_item_text() {
        for end in [
            "SIGNATURES:",
            "Signature.",
            "Pursuant to the requirements of the Exchange Act, the registrant has duly caused",
            "/s/ Jane Doe",
        ] {
            let b = read(&format!(
                "Item 8.01 Other Events.\nWe signed a lease.\n{end}\nJane Doe\nChief Financial Officer"
            ));
            assert_eq!(
                (b.text.as_deref(), b.cut),
                (Some("Item 8.01 Other Events.\nWe signed a lease."), false),
                "{end}"
            );
        }
    }

    #[test]
    fn text_left_out_after_a_forward_looking_notice_is_marked() {
        // What follows the notice under the same item cannot be told from
        // the notice, so it is left out and the text is marked as not whole.
        let b = read(
            "Item 1.01 Entry into a Material Definitive Agreement.\nWe signed.\n\
             Cautionary Note Regarding Forward-Looking Statements\nBoilerplate.\n\
             The agreement also provides for a $5 billion term loan.\n\
             Item 8.01 Other Events.\nMore.\nSIGNATURE",
        );
        assert_eq!(
            b.text.as_deref(),
            Some("Item 1.01 Entry into a Material Definitive Agreement.\nWe signed.\nItem 8.01 Other Events.\nMore.")
        );
        assert!(b.cut);
        // The usual case, a notice that closes the filing, is not a cut:
        // only the boilerplate is left out.
        let b = read(
            "Item 8.01 Other Events.\nWe signed.\nForward-Looking Statements\n\
             This report contains forward-looking statements.\nSIGNATURE",
        );
        assert_eq!(
            (b.text.as_deref(), b.cut),
            (Some("Item 8.01 Other Events.\nWe signed."), false)
        );
        // Nor is one that closes the items before the exhibit list.
        let b = read(
            "Item 7.01 Regulation FD Disclosure.\nWe presented.\nForward-Looking Statements\n\
             This report contains forward-looking statements.\n\
             Item 9.01 Financial Statements and Exhibits.\n(d) Exhibits\nSIGNATURE",
        );
        assert_eq!(
            (b.text.as_deref(), b.cut),
            (
                Some("Item 7.01 Regulation FD Disclosure.\nWe presented."),
                false
            )
        );
    }

    #[test]
    fn several_items_a_notice_and_a_long_text() {
        let t = read(
            "FORM 8-K\nItem 1.01 Entry into a Material Definitive Agreement.\nThe company signed.\n\
             Forward-Looking Statements\nThis report contains forward-looking statements.\n\
             Item 2.03 Creation of a Direct Financial Obligation.\nSee Item 1.01.\n12\n\
             ITEM 9.01. Financial Statements and Exhibits.\n10.1 The agreement\n\
             Pursuant to the requirements of the Securities Exchange Act of 1934, signed.\nItem 8.01 late",
        );
        assert_eq!(
            t.text.as_deref(),
            Some(
                "Item 1.01 Entry into a Material Definitive Agreement.\nThe company signed.\n\
                 Item 2.03 Creation of a Direct Financial Obligation.\nSee Item 1.01."
            )
        );
        // A sentence or a bullet that mentions such statements is not the heading.
        let t = read(
            "Item 8.01 Other Events.\nThis is not a forward-looking statement about anything.\n\
             • updating forward-looking statements in its MD&A\nMore.",
        );
        assert_eq!(t.text.unwrap().lines().count(), 4);
        // Past the cap: whole lines only, and marked cut.
        let line = "The company signed an agreement. ".repeat(20);
        let long = format!(
            "Item 8.01 Other Events.\n{}",
            format!("{}\n", line.trim()).repeat(20)
        );
        let b = read(&long);
        assert!(b.cut);
        let t = b.text.unwrap();
        assert!(t.chars().count() <= BODY_MAX_CHARS);
        assert!(t.lines().skip(1).all(|l| l == line.trim()));
    }

    #[test]
    fn forms_read() {
        assert!(is_read("8-K") && is_read("8-K/A"));
        assert!(!is_read("10-Q") && !is_read("NT 10-Q") && !is_read("DEF 14A"));
    }
}
