//! Formatting belongs to the editor, not to the grammar checker.

use std::ops::Range;
use std::sync::OnceLock;

use regex::Regex;
use similar::{Algorithm, DiffOp, capture_diff_slices};

/// Includes indentation, quote/list/heading markers and optional checkboxes.
/// Keeping the number and its dot together also prevents a numbered item
/// from being split into a number and an apparently unformatted sentence.
pub fn prefix_len(line: &str) -> usize {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| {
        Regex::new(concat!(
            r"(?x)\A[\t\p{Zs}]*",
            r"(?:>[\t\p{Zs}]*)*",
            r"(?:(?:[-+*•◦▪▫‣⁃–—●○■□◆◇∙·‧►▸➤→✓✔☐☑☒]|[0-9]{1,9}[.)]|\#{1,6})[\t\p{Zs}]+)?",
            r"(?:\[[\x20xX]\][\t\p{Zs}]+)?",
        ))
        .expect("formatting prefix regex")
    })
    .find(line)
    .map_or(0, |m| m.end())
}

/// Complete fenced blocks, including an unfinished block still being typed.
pub fn code_spans(text: &str) -> Vec<Range<usize>> {
    let mut out = Vec::new();
    let mut fence: Option<(usize, u8, usize)> = None;
    let mut offset = 0;
    for line in text.split_inclusive(['\r', '\n']) {
        let body = line.trim_start_matches([' ', '\t']);
        let marker = body.as_bytes().first().copied().unwrap_or(0);
        let count = body.bytes().take_while(|&c| c == marker).count();
        if matches!(marker, b'`' | b'~') && count >= 3 {
            match fence {
                Some((start, open, n)) if marker == open && count >= n && body[count..].trim().is_empty() => {
                    out.push(start..offset + line.len());
                    fence = None;
                }
                None => fence = Some((offset, marker, count)),
                _ => {}
            }
        }
        offset += line.len();
    }
    if let Some((start, _, _)) = fence {
        out.push(start..text.len());
    }
    out
}

pub fn spans(text: &str) -> Vec<Range<usize>> {
    let mut out = code_spans(text);
    let mut offset = 0;
    for line in text.split_inclusive(['\r', '\n']) {
        let prefix = prefix_len(line);
        if prefix > 0 {
            out.push(offset..offset + prefix);
        }
        let body = line.trim();
        if body.chars().filter(|c| !c.is_whitespace()).count() >= 3 && ['-', '*', '_'].iter().any(|&mark| body.chars().all(|c| c == mark || c.is_whitespace()))
        {
            out.push(offset..offset + line.len());
        }
        offset += line.len();
    }
    // Line breaks and tabs are layout, including in model-generated text.
    out.extend(
        text.char_indices()
            .filter(|(_, c)| matches!(c, '\r' | '\n' | '\t'))
            .map(|(i, c)| i..i + c.len_utf8()),
    );

    static LINKS: OnceLock<Regex> = OnceLock::new();
    let links = LINKS.get_or_init(|| {
        Regex::new(r"(!?\[)([^\]\r\n]+)(\]\([^\)\r\n]*\))|(<(?:https?://|mailto:)[^>|\r\n]+\|)([^>\r\n]+)(>)|<[^>\s]+>").expect("formatted link regex")
    });
    for captures in links.captures_iter(text) {
        if captures.get(1).is_some() {
            out.extend([captures.get(1).unwrap().range(), captures.get(3).unwrap().range()]);
        } else if captures.get(4).is_some() {
            out.extend([captures.get(4).unwrap().range(), captures.get(6).unwrap().range()]);
        } else {
            out.push(captures.get(0).unwrap().range());
        }
    }

    // Protect paired emphasis delimiters, while leaving the words inside
    // checkable. Underscores inside identifiers are not emphasis.
    let mut at = 0;
    while at < text.len() {
        let c = text[at..].chars().next().unwrap();
        if !matches!(c, '*' | '_' | '~' | '`') {
            at += c.len_utf8();
            continue;
        }
        let n = text[at..].chars().take_while(|&next| next == c).count();
        let end = at + n;
        let marker = &text[at..end];
        let before = text[..at].chars().next_back();
        let after = text[end..].chars().next();
        if (c != '_' || !before.is_some_and(char::is_alphanumeric)) && after.is_some_and(|next| !next.is_whitespace()) {
            let mut search = end;
            while let Some(relative) = text[search..].find(marker) {
                let close = search + relative;
                let tail = close + n;
                if text[..close].chars().next_back().is_some_and(|prev| !prev.is_whitespace() && prev != c)
                    && !text[tail..].starts_with(c)
                    && (c != '_' || !text[tail..].chars().next().is_some_and(char::is_alphanumeric))
                {
                    if c == '`' {
                        out.push(at..tail);
                        at = tail;
                    } else {
                        out.extend([at..end, close..tail]);
                        at = end;
                    }
                    break;
                }
                search = tail;
            }
        }
        if at < end {
            at = end;
        }
    }
    out
}

