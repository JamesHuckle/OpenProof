//! Sentence segmentation, protected spans and offset helpers.

use std::ops::Range;
use std::sync::OnceLock;

use regex::Regex;

/// A sentence inside a larger text, as a byte range.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Sentence {
    pub range: Range<usize>,
    /// True when the sentence ends with terminal punctuation or a line break,
    /// i.e. the writer has moved on from it.
    pub complete: bool,
}

const ABBREVIATIONS: &[&str] = &[
    "mr", "mrs", "ms", "dr", "prof", "sr", "jr", "st", "vs", "etc", "e.g", "i.e", "eg", "ie",
    "approx", "dept", "est", "fig", "inc", "ltd", "co", "no", "vol", "jan", "feb", "mar", "apr",
    "jun", "jul", "aug", "sep", "sept", "oct", "nov", "dec", "mon", "tue", "wed", "thu", "fri",
    "sat", "sun", "a.m", "p.m",
];

/// Splits text into sentences. Line breaks always end a sentence, so chat
/// messages, lists and email lines are checked one at a time.
pub fn split_sentences(text: &str) -> Vec<Sentence> {
    let mut out = Vec::new();
    let bytes = text.as_bytes();
    let mut start = 0;
    let mut i = 0;
    while i < bytes.len() {
        let c = bytes[i];
        if c == b'\n' {
            push_sentence(text, start, i, true, &mut out);
            start = i + 1;
            i += 1;
            continue;
        }
        if matches!(c, b'.' | b'!' | b'?') {
            // Consume a run of terminal punctuation and closing quotes/brackets.
            let mut j = i + 1;
            while j < bytes.len() && matches!(bytes[j], b'.' | b'!' | b'?' | b'"' | b'\'' | b')' | b']') {
                j += 1;
            }
            // Curly closing quotes are multi-byte.
            while j < bytes.len() && (text[j..].starts_with('\u{201d}') || text[j..].starts_with('\u{2019}')) {
                j += 3;
            }
            let at_end = j >= bytes.len();
            let followed_by_space = !at_end && (bytes[j] == b' ' || bytes[j] == b'\t' || bytes[j] == b'\n' || bytes[j] == b'\r');
            if (at_end || followed_by_space) && !(c == b'.' && is_abbreviation_or_number(text, start, i)) {
                push_sentence(text, start, j, true, &mut out);
                start = j;
                i = j;
                continue;
            }
            i = j;
            continue;
        }
        i += 1;
    }
    push_sentence(text, start, text.len(), false, &mut out);
    out
}

fn push_sentence(text: &str, start: usize, end: usize, complete: bool, out: &mut Vec<Sentence>) {
    let slice = &text[start..end];
    let lead = slice.len() - slice.trim_start().len();
    let trail = slice.len() - slice.trim_end().len();
    let (s, e) = (start + lead, end - trail);
    if s < e {
        out.push(Sentence { range: s..e, complete });
    }
}

fn is_abbreviation_or_number(text: &str, sentence_start: usize, dot: usize) -> bool {
    let before = &text[sentence_start..dot];
    let word = before
        .rsplit(|c: char| c.is_whitespace() || c == '(')
        .next()
        .unwrap_or("")
        .to_lowercase();
    if word.is_empty() {
        return false;
    }
    if ABBREVIATIONS.contains(&word.as_str()) {
        return true;
    }
    // Single initials such as "J. Smith".
    if word.chars().count() == 1 && word.chars().all(|c| c.is_alphabetic()) {
        return true;
    }
    // Decimal numbers are handled because the next char is not whitespace;
    // version-like "v2." at end of sentence still ends it.
    false
}

fn protected_regex() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| {
        Regex::new(concat!(
            r"(?x)",
            r"https?://\S+",                        // URLs
            r"|www\.\S+",
            r"|[\w.+-]+@[\w-]+\.[\w.-]+",          // emails
            r"|`[^`]*`",                            // inline code
            r"|[@\#][\w.-]+",                       // mentions and hashtags
            r"|\b[A-Za-z]:\\\S+",                   // Windows paths
            r"|(?:\.{0,2}/)?(?:[\w.-]+/)+[\w.-]+",  // unix paths
            r"|\b\w+\.(?:rs|ts|tsx|js|py|md|json|toml|yaml|yml|exe|dll|kt|txt|csv|html)\b",
            r"|\b\d[\d,.:/-]*\b",                  // numbers, dates, times
            r"|\b[a-z]+[A-Z]\w*\b",                 // camelCase identifiers
            r"|\b\w+_\w+\b",                         // snake_case identifiers
        ))
        .expect("protected span regex")
    })
}

/// Byte ranges an automatic correction must never touch: URLs, emails,
/// code, paths, mentions, numbers and identifiers.
pub fn protected_spans(text: &str) -> Vec<Range<usize>> {
    protected_regex().find_iter(text).map(|m| m.range()).collect()
}

/// Converts a byte offset into a UTF-16 code-unit offset, for JavaScript
/// and Android clients.
pub fn utf16_offset(text: &str, byte: usize) -> usize {
    text[..byte].encode_utf16().count()
}

/// Maps Harper's char indices to byte offsets.
pub struct CharMap {
    byte_of_char: Vec<usize>,
}

impl CharMap {
    pub fn new(text: &str) -> Self {
        let mut byte_of_char: Vec<usize> = text.char_indices().map(|(b, _)| b).collect();
        byte_of_char.push(text.len());
        Self { byte_of_char }
    }

    pub fn byte(&self, char_index: usize) -> usize {
        self.byte_of_char[char_index.min(self.byte_of_char.len() - 1)]
    }
}

pub fn overlaps(a: &Range<usize>, b: &Range<usize>) -> bool {
    // Zero-width ranges (insertions) overlap when they sit inside or at the edge.
    if a.start == a.end {
        return b.start <= a.start && a.start <= b.end;
    }
    if b.start == b.end {
        return a.start <= b.start && b.start <= a.end;
    }
    a.start < b.end && b.start < a.end
}

#[cfg(test)]
mod tests {
    use super::*;

    fn texts(t: &str) -> Vec<(&str, bool)> {
        split_sentences(t).into_iter().map(|s| (&t[s.range], s.complete)).collect()
    }

    #[test]
    fn splits_sentences_and_keeps_abbreviations() {
        assert_eq!(
            texts("Hi Dr. Smith, it costs 3.5 pounds. Is that ok?  I think so e.g. maybe\nNext line"),
            vec![
                ("Hi Dr. Smith, it costs 3.5 pounds.", true),
                ("Is that ok?", true),
                ("I think so e.g. maybe", true),
                ("Next line", false),
            ]
        );
    }

    #[test]
    fn protects_urls_code_and_numbers() {
        let t = "See https://x.com/a?b=1 or `cargo run` and mail me@x.io by 12:30 on 3/4, ok @james";
        let spans: Vec<&str> = protected_spans(t).into_iter().map(|r| &t[r]).collect();
        assert!(spans.contains(&"https://x.com/a?b=1"));
        assert!(spans.contains(&"`cargo run`"));
        assert!(spans.contains(&"me@x.io"));
        assert!(spans.contains(&"12:30"));
        assert!(spans.contains(&"@james"));
    }
}
