//! Quotation marks belong to the author. Sentences are checked one at a
//! time, so a quotation that runs over several sentences looks unbalanced
//! to the model ("“We left early." becomes "“We left early.”"). The model
//! may therefore never add or remove a quotation mark; apostrophes inside
//! or after words ("dont" -> "don't", "the boys" -> "the boys'") are still
//! fixed.

use similar::{Algorithm, DiffOp, capture_diff_slices};

fn fold(c: char) -> char {
    match c {
        '\u{2018}' | '\u{2019}' => '\'',
        '\u{201c}' | '\u{201d}' | '\u{201e}' => '"',
        c => c,
    }
}

/// Whether `chars[i]` is a quotation mark rather than an apostrophe. A
/// straight or right single quote straight after a letter or digit is an
/// apostrophe; anywhere else (".’", " 'Hi", "‘") it opens or closes a quote.
fn is_quote(chars: &[char], i: usize) -> bool {
    match chars[i] {
        '"' | '\u{201c}' | '\u{201d}' | '\u{201e}' | '\u{00ab}' | '\u{00bb}' | '\u{2018}' => true,
        '\'' | '\u{2019}' => !i.checked_sub(1).is_some_and(|j| chars[j].is_alphanumeric()),
        _ => false,
    }
}

/// `corrected` with every quotation mark the model added taken out and
/// every one it removed put back.
pub fn correction(original: &str, corrected: &str) -> String {
    let a: Vec<char> = original.chars().collect();
    let b: Vec<char> = corrected.chars().collect();
    if !(0..a.len()).any(|i| is_quote(&a, i)) && !(0..b.len()).any(|i| is_quote(&b, i)) {
        return corrected.to_string();
    }
    let fa: Vec<char> = a.iter().copied().map(fold).collect();
    let fb: Vec<char> = b.iter().copied().map(fold).collect();
    let mut out = String::with_capacity(corrected.len());
    for op in capture_diff_slices(Algorithm::Myers, &fa, &fb) {
        let (old, new) = match op {
            DiffOp::Equal { new_index, len, .. } => {
                out.extend(&b[new_index..new_index + len]);
                continue;
            }
            DiffOp::Delete { old_index, old_len, .. } => (old_index..old_index + old_len, 0..0),
            DiffOp::Insert { new_index, new_len, .. } => (0..0, new_index..new_index + new_len),
            DiffOp::Replace { old_index, old_len, new_index, new_len } => (old_index..old_index + old_len, new_index..new_index + new_len),
        };
        // Quotes that opened the replaced text stay in front of the new
        // text; the rest go after it.
        let lead = old.clone().take_while(|&i| is_quote(&a, i)).count();
        out.extend(old.clone().take(lead).map(|i| a[i]));
        out.extend(new.filter(|&i| !is_quote(&b, i)).map(|i| b[i]));
        out.extend(old.skip(lead).filter(|&i| is_quote(&a, i)).map(|i| a[i]));
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{CheckRequest, Engine, config::{Config, Paths}, llm::Llm};
    use std::sync::Arc;

    #[test]
    fn quotes_are_never_added_or_removed() {
        for (before, model, expected) in [
            // An open quotation that goes on in the next sentence.
            ("\"I saw teh cat.", "\"I saw the cat.\"", "\"I saw the cat."),
            ("“I saw teh cat.", "“I saw the cat.”", "“I saw the cat."),
            ("‘I saw teh cat.", "‘I saw the cat.’", "‘I saw the cat."),
            ("'I saw teh cat.", "'I saw the cat.'", "'I saw the cat."),
            // ...and where it closes, a sentence or two later.
            ("We left erly.\" She smiled.", "We left early. She smiled.", "We left early.\" She smiled."),
            ("We left erly.” She smiled.", "“We left early.” She smiled.", "We left early.” She smiled."),
            // Removed opening quotes come back.
            ("\"Teh cat sat.", "The cat sat.", "\"The cat sat."),
            // Balanced quotes and real fixes inside them are untouched.
            ("She said \"hi\" to teh cat.", "She said \"hi\" to the cat.", "She said \"hi\" to the cat."),
            ("“Thanks,” he said", "“Thanks,” he said.", "“Thanks,” he said."),
            // Apostrophes are still fixed.
            ("I dont know.", "I don't know.", "I don't know."),
            ("I dont know.", "I don’t know.", "I don’t know."),
            ("The boys bags.", "The boys' bags.", "The boys' bags."),
            ("It's teh dog's.", "It's the dog's.", "It's the dog's."),
            ("No quotes here.", "No quotes here!", "No quotes here!"),
        ] {
            assert_eq!(correction(before, model), expected, "{before:?} -> {model:?}");
        }
    }

    /// Closes every quotation it sees, like Gemini does sentence by sentence.
    struct ClosingModel;
    impl Llm for ClosingModel {
        fn complete(&self, system: &str, user: &str, _: u32) -> Result<String, String> {
            if system.starts_with("You check whether") {
                return Ok("OK".into());
            }
            let fixed = user.trim().replace("teh", "the");
            Ok(match fixed.chars().next() {
                Some('"') if !fixed.ends_with('"') => format!("{fixed}\""),
                Some('“') if !fixed.ends_with('”') => format!("{fixed}”"),
                _ => fixed,
            })
        }
        fn describe(&self) -> String {
            "quote-closing model".into()
        }
    }

    #[test]
    fn multi_sentence_quotations_get_no_closing_quote_suggestions() {
        let e = Engine::with_llm(Config::default(), Paths { root: std::env::temp_dir().join(format!("openproof-quotes-{}", std::process::id())) }, Some(Arc::new(ClosingModel)));
        for text in [
            "\"I saw the cat. It ran away. Then it came back.\"",
            "“I saw the cat. It ran away.” Then it came back.",
            "\"I saw teh cat. It ran away.\"",
        ] {
            let result = e.check(&CheckRequest::new(text));
            assert_eq!(result.corrected, text.replace("teh", "the"), "{text:?}");
            assert!(result.suggestions.iter().all(|s| !s.replacements[0].contains(['"', '“', '”'])), "{text:?}: {:?}", result.suggestions);
        }
    }
}
