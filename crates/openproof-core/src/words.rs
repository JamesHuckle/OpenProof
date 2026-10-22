//! A plain English word list (SCOWL size 50, US and British spellings),
//! used only to label a fix as "spelling" or "grammar".

use std::sync::OnceLock;

static WORDS: &str = include_str!("../data/words.txt");

fn list() -> &'static [&'static str] {
    static LIST: OnceLock<Vec<&'static str>> = OnceLock::new();
    LIST.get_or_init(|| WORDS.lines().collect())
}

/// Whether `word` is a known English word (case-insensitive; a trailing
/// possessive "'s" is ignored).
pub fn is_word(word: &str) -> bool {
    let w = word.trim_matches(|c: char| !c.is_alphanumeric()).replace('\u{2019}', "'").to_lowercase();
    let w = w.strip_suffix("'s").unwrap_or(&w);
    !w.is_empty() && list().binary_search(&w).is_ok()
}

#[cfg(test)]
mod tests {
    use super::is_word;

    #[test]
    fn knows_common_words_in_both_spellings() {
        for w in ["received", "Their", "colour", "color", "organise", "children's", "don't"] {
            assert!(is_word(w), "{w}");
        }
        for w in ["recieved", "documnet", "definately"] {
            assert!(!is_word(w), "{w}");
        }
    }
}
