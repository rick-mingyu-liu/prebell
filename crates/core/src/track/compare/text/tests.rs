//! The `compare_lines_*` fixtures are lines of real reports as `notice::text`
//! gives them, before the joining rule. `D` is the folder with the documents
//! as EDGAR serves them:
//!
//! ```text
//! compare-brief --lines 10-K=$D/NVDA-10-K-2026-01-25.htm 44-70 93-95 \
//!   228-231 504-507 518-524 560-580 757-800 831-858 1814-1816
//! compare-brief --lines 10-Q=$D/NVDA-10-Q-2026-10-25.htm 36-52 70-73 \
//!   755-775 955-1006 1169-1175
//! compare-brief --lines 10-Q=$D/TSLA-10-Q-2026-09-30.htm 36-54 61-64 \
//!   701-715 850-884
//! compare-brief --lines 10-K=$D/META-10-K-2025-12-31.htm 624-640 1944-1966
//! ```

use super::*;

const NVDA_10K: &str =
    include_str!("../../../../tests/fixtures/compare_lines_nvda_10k_20260125.txt");
const NVDA_10Q: &str =
    include_str!("../../../../tests/fixtures/compare_lines_nvda_10q_20261025.txt");
const TSLA_10Q: &str =
    include_str!("../../../../tests/fixtures/compare_lines_tsla_10q_20260930.txt");
const META_10K: &str =
    include_str!("../../../../tests/fixtures/compare_lines_meta_10k_20251231.txt");

fn of(s: &Sections, section: Section) -> Option<&[String]> {
    s.found
        .iter()
        .find(|(k, _)| *k == section)
        .map(|(_, p)| p.as_slice())
}

/// The one line that holds `part`.
fn line<'a>(lines: &'a [String], part: &str) -> &'a str {
    let hits: Vec<&String> = lines.iter().filter(|l| l.contains(part)).collect();
    assert_eq!(hits.len(), 1, "{part}");
    hits[0]
}

/// Nvidia's Item 8 is one line of 154 characters that points to the
/// statements under Item 15.
#[test]
fn an_annual_report_s_notes_are_read_from_item_15_when_item_8_is_a_pointer() {
    let lines = join_lines(NVDA_10K);
    let s = sections(&lines, Report::Annual);
    assert_eq!(s.missing, []);
    let notes = of(&s, Section::Notes).unwrap();
    // The auditor's report; not the lists of statements and exhibits before
    // it, whose lines end in a page number, and not its headings.
    assert_eq!(notes.len(), 6);
    assert!(notes[0].starts_with("We have audited the accompanying consolidated balance sheets"));
    assert!(notes[5].starts_with("A company’s internal control over financial reporting is a"));

    // Without Item 15 the pointer is no section.
    let at = lines.iter().rposition(|l| l.starts_with("Item 15."));
    let s = sections(&lines[..at.unwrap()], Report::Annual);
    assert_eq!(s.missing, [Section::Notes]);
    assert!(s.is_readable());
}

/// The contents page lists every item first, with its page number.
#[test]
fn a_section_starts_at_the_last_heading_of_its_item() {
    let s = sections(&join_lines(NVDA_10K), Report::Annual);
    let legal = of(&s, Section::Legal).unwrap();
    assert_eq!(legal.len(), 1);
    assert!(legal[0].starts_with("Please see Note 12 of the Notes to the Consolidated"));
    let risks = of(&s, Section::Risks).unwrap();
    assert_eq!(risks.len(), 1);
    assert!(risks[0].starts_with("The following risk factors should be considered"));
    // The rows of the trading plans' table are not prose, its note is.
    let other = of(&s, Section::Other).unwrap();
    assert_eq!(other.len(), 2);
    assert!(other[0].ends_with("or a Rule 10b5-1 Trading Arrangement:"));
    assert!(other[1].starts_with("*Estimated assuming our closing stock price"));
    let total: usize = s.found.iter().map(|(_, p)| chars(p)).sum();
    assert_eq!(s.chars, total);
}

