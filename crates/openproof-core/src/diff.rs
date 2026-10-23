//! Turns a corrected sentence back into small, reviewable edits.

use std::ops::Range;

use similar::{Algorithm, DiffOp, capture_diff_slices};

/// One replacement of `range` (bytes in the original) with `replacement`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Edit {
    pub range: Range<usize>,
    pub replacement: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Kind {
    Word,
    Space,
    Punct,
}

#[derive(Debug, Clone)]
struct Tok<'a> {
    text: &'a str,
    start: usize,
    kind: Kind,
}

fn is_word_char(c: char) -> bool {
    c.is_alphanumeric() || matches!(c, '\'' | '\u{2018}' | '\u{2019}' | '\u{02bc}' | '_')
}

/// Curly and straight quotes are the same mark; the model's preference for
/// one over the other is never worth a suggestion ("King’s" vs "King's").
fn fold_quotes(s: &str) -> String {
    s.chars()
        .map(|c| match c {
            '\u{2018}' | '\u{2019}' | '\u{02bc}' | '\u{2032}' => '\'',
            '\u{201c}' | '\u{201d}' | '\u{2033}' => '"',
            c => c,
        })
        .collect()
}

fn tokenize(s: &str) -> Vec<Tok<'_>> {
    let mut out = Vec::new();
    let mut iter = s.char_indices().peekable();
    while let Some((start, c)) = iter.next() {
        let kind = if is_word_char(c) {
            Kind::Word
        } else if c.is_whitespace() {
            Kind::Space
        } else {
            Kind::Punct
        };
        let mut end = start + c.len_utf8();
        if kind != Kind::Punct {
            while let Some(&(i, n)) = iter.peek() {
                let same = match kind {
                    Kind::Word => is_word_char(n) || (n == '-' && next_is_word(s, i + 1)),
                    Kind::Space => n.is_whitespace(),
                    Kind::Punct => false,
                };
                if !same {
                    break;
                }
                end = i + n.len_utf8();
                iter.next();
            }
        }
        out.push(Tok { text: &s[start..end], start, kind });
    }
    out
}

fn next_is_word(s: &str, i: usize) -> bool {
    s[i..].chars().next().is_some_and(is_word_char)
}

/// Word-level diff of `original` against `corrected`. Pure whitespace
/// changes are ignored; insertions are anchored to the preceding word so
/// every edit has visible original text.
pub fn word_edits(original: &str, corrected: &str) -> Vec<Edit> {
    let a = tokenize(original);
    let b = tokenize(corrected);
    let a_txt: Vec<String> = a.iter().map(|t| fold_quotes(t.text)).collect();
    let b_txt: Vec<String> = b.iter().map(|t| fold_quotes(t.text)).collect();
    let ops = capture_diff_slices(Algorithm::Patience, &a_txt, &b_txt);

    // Group consecutive non-equal ops, allowing single-space equal tokens
    // between changes to join them ("teh cat sat" -> "the cats sat").
    let mut groups: Vec<(Range<usize>, Range<usize>)> = Vec::new(); // token ranges in a and b
    for op in ops {
        let (tag_equal, ar, br) = match op {
            DiffOp::Equal { old_index, new_index, len } => (true, old_index..old_index + len, new_index..new_index + len),
            DiffOp::Delete { old_index, old_len, new_index } => (false, old_index..old_index + old_len, new_index..new_index),
            DiffOp::Insert { old_index, new_index, new_len } => (false, old_index..old_index, new_index..new_index + new_len),
            DiffOp::Replace { old_index, old_len, new_index, new_len } => {
                (false, old_index..old_index + old_len, new_index..new_index + new_len)
            }
        };
        if tag_equal {
            continue;
        }
        if let Some(last) = groups.last_mut() {
            let gap = &a[last.0.end..ar.start];
            if gap.iter().all(|t| t.kind == Kind::Space) && gap.len() <= 1 && last.1.end + gap.len() == br.start {
                last.0.end = ar.end;
                last.1.end = br.end;
                continue;
            }
        }
        groups.push((ar, br));
    }

    let mut edits = Vec::new();
    for (ar, br) in groups {
        let old: String = a[ar.clone()].iter().map(|t| t.text).collect();
        let new: String = b[br.clone()].iter().map(|t| t.text).collect();
        if old.split_whitespace().eq(new.split_whitespace()) {
            continue; // whitespace-only change
        }
        let start = a.get(ar.start).map_or(original.len(), |t| t.start);
        let end = if ar.end > ar.start { a[ar.end - 1].start + a[ar.end - 1].text.len() } else { start };
        let mut edit = Edit { range: start..end, replacement: new };
        let floor = edits.last().map_or(0, |e: &Edit| e.range.end);
        if anchor_insertion(original, &a, ar.start, floor, &mut edit) == Anchor::Previous
            && let Some(prev) = edits.last_mut()
        {
            // The word to anchor to is part of the previous edit: extend that one.
            prev.replacement = format!("{}{}{}", prev.replacement, &original[prev.range.end..edit.range.start], edit.replacement);
            prev.range.end = edit.range.end;
            continue;
        }
        trim_shared_whitespace(original, &mut edit);
        edits.push(edit);
    }
    drop_overlaps(join_restructured(original, drop_overlaps(split_word_by_word(original, edits))))
}