fn touches(change: &Range<usize>, protected: &Range<usize>) -> bool {
    if change.is_empty() {
        protected.start < change.start && change.start < protected.end
    } else {
        change.start < protected.end && protected.start < change.end
    }
}

/// Discard the model's formatting changes before turning its answer into
/// word edits. Character-level filtering keeps a real typo fix even when
/// the model removed the neighbouring bullet or emphasis in the same answer.
pub fn preserve(original: &str, proposed: &str) -> String {
    let (old_spans, new_spans) = (spans(original), spans(proposed));
    if old_spans.is_empty() && new_spans.is_empty() {
        return proposed.to_string();
    }
    let chars = |s: &str| s.chars().collect::<Vec<_>>();
    let offsets = |s: &str| s.char_indices().map(|(i, _)| i).chain(std::iter::once(s.len())).collect::<Vec<_>>();
    let (old, new) = (chars(original), chars(proposed));
    let (a, b) = (offsets(original), offsets(proposed));
    let mut out = String::new();
    for op in capture_diff_slices(Algorithm::Myers, &old, &new) {
        let (equal, ar, br) = match op {
            DiffOp::Equal { old_index, new_index, len } => (true, old_index..old_index + len, new_index..new_index + len),
            DiffOp::Delete { old_index, old_len, new_index } => (false, old_index..old_index + old_len, new_index..new_index),
            DiffOp::Insert { old_index, new_index, new_len } => (false, old_index..old_index, new_index..new_index + new_len),
            DiffOp::Replace {
                old_index,
                old_len,
                new_index,
                new_len,
            } => (false, old_index..old_index + old_len, new_index..new_index + new_len),
        };
        let (ar, br) = (a[ar.start]..a[ar.end], b[br.start]..b[br.end]);
        if equal || old_spans.iter().any(|p| touches(&ar, p)) || new_spans.iter().any(|p| touches(&br, p)) {
            out.push_str(&original[ar]);
        } else {
            out.push_str(&proposed[br]);
        }
    }
    out
}

/// List items and headings may be fragments: their initial case and lack
/// of a full stop are not errors. Still fix the pronoun "i" and real words.
pub fn correction(original: &str, proposed: &str) -> String {
    let mut proposed = preserve(original, proposed);
    let prefix = prefix_len(original);
    if prefix == 0 || original[..prefix].trim().is_empty() {
        return proposed;
    }
    let content_end = |s: &str| s.trim_end_matches(|c: char| c.is_whitespace() || matches!(c, '*' | '_' | '~')).len();
    let (old_end, new_end) = (content_end(original), content_end(&proposed));
    if !original[..old_end].ends_with(['.', '!', '?']) {
        let end = proposed[..new_end].trim_end_matches(['.', '!', '?']).len();
        proposed.replace_range(end..new_end, "");
    }
    let old_content = original[prefix..].trim_start_matches(['*', '_', '~']);
    let start = prefix_len(&proposed);
    let new_content = proposed[start..].trim_start_matches(['*', '_', '~']);
    if let (Some(old), Some(new)) = (old_content.chars().next(), new_content.chars().next()) {
        let word = old_content.split(|c: char| !c.is_alphabetic()).next().unwrap_or("");
        if old.is_lowercase() && new.is_uppercase() && old.to_lowercase().eq(new.to_lowercase()) && word != "i" {
            let at = proposed.len() - new_content.len();
            proposed.replace_range(at..at + new.len_utf8(), &old.to_string());
        }
    }
    proposed
}