/// Tesla's "Risk Factors" and "Legal Proceedings" are one line each. A 10-Q
/// has an Item 1 in both of its parts.
#[test]
fn a_one_line_pointer_is_a_section_but_not_for_the_statements() {
    let s = sections(&join_lines(TSLA_10Q), Report::Quarterly);
    let risks = of(&s, Section::Risks).unwrap();
    assert_eq!(risks.len(), 1);
    assert!(risks[0].starts_with("Our operations and financial results are subject to"));
    let legal = of(&s, Section::Legal).unwrap();
    assert_eq!(legal.len(), 1);
    assert!(legal[0].starts_with("For a description of our material pending legal proceedings"));
    assert_eq!(of(&s, Section::Market).unwrap().len(), 3);
    assert_eq!(of(&s, Section::Controls).unwrap().len(), 3);
    assert_eq!(of(&s, Section::Other).unwrap().len(), 2);
    // The excerpt has the first three lines of Part I, Item 1.
    assert_eq!(s.missing, [Section::Notes]);
}

#[test]
fn an_item_answered_with_none_is_found_and_empty() {
    let lines: Vec<String> = ["ITEM 5. OTHER INFORMATION", "None.", "ITEM 6. EXHIBITS"]
        .map(String::from)
        .into();
    let part: Vec<String> = std::iter::once("PART II. OTHER INFORMATION".to_string())
        .chain(lines.clone())
        .collect();
    let s = sections(&part, Report::Quarterly);
    assert_eq!(s.found, [(Section::Other, Vec::new())]);
    // Outside its part it is another item, and a heading with nothing under
    // it is a line of the contents.
    assert_eq!(sections(&lines, Report::Quarterly).found, []);
    assert_eq!(sections(&part[..2], Report::Quarterly).found, []);
}

#[test]
fn a_document_of_another_shape_is_not_readable() {
    let without_mda: Vec<String> = join_lines(NVDA_10K)
        .into_iter()
        .filter(|l| !l.starts_with("Item 7."))
        .collect();
    let s = sections(&without_mda, Report::Annual);
    assert_eq!(s.missing, [Section::Mda]);
    assert!(!s.is_readable());
    assert!(!sections(&[], Report::Annual).is_readable());
}

/// The first half ends in "and by" or "our"; the page's number, and in a
/// 10-K "Table of Contents", stand between the halves.
#[test]
fn a_paragraph_split_by_a_page_break_is_made_whole() {
    let q = join_lines(NVDA_10Q);
    let investigation = line(&q, "On November 8, 2026, our Board of Directors commenced");
    assert!(investigation.contains(
        "related to relationships with our employees, and by Ajay K. Puri, our former \
         Executive Vice President, Worldwide Field Operations"
    ));
    assert!(investigation.ends_with("violations of export control rules."));
    // A bullet after a page break is an item of its own.
    assert!(q
        .iter()
        .any(|l| l.starts_with("• Reinforce, through additional training")));

    let k = join_lines(NVDA_10K);
    assert!(line(&k, "Our management is responsible for establishing")
        .contains("with the participation of our management, including our Chief Executive"));

    let m = join_lines(META_10K);
    assert!(line(&m, "In some instances, particularly with novel legal")
        .contains("While we have identified below certain matters that we believe to be material"));
    assert!(
        line(&m, "On November 29, 2023, we separately filed a complaint")
            .contains("the FTC filed an opposition to our motion for preliminary injunction")
    );
    for lines in [q, k, m] {
        assert!(!lines
            .iter()
            .any(|l| l == "Table of Contents" || is_page_number(l)));
    }
}

/// A running header is dropped wherever it stands, a heading and a short
/// answer never.
#[test]
fn page_furniture_is_a_short_line_that_comes_three_times() {
    let header = "Notes to Condensed Consolidated Financial Statements (Continued)";
    let page =
        |n: usize| format!("{header}\nItem 9B. Other Information\nNone.\nNote {n} - Leases\n{n}\n");
    let twice = join_lines(&(page(1) + &page(2)));
    assert_eq!(twice.iter().filter(|l| *l == header).count(), 2);
    assert_eq!(
        join_lines(&(page(1) + &page(2) + &page(3))),
        [
            "Item 9B. Other Information",
            "None.",
            "Note 1 - Leases",
            "Item 9B. Other Information",
            "None.",
            "Note 2 - Leases",
            "Item 9B. Other Information",
            "None.",
            "Note 3 - Leases",
        ]
    );
}