/// Keeps edits in order and never overlapping (the first wins), so the
/// text between them can always be sliced. A safety net: anchoring can
/// widen an edit onto its neighbour's word.
fn drop_overlaps(mut edits: Vec<Edit>) -> Vec<Edit> {
    edits.sort_by_key(|e| e.range.start);
    let mut end = 0;
    edits.retain(|e| {
        let keep = e.range.start >= end;
        if keep {
            end = e.range.end;
        }
        keep
    });
    edits
}

/// A capitalisation or spelling fix stands on its own.
fn is_minor(old: &str, new: &str) -> bool {
    old.to_lowercase() == new.to_lowercase() || !crate::words::is_word(old)
}

/// Splits a run of changed words into one edit per word when the shape
/// matches word for word ("i recieved you're" -> "I" / "received" /
/// "your"), keeping neighbouring grammar changes together ("has went" ->
/// "had gone").
fn split_word_by_word(original: &str, edits: Vec<Edit>) -> Vec<Edit> {
    let mut out = Vec::new();
    for e in edits {
        let old = &original[e.range.clone()];
        let (ta, tb) = (tokenize(old), tokenize(&e.replacement));
        let same_shape = ta.len() > 1 && ta.len() == tb.len() && ta.iter().zip(&tb).all(|(x, y)| x.kind == y.kind);
        if !same_shape {
            out.push(e);
            continue;
        }
        // (index of last token, edit, minor)
        let mut cur: Option<(usize, Edit, bool)> = None;
        for (i, (x, y)) in ta.iter().zip(&tb).enumerate() {
            // Web pages report typed spaces as non-breaking ones; a change
            // of space is never a mistake.
            if fold_quotes(x.text) == fold_quotes(y.text) || x.kind == Kind::Space {
                continue;
            }
            let minor = is_minor(x.text, y.text);
            let start = e.range.start + x.start;
            let piece = Edit { range: start..start + x.text.len(), replacement: y.text.to_string() };
            match cur.take() {
                Some((last, mut joined, false)) if !minor && i == last + 2 && ta[i - 1].kind == Kind::Space => {
                    joined.replacement = format!("{}{}{}", joined.replacement, tb[i - 1].text, y.text);
                    joined.range.end = piece.range.end;
                    cur = Some((i, joined, false));
                }
                Some((_, prev, _)) => {
                    out.push(prev);
                    cur = Some((i, piece, minor));
                }
                None => cur = Some((i, piece, minor)),
            }
        }
        if let Some((_, last, _)) = cur {
            out.push(last);
        }
    }
    out
}

