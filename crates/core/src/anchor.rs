//! Proves an LLM-proposed reason is anchored in the fetched article text.

use crate::facts::{quote_numbers, NewsReason};
use crate::numbers::{check, Lang};

const MIN_QUOTE_CHARS: usize = 20;

fn decode_entity(name: &str) -> Option<char> {
    match name {
        "amp" => Some('&'),
        "lt" => Some('<'),
        "gt" => Some('>'),
        "quot" => Some('"'),
        "apos" => Some('\''),
        "nbsp" => Some('\u{a0}'),
        _ => {
            let num = name.strip_prefix('#')?;
            let code = match num.strip_prefix(['x', 'X']) {
                Some(h) => u32::from_str_radix(h, 16).ok()?,
                None => num.parse().ok()?,
            };
            char::from_u32(code)
        }
    }
}

/// Decodes HTML entities (`&amp;`, `&#8217;`, `&#x27;`, ...); unknown ones stay as written.
pub(crate) fn decode_entities(s: &str) -> String {
    let mut decoded = String::with_capacity(s.len());
    let mut rest = s;
    while let Some(i) = rest.find('&') {
        decoded.push_str(&rest[..i]);
        let tail = &rest[i + 1..];
        // Only a few bytes on: a name is at most 10.
        let hit = tail
            .bytes()
            .take(11)
            .position(|b| b == b';')
            .and_then(|e| decode_entity(&tail[..e]).map(|c| (c, e)));
        match hit {
            Some((c, e)) => {
                decoded.push(c);
                rest = &tail[e + 1..];
            }
            None => {
                decoded.push('&');
                rest = tail;
            }
        }
    }
    decoded.push_str(rest);
    decoded
}

/// Decode entities, unify curly quotes, collapse whitespace, trim.
pub(crate) fn normalize(s: &str) -> String {
    let mapped: String = decode_entities(s)
        .chars()
        .map(|c| match c {
            '\u{2018}' | '\u{2019}' => '\'',
            '\u{201c}' | '\u{201d}' => '"',
            c => c,
        })
        .collect();
    mapped.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// `needle` occurs in `hay` (ASCII case-insensitive) with no letter or
/// digit right before or after it: "Intuit" is not in "Intuitive".
pub(crate) fn has_word(hay: &str, needle: &str) -> bool {
    if needle.is_empty() {
        return false;
    }
    let (h, n) = (hay.to_ascii_lowercase(), needle.to_ascii_lowercase());
    h.match_indices(&n).any(|(i, _)| {
        let before = h[..i].chars().next_back();
        let after = h[i + n.len()..].chars().next();
        !before.is_some_and(char::is_alphanumeric) && !after.is_some_and(char::is_alphanumeric)
    })
}

/// True if `quote` (>= 20 chars) appears verbatim in `source_text` after normalization.
pub fn verify_quote(source_text: &str, quote: &str) -> bool {
    let q = normalize(quote);
    q.chars().count() >= MIN_QUOTE_CHARS && normalize(source_text).contains(&q)
}

/// Quote is anchored in the source AND the summary only uses numbers in the quote.
pub fn verify_reason(source_text: &str, r: &NewsReason) -> bool {
    verify_quote(source_text, &r.quote)
        && check(&r.summary_en, Lang::En, &quote_numbers(&r.quote)).is_ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn reason(quote: &str, summary: &str) -> NewsReason {
        NewsReason {
            url: "u".into(),
            title: "t".into(),
            quote: quote.into(),
            summary_en: summary.into(),
        }
    }

    #[test]
    fn whitespace_and_amp() {
        let src = "Profits at AT&amp;T\n  rose   sharply this quarter.";
        assert!(verify_quote(
            src,
            "Profits at AT&T rose sharply this quarter."
        ));
    }
    #[test]
    fn short_quote_rejected() {
        let q = "a".repeat(19);
        assert!(!verify_quote(&q, &q));
        let q = "a".repeat(20);
        assert!(verify_quote(&q, &q));
    }
    #[test]
    fn absent_quote() {
        assert!(!verify_quote(
            "Shares rose after earnings beat estimates.",
            "Shares fell after earnings missed estimates."
        ));
    }
    #[test]
    fn curly_quotes() {
        let src = "The CEO said \"we're very confident\" on the call.";
        assert!(verify_quote(
            src,
            "The CEO said \u{201c}we\u{2019}re very confident\u{201d} on the call."
        ));
    }
    #[test]
    fn numeric_entity() {
        assert!(verify_quote(
            "The firm&#39;s revenue grew strongly in Q3.",
            "The firm's revenue grew strongly in Q3."
        ));
        assert!(verify_quote(
            "The firm&#x27;s revenue grew strongly in Q3.",
            "The firm's revenue grew strongly in Q3."
        ));
    }
    #[test]
    fn summary_number_mismatch() {
        let q = "Shares jumped 10% after the earnings report.";
        assert!(!verify_reason(q, &reason(q, "Stock rose 12% on earnings.")));
        assert!(verify_reason(q, &reason(q, "Stock rose 10% on earnings.")));
    }
    /// 16 times as many "&" with no entity take about 16 times as long; work
    /// that grows with the square takes 256.
    #[test]
    fn a_bare_ampersand_is_not_looked_up_to_the_end() {
        let time = |n: usize| {
            let text = "& ".repeat(n);
            let run = || {
                let from = std::time::Instant::now();
                assert_eq!(decode_entities(&text), text);
                from.elapsed()
            };
            (0..5).map(|_| run()).min().unwrap()
        };
        let (a, b) = (time(5_000), time(80_000));
        assert!(b < a * 64, "entities: {a:?}, then {b:?}");
        // A name of 10 bytes is still read, and one of 11 is not.
        assert_eq!(decode_entities("&#000000039;"), "'");
        assert_eq!(decode_entities("&#0000000039;"), "&#0000000039;");
    }
}