#[test]
fn a_heading_or_a_table_row_takes_no_continuation() {
    let sentence = "The remaining amount of these commitments is due in the next fiscal year.";
    for before in [
        "Changes in Internal Control over Financial Reporting",
        "Net cash provided by operating activities 50,344 27,414 119,000 66,500",
        "Item 7A. Quantitative and Qualitative Disclosures About Market Risk",
    ] {
        let text = format!("{before}\n39\n{sentence}");
        assert_eq!(join_lines(&text), [before, sentence]);
    }
}

#[test]
fn lines_reads_a_document_s_html() {
    let html = "<html><body><p>We may at times not be able to supply the third-</p><div>12</div>\
                <p>party products that our customers ask for.</p></body></html>";
    assert_eq!(
        lines(html),
        ["We may at times not be able to supply the third-party products that our customers ask for."]
    );
}

#[test]
fn a_heading_is_not_a_sentence_about_an_item() {
    let item = |n, letter| Some(Heading::Item(n, letter));
    for (line, heading) in [
        ("Item 1A. Risk Factors", item(1, Some(b'A'))),
        ("ITEM 1A. RISK FACTORS", item(1, Some(b'A'))),
        ("Item 1B.Unresolved Staff Comments", item(1, Some(b'B'))),
        ("Item 1C Cybersecurity 32", item(1, Some(b'C'))),
        ("Item 6. [Reserved]", item(6, None)),
        ("Item 7", item(7, None)),
        ("Part II. Other Information", Some(Heading::Part(2))),
        ("PART IV", Some(Heading::Part(4))),
        ("Item 1A of this report lists the risks we know of.", None),
        (
            "Part II, Item 7 of our annual report has more on this.",
            None,
        ),
        ("Items 1 and 2 are combined.", None),
        ("Part of our supply comes from one source.", None),
        ("Partners", None),
        ("Item", None),
    ] {
        assert_eq!(Heading::of(line), heading, "{line}");
    }
}

#[test]
fn prose_is_sentences_and_not_table_rows() {
    for line in [
        "None of the directors adopted a trading plan.",
        "Revenue was $96.2 billion, up 106% from a year ago and up 18% sequentially.",
        "• impairments of our long-lived assets or goodwill",
    ] {
        assert!(is_prose(line), "{line}");
    }
    for line in [
        "None.",
        "Changes in Internal Control over Financial Reporting",
        "Total cost of revenues 21,456 18,402 60,113 52,871",
        "John O. Dabiri Director Adoption 12/10/2025 3,984* 12/7/2026",
        // A contents line, and a long row of column heads.
        "Consolidated Statements of Income for the years ended January 25, 2026, \
         January 26, 2025, and January 28, 2024 51",
        "Name and Title of Director or Officer Action Taken and Date Total Number of Shares \
         of Common Stock Covered by the Plan Expiration Date",
    ] {
        assert!(!is_prose(line), "{line}");
    }
}

/// Lines of the real documents (Nvidia's and Meta's 10-K, Tesla's 10-Q).
#[test]
fn table_rows_are_dropped_and_sentences_full_of_figures_are_kept() {
    for row in [
        "Net cash provided by operating activities $102,718 $64,089",
        "Net cash provided by operating activities $115,800 $91,328 $71,113",
        "Purchases of property and equipment excluding finance leases, net of sales (13,014) (6,134)",
        "Change in unrealized gain (loss) on available-for-sale investments and other, net of tax \
         675 471 757",
        "Total liabilities and shareholders' equity $206,803 $111,601",
        "Accounts payable, accrued and other liabilities 7,332 2,979",
        "Compute & Networking $193,479 $116,193 $77,286 67%",
        "Reality Labs (19,193) (17,729) (16,120) (8) % (10) %",
        "Stock-based compensation — — 3,568 — — 3,568",
    ] {
        assert!(!is_prose(row), "{row}");
    }
    for sentence in [
        "(1)Dividend per share was $2.10 and $2.00 for the years ended December 31, 2025 and \
         2024, respectively.",
        "(1)United States revenue was $74.78 billion, $59.73 billion, and $49.78 billion for the \
         years ended December 31, 2025, 2024, and 2023, respectively.",
        "During the years ended December 31, 2025, 2024, and 2023, total impairment losses for \
         property and equipment were $237 million, $288 million and $738 million, respectively.",
    ] {
        assert!(is_prose(sentence), "{sentence}");
    }
}

