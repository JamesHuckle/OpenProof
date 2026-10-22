//! OpenProof engine: instant Harper rules plus sentence-by-sentence
//! corrections from a small local language model.
//!
//! ```no_run
//! use openproof_core::{CheckRequest, Engine, config::{Config, Paths}};
//! let engine = Engine::from_config(Config::default(), Paths::discover());
//! let result = engine.check(&CheckRequest::new("i has a apple."));
//! for s in &result.suggestions {
//!     println!("{} -> {:?}", s.original, s.replacements);
//! }
//! ```

pub mod config;
pub mod diff;
pub mod llm;
pub mod models;
mod process;
pub mod prompt;
mod rules;
pub mod text;

use std::collections::{HashMap, HashSet};
use std::hash::{DefaultHasher, Hash, Hasher};
use std::ops::Range;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};

use config::{Config, Paths};
use diff::Edit;
use llm::{LocalLlm, LocalLlmSettings, Llm, RemoteLlm};
use rules::Rules;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Category {
    Spelling,
    Grammar,
    Punctuation,
    Capitalisation,
    Style,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Source {
    /// Harper's rule engine (instant).
    Rules,
    /// The language model.
    Model,
}

/// One suggested change to the checked text.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Suggestion {
    /// Stable id: the same mistake in the same sentence keeps its id, which
    /// is what "ignore" remembers.
    pub id: String,
    /// Byte offsets into the checked text.
    pub start: usize,
    pub end: usize,
    /// UTF-16 offsets, for JavaScript and Android clients.
    pub start_utf16: usize,
    pub end_utf16: usize,
    pub original: String,
    /// Best first.
    pub replacements: Vec<String>,
    pub message: String,
    pub category: Category,
    pub source: Source,
    /// A rule flag the model disagreed with (often a name or jargon). Shown,
    /// but left out of "accept all" and `corrected`.
    #[serde(default)]
    pub tentative: bool,
}

impl Suggestion {
    pub fn new(text: &str, range: Range<usize>, replacements: Vec<String>, message: String, category: Category, source: Source) -> Self {
        let original = text[range.clone()].to_string();
        let sentence = text::split_sentences(text)
            .into_iter()
            .find(|s| s.range.start <= range.start && range.end <= s.range.end)
            .map(|s| text[s.range].to_string())
            .unwrap_or_default();
        let mut h = DefaultHasher::new();
        (&sentence, &original, replacements.first()).hash(&mut h);
        Self {
            id: format!("{:016x}", h.finish()),
            start: range.start,
            end: range.end,
            start_utf16: text::utf16_offset(text, range.start),
            end_utf16: text::utf16_offset(text, range.end),
            original,
            replacements,
            message,
            category,
            source,
            tentative: false,
        }
    }

