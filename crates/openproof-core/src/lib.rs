//! OpenProof engine: sentence-by-sentence corrections from a small local
//! language model, with guards that keep it to fixing mistakes.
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
pub mod process;
pub mod prompt;
pub mod text;
pub mod words;

use std::collections::{HashMap, HashSet};
use std::hash::{DefaultHasher, Hash, Hasher};
use std::ops::Range;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};

use config::{Config, Paths};
use diff::Edit;
use llm::{FallbackLlm, LocalLlm, LocalLlmSettings, Llm, RemoteLlm};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Category {
    Spelling,
    Grammar,
    Punctuation,
    Capitalisation,
    Style,
    /// The whole sentence is hard to follow; the suggestion rewrites it.
    Clarity,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Source {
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
    /// Only send finished sentences to the model (typing mode).
    pub only_complete: bool,
    /// Also ask whether whole sentences are clear (if enabled in the
    /// config). The desktop app first checks without it, so word fixes
    /// show sooner, then again with it.
    pub clarity: bool,
    /// At most this many model calls; sentences beyond it are left out
    /// (cached ones still count). Lets the desktop app check a long text a
    /// sentence at a time and stay responsive. `Some(0)`: cache only.
    pub model_budget: Option<usize>,
}

impl Default for CheckRequest {
    fn default() -> Self {
        Self { text: String::new(), app: String::new(), title: String::new(), style: None, only_complete: false, clarity: true, model_budget: None }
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
    /// Why the model was skipped or failed.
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
    llm: Option<Arc<dyn Llm>>,
    lists: Mutex<WordLists>,
    cache: Mutex<HashMap<u64, Option<Vec<Edit>>>>,
    clarity_cache: Mutex<HashMap<u64, Option<String>>>,
}

const CACHE_LIMIT: usize = 4000;

impl Engine {
    /// Builds the engine with the model backend described by `config.llm`.
    pub fn from_config(config: Config, paths: Paths) -> Self {
        let local = || {
            let _ = std::fs::create_dir_all(paths.logs());
            LocalLlm::new(LocalLlmSettings {
                server: paths.server_path(&config.llm),
                model: paths.model_path(&config.llm.model),
                gpu: config.llm.gpu,
                threads: config.llm.threads,
                ctx: config.llm.ctx,
                idle_unload: Duration::from_secs(config.llm.idle_unload_secs.max(10)),
                log_file: Some(paths.logs().join("llama-server.log")),
                extra_args: config.llm.extra_args.clone(),
            })
        };
        let llm: Option<Arc<dyn Llm>> = match config.llm.mode.as_str() {
            "off" => None,
            "remote" => {
                let remote = RemoteLlm::new(
                    &config.llm.endpoint,
                    &config.llm.remote_model,
                    std::env::var(&config.llm.api_key_env).ok(),
                    &config.llm.reasoning_effort,
                );
                if config.llm.offline_fallback && paths.model_path(&config.llm.model).exists() {
                    Some(Arc::new(FallbackLlm::new(remote, local())))
                } else {
                    Some(Arc::new(remote))
                }
            }
            _ => Some(local()),
        };
        Self::with_llm(config, paths, llm)
    }

    pub fn with_llm(config: Config, paths: Paths, llm: Option<Arc<dyn Llm>>) -> Self {
        let lists = load_lists(&paths);
        Self {
            config: Mutex::new(config),
            paths,
            llm,
            lists: Mutex::new(lists),
            cache: Mutex::new(HashMap::new()),
            clarity_cache: Mutex::new(HashMap::new()),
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
        *self.config.lock().unwrap() = config;
        self.clear_caches();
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
        {
            let mut lists = self.lists.lock().unwrap();
            if lists.words.iter().any(|w| w == &word) {
                return Ok(());
            }
            lists.words.push(word.clone());
        }
        append_line(&self.paths.dictionary(), &word)?;
        self.clear_caches();
        Ok(())
    }

    pub fn remove_word(&self, word: &str) -> Result<(), String> {
        let words = {
            let mut lists = self.lists.lock().unwrap();
            lists.words.retain(|w| w != word);
            lists.words.clone()
        };
        write_lines(&self.paths.dictionary(), &words)?;
        self.clear_caches();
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

    /// Context for word-level fixes: an explicit style or the app's own
    /// rules ("lowercase is fine in Slack"), never the general tone, which
    /// invites rewording correct text. Tone shapes rewrites only.
    fn fix_style(&self, req: &CheckRequest) -> String {
        if let Some(s) = &req.style {
            return s.clone();
        }
        let cfg = self.config.lock().unwrap();
        cfg.profile_for(&req.app, &req.title)
            .filter(|p| !p.style.trim().is_empty())
            .map_or_else(|| "Keep my voice. Fix mistakes only.".to_string(), |p| p.style.clone())
    }

    /// Words from the user dictionary that occur in `text`.
    fn keep_words(&self, text: &str) -> Vec<String> {
        let lower = text.to_lowercase();
        self.lists.lock().unwrap().words.iter().filter(|w| lower.contains(&w.to_lowercase())).cloned().collect()
    }

    /// Checks every sentence with the model. Results are cached per
    /// sentence, so re-checking a long text only costs the changed sentences.
    pub fn check(&self, req: &CheckRequest) -> CheckResult {
        let started = Instant::now();
        let text = req.text.as_str();
        let mut suggestions = Vec::new();
        let mut clarity_suggestions = Vec::new();
        let mut model_error = None;
        let mut model_name = None;

        match &self.llm {
            None => model_error = Some("the language model is off (llm.mode = \"off\")".to_string()),
            Some(llm) => {
                let (style, fix_style) = (self.style_for(req), self.fix_style(req));
                let dialect = self.config.lock().unwrap().dialect_name();
                model_name = Some(llm.describe());
                let protected = text::protected_spans(text);
                let ignored = self.lists.lock().unwrap().ignored.clone();
                let clarity = req.clarity && self.config.lock().unwrap().clarity;
                let helpful = self.helpful_suggestions();
                let mut budget = req.model_budget.unwrap_or(usize::MAX);
                for sentence in text::split_sentences(text) {
                    if req.only_complete && !sentence.complete {
                        continue;
                    }
                    let s = &text[sentence.range.clone()];
                    if s.split_whitespace().count() < 2 || !s.chars().any(char::is_alphabetic) {
                        continue;
                    }
                    if !self.cache.lock().unwrap().contains_key(&self.correction_key(s, dialect, &fix_style)) {
                        if budget == 0 {
                            continue;
                        }
                        budget -= 1;
                    }
                    match self.correct_sentence(llm.as_ref(), s, dialect, &fix_style) {
                        Ok(fixes) => {
                            let keep = self.keep_words(s);
                            let edits = fixes.clone().unwrap_or_default();
                            let clarity_cached = || self.clarity_cache.lock().unwrap().contains_key(&clarity_key(s, dialect, &style, helpful));
                            if clarity
                                && sentence.complete
                                && s.split_whitespace().count() >= 5
                                && (helpful || looks_garbled(&fixes))
                                && (clarity_cached() || budget.checked_sub(1).map(|b| budget = b).is_some())
                            {
                                let corrected = diff::apply_edits(s, &edits);
                                match self.clarify_sentence(llm.as_ref(), s, &corrected, dialect, &style, helpful) {
                                    Ok(Some(rewrite))
                                        if protected.iter().filter(|p| text::overlaps(&sentence.range, p)).all(|p| rewrite.contains(&text[p.clone()]))
                                            && keep.iter().all(|w| rewrite.contains(w.as_str())) =>
                                    {
                                        let message = if looks_garbled(&fixes) { message_for(Category::Clarity) } else { "Clearer wording" };
                                        let s = Suggestion::new(text, sentence.range.clone(), vec![rewrite], message.into(), Category::Clarity, Source::Model);
                                        if !ignored.contains(&s.id) {
                                            clarity_suggestions.push(s);
                                        }
                                    }
                                    Ok(_) => {}
                                    Err(err) => model_error = Some(err),
                                }
                            }
                            for e in edits {
                                let range = sentence.range.start + e.range.start..sentence.range.start + e.range.end;
                                if protected.iter().any(|p| text::overlaps(&range, p)) {
                                    continue;
                                }
                                let original = &text[range.clone()];
                                if keep.iter().any(|w| original.contains(w.as_str()) && !e.replacement.contains(w.as_str())) {
                                    continue;
                                }
                                let category = classify(original, &e.replacement, words::is_word);
                                let s = Suggestion::new(text, range, vec![e.replacement.clone()], message_for(category).into(), category, Source::Model);
                                if !ignored.contains(&s.id) {
                                    suggestions.push(s);
                                }
                            }
                        }
                        Err(err) => {
                            model_error = Some(err);
                            break; // don't hammer a broken backend
                        }
                    }
                }
            }
        }

        // Word-level fixes make up `corrected`; sentence rewrites are only
        // ever applied one by one, when the user asks.
        let edits: Vec<Edit> = suggestions.iter().map(|s| Edit { range: s.range(), replacement: s.replacements[0].clone() }).collect();
        suggestions.extend(clarity_suggestions);
        suggestions.sort_by_key(|s| (s.start, s.category == Category::Clarity));
        CheckResult {
            corrected: diff::apply_edits(text, &edits),
            text: text.to_string(),
            suggestions,
            model: model_name,
            model_error,
            millis: started.elapsed().as_millis() as u64,
        }
    }

    fn correction_key(&self, sentence: &str, dialect: &str, style: &str) -> u64 {
        let mut h = DefaultHasher::new();
        (sentence, dialect, style, &self.keep_words(sentence)).hash(&mut h);
        h.finish()
    }

    /// Whether checking `req` will have to ask the model (some sentence is
    /// not cached yet), so the app can show that it is working.
    pub fn needs_model(&self, req: &CheckRequest) -> bool {
        if self.llm.is_none() {
            return false;
        }
        let (style, fix_style) = (self.style_for(req), self.fix_style(req));
        let (dialect, clarity) = {
            let c = self.config.lock().unwrap();
            (c.dialect_name(), req.clarity && c.clarity)
        };
        text::split_sentences(&req.text).into_iter().any(|sentence| {
            let s = &req.text[sentence.range.clone()];
            if (req.only_complete && !sentence.complete) || s.split_whitespace().count() < 2 || !s.chars().any(char::is_alphabetic) {
                return false;
            }
            let Some(fixes) = self.cache.lock().unwrap().get(&self.correction_key(s, dialect, &fix_style)).cloned() else {
                return true;
            };
            let helpful = self.helpful_suggestions();
            clarity
                && sentence.complete
                && s.split_whitespace().count() >= 5
                && (helpful || looks_garbled(&fixes))
                && !self.clarity_cache.lock().unwrap().contains_key(&clarity_key(s, dialect, &style, helpful))
        })
    }

    /// Whether every sentence (not only garbled ones) is offered clearer wording.
    fn helpful_suggestions(&self) -> bool {
        self.config.lock().unwrap().suggestions.eq_ignore_ascii_case("helpful")
    }

    /// Model corrections for one sentence, cached by content and context.
    /// `None` when the model's answer was rejected (it rewrote or answered
    /// the sentence instead of correcting it).
    fn correct_sentence(&self, llm: &dyn Llm, sentence: &str, dialect: &str, style: &str) -> Result<Option<Vec<Edit>>, String> {
        let keep = self.keep_words(sentence);
        let key = self.correction_key(sentence, dialect, style);
        if let Some(cached) = self.cache.lock().unwrap().get(&key) {
            return Ok(cached.clone());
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
        Ok(edits)
    }

    /// A clearer rewrite of `sentence` if the model finds it hard to follow,
    /// or with `helpful`, if clearer or more precise wording would improve it
    /// (`corrected` is the sentence with its word-level fixes applied).
    fn clarify_sentence(&self, llm: &dyn Llm, sentence: &str, corrected: &str, dialect: &str, style: &str, helpful: bool) -> Result<Option<String>, String> {
        let key = clarity_key(sentence, dialect, style, helpful);
        if let Some(cached) = self.clarity_cache.lock().unwrap().get(&key) {
            return Ok(cached.clone());
        }
        let system = if helpful { prompt::polish_system(dialect, style) } else { prompt::clarity_system(dialect, style) };
        let raw = llm.complete_in(1, &system, sentence, (sentence.len() / 2 + 64) as u32)?;
        let rewrite = accept_clarity(sentence, corrected, &prompt::clean_output(sentence, &raw), helpful);
        let mut cache = self.clarity_cache.lock().unwrap();
        if cache.len() > CACHE_LIMIT {
            cache.clear();
        }
        cache.insert(key, rewrite.clone());
        Ok(rewrite)
    }

    fn clear_caches(&self) {
        self.cache.lock().unwrap().clear();
        self.clarity_cache.lock().unwrap().clear();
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

/// Only sentences with real trouble get the clarity check: two or more
/// mistakes, or a correction so heavy it was rejected. Clean sentences and
/// single slips never get rewritten (and cost no extra model call).
fn looks_garbled(fixes: &Option<Vec<Edit>>) -> bool {
    fixes.as_ref().is_none_or(|e| e.len() >= 2)
}

fn clarity_key(sentence: &str, dialect: &str, style: &str, helpful: bool) -> u64 {
    let mut h = DefaultHasher::new();
    ("clarity", sentence, dialect, style, helpful).hash(&mut h);
    h.finish()
}

/// Keeps a clarity rewrite only if the model really rewrote the sentence
/// (not just the word fixes), kept its content, and didn't answer it.
/// `helpful` rewrites may be small, but must change at least one word:
/// punctuation alone is never worth a suggestion.
fn accept_clarity(original: &str, corrected: &str, rewrite: &str, helpful: bool) -> Option<String> {
    let rewrite = rewrite.trim();
    let bare = rewrite.trim_matches(|c: char| !c.is_alphanumeric());
    if bare.is_empty() || bare.eq_ignore_ascii_case("ok") || rewrite.contains('\n') {
        return None;
    }
    if original.trim_end().ends_with('?') && !rewrite.ends_with('?') {
        return None;
    }
    let (lo, lr) = (original.chars().count() as f32, rewrite.chars().count() as f32);
    if lr < lo * 0.5 || lr > lo * 2.0 + 10.0 {
        return None;
    }
    // Most of the meaningful words survive a rewrite; an answer doesn't keep them.
    let content: Vec<String> = original
        .split(|c: char| !c.is_alphanumeric() && c != '\'')
        .filter(|w| w.chars().count() >= 4)
        .map(str::to_lowercase)
        .collect();
    let lower = rewrite.to_lowercase();
    if content.len() >= 3 && (content.iter().filter(|w| lower.contains(w.as_str())).count() as f32) < content.len() as f32 * 0.3 {
        return None;
    }
    // Just the word fixes again: the word-level suggestions already cover it.
    // A sentence with no fixes may get a small wording change; one that has
    // fixes only gets a real rewrite, not the fixes reworded.
    if helpful && corrected == original {
        let words = |s: &str| s.split(|c: char| !c.is_alphanumeric() && c != '\'').filter(|w| !w.is_empty()).map(str::to_lowercase).collect::<Vec<_>>();
        if words(corrected) == words(rewrite) {
            return None;
        }
    } else {
        let d = edit_distance(&corrected.to_lowercase(), &lower) as f32;
        if d / lr.max(corrected.chars().count() as f32).max(1.0) < 0.15 {
            return None;
        }
    }
    Some(rewrite.to_string())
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
    if letters(original).to_lowercase() == letters(replacement).to_lowercase() {
        return if letters(original) != letters(replacement) { Category::Capitalisation } else { Category::Punctuation };
    }
    // A single unknown word swapped for another is a spelling fix; a real
    // word swapped for another form (has/had, their/there) is grammar.
    let words: Vec<&str> = original.split_whitespace().collect();
    if words.len() == 1 && replacement.split_whitespace().count() == 1 {
        let w = letters(words[0]);
        if !w.is_empty() && !w.chars().all(|c| c.is_ascii_digit()) && !is_word(&w) {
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
        Category::Clarity => "Clarity",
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
    fn clarity_keeps_real_rewrites_only() {
        use super::accept_clarity;
        let o = "me going shop later maybe you want thing from it buy";
        assert!(accept_clarity(o, o, "I'm going to the shop later. Do you want me to buy anything?", false).is_some());
        assert!(accept_clarity(o, o, "OK", false).is_none());
        assert!(accept_clarity("I has went home.", "I went home.", "I went home.", false).is_none());
        assert!(accept_clarity("Can you tell me what the plan for the launch is?", "Can you tell me what the plan for the launch is?", "The plan is to launch on Monday.", false).is_none());
        // Helpful mode: a small wording change counts, punctuation alone doesn't.
        let s = "Can we sort the thing we talked about by Friday?";
        assert!(accept_clarity(s, s, "Can we sort out what we discussed by Friday?", true).is_some());
        let t = "Great to see you, the kids loved it.";
        assert!(accept_clarity(t, t, "Great to see you. The kids loved it.", true).is_none());
    }

    /// A stand-in model that fixes "teh" and counts its calls.
    struct FakeLlm(std::sync::atomic::AtomicUsize);

    impl super::Llm for FakeLlm {
        fn complete(&self, _system: &str, user: &str, _max_tokens: u32) -> Result<String, String> {
            self.0.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            Ok(user.replace("teh", "the"))
        }
        fn describe(&self) -> String {
            "fake".into()
        }
    }

    #[test]
    fn model_budget_checks_a_sentence_at_a_time() {
        use super::*;
        let llm = Arc::new(FakeLlm(Default::default()));
        let dir = std::env::temp_dir().join(format!("openproof-budget-{}", std::process::id()));
        let config = Config { clarity: false, ..Config::default() };
        let engine = Engine::with_llm(config, Paths { root: dir.clone() }, Some(llm.clone()));
        let text = "I saw teh cat today. Then teh dog came home. We had teh tea after.";
        let step = CheckRequest { text: text.into(), model_budget: Some(1), ..Default::default() };
        let counts: Vec<usize> = (0..3).map(|_| engine.check(&step).suggestions.len()).collect();
        assert_eq!(counts, [1, 2, 3], "one more sentence per step, earlier ones from the cache");
        assert!(!engine.needs_model(&step));
        assert_eq!(llm.0.load(std::sync::atomic::Ordering::Relaxed), 3);
        let cached_only = CheckRequest { text: format!("{text} And teh end."), model_budget: Some(0), ..Default::default() };
        assert_eq!(engine.check(&cached_only).suggestions.len(), 3, "cache only: the new sentence waits");
        assert_eq!(llm.0.load(std::sync::atomic::Ordering::Relaxed), 3);
        let _ = std::fs::remove_dir_all(dir);
    }

    /// A model that answers with a scripted mutation of each sentence.
    struct MutatingLlm(std::sync::Mutex<u64>);

    impl super::Llm for MutatingLlm {
        fn complete(&self, _system: &str, user: &str, _max_tokens: u32) -> Result<String, String> {
            let mut seed = self.0.lock().unwrap();
            let mut next = || {
                *seed = seed.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
                (*seed >> 33) as usize
            };
            let mut out: Vec<char> = user.chars().collect();
            for _ in 0..(next() % 4 + 1) {
                if out.is_empty() {
                    break;
                }
                let i = next() % out.len();
                let pieces = [" ", "\u{a0}", "-", ",", ".", "’", "'", "é", "😀", "the ", "s", ""];
                match next() % 4 {
                    0 => {
                        out.remove(i);
                    }
                    1 => out.splice(i..i, pieces[next() % pieces.len()].chars()).for_each(drop),
                    2 => out[i] = pieces[next() % pieces.len()].chars().next().unwrap_or(' '),
                    _ => out[i] = out[i].to_uppercase().next().unwrap_or(out[i]),
                }
            }
            Ok(out.into_iter().collect())
        }
        fn describe(&self) -> String {
            "mutating".into()
        }
    }

    #[test]
    fn suggestions_stay_on_character_boundaries() {
        use super::*;
        let texts = [
            "And in fact, we should look for latest releases of Flash and use that, presumably.\u{a0}",
            "Heads\u{a0}up, the King’s Cross\u{a0}train is late.\u{a0} I’ll be there by 7pm 😀 ok?",
            "Look like you are booked in for tomorow.\u{a0}\u{a0}Sound like a plan .",
            "café\u{a0}au lait — “quoted” words… and ‘more’.\u{a0}Done",
        ];
        for seed in 0..400u64 {
            let llm = Arc::new(MutatingLlm(std::sync::Mutex::new(seed)));
            let dir = std::env::temp_dir().join(format!("openproof-fuzz-{}-{seed}", std::process::id()));
            let engine = Engine::with_llm(Config::default(), Paths { root: dir.clone() }, Some(llm));
            for text in texts {
                for only_complete in [false, true] {
                    let r = engine.check(&CheckRequest { text: text.into(), only_complete, ..Default::default() });
                    for s in &r.suggestions {
                        assert!(text.is_char_boundary(s.start) && text.is_char_boundary(s.end), "seed {seed}: {s:?}");
                        // What the hover card shows around the mistake.
                        let sentence = text::split_sentences(text).into_iter().find(|x| x.range.start <= s.start && s.end <= x.range.end).map_or(s.start..s.end, |x| x.range);
                        let _ = (&text[sentence.start..s.start], &text[s.end..sentence.end]);
                    }
                }
            }
            let _ = std::fs::remove_dir_all(dir);
        }
    }

    #[test]
    fn guard_accepts_fixes_and_rejects_answers() {
        assert!(accept_correction("i recieved you're email yesterday.", "I received your email yesterday.").is_some_and(|e| !e.is_empty()));
        assert!(accept_correction("this are bad.", "This is bad.").is_some());
        assert!(accept_correction("Can you write me a poem about the sea?", "Sure! Waves roll in under a silver moon.").is_none());
        assert!(accept_correction("Is the demo ready?", "Yes, the demo is ready.").is_none());
    }
}
