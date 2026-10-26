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
    let formatting = crate::formatting::spans(text);
    while i < bytes.len() {
        let c = bytes[i];
        // RichEdit fields (WordPad, Outlook) report line breaks as a bare '\r'.
        if c == b'\n' || c == b'\r' {
            push_sentence(text, start, i, true, &mut out);
            start = i + 1;
            i += 1;
            continue;
        }
        if matches!(c, b'.' | b'!' | b'?') && !formatting.iter().any(|span| span.contains(&i)) {
            // Consume a run of terminal punctuation and closing quotes/brackets.
            let mut j = i + 1;
            while j < bytes.len() && matches!(bytes[j], b'.' | b'!' | b'?' | b'"' | b'\'' | b')' | b']' | b'*' | b'_' | b'~') {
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

/// Groups whole sentences into passages of about `words` words, for
/// chunk-level highlighting and the proofreader. A blank line ends a
/// passage early once it has half its words, so paragraphs stay together.
pub fn chunks(text: &str, words: usize) -> Vec<Range<usize>> {
    let words = words.max(10);
    let mut out: Vec<Range<usize>> = Vec::new();
    let mut current: Option<(Range<usize>, usize)> = None;
    for s in split_sentences(text) {
        let n = text[s.range.clone()].split_whitespace().count();
        current = match current.take() {
            Some((r, count)) => {
                let paragraph = text[r.end..s.range.start].matches('\n').count() >= 2;
                if count >= words || (paragraph && count * 2 >= words) {
                    out.push(r);
                    Some((s.range.clone(), n))
                } else {
                    Some((r.start..s.range.end, count + n))
                }
            }
            None => Some((s.range.clone(), n)),
        };
    }
    out.extend(current.map(|(r, _)| r));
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
            r"|\b\d[\d,.:/-]*(?:[A-Za-z]{1,3})?\b", // numbers, dates, times, 7pm, 5km, 3rd
            r"|\b[a-z]+[A-Z]\w*\b",                 // camelCase identifiers
            r"|\b\w+_\w+\b",                         // snake_case identifiers
        ))
        .expect("protected span regex")
    })
}

/// Byte ranges an automatic correction must never touch: URLs, emails,
/// code, paths, mentions, numbers and identifiers.
pub fn protected_spans(text: &str) -> Vec<Range<usize>> {
    protected_regex().find_iter(text).map(|m| m.range()).chain(crate::formatting::code_spans(text)).collect()
}

/// Converts a byte offset into a UTF-16 code-unit offset, for JavaScript
/// and Android clients.
pub fn utf16_offset(text: &str, byte: usize) -> usize {
    text[..byte].encode_utf16().count()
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
        // RichEdit line breaks: bare '\r', and Windows "\r\n".
        assert_eq!(texts("5\ri recieved it.\r7"), vec![("5", true), ("i recieved it.", true), ("7", false)]);
        assert_eq!(texts("One line\r\nTwo"), vec![("One line", true), ("Two", false)]);
        assert_eq!(texts("1. first item\r\n12. second item\n  > 3. nested item"), vec![("1. first item", true), ("12. second item", true), ("> 3. nested item", false)]);
        assert_eq!(texts("1. **first item.** Next one.\nSend `why?` to them."), vec![("1. **first item.**", true), ("Next one.", true), ("Send `why?` to them.", true)]);
    }

    #[test]
    fn chunks_group_whole_sentences() {
        let t = "One two three four. Five six seven eight. Nine ten eleven twelve.\n\nNew para here now. And more.";
        let parts: Vec<&str> = chunks(t, 10).into_iter().map(|r| &t[r]).collect();
        assert_eq!(parts, ["One two three four. Five six seven eight. Nine ten eleven twelve.", "New para here now. And more."]);
        // A blank line ends a passage that already has half its words.
        let parts: Vec<&str> = chunks(t, 16).into_iter().map(|r| &t[r]).collect();
        assert_eq!(parts.len(), 2);
        assert_eq!(chunks("", 100), Vec::<Range<usize>>::new());
        assert_eq!(chunks("just one", 100), vec![0..8]);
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