    pub fn range(&self) -> Range<usize> {
        self.start..self.end
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct CheckRequest {
    pub text: String,
    /// Process name of the app the text is in (selects the style profile).
    pub app: String,
    /// Window title (some profiles match on it, e.g. Gmail in Chrome).
    pub title: String,
    /// Explicit style instruction; overrides the app profile.
    pub style: Option<String>,
    /// Ask the language model as well as the rules.
    pub use_model: bool,
    /// Only send finished sentences to the model (typing mode).
    pub only_complete: bool,
}

impl Default for CheckRequest {
    fn default() -> Self {
        Self { text: String::new(), app: String::new(), title: String::new(), style: None, use_model: true, only_complete: false }
    }
}

impl CheckRequest {
    pub fn new(text: impl Into<String>) -> Self {
        Self { text: text.into(), ..Default::default() }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CheckResult {
    pub text: String,
    pub suggestions: Vec<Suggestion>,
    /// `text` with the first replacement of every suggestion applied.
    pub corrected: String,
    /// Which model answered, if any.
    pub model: Option<String>,
    /// Why the model was skipped or failed (rules still ran).
    pub model_error: Option<String>,
    pub millis: u64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RewriteResult {
    pub text: String,
    pub rewritten: String,
    pub style: String,
    pub millis: u64,
}

/// User dictionary and ignored suggestions, persisted as plain text files.
#[derive(Default)]
struct WordLists {
    words: Vec<String>,
    ignored: HashSet<String>,
}

pub struct Engine {
    config: Mutex<Config>,
    paths: Paths,
    rules: Mutex<Rules>,
    llm: Option<Arc<dyn Llm>>,
    lists: Mutex<WordLists>,
    cache: Mutex<HashMap<u64, Option<Vec<Edit>>>>,
}

const CACHE_LIMIT: usize = 4000;

impl Engine {
    /// Builds the engine with the model backend described by `config.llm`.
    pub fn from_config(config: Config, paths: Paths) -> Self {
        let llm: Option<Arc<dyn Llm>> = match config.llm.mode.as_str() {
            "off" => None,
            "remote" => Some(Arc::new(RemoteLlm::new(
                &config.llm.endpoint,
                &config.llm.remote_model,
                std::env::var(&config.llm.api_key_env).ok(),
            ))),
            _ => {
                let _ = std::fs::create_dir_all(paths.logs());
                Some(LocalLlm::new(LocalLlmSettings {
                    server: paths.server_path(&config.llm),
                    model: paths.model_path(&config.llm.model),
                    gpu: config.llm.gpu,
                    threads: config.llm.threads,
                    ctx: config.llm.ctx,
                    idle_unload: Duration::from_secs(config.llm.idle_unload_secs.max(10)),
                    log_file: Some(paths.logs().join("llama-server.log")),
                    extra_args: config.llm.extra_args.clone(),
                }))
            }
        };
        Self::with_llm(config, paths, llm)
    }

    pub fn with_llm(config: Config, paths: Paths, llm: Option<Arc<dyn Llm>>) -> Self {
        let lists = load_lists(&paths);
        let rules = Rules::new(config.harper_dialect(), &lists.words);
        Self {
            config: Mutex::new(config),
            paths,
            rules: Mutex::new(rules),
            llm,
            lists: Mutex::new(lists),
            cache: Mutex::new(HashMap::new()),
        }
    }

    pub fn config(&self) -> Config {
        self.config.lock().unwrap().clone()
    }

    pub fn paths(&self) -> &Paths {
        &self.paths
    }

    /// Swaps in a new configuration (dialect, styles). The model backend is
    /// kept; restart to change it.
    pub fn set_config(&self, config: Config) {
        let words = self.lists.lock().unwrap().words.clone();
        *self.rules.lock().unwrap() = Rules::new(config.harper_dialect(), &words);
        *self.config.lock().unwrap() = config;
        self.cache.lock().unwrap().clear();
    }

    pub fn llm(&self) -> Option<&Arc<dyn Llm>> {
        self.llm.as_ref()
    }

    /// Words in the user dictionary.
    pub fn words(&self) -> Vec<String> {
        self.lists.lock().unwrap().words.clone()
    }

    /// Adds a word to the dictionary: it is never flagged or changed again.
    pub fn add_word(&self, word: &str) -> Result<(), String> {
        let word = word.trim().to_string();
        if word.is_empty() || word.contains(char::is_whitespace) && word.split_whitespace().count() > 4 {
            return Err("not a word".into());
        }
        let words = {
            let mut lists = self.lists.lock().unwrap();
            if lists.words.iter().any(|w| w == &word) {
                return Ok(());
            }
            lists.words.push(word.clone());
            lists.words.clone()
        };
        append_line(&self.paths.dictionary(), &word)?;
        *self.rules.lock().unwrap() = Rules::new(self.config.lock().unwrap().harper_dialect(), &words);
        self.cache.lock().unwrap().clear();
        Ok(())
    }

    pub fn remove_word(&self, word: &str) -> Result<(), String> {
        let words = {
            let mut lists = self.lists.lock().unwrap();
            lists.words.retain(|w| w != word);
            lists.words.clone()
        };
        write_lines(&self.paths.dictionary(), &words)?;
        *self.rules.lock().unwrap() = Rules::new(self.config.lock().unwrap().harper_dialect(), &words);
        self.cache.lock().unwrap().clear();
        Ok(())
    }

    /// Hides a suggestion (by id) from now on.
    pub fn ignore(&self, suggestion_id: &str) -> Result<(), String> {
        if self.lists.lock().unwrap().ignored.insert(suggestion_id.to_string()) {
            append_line(&self.paths.ignored(), suggestion_id)?;
        }
        Ok(())
    }

    fn style_for(&self, req: &CheckRequest) -> String {
        req.style.clone().unwrap_or_else(|| self.config.lock().unwrap().style_for(&req.app, &req.title))
    }

    /// Words from the user dictionary that occur in `text`.
    fn keep_words(&self, text: &str) -> Vec<String> {
        let lower = text.to_lowercase();
        self.lists.lock().unwrap().words.iter().filter(|w| lower.contains(&w.to_lowercase())).cloned().collect()
    }

    /// Rules only: microseconds to milliseconds, no model.
    pub fn check_rules(&self, text: &str) -> Vec<Suggestion> {
        let protected = text::protected_spans(text);
        let lists = self.lists.lock().unwrap();
        let mut out = self.rules.lock().unwrap().check(text);
        out.retain(|s| !lists.ignored.contains(&s.id) && !protected.iter().any(|p| text::overlaps(&s.range(), p)));
        out
    }

    /// Full check: rules for everything, plus the model for each sentence.
    pub fn check(&self, req: &CheckRequest) -> CheckResult {
        let started = Instant::now();
        let text = req.text.as_str();
        let mut rule_suggestions = self.check_rules(text);
        let mut model_suggestions = Vec::new();
        let mut model_error = None;
        let mut model_name = None;
        let mut checked_sentences: Vec<Range<usize>> = Vec::new();

        if req.use_model && let Some(llm) = &self.llm {
            let style = self.style_for(req);
            let dialect = self.config.lock().unwrap().dialect_name();
            model_name = Some(llm.describe());
            let protected = text::protected_spans(text);
            for sentence in text::split_sentences(text) {
                if req.only_complete && !sentence.complete {
                    continue;
                }
                let s = &text[sentence.range.clone()];
                if s.split_whitespace().count() < 2 || !s.chars().any(char::is_alphabetic) {
                    continue;
                }
                match self.correct_sentence(llm.as_ref(), s, dialect, &style) {
                    Ok(edits) => {
                        checked_sentences.push(sentence.range.clone());
                        let keep = self.keep_words(s);
                        for e in edits {
                            let range = sentence.range.start + e.range.start..sentence.range.start + e.range.end;
                            if protected.iter().any(|p| text::overlaps(&range, p)) {
                                continue;
                            }
                            let original = &text[range.clone()];
                            if keep.iter().any(|w| original.contains(w.as_str()) && !e.replacement.contains(w.as_str())) {
                                continue;
                            }
                            let category = classify(original, &e.replacement, |w| self.rules.lock().unwrap().is_word(w));
                            model_suggestions.push(Suggestion::new(
                                text,
                                range,
                                vec![e.replacement.clone()],
                                message_for(category).into(),
                                category,
                                Source::Model,
                            ));
                        }
                    }
                    Err(err) => {
                        model_error = Some(err);
                        break; // rules still apply; don't hammer a broken backend
                    }
                }
            }
        }

        // The model has read the whole sentence, so where both flag the same
        // words its fix wins. A rule spelling flag inside a sentence the model
        // checked and left alone is usually a name or jargon: keep it, but as
        // tentative.
        rule_suggestions.retain(|r| !model_suggestions.iter().any(|m| text::overlaps(&r.range(), &m.range())));
        for r in &mut rule_suggestions {
            let in_checked = checked_sentences.iter().any(|c| c.start <= r.start && r.end <= c.end);
            r.tentative = in_checked && r.category == Category::Spelling;
        }
        let ignored = self.lists.lock().unwrap().ignored.clone();
        model_suggestions.retain(|s| !ignored.contains(&s.id));

        let mut suggestions = rule_suggestions;
        suggestions.extend(model_suggestions);
        suggestions.sort_by_key(|s| (s.start, s.end));
        let edits: Vec<Edit> = suggestions
            .iter()
            .filter(|s| !s.tentative)
            .map(|s| Edit { range: s.range(), replacement: s.replacements[0].clone() })
            .collect();
        CheckResult {
            corrected: diff::apply_edits(text, &edits),
            text: text.to_string(),
            suggestions,
            model: model_name,
            model_error,
            millis: started.elapsed().as_millis() as u64,
        }
    }

    /// Model corrections for one sentence, cached by content and context.
    fn correct_sentence(&self, llm: &dyn Llm, sentence: &str, dialect: &str, style: &str) -> Result<Vec<Edit>, String> {
        let keep = self.keep_words(sentence);
        let mut h = DefaultHasher::new();
        (sentence, dialect, style, &keep).hash(&mut h);
        let key = h.finish();
        if let Some(cached) = self.cache.lock().unwrap().get(&key) {
            return Ok(cached.clone().unwrap_or_default());
        }
        let system = prompt::correction_system(dialect, style, &keep);
        let max_tokens = (sentence.len() / 2 + 64) as u32;
        let raw = llm.complete(&system, sentence, max_tokens)?;
        let corrected = prompt::clean_output(sentence, &raw);
        let edits = accept_correction(sentence, &corrected);
        let mut cache = self.cache.lock().unwrap();
        if cache.len() > CACHE_LIMIT {
            cache.clear();
        }
        cache.insert(key, edits.clone());
        Ok(edits.unwrap_or_default())
    }

    /// Rewrites the whole text in the app's (or the given) style.
    pub fn rewrite(&self, req: &CheckRequest) -> Result<RewriteResult, String> {
        let started = Instant::now();
        let llm = self.llm.as_ref().ok_or("rewriting needs a language model (llm.mode is off)")?;
        let style = self.style_for(req);
        let dialect = self.config.lock().unwrap().dialect_name();
        let system = prompt::rewrite_system(dialect, &style, &self.keep_words(&req.text));
        let raw = llm.complete(&system, &req.text, (req.text.len() + 128) as u32)?;
        let rewritten = prompt::clean_output(&req.text, &raw);
        if rewritten.is_empty() {
            return Err("the model returned nothing".into());
        }
        Ok(RewriteResult { text: req.text.clone(), rewritten, style, millis: started.elapsed().as_millis() as u64 })
    }
}

/// Guards against a small model rewriting or answering instead of
/// correcting. Returns `None` when the output is rejected.
fn accept_correction(original: &str, corrected: &str) -> Option<Vec<Edit>> {
    if corrected.is_empty() {
        return None;
    }
    let (lo, co) = (original.chars().count() as f32, corrected.chars().count() as f32);
    if co < lo * 0.6 || co > lo * 1.5 + 8.0 {
        return None;
    }
    // A question stays a question; an answer to it is not a correction.
    if original.trim_end().ends_with('?') && !corrected.trim_end().ends_with('?') {
        return None;
    }
    // A correction stays close to the original letter for letter; an
    // answer or a rewrite does not.
    let distance = edit_distance(&original.to_lowercase(), &corrected.to_lowercase()) as f32;
    if distance / lo.max(co).max(1.0) > 0.35 {
        return None;
    }
    Some(diff::word_edits(original, corrected))
}

fn edit_distance(a: &str, b: &str) -> usize {
    let b: Vec<char> = b.chars().collect();
    let mut prev: Vec<usize> = (0..=b.len()).collect();
    for (i, ca) in a.chars().enumerate() {
        let mut cur = vec![i + 1; b.len() + 1];
        for (j, cb) in b.iter().enumerate() {
            cur[j + 1] = (prev[j] + usize::from(ca != *cb)).min(prev[j + 1] + 1).min(cur[j] + 1);
        }
        prev = cur;
    }
    prev[b.len()]
}

fn classify(original: &str, replacement: &str, is_word: impl Fn(&str) -> bool) -> Category {
    let letters = |s: &str| s.chars().filter(|c| c.is_alphanumeric() || *c == '\'').collect::<String>();
    if letters(original) == letters(replacement) {
        return if original.to_lowercase() == replacement.to_lowercase() { Category::Capitalisation } else { Category::Punctuation };
    }
    // A single unknown word swapped for another is a spelling fix; a real
    // word swapped for another form (has/had, their/there) is grammar.
    let words: Vec<&str> = original.split_whitespace().collect();
    if words.len() == 1 && replacement.split_whitespace().count() == 1 {
        let w = letters(words[0]);
        if !w.is_empty() && !is_word(&w) {
            return Category::Spelling;
        }
    }
    Category::Grammar
}

fn message_for(c: Category) -> &'static str {
    match c {
        Category::Spelling => "Spelling",
        Category::Grammar => "Grammar",
        Category::Punctuation => "Punctuation",
        Category::Capitalisation => "Capitalisation",
        Category::Style => "Style",
    }
}

fn load_lists(paths: &Paths) -> WordLists {
    let read = |p: std::path::PathBuf| -> Vec<String> {
        std::fs::read_to_string(p)
            .unwrap_or_default()
            .lines()
            .map(str::trim)
            .filter(|l| !l.is_empty() && !l.starts_with('#'))
            .map(str::to_string)
            .collect()
    };
    WordLists { words: read(paths.dictionary()), ignored: read(paths.ignored()).into_iter().collect() }
}

fn append_line(path: &std::path::Path, line: &str) -> Result<(), String> {
    use std::io::Write;
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir).map_err(|e| e.to_string())?;
    }
    let mut f = std::fs::OpenOptions::new().create(true).append(true).open(path).map_err(|e| e.to_string())?;
    writeln!(f, "{line}").map_err(|e| e.to_string())
}

fn write_lines(path: &std::path::Path, lines: &[String]) -> Result<(), String> {
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir).map_err(|e| e.to_string())?;
    }
    let mut body = lines.join("\n");
    body.push('\n');
    std::fs::write(path, body).map_err(|e| e.to_string())
}

#[cfg(test)]
mod tests {
    use super::accept_correction;

    #[test]
    fn guard_accepts_fixes_and_rejects_answers() {
        assert!(accept_correction("i recieved you're email yesterday.", "I received your email yesterday.").is_some_and(|e| !e.is_empty()));
        assert!(accept_correction("this are bad.", "This is bad.").is_some());
        assert!(accept_correction("Can you write me a poem about the sea?", "Sure! Waves roll in under a silver moon.").is_none());
        assert!(accept_correction("Is the demo ready?", "Yes, the demo is ready.").is_none());
    }
}
