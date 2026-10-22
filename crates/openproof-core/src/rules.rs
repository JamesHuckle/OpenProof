//! Instant rule-based checks with Harper (spelling and common grammar).

use std::sync::Arc;

use harper_core::linting::{LintGroup, LintKind, Linter, Suggestion as HarperSuggestion};
use harper_core::spell::{FstDictionary, MergedDictionary, MutableDictionary};
use harper_core::{DictWordMetadata, Dialect, Document};

use crate::text::CharMap;
use crate::{Category, Source, Suggestion};

pub struct Rules {
    dictionary: Arc<MergedDictionary>,
    linter: LintGroup,
}

/// Harper rules that are noisy for everyday typing.
const DISABLED_RULES: &[&str] = &["LongSentences", "SentenceCapitalization", "SpelledNumbers", "BoringWords", "OxfordComma", "OrthographicConsistency"];

impl Rules {
    pub fn new(dialect: Dialect, user_words: &[String]) -> Self {
        let mut user = MutableDictionary::new();
        for w in user_words {
            user.append_word_str(w, DictWordMetadata::default());
            // Harper stores lexemes case-folded but checks capitalised forms, so add both.
            user.append_word_str(&w.to_lowercase(), DictWordMetadata::default());
        }
        let mut merged = MergedDictionary::new();
        merged.add_dictionary(FstDictionary::curated());
        merged.add_dictionary(Arc::new(user));
        let dictionary = Arc::new(merged);
        let mut linter = LintGroup::new_curated(dictionary.clone(), dialect);
        for rule in DISABLED_RULES {
            linter.config.set_rule_enabled(*rule, false);
        }
        Self { dictionary, linter }
    }

    pub fn check(&mut self, text: &str) -> Vec<Suggestion> {
        let doc = Document::new_plain_english(text, &*self.dictionary);
        let map = CharMap::new(text);
        let mut out: Vec<(u8, Suggestion)> = Vec::new();
        for lint in self.linter.lint(&doc) {
            let start = map.byte(lint.span.start);
            let end = map.byte(lint.span.end);
            let original = &text[start..end];
            let mut replacements: Vec<String> = Vec::new();
            for s in &lint.suggestions {
                let r = match s {
                    HarperSuggestion::ReplaceWith(chars) => chars.iter().collect(),
                    HarperSuggestion::InsertAfter(chars) => format!("{original}{}", chars.iter().collect::<String>()),
                    HarperSuggestion::Remove => String::new(),
                };
                if r != original && !replacements.iter().any(|x| x.trim() == r.trim()) {
                    replacements.push(r);
                }
            }
            if replacements.is_empty() {
                continue; // advice without a fix is too noisy for inline use
            }
            replacements.truncate(3);
            out.push((
                lint.priority,
                Suggestion::new(text, start..end, replacements, lint.message.clone(), category_of(lint.lint_kind), Source::Rules),
            ));
        }
        // Overlapping lints would produce garbled fixes; keep the most important.
        out.sort_by_key(|(priority, s)| (*priority, s.start));
        let mut kept: Vec<Suggestion> = Vec::new();
        for (_, s) in out {
            if !kept.iter().any(|k| crate::text::overlaps(&k.range(), &s.range())) {
                kept.push(s);
            }
        }
        kept.sort_by_key(|s| s.start);
        kept
    }
}

fn category_of(kind: LintKind) -> Category {
    match kind {
        LintKind::Spelling | LintKind::Typo => Category::Spelling,
        LintKind::Punctuation | LintKind::Formatting => Category::Punctuation,
        LintKind::Capitalization => Category::Capitalisation,
        LintKind::Style | LintKind::Readability | LintKind::Redundancy | LintKind::Repetition | LintKind::Enhancement => {
            Category::Style
        }
        _ => Category::Grammar,
    }
}

impl Rules {
    /// Whether `word` is in the curated or user dictionary.
    pub fn is_word(&self, word: &str) -> bool {
        use harper_core::spell::Dictionary;
        self.dictionary.contains_word_str(word) || self.dictionary.contains_word_str(&word.to_lowercase())
    }
}