/// The section still open where the document was cut is missing, not short.
#[test]
fn a_cut_document_loses_its_last_section_only() {
    let lines = join_lines(TSLA_10Q);
    let at = |part: &str| lines.iter().position(|l| l.contains(part)).unwrap();
    // Cut inside Item 3 of Part I.
    let cut = lines[..=at("We have also experienced, and will continue to")].to_vec();
    let s = sections(&before_cut(cut), Report::Quarterly);
    assert_eq!(s.found.len(), 1);
    assert_eq!(s.found[0].0, Section::Mda);
    assert_eq!(
        of(&s, Section::Mda),
        of(&sections(&lines, Report::Quarterly), Section::Mda)
    );
    assert_eq!(before_cut(vec!["No heading at all.".into()]), [""; 0]);
}

/// The contents page's heading must not stand in for one of the body that is
/// not recognised.
#[test]
fn a_section_with_neither_prose_nor_an_answer_is_missing() {
    let of = |body: &[&str]| {
        let lines = [
            "PART II. OTHER INFORMATION",
            "Item 1.",
            "Legal Proceedings",
            "Item 1A.",
        ]
        .iter()
        .chain(body)
        .map(|l| l.to_string())
        .collect::<Vec<_>>();
        sections(&lines, Report::Quarterly)
    };
    let suit = "The plaintiffs filed a complaint against us in the district court this year.";
    let s = of(&["Legal Proceedings (Item 1)", suit]);
    assert!(s.missing.contains(&Section::Legal));
    let answers = ["None.", "Not applicable.", "NOT APPLICABLE", "N/A"];
    for answer in answers {
        let s = of(&["Item 1. Legal Proceedings", answer, "Item 5. Other"]);
        assert_eq!(s.found, [(Section::Legal, Vec::new())], "{answer}");
    }
}

/// "PART I" and the item's heading again at the top of each page.
#[test]
fn a_running_heading_does_not_cut_its_section() {
    let (a, b) = (
        "Our sales grew this year because we opened a number of new stores.",
        "Our costs grew more slowly than our sales did in the same period.",
    );
    let lines: Vec<String> = [
        "PART II",
        "Item 1A. Risk Factors",
        a,
        "PART II",
        "Item 1A. Risk Factors",
        b,
        "Item 5. Other Information",
        "None.",
    ]
    .map(String::from)
    .into();
    let s = sections(&lines, Report::Quarterly);
    assert_eq!(of(&s, Section::Risks).unwrap(), [a, b]);
    // Nor is what stands before it lost when the document is cut there.
    let cut = before_cut(lines[..6].to_vec());
    assert_eq!(cut, lines[..2]);
}

/// A paragraph over many lines: 16 times as many take about 16 times as long;
/// work that grows with the square takes 256.
#[test]
fn a_paragraph_of_many_lines_is_joined_in_one_go() {
    let time = |lines: usize| {
        let text = "and then the company went on to say more of the same things\n".to_string();
        let text: String = (0..lines).map(|i| text.replace("more", &word(i))).collect();
        let run = || {
            let from = std::time::Instant::now();
            assert_eq!(join_lines(&text).len(), 1);
            from.elapsed()
        };
        (0..5).map(|_| run()).min().unwrap()
    };
    let (a, b) = (time(500), time(8_000));
    assert!(b < a * 64, "lines: {a:?}, then {b:?}");
}

/// A word of its own for each number.
fn word(i: usize) -> String {
    let letter = |i: usize| char::from(b'a' + (i % 26) as u8);
    [letter(i), letter(i / 26), letter(i / 676)]
        .iter()
        .collect()
}

/// Counting on gives what counting the whole gives.
#[test]
fn tokens_are_counted_on_as_a_line_grows() {
    for (a, b, one_word) in [
        ("the net sales of", "all 12 stores", false),
        ("claims by a third-", "party or 2 others", true),
        ("claims by a third-", "party", true),
        ("claims by a third-", "2026", true),
        ("sales of 2,000-", "odd stores", true),
    ] {
        let mut t = Tokens::of(a);
        t.join(b, one_word);
        let whole = format!("{a}{}{b}", if one_word { "" } else { " " });
        assert_eq!(t, Tokens::of(&whole), "{whole}");
    }
}