/// Joins edits a word apart when they restructure the phrase (the number
/// of words changes): "Me and the team was" -> "The team and I were" is
/// one change, not two odd fragments.
fn join_restructured(original: &str, edits: Vec<Edit>) -> Vec<Edit> {
    let count_changes = |o: &str, n: &str| o.split_whitespace().count() != n.split_whitespace().count();
    let mut out: Vec<Edit> = Vec::new();
    for e in edits {
        if let Some(last) = out.last_mut() {
            let gap = &original[last.range.end..e.range.start];
            let restructured = count_changes(&original[last.range.clone()], &last.replacement) || count_changes(&original[e.range.clone()], &e.replacement);
            if restructured && gap.split_whitespace().count() <= 1 && !gap.contains(['.', '!', '?', ',', ';', ':', '\n']) {
                last.replacement = format!("{}{}{}", last.replacement, gap, e.replacement);
                last.range.end = e.range.end;
                continue;
            }
        }
        out.push(e);
    }
    out
}

#[derive(Debug, PartialEq, Eq)]
enum Anchor {
    Done,
    /// The word to anchor to belongs to the previous edit.
    Previous,
}

/// An insertion or a deletion is widened to include the previous word so
/// it reads naturally ("to shop" -> "to the shop", "the the" -> "the").
/// `floor` is where the previous edit ends; anchoring never reaches back
/// past it.
fn anchor_insertion(original: &str, a: &[Tok<'_>], first_tok: usize, floor: usize, edit: &mut Edit) -> Anchor {
    let deletion = !edit.range.is_empty() && edit.replacement.trim().is_empty();
    if !edit.range.is_empty() && !deletion {
        return Anchor::Done;
    }
    if deletion {
        // Swallow the whitespace before the deleted words, then anchor to the previous word.
        let mut i = first_tok;
        while i > 0 && a[i - 1].kind == Kind::Space {
            i -= 1;
        }
        if i > 0 && a[i - 1].kind == Kind::Word {
            let start = a[i - 1].start;
            if start < floor {
                return Anchor::Previous;
            }
            edit.replacement = original[start..edit.range.start].to_string();
            edit.range.start = start;
        }
        return Anchor::Done;
    }
    // Prefer the previous word (and any whitespace before the insertion point).
    let mut i = first_tok;
    while i > 0 {
        i -= 1;
        if a[i].start < floor {
            return Anchor::Previous;
        }
        if a[i].kind == Kind::Word {
            let start = a[i].start;
            let prefix = &original[start..edit.range.start];
            edit.replacement = format!("{prefix}{}", edit.replacement);
            edit.range.start = start;
            return Anchor::Done;
        }
    }
    // At sentence start: attach to the following word.
    if let Some(next) = a[first_tok..].iter().find(|t| t.kind == Kind::Word) {
        let end = next.start + next.text.len();
        let suffix = &original[edit.range.end..end];
        edit.replacement = format!("{}{suffix}", edit.replacement);
        edit.range.end = end;
    }
    Anchor::Done
}

fn trim_shared_whitespace(original: &str, edit: &mut Edit) {
    // Leading/trailing whitespace that is identical on both sides is not part of the change.
    while let (Some(o), Some(r)) = (original[edit.range.clone()].chars().last(), edit.replacement.chars().last()) {
        if o == r && o.is_whitespace() && edit.range.len() > 1 {
            edit.range.end -= o.len_utf8();
            edit.replacement.pop();
        } else {
            break;
        }
    }
}

/// Applies non-overlapping edits (any order) to `text`.
pub fn apply_edits(text: &str, edits: &[Edit]) -> String {
    let mut sorted: Vec<&Edit> = edits.iter().collect();
    sorted.sort_by_key(|e| e.range.start);
    let mut out = String::with_capacity(text.len());
    let mut pos = 0;
    for e in sorted {
        if e.range.start < pos {
            continue; // overlapping; keep the earlier one
        }
        out.push_str(&text[pos..e.range.start]);
        out.push_str(&e.replacement);
        pos = e.range.end;
    }
    out.push_str(&text[pos..]);
    out
}

/// Fraction of original words that the correction touched.
pub fn change_ratio(original: &str, edits: &[Edit]) -> f32 {
    let words = original.split_whitespace().count().max(1);
    let changed: usize = edits
        .iter()
        .map(|e| original[e.range.clone()].split_whitespace().count().max(1))
        .sum();
    changed as f32 / words as f32
}

#[cfg(test)]
mod tests {
    use super::*;

    fn show(o: &str, c: &str) -> Vec<(String, String)> {
        word_edits(o, c)
            .into_iter()
            .map(|e| (o[e.range].to_string(), e.replacement))
            .collect()
    }

    #[test]
    fn finds_word_and_punctuation_edits() {
        assert_eq!(
            show("i has went to teh shop yesterday", "I had gone to the shop yesterday."),
            vec![
                ("i".into(), "I".into()),
                ("has went".into(), "had gone".into()),
                ("teh".into(), "the".into()),
                ("yesterday".into(), "yesterday.".into()),
            ]
        );
    }

    #[test]
    fn one_edit_per_word_and_one_per_restructured_phrase() {
        assert_eq!(
            show("hey, i recieved you're message.", "Hey, I received your message."),
            vec![("hey".into(), "Hey".into()), ("i".into(), "I".into()), ("recieved".into(), "received".into()), ("you're".into(), "your".into())]
        );
        let (o, c) = ("Me and the team was hoping to come.", "The team and I were hoping to come.");
        assert_eq!(show(o, c), vec![("Me and the team was".into(), "The team and I were".into())]);
        assert_eq!(apply_edits(o, &word_edits(o, c)), c);
    }

    #[test]
    fn anchors_insertions_and_round_trips() {
        let o = "I went to shop and bought apple.";
        let c = "I went to the shop and bought an apple.";
        let edits = word_edits(o, c);
        assert_eq!(apply_edits(o, &edits), c);
        assert!(edits.iter().all(|e| !e.range.is_empty()));
        let (o, c) = ("Send the the contract now.", "Send the contract now.");
        let edits = word_edits(o, c);
        assert_eq!(apply_edits(o, &edits), c);
        assert_eq!((&o[edits[0].range.clone()], edits[0].replacement.as_str()), ("the the", "the"));
        assert!(word_edits("Same text here.", "Same  text here.").is_empty());
    }

    #[test]
    fn ignores_curly_versus_straight_quotes() {
        assert!(word_edits("King’s Cross isn’t far.", "King's Cross isn't far.").is_empty());
        assert!(word_edits("She said “hi” and ‘bye’.", "She said \"hi\" and 'bye'.").is_empty());
        assert_eq!(show("i went to King’s Cross", "I went to King's Cross."), vec![("i".into(), "I".into()), ("Cross".into(), "Cross.".into())]);
    }

    #[test]
    fn a_moved_word_next_to_a_deletion_does_not_overlap() {
        // The model deleted " tomorow" and re-inserted it after the full
        // stop: the insertion's anchor word is inside the deletion's edit.
        let o = "Look like you are booked in for tomorow.\u{a0}\u{a0}Sound like a plan .";
        let c = "Look like you ae booked in for.tomoRow.\u{a0}\u{a0}Sound like a plan .";
        let edits = word_edits(o, c);
        assert!(edits.windows(2).all(|w| w[0].range.end <= w[1].range.start), "{edits:?}");
        assert_eq!(apply_edits(o, &edits), c);
    }

    #[test]
    fn non_breaking_spaces_are_not_mistakes() {
        let o = "Look like you are booked in for tomorow.\u{a0}\u{a0}Sound like a plan.";
        let c = "Looks like you are booked in for tomorrow. Sounds like a plan.";
        assert_eq!(
            show(o, c),
            vec![("Look".into(), "Looks".into()), ("tomorow".into(), "tomorrow".into()), ("Sound".into(), "Sounds".into())]
        );
    }
}
