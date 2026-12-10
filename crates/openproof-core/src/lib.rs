//! OpenProof engine: sentence-by-sentence corrections from a hosted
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
mod formatting;
mod punctuation;
mod quotes;
pub mod llm;
pub mod process;
pub mod prompt;
pub mod text;
pub mod usage;
pub mod words;

use std::collections::{HashMap, HashSet};
use std::hash::{DefaultHasher, Hash, Hasher};
use std::ops::Range;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};

use config::{Config, Paths};
use diff::Edit;
use llm::{Llm, RemoteLlm};

#[derive(Hash)]
struct CorrectionContext {
    style: String,
    optional_full_stop: bool,
}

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

/// A passage of whole sentences and how the proofreader would have it read.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Chunk {
    /// Byte offsets into the checked text.
    pub start: usize,
    pub end: usize,
    pub original: String,
    pub proposed: String,
    /// The sentence-by-sentence suggestions inside the passage.
    pub ids: Vec<String>,
    /// Proofread as a whole passage, not only sentence by sentence.
    pub holistic: bool,
    /// Why the whole-passage pass was not used, when it failed.
    #[serde(default)]
    pub note: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ProofreadResult {
    pub text: String,
    pub chunks: Vec<Chunk>,
    pub model_error: Option<String>,
    pub millis: u64,
    /// Of `millis`, the time spent on the sentence-by-sentence check.
    #[serde(default)]
    pub check_millis: u64,
}

/// The edits that turn `result.text` into the proofreader's draft, each
/// with its suggestion id: every word fix, except inside a sentence that
/// has a rewrite, which wins.
pub fn draft_edits(result: &CheckResult) -> Vec<(Edit, String)> {
    let rewrites: Vec<&Suggestion> = result.suggestions.iter().filter(|s| s.category == Category::Clarity).collect();
    result
        .suggestions
        .iter()
        .filter(|s| s.category == Category::Clarity || !rewrites.iter().any(|r| r.start <= s.start && s.end <= r.end))
        .map(|s| (Edit { range: s.range(), replacement: s.replacements[0].clone() }, s.id.clone()))
        .collect()
}

/// `result.text` in passages of about `words` words, each with its
/// sentence-by-sentence draft. With `changed_only`, just the passages that
/// change, each narrowed to the sentences that do (chunk-level highlighting).
pub fn chunks(result: &CheckResult, words: usize, changed_only: bool) -> Vec<Chunk> {
    let text = &result.text;
    let edits = draft_edits(result);
    let sentences = text::split_sentences(text);
    let around = |at: usize| sentences.iter().find(|s| s.range.start <= at && at <= s.range.end).map(|s| s.range.clone());
    text::chunks(text, words)
        .into_iter()
        .filter_map(|c| {
            let inside: Vec<&(Edit, String)> = edits.iter().filter(|(e, _)| c.start <= e.range.start && e.range.end <= c.end).collect();
            if changed_only && inside.is_empty() {
                return None;
            }
            let range = match (inside.iter().map(|(e, _)| e.range.start).min(), inside.iter().map(|(e, _)| e.range.end).max()) {
                (Some(first), Some(last)) if changed_only => {
                    around(first).map_or(first, |s| s.start).max(c.start)..around(last).map_or(last, |s| s.end).min(c.end)
                }
                _ => c,
            };
            let rebased: Vec<Edit> =
                inside.iter().map(|(e, _)| Edit { range: e.range.start - range.start..e.range.end - range.start, replacement: e.replacement.clone() }).collect();
            let original = text[range.clone()].to_string();
            Some(Chunk {
                start: range.start,
                end: range.end,
                proposed: diff::apply_edits(&original, &rebased),
                original,
                ids: inside.iter().map(|(_, id)| id.clone()).collect(),
                holistic: false,
                note: None,
            })
        })
        .collect()
}

impl Chunk {
    /// Just the part of the passage that changes: from the sentence with
    /// its first change to the sentence with its last. `None` if nothing
    /// changes.
    pub fn narrowed(&self) -> Option<Chunk> {
        let edits = diff::word_edits(&self.original, &self.proposed);
        let (first, last) = (edits.first()?.range.start, edits.last()?.range.end);
        let sentences = text::split_sentences(&self.original);
        let around = |at: usize| sentences.iter().find(|s| s.range.start <= at && at <= s.range.end).map(|s| s.range.clone());
        let range = around(first).map_or(first, |s| s.start)..around(last).map_or(last, |s| s.end);
        let range = range.start.min(first)..range.end.max(last);
        let inside: Vec<Edit> = edits
            .iter()
            .map(|e| Edit { range: e.range.start - range.start..e.range.end - range.start, replacement: e.replacement.clone() })
            .collect();
        let original = self.original[range.clone()].to_string();
        Some(Chunk {
            start: self.start + range.start,
            end: self.start + range.end,
            proposed: diff::apply_edits(&original, &inside),
            original,
            ids: self.ids.clone(),
            holistic: self.holistic,
            note: None,
        })
    }
}

/// User dictionary, ignored suggestions, turned-down changes and style
/// notes, persisted as plain text files.
#[derive(Default)]
struct WordLists {
    words: Vec<String>,
    ignored: HashSet<String>,
    /// (original, replacement) pairs never to suggest again.
    rejected: HashSet<(String, String)>,
    /// How the user likes their writing, in their words.
    notes: Vec<String>,
}

impl WordLists {
    fn rejects(&self, original: &str, replacement: &str) -> bool {
        self.rejected.contains(&(original.trim().to_string(), replacement.trim().to_string()))
    }
}

pub struct Engine {
    config: Mutex<Config>,
    paths: Paths,
    llm: Option<Arc<dyn Llm>>,
    lists: Mutex<WordLists>,
    cache: Mutex<HashMap<u64, Option<Vec<Edit>>>>,
    clarity_cache: Mutex<HashMap<u64, Option<String>>>,
    passage_cache: Mutex<HashMap<u64, String>>,
    /// Model calls under way (by cache key). A second request for the same
    /// sentence waits for the first instead of paying for it twice.
    in_flight: (Mutex<HashSet<u64>>, std::sync::Condvar),
}

const CACHE_LIMIT: usize = 4000;

impl Engine {
    /// Builds the engine with the model backend described by `config.llm`.
    pub fn from_config(config: Config, paths: Paths) -> Self {
        let llm: Option<Arc<dyn Llm>> = match config.llm.mode.as_str() {
            "off" => None,
            _ => {
                let llm = RemoteLlm::new(&config.llm.endpoint, &config.llm.remote_model, std::env::var(&config.llm.api_key_env).ok().filter(|k| !k.is_empty()), &config.llm.reasoning_effort)
                    .with_meter(usage::Meter::new(paths.usage(), config.llm.prices()));
                // A model on this computer needs no key.
                let local = ["://localhost", "://127.0.0.1"].iter().any(|h| config.llm.endpoint.contains(h));
                Some(Arc::new(if local { llm } else { llm.with_key_file(paths.secrets(), &config.llm.api_key_env) }))
            }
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
            passage_cache: Mutex::new(HashMap::new()),
            in_flight: Default::default(),
        }
    }

    /// Runs `call` unless the same model call (by `key`) is already under
    /// way on another thread; then waits for that one and returns `None`,
    /// so the caller reads its result from the cache.
    fn once<T>(&self, key: u64, call: impl FnOnce() -> T) -> Option<T> {
        let (set, done) = &self.in_flight;
        let mut running = set.lock().unwrap();
        if running.contains(&key) {
            // Bounded: a stuck call must not hold up its twin for ever.
            let _ = done.wait_timeout_while(running, Duration::from_secs(30), |r| r.contains(&key)).unwrap();
            return None;
        }
        running.insert(key);
        drop(running);
        struct Release<'a>(&'a (Mutex<HashSet<u64>>, std::sync::Condvar), u64);
        impl Drop for Release<'_> {
            fn drop(&mut self) {
                self.0.0.lock().unwrap().remove(&self.1);
                self.0.1.notify_all();
            }
        }
        let _release = Release(&self.in_flight, key);
        Some(call())
    }

    pub fn config(&self) -> Config {
        self.config.lock().unwrap().clone()
    }

    pub fn paths(&self) -> &Paths {
        &self.paths
    }

    /// Swaps in a new configuration (dialect, styles). The model backend is
    /// kept; restart to change it. The caches stay: they are keyed by
    /// dialect and style, so only sentences whose context changed are
    /// checked again.
    pub fn set_config(&self, config: Config) {
        *self.config.lock().unwrap() = config;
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
        // No cache to clear: the dictionary words in a sentence are part of
        // its cache key, so only sentences with this word are checked again.
        append_line(&self.paths.dictionary(), &word)
    }

    pub fn remove_word(&self, word: &str) -> Result<(), String> {
        let words = {
            let mut lists = self.lists.lock().unwrap();
            lists.words.retain(|w| w != word);
            lists.words.clone()
        };
        write_lines(&self.paths.dictionary(), &words)
    }

    /// Hides a suggestion (by id) from now on.
    pub fn ignore(&self, suggestion_id: &str) -> Result<(), String> {
        if self.lists.lock().unwrap().ignored.insert(suggestion_id.to_string()) {
            append_line(&self.paths.ignored(), suggestion_id)?;
        }
        Ok(())
    }

    /// Never suggests changing `original` to `replacement` again (the user
    /// turned it down and asked OpenProof to remember).
    pub fn reject(&self, original: &str, replacement: &str) -> Result<(), String> {
        let pair = (original.trim().to_string(), replacement.trim().to_string());
        let bad = |s: &str| s.contains(['\t', '\n', '\r']);
        if pair.0.is_empty() || bad(&pair.0) || bad(&pair.1) {
            return Err("not a single change".into());
        }
        if self.lists.lock().unwrap().rejected.insert(pair.clone()) {
            append_line(&self.paths.rejected(), &format!("{}\t{}", pair.0, pair.1))?;
        }
        Ok(())
    }

    /// Reads the dictionary, ignore list, turned-down changes and style
    /// notes again (after the user edited one of the files).
    pub fn reload_lists(&self) {
        *self.lists.lock().unwrap() = load_lists(&self.paths);
    }

    /// Style memory: notes on how the user likes their writing.
    pub fn notes(&self) -> Vec<String> {
        self.lists.lock().unwrap().notes.clone()
    }

    /// Remembers a note ("Keep my sign-off as Kind regards") for every
    /// later proofread, rewrite and wording suggestion.
    pub fn add_note(&self, note: &str) -> Result<(), String> {
        let note = note.split_whitespace().collect::<Vec<_>>().join(" ");
        if note.is_empty() {
            return Err("empty note".into());
        }
        {
            let mut lists = self.lists.lock().unwrap();
            if lists.notes.contains(&note) {
                return Ok(());
            }
            lists.notes.push(note.clone());
        }
        append_line(&self.paths.notes(), &note)
    }

    /// The writing style for wording suggestions, proofreading and
    /// rewrites: the app's (or the given) style plus the user's notes.
    fn style_for(&self, req: &CheckRequest) -> String {
        let style = req.style.clone().unwrap_or_else(|| self.config.lock().unwrap().style_for(&req.app, &req.title));
        let notes = self.notes();
        if notes.is_empty() { style } else { format!("{} The author's preferences: {}.", style.trim(), notes.join("; ")) }
    }

    /// Context for word-level fixes: an explicit style or the app's own
    /// rules ("lowercase is fine in Slack"), never the general tone, which
    /// invites rewording correct text. Tone shapes rewrites only.
    fn fix_style(&self, req: &CheckRequest) -> CorrectionContext {
        let cfg = self.config.lock().unwrap();
        let style = req.style.clone().unwrap_or_else(|| cfg.profile_for(&req.app, &req.title)
            .filter(|p| !p.style.trim().is_empty())
            .map_or_else(|| "Keep my voice. Fix mistakes only.".to_string(), |p| p.style.clone()));
        let app = req.app.to_lowercase();
        let app = app.trim_end_matches(".exe");
        let optional_full_stop = matches!(app, "whatsapp" | "whatsapp.root")
            || (matches!(app, "chrome" | "msedge" | "firefox" | "brave") && req.title.to_lowercase().contains("whatsapp"));
        CorrectionContext { style, optional_full_stop }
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
        // A whole check (the shortcut, the API): ask about every sentence
        // at once, so a long text takes about as long as its slowest one.
        if req.model_budget.is_none() {
            self.prefetch(req);
        }
        let text = req.text.as_str();
        let mut suggestions = Vec::new();
        let mut clarity_suggestions = Vec::new();
        let mut model_error = None;
        let mut model_name = None;

        match &self.llm {
            None => model_error = Some("the language model is off (llm.mode = \"off\")".to_string()),
            Some(llm) => {
                let fix_style = self.fix_style(req);
                let dialect = self.config.lock().unwrap().dialect_name();
                model_name = Some(llm.describe());
                let protected = text::protected_spans(text);
                let ignored = self.lists.lock().unwrap().ignored.clone();
                let rejects = |original: &str, replacement: &str| self.lists.lock().unwrap().rejects(original, replacement);
                let clarity = req.clarity && self.config.lock().unwrap().clarity;
                let mut budget = req.model_budget.unwrap_or(usize::MAX);
                for sentence in checked_sentences(text) {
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
                            let clarity_cached = || self.clarity_cache.lock().unwrap().contains_key(&clarity_key(s, dialect));
                            if clarity
                                && sentence.complete
                                && s.split_whitespace().count() >= 5
                                && looks_garbled(&fixes)
                                && (clarity_cached() || budget.checked_sub(1).map(|b| budget = b).is_some())
                            {
                                match self.clarify_sentence(llm.as_ref(), s, &diff::apply_edits(s, &edits), dialect) {
                                    Ok(Some(rewrite))
                                        if protected.iter().filter(|p| text::overlaps(&sentence.range, p)).all(|p| rewrite.contains(&text[p.clone()]))
                                            && keep.iter().all(|w| rewrite.contains(w.as_str())) =>
                                    {
                                        let rewrite = punctuation::correction(s, &quotes::correction(s, &rewrite), fix_style.optional_full_stop);
                                        let s = Suggestion::new(text, sentence.range.clone(), vec![rewrite], message_for(Category::Clarity).into(), Category::Clarity, Source::Model);
                                        if s.original != s.replacements[0] && !ignored.contains(&s.id) && !rejects(&s.original, &s.replacements[0]) {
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
                                if !ignored.contains(&s.id) && !rejects(&s.original, &s.replacements[0]) {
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

    fn correction_key(&self, sentence: &str, dialect: &str, style: &CorrectionContext) -> u64 {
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
        let fix_style = self.fix_style(req);
        let (dialect, clarity) = {
            let c = self.config.lock().unwrap();
            (c.dialect_name(), req.clarity && c.clarity)
        };
        checked_sentences(&req.text).any(|sentence| {
            let s = &req.text[sentence.range.clone()];
            if (req.only_complete && !sentence.complete) || s.split_whitespace().count() < 2 || !s.chars().any(char::is_alphabetic) {
                return false;
            }
            let Some(fixes) = self.cache.lock().unwrap().get(&self.correction_key(s, dialect, &fix_style)).cloned() else {
                return true;
            };
            clarity
                && sentence.complete
                && s.split_whitespace().count() >= 5
                && looks_garbled(&fixes)
                && !self.clarity_cache.lock().unwrap().contains_key(&clarity_key(s, dialect))
        })
    }

    /// Model corrections for one sentence, cached by content and context.
    /// `None` when the model's answer was rejected (it rewrote or answered
    /// the sentence instead of correcting it).
    fn correct_sentence(&self, llm: &dyn Llm, sentence: &str, dialect: &str, style: &CorrectionContext) -> Result<Option<Vec<Edit>>, String> {
        let keep = self.keep_words(sentence);
        let key = self.correction_key(sentence, dialect, style);
        if let Some(cached) = self.cache.lock().unwrap().get(&key) {
            return Ok(cached.clone());
        }
        let ask = || -> Result<Option<Vec<Edit>>, String> {
            let mut system = prompt::correction_system(dialect, &style.style, &keep);
            if style.optional_full_stop {
                system.push_str("\nIn this chat, a final full stop is optional. Preserve its presence or absence. Never remove an existing full stop or add a missing final full stop, even alongside another correction.");
            }
            let max_tokens = (sentence.len() / 2 + 64) as u32;
            let raw = llm.complete(&system, sentence, max_tokens)?;
            let corrected = formatting::correction(sentence, &prompt::clean_output(sentence, &raw));
            let corrected = quotes::correction(sentence, &corrected);
            let corrected = punctuation::correction(sentence, &corrected, style.optional_full_stop);
            let edits = accept_correction(sentence, &corrected);
            let mut cache = self.cache.lock().unwrap();
            if cache.len() > CACHE_LIMIT {
                cache.clear();
            }
            cache.insert(key, edits.clone());
            Ok(edits)
        };
        match self.once(key, ask) {
            Some(answer) => answer,
            // Asked meanwhile by another thread: its answer, or ask again if it failed.
            None => match self.cache.lock().unwrap().get(&key).cloned() {
                Some(cached) => Ok(cached),
                None => Err("the model did not answer".into()),
            },
        }
    }

    /// A corrected version of `sentence` if the model finds it makes no
    /// sense as written (`corrected` is the sentence with its word-level
    /// fixes applied).
    fn clarify_sentence(&self, llm: &dyn Llm, sentence: &str, corrected: &str, dialect: &str) -> Result<Option<String>, String> {
        let key = clarity_key(sentence, dialect);
        if let Some(cached) = self.clarity_cache.lock().unwrap().get(&key) {
            return Ok(cached.clone());
        }
        let ask = || -> Result<Option<String>, String> {
            let raw = llm.complete(&prompt::clarity_system(dialect), sentence, (sentence.len() / 2 + 64) as u32)?;
            let rewrite = accept_clarity(sentence, corrected, &prompt::clean_output(sentence, &raw));
            let mut cache = self.clarity_cache.lock().unwrap();
            if cache.len() > CACHE_LIMIT {
                cache.clear();
            }
            cache.insert(key, rewrite.clone());
            Ok(rewrite)
        };
        match self.once(key, ask) {
            Some(answer) => answer,
            None => match self.clarity_cache.lock().unwrap().get(&key).cloned() {
                Some(cached) => Ok(cached),
                None => Err("the model did not answer".into()),
            },
        }
    }

    /// Applies `picked` (suggestions from `result`) and returns the new text.
    /// The sentences they change are cached as checked, with the other
    /// suggestions in them carried over, so checking the new text costs no
    /// model call and the rest of the underlines stay where they are.
    pub fn accept(&self, req: &CheckRequest, result: &CheckResult, picked: &[Suggestion]) -> String {
        let text = &result.text;
        let chosen: Vec<&Suggestion> = result.suggestions.iter().filter(|s| picked.contains(s)).collect();
        let fix_style = self.fix_style(req);
        let dialect = self.config.lock().unwrap().dialect_name();
        let mut all = Vec::new();
        for sentence in text::split_sentences(text) {
            let r = sentence.range.clone();
            let mine: Vec<&Suggestion> = chosen.iter().copied().filter(|s| r.start <= s.start && s.end <= r.end).collect();
            if mine.is_empty() {
                continue;
            }
            let old = &text[r.clone()];
            if let Some(rewrite) = mine.iter().find(|s| s.category == Category::Clarity) {
                // The model's own rewrite: nothing left to fix in it.
                all.push(Edit { range: r.clone(), replacement: rewrite.replacements[0].clone() });
                self.seed_clean(req, &rewrite.replacements[0]);
                continue;
            }
            let accepted: Vec<Edit> = mine.iter().map(|s| Edit { range: s.start - r.start..s.end - r.start, replacement: s.replacements[0].clone() }).collect();
            all.extend(accepted.iter().map(|e| Edit { range: e.range.start + r.start..e.range.end + r.start, replacement: e.replacement.clone() }));
            let new = diff::apply_edits(old, &accepted);
            if text::split_sentences(&new).len() != 1 {
                continue; // the fix split the sentence: the next check sees it fresh
            }
            let cached = self.cache.lock().unwrap().get(&self.correction_key(old, dialect, &fix_style)).cloned().flatten();
            if let Some(left) = cached.and_then(|edits| remaining_edits(&edits, &accepted)) {
                let key = self.correction_key(&new, dialect, &fix_style);
                self.cache.lock().unwrap().insert(key, Some(left));
                let clarity = self.clarity_cache.lock().unwrap().get(&clarity_key(old, dialect)).cloned();
                if let Some(rewrite) = clarity {
                    self.clarity_cache.lock().unwrap().insert(clarity_key(&new, dialect), rewrite.filter(|w| *w != new));
                }
            }
        }
        diff::apply_edits(text, &all)
    }

    /// Records every sentence of `text` that isn't cached yet as correct:
    /// text the user just accepted from the model needs no second look.
    pub fn seed_clean(&self, req: &CheckRequest, text: &str) {
        let fix_style = self.fix_style(req);
        let dialect = self.config.lock().unwrap().dialect_name();
        for sentence in text::split_sentences(text) {
            let s = &text[sentence.range];
            let key = self.correction_key(s, dialect, &fix_style);
            self.cache.lock().unwrap().entry(key).or_insert_with(|| Some(Vec::new()));
            self.clarity_cache.lock().unwrap().entry(clarity_key(s, dialect)).or_insert(None);
        }
    }

    /// Proofreads `req.text` passage by passage (`chunk_words` words each):
    /// the sentence-by-sentence check (cached, so usually instant), grouped
    /// into passages. Only with an `instruction` ("more casual", "keep the
    /// sign-off") is each passage also rewritten as a whole, in parallel, to
    /// follow it; without one nothing is reworded.
    pub fn proofread(&self, req: &CheckRequest, instruction: &str) -> ProofreadResult {
        let started = Instant::now();
        self.prefetch(req);
        let result = self.check(&CheckRequest { only_complete: false, model_budget: None, clarity: true, ..req.clone() });
        let check_millis = started.elapsed().as_millis() as u64;
        let words = self.config.lock().unwrap().chunk_words;
        let mut chunks = chunks(&result, words, false);
        if let Some(llm) = &self.llm
            && result.model_error.is_none()
            && !instruction.trim().is_empty()
        {
            std::thread::scope(|scope| {
                let jobs: Vec<_> = chunks
                    .iter()
                    .map(|c| {
                        let (original, draft) = (c.original.clone(), c.proposed.clone());
                        scope.spawn(move || self.proofread_passage(llm.as_ref(), req, &original, &draft, instruction))
                    })
                    .collect();
                for (c, job) in chunks.iter_mut().zip(jobs) {
                    match job.join() {
                        Ok(Ok(passage)) => {
                            c.proposed = passage;
                            c.holistic = true;
                        }
                        Ok(Err(e)) => c.note = Some(e),
                        Err(_) => c.note = Some("the passage check failed".into()),
                    }
                }
            });
        }
        ProofreadResult { text: result.text, chunks, model_error: result.model_error, millis: started.elapsed().as_millis() as u64, check_millis }
    }

    /// Asks the model about every sentence that isn't cached yet, all at
    /// once (up to `AT_ONCE` calls in flight), so a fresh text takes about
    /// as long as its slowest sentence rather than all of them. Honours
    /// `only_complete` and `clarity`; `check` then reads the cache.
    pub fn prefetch(&self, req: &CheckRequest) {
        const AT_ONCE: usize = 16;
        let Some(llm) = &self.llm else { return };
        let text = req.text.as_str();
        let fix_style = self.fix_style(req);
        let (dialect, clarity) = {
            let c = self.config.lock().unwrap();
            (c.dialect_name(), c.clarity && req.clarity)
        };
        let fixed = |s: &str| self.cache.lock().unwrap().contains_key(&self.correction_key(s, dialect, &fix_style));
        let worded = |s: &str| self.clarity_cache.lock().unwrap().contains_key(&clarity_key(s, dialect));
        // (sentence, whether its wording may need a look)
        let todo: Vec<(&str, bool)> = checked_sentences(text)
            .filter(|s| s.complete || !req.only_complete)
            .map(|s| (&text[s.range.clone()], clarity && s.complete))
            .filter(|(s, _)| s.split_whitespace().count() >= 2 && s.chars().any(char::is_alphabetic))
            .map(|(s, w)| (s, w && s.split_whitespace().count() >= 5))
            .filter(|(s, w)| !fixed(s) || (*w && !worded(s)))
            .collect();
        let one = |s: &str, wording: bool| {
            if let Ok(fixes) = self.correct_sentence(llm.as_ref(), s, dialect, &fix_style)
                && wording
                && looks_garbled(&fixes)
            {
                let _ = self.clarify_sentence(llm.as_ref(), s, &diff::apply_edits(s, &fixes.unwrap_or_default()), dialect);
            }
        };
        let next = std::sync::atomic::AtomicUsize::new(0);
        std::thread::scope(|scope| {
            for _ in 0..todo.len().min(AT_ONCE) {
                scope.spawn(|| {
                    while let Some(&(s, wording)) = todo.get(next.fetch_add(1, std::sync::atomic::Ordering::Relaxed)) {
                        one(s, wording);
                    }
                });
            }
        });
    }

    /// One passage proofread as a whole, cached by content and context.
    fn proofread_passage(&self, llm: &dyn Llm, req: &CheckRequest, original: &str, draft: &str, instruction: &str) -> Result<String, String> {
        let style = self.style_for(req);
        let dialect = self.config.lock().unwrap().dialect_name();
        let keep = self.keep_words(original);
        let mut h = DefaultHasher::new();
        ("passage", original, draft, instruction.trim(), dialect, &style, &keep).hash(&mut h);
        let key = h.finish();
        if let Some(cached) = self.passage_cache.lock().unwrap().get(&key) {
            return Ok(cached.clone());
        }
        let system = prompt::proofread_system(dialect, &style, &keep, instruction);
        let raw = llm.complete(&system, &prompt::proofread_user(original, draft), (original.len() + 256) as u32)?;
        let passage = self.accept_passage(original, &prompt::clean_passage(&raw), &keep, !instruction.trim().is_empty())?;
        let mut cache = self.passage_cache.lock().unwrap();
        if cache.len() > CACHE_LIMIT {
            cache.clear();
        }
        cache.insert(key, passage.clone());
        Ok(passage)
    }

    /// Keeps a whole-passage answer only if it is still the same passage,
    /// then drops single changes the user turned down for good, changes to
    /// names, numbers, URLs and code (unless an instruction asked for
    /// bigger changes) and changes that lose a dictionary word.
    fn accept_passage(&self, original: &str, passage: &str, keep: &[String], instructed: bool) -> Result<String, String> {
        if passage.is_empty() {
            return Err("the model returned nothing".into());
        }
        let passage = formatting::preserve(original, passage);
        let passage = passage.as_str();
        let (lo, lp) = (original.chars().count() as f32, passage.chars().count() as f32);
        let (min, max) = if instructed { (0.2, 4.0) } else { (0.5, 1.8) };
        if lp < lo * min || lp > lo * max + 20.0 {
            return Err("the model changed the length too much".into());
        }
        if !instructed {
            let content: Vec<String> =
                original.split(|c: char| !c.is_alphanumeric() && c != '\'').filter(|w| w.chars().count() >= 4).map(str::to_lowercase).collect();
            let lower = passage.to_lowercase();
            if content.len() >= 3 && (content.iter().filter(|w| lower.contains(w.as_str())).count() as f32) < content.len() as f32 * 0.5 {
                return Err("the model rewrote the passage instead of proofreading it".into());
            }
        }
        let protected = text::protected_spans(original);
        let lists = self.lists.lock().unwrap();
        let edits: Vec<Edit> = diff::word_edits(original, passage)
            .into_iter()
            .filter(|e| {
                let was = &original[e.range.clone()];
                !lists.rejects(was, &e.replacement)
                    && (instructed || !protected.iter().any(|p| text::overlaps(&e.range, p)))
                    && !keep.iter().any(|w| was.contains(w.as_str()) && !e.replacement.contains(w.as_str()))
            })
            .collect();
        Ok(diff::apply_edits(original, &edits))
    }

    /// Rewrites the whole text in the app's (or the given) style.
    pub fn rewrite(&self, req: &CheckRequest) -> Result<RewriteResult, String> {
        let started = Instant::now();
        let llm = self.llm.as_ref().ok_or("rewriting needs a language model (llm.mode is off)")?;
        let style = self.style_for(req);
        let dialect = self.config.lock().unwrap().dialect_name();
        let system = prompt::rewrite_system(dialect, &style, &self.keep_words(&req.text));
        let raw = llm.complete(&system, &req.text, (req.text.len() + 128) as u32)?;
        let rewritten = formatting::preserve(&req.text, &prompt::clean_output(&req.text, &raw));
        if rewritten.is_empty() {
            return Err("the model returned nothing".into());
        }
        Ok(RewriteResult { text: req.text.clone(), rewritten, style, millis: started.elapsed().as_millis() as u64 })
    }
}

/// Guards against the model rewriting or answering instead of
/// correcting. Returns `None` when the output is rejected.
fn accept_correction(original: &str, corrected: &str) -> Option<Vec<Edit>> {
    if corrected.is_empty() {
        return None;
    }
    // A question stays a question: the author chose the "?". Models often
    // swap it for a full stop while fixing the rest ("meet our robotsss in
    // our lab?"), and dropping the whole answer then loses every real fix;
    // so put the "?" back, as long as the rest stays very close to what was
    // written. An answer to the question ("Yes, the demo is ready.") doesn't.
    let mut corrected = corrected.to_string();
    let mut max_distance = 0.35;
    if original.trim_end().ends_with('?') && !corrected.trim_end().ends_with('?') {
        let end = corrected.trim_end().len();
        let Some(rest) = corrected[..end].strip_suffix(['.', '!']) else { return None };
        corrected = format!("{rest}?{}", &corrected[end..]);
        max_distance = 0.2;
    }
    let corrected = corrected.as_str();
    let (lo, co) = (original.chars().count() as f32, corrected.chars().count() as f32);
    if co < lo * 0.6 || co > lo * 1.5 + 8.0 {
        return None;
    }
    // A correction stays close to the original letter for letter; an
    // answer or a rewrite does not.
    let distance = edit_distance(&original.to_lowercase(), &corrected.to_lowercase()) as f32;
    if distance / lo.max(co).max(1.0) > max_distance {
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

/// Longer texts are checked up to here (in bytes), which bounds what opening
/// one costs: about a model call for every 100 characters.
const MAX_CHECKED: usize = 100_000;

/// The sentences of `text` that are checked.
fn checked_sentences(text: &str) -> impl Iterator<Item = text::Sentence> {
    text::split_sentences(text).into_iter().take_while(|s| s.range.end <= MAX_CHECKED)
}

fn clarity_key(sentence: &str, dialect: &str) -> u64 {
    let mut h = DefaultHasher::new();
    ("clarity", sentence, dialect).hash(&mut h);
    h.finish()
}

/// Keeps a clarity rewrite only if the model really rewrote the sentence
/// (not just the word fixes), kept its content, and didn't answer it.
fn accept_clarity(original: &str, corrected: &str, rewrite: &str) -> Option<String> {
    let rewrite = rewrite.trim();
    if formatting::correction(original, rewrite) != rewrite {
        return None;
    }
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
    // Just the word fixes again (or those reworded a little): the word-level
    // suggestions already cover it.
    let d = edit_distance(&corrected.to_lowercase(), &lower) as f32;
    if d / lr.max(corrected.chars().count() as f32).max(1.0) < 0.15 {
        return None;
    }
    Some(rewrite.to_string())
}

/// A sentence's other edits once `accepted` are applied, moved to where
/// they now sit. `None` when they don't line up (an accepted change that
/// isn't one of the model's edits), so nothing wrong is cached.
fn remaining_edits(edits: &[Edit], accepted: &[Edit]) -> Option<Vec<Edit>> {
    let mut left = Vec::new();
    for e in edits {
        if accepted.contains(e) {
            continue;
        }
        if accepted.iter().any(|a| text::overlaps(&a.range, &e.range)) {
            return None;
        }
        let shift: isize = accepted.iter().filter(|a| a.range.end <= e.range.start).map(|a| a.replacement.len() as isize - a.range.len() as isize).sum();
        let at = |i: usize| (i as isize + shift) as usize;
        left.push(Edit { range: at(e.range.start)..at(e.range.end), replacement: e.replacement.clone() });
    }
    (left.len() + accepted.len() == edits.len()).then_some(left)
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
    let rejected = read(paths.rejected())
        .into_iter()
        .filter_map(|l| l.split_once('\t').map(|(a, b)| (a.trim().to_string(), b.trim().to_string())))
        .collect();
    WordLists { words: read(paths.dictionary()), ignored: read(paths.ignored()).into_iter().collect(), rejected, notes: read(paths.notes()) }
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
    fn a_grant_bid_is_checked_to_its_end_and_a_book_up_to_the_limit() {
        let sentence = "The team kept a separate record for each shop. ";
        let bid = sentence.repeat(600); // 28,200 characters
        assert_eq!(super::checked_sentences(&bid).count(), 600);
        assert_eq!(super::checked_sentences(&sentence.repeat(20_000)).last().map(|s| s.range.end <= super::MAX_CHECKED), Some(true));
    }

    #[test]
    fn clarity_keeps_real_rewrites_only() {
        use super::accept_clarity;
        let o = "me going shop later maybe you want thing from it buy";
        assert!(accept_clarity(o, o, "I'm going to the shop later. Do you want me to buy anything?").is_some());
        assert!(accept_clarity(o, o, "OK").is_none());
        assert!(accept_clarity("I has went home.", "I went home.", "I went home.").is_none());
        assert!(accept_clarity("Can you tell me what the plan for the launch is?", "Can you tell me what the plan for the launch is?", "The plan is to launch on Monday.").is_none());
        // Punctuation alone is never a rewrite.
        let t = "Great to see you, the kids loved it.";
        assert!(accept_clarity(t, t, "Great to see you. The kids loved it.").is_none());
    }

    /// Answers every wording question with a rewrite, as an over-eager model would.
    struct EagerLlm(std::sync::atomic::AtomicUsize);

    impl super::Llm for EagerLlm {
        fn complete(&self, system: &str, user: &str, _max_tokens: u32) -> Result<String, String> {
            if system.starts_with("You check whether a sentence makes sense") {
                self.0.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                return Ok("We will go through all of the numbers together during next week.".into());
            }
            Ok(user.replace("teh", "the"))
        }
        fn describe(&self) -> String {
            "eager".into()
        }
    }

    #[test]
    fn only_mistakes_are_flagged_never_wording() {
        use super::*;
        let llm = Arc::new(EagerLlm(Default::default()));
        let dir = std::env::temp_dir().join(format!("openproof-mistakes-{}", std::process::id()));
        let engine = Engine::with_llm(Config::default(), Paths { root: dir.clone() }, Some(llm.clone()));
        // A correct sentence and one with a single typo: no wording question
        // is asked and only the typo is flagged.
        let text = "We will be conducting a review of the figures next week. I read teh report today.";
        let r = engine.check(&CheckRequest::new(text));
        assert_eq!(r.suggestions.iter().map(|s| (s.original.as_str(), s.category)).collect::<Vec<_>>(), [("teh", Category::Spelling)]);
        assert_eq!(llm.0.load(std::sync::atomic::Ordering::Relaxed), 0);
        // Proofreading passages without an instruction rewords nothing either.
        let p = engine.proofread(&CheckRequest::new(text), "");
        assert!(p.chunks.iter().all(|c| !c.holistic));
        assert_eq!(p.chunks.iter().map(|c| c.proposed.as_str()).collect::<String>(), "We will be conducting a review of the figures next week. I read the report today.");
        let _ = std::fs::remove_dir_all(dir);
    }

    /// Reproduces a model that treats chat formatting as mistakes, while
    /// also correcting genuine typos in the underlying text.
    struct FormattingLlm;

    impl super::Llm for FormattingLlm {
        fn complete(&self, system: &str, user: &str, _max_tokens: u32) -> Result<String, String> {
            if system.starts_with("You check whether a sentence makes sense") {
                return Ok("OK".into());
            }
            let user = if system.starts_with("You are a careful proofreader") {
                user.rsplit("<<<\n").next().unwrap().trim_end_matches(">>>").trim()
            } else {
                user
            };
            let answers = [
                ("• project updates", "Project updates."),
                ("◦ nested notes", "Nested notes."),
                ("- release notes", "Release notes."),
                ("* task list", "Task list."),
                ("+ task list", "Task list."),
                ("12. project updates", "12) Project updates."),
                ("- [ ] project updates", "- [x] Project updates."),
                ("> quoted text", "Quoted text."),
                ("## project updates", "Project updates."),
                ("Review *bold words* and _italic words_.", "Review bold words and italic words."),
                ("Review ~old words~ and ~~older words~~.", "Review old words and older words."),
                ("See [the report](https://x.io) today.", "See the report today."),
                ("See <https://x.io|the report> today.", "See the report today."),
                ("• we recieved teh report", "We received the report."),
                ("1. we recieved teh report", "1) We received the report."),
                ("- **teh report** is ready", "- **the report** is ready."),
                ("• _teh report_ is ready", "• _the report_ is ready."),
                ("• i recieved it", "• I received it."),
                ("• they was ready", "• They were ready."),
                ("• we received the report", "We received the report."),
            ];
            Ok(answers.iter().find(|(original, _)| *original == user).map_or_else(|| user.replace("teh", "the"), |(_, answer)| answer.to_string()))
        }
        fn describe(&self) -> String {
            "formatting".into()
        }
    }

    #[test]
    fn formatting_is_never_a_grammar_error() {
        use super::*;
        let dir = std::env::temp_dir().join(format!("openproof-formatting-clean-{}", std::process::id()));
        let engine = Engine::with_llm(Config::default(), Paths { root: dir }, Some(Arc::new(FormattingLlm)));
        let text = "• project updates\r\n  ◦ nested notes\n- release notes\n* task list\n+ task list\n12. project updates\n- [ ] project updates\n> quoted text\n## project updates\nReview *bold words* and _italic words_.\nReview ~old words~ and ~~older words~~.\nSee [the report](https://x.io) today.\nSee <https://x.io|the report> today.\nSend `teh config` today.\n---";
        // Both Slack's profile and other apps get the same protection.
        for app in ["slack", "outlook"] {
            let req = CheckRequest { app: app.into(), ..CheckRequest::new(text) };
            let r = engine.check(&req);
            assert!(r.model_error.is_none(), "{:?}", r.model_error);
            assert!(r.suggestions.is_empty(), "{app}: {:?}", r.suggestions);
            assert_eq!(r.corrected, text);
            assert!(!engine.needs_model(&req));
            let p = engine.proofread(&req, "");
            assert!(p.chunks.iter().all(|c| c.original == c.proposed));
        }
    }

    #[test]
    fn formatting_keeps_real_fixes_and_their_original_offsets() {
        use super::*;
        let dir = std::env::temp_dir().join(format!("openproof-formatting-fixes-{}", std::process::id()));
        let engine = Engine::with_llm(Config::default(), Paths { root: dir }, Some(Arc::new(FormattingLlm)));
        let text = "• we recieved teh report\n1. we recieved teh report\n- **teh report** is ready\n• _teh report_ is ready\n• i recieved it\n• they was ready\nOutside teh code.\n```rust\nlet teh = value;\nmore teh code.\n```\nAfter teh code.\n~~~\nmore teh code.\n~~~";
        let expected = "• we received the report\n1. we received the report\n- **the report** is ready\n• _the report_ is ready\n• I received it\n• they were ready\nOutside the code.\n```rust\nlet teh = value;\nmore teh code.\n```\nAfter the code.\n~~~\nmore teh code.\n~~~";
        let req = CheckRequest { app: "slack".into(), ..CheckRequest::new(text) };
        let r = engine.check(&req);
        assert!(r.model_error.is_none());
        assert_eq!(r.corrected, expected, "{:?}", r.suggestions);
        assert!(r.suggestions.iter().all(|s| s.category != Category::Clarity));
        assert!(r.suggestions.iter().any(|s| s.original == "was" && s.category == Category::Grammar));
        for s in &r.suggestions {
            assert_eq!(&text[s.range()], s.original);
            assert_eq!(text::utf16_offset(text, s.start), s.start_utf16);
            assert_eq!(text::utf16_offset(text, s.end), s.end_utf16);
        }
        assert_eq!(engine.accept(&req, &r, &r.suggestions), expected);
        let checked = engine.check(&CheckRequest { text: expected.into(), ..req });
        assert!(checked.suggestions.is_empty(), "{:?}", checked.suggestions);
    }

    #[test]
    fn formatting_does_not_hide_normal_prose_errors() {
        use super::*;
        assert_eq!(formatting::correction("she recieved teh report", "She received the report."), "She received the report.");
        assert_eq!(formatting::correction("• send teh report!", "• send the report!"), "• send the report!");
        assert_eq!(formatting::correction("• send teh report?", "• send the report?"), "• send the report?");
        assert_eq!(formatting::preserve("send *teh* report", "send *the* report"), "send *the* report");
        assert_eq!(formatting::preserve("send _teh_ report", "send _the_ report"), "send _the_ report");
        assert_eq!(formatting::preserve("read `teh code` today", "read `the code` today"), "read `teh code` today");
        assert_eq!(formatting::preserve("read ``teh `code` here`` today", "read ``the `code` here`` today"), "read ``teh `code` here`` today");
        assert_eq!(formatting::preserve("See [teh report](https://x.io) today.", "See [the report](https://y.io) today."), "See [the report](https://x.io) today.");
        assert_eq!(formatting::preserve("See <https://x.io|teh report> today.", "See <https://y.io|the report> today."), "See <https://x.io|the report> today.");
    }

    #[test]
    fn formatting_survives_requested_proofreading_and_rewrites() {
        use super::*;
        let dir = std::env::temp_dir().join(format!("openproof-formatting-rewrite-{}", std::process::id()));
        let engine = Engine::with_llm(Config::default(), Paths { root: dir }, Some(Arc::new(FormattingLlm)));
        let req = CheckRequest::new("• we recieved teh report");
        let r = engine.proofread(&req, "make it formal");
        assert_eq!(r.chunks[0].proposed, "• we received the report.");
        assert!(r.chunks[0].holistic);
        assert_eq!(engine.rewrite(&req).unwrap().rewritten, "• we received the report.");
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

    /// A model that takes a while, counting its calls.
    struct SlowLlm(std::sync::atomic::AtomicUsize);

    impl super::Llm for SlowLlm {
        fn complete(&self, _system: &str, user: &str, _max_tokens: u32) -> Result<String, String> {
            self.0.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            std::thread::sleep(std::time::Duration::from_millis(300));
            Ok(user.replace("teh", "the"))
        }
        fn describe(&self) -> String {
            "slow".into()
        }
    }

    #[test]
    fn a_whole_check_asks_about_its_sentences_at_once_and_only_once() {
        use super::*;
        let llm = Arc::new(SlowLlm(Default::default()));
        let dir = std::env::temp_dir().join(format!("openproof-parallel-{}", std::process::id()));
        let engine = Arc::new(Engine::with_llm(Config { clarity: false, ..Config::default() }, Paths { root: dir.clone() }, Some(llm.clone())));
        let text = "I saw teh cat today. Then teh dog came home. We had teh tea after. It was teh best day.";
        let req = CheckRequest { text: text.into(), ..Default::default() };
        // Two callers at once (the app's background check and a click):
        // each sentence still goes to the model once.
        let other = { let (e, r) = (engine.clone(), req.clone()); std::thread::spawn(move || e.check(&r)) };
        let started = std::time::Instant::now();
        let r = engine.check(&req);
        assert_eq!(other.join().unwrap().suggestions.len(), 4);
        assert_eq!(r.suggestions.len(), 4);
        assert!(started.elapsed() < std::time::Duration::from_millis(900), "took {:?}", started.elapsed());
        assert_eq!(llm.0.load(std::sync::atomic::Ordering::Relaxed), 4);
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn accepting_a_fix_needs_no_new_model_call() {
        use super::*;
        let llm = Arc::new(FakeLlm(Default::default()));
        let dir = std::env::temp_dir().join(format!("openproof-accept-{}", std::process::id()));
        let engine = Engine::with_llm(Config { clarity: false, ..Config::default() }, Paths { root: dir.clone() }, Some(llm.clone()));
        let req = CheckRequest::new("I saw teh cat with the big hat and teh dog. Fine here.");
        let first = engine.check(&req);
        assert_eq!(first.suggestions.len(), 2);
        let calls = llm.0.load(std::sync::atomic::Ordering::Relaxed);
        let text = engine.accept(&req, &first, &first.suggestions[..1]);
        assert_eq!(text, "I saw the cat with the big hat and teh dog. Fine here.");
        let again = engine.check(&CheckRequest::new(text.clone()));
        assert_eq!(again.suggestions.iter().map(|s| (s.original.as_str(), s.replacements[0].as_str())).collect::<Vec<_>>(), [("teh", "the")]);
        assert_eq!(&text[again.suggestions[0].range()], "teh");
        assert_eq!(llm.0.load(std::sync::atomic::Ordering::Relaxed), calls, "the changed sentence came from the cache");
        // Turned down for good: never suggested again.
        engine.reject("teh", "the").unwrap();
        assert!(engine.check(&CheckRequest::new(text)).suggestions.is_empty());
        let _ = std::fs::remove_dir_all(dir);
    }

    /// Fixes "teh" sentence by sentence; proofreading a passage (with an
    /// instruction) it joins "Thanks. Speak soon." into one sentence.
    struct PassageLlm;

    impl super::Llm for PassageLlm {
        fn complete(&self, system: &str, user: &str, _max_tokens: u32) -> Result<String, String> {
            if system.starts_with("You are a careful proofreader") {
                let draft = user.rsplit("<<<\n").next().unwrap().trim_end_matches(">>>").trim();
                return Ok(format!("<<<\n{}\n>>>", draft.replace("Thanks. Speak soon.", "Thanks, speak soon.")));
            }
            Ok(user.replace("teh", "the"))
        }
        fn describe(&self) -> String {
            "passage".into()
        }
    }

    #[test]
    fn proofreads_in_passages() {
        use super::*;
        let dir = std::env::temp_dir().join(format!("openproof-passage-{}", std::process::id()));
        let config = Config { clarity: false, chunk_words: 10, ..Config::default() };
        let engine = Engine::with_llm(config, Paths { root: dir.clone() }, Some(Arc::new(PassageLlm)));
        // Short paragraphs join the next passage; a full one ends it.
        let text = "Hi James, I read teh report today. It looks good to me.\n\nThanks. Speak soon.\n\nOne more thing here now.";
        let r = engine.proofread(&CheckRequest::new(text), "join short sentences");
        let got: Vec<(&str, &str, bool)> = r.chunks.iter().map(|c| (c.original.as_str(), c.proposed.as_str(), c.holistic)).collect();
        assert_eq!(
            got,
            [
                ("Hi James, I read teh report today. It looks good to me.", "Hi James, I read the report today. It looks good to me.", true),
                ("Thanks. Speak soon.\n\nOne more thing here now.", "Thanks, speak soon.\n\nOne more thing here now.", true),
            ]
        );
        let single = engine.proofread(&CheckRequest::new("I read teh report."), "");
        assert_eq!((single.chunks[0].proposed.as_str(), single.chunks[0].holistic), ("I read the report.", false));
        // Chunk-level marks: only the passages that change, narrowed to their sentences.
        let check = engine.check(&CheckRequest::new(text));
        let marks = chunks(&check, 10, true);
        assert_eq!(marks.len(), 1);
        assert_eq!(marks[0].original, "Hi James, I read teh report today.");
        assert_eq!(&text[marks[0].start..marks[0].end], marks[0].original);
        // A passage narrowed to the sentences that change.
        let joined = r.chunks[1].narrowed().unwrap();
        assert_eq!((joined.original.as_str(), joined.proposed.as_str()), ("Thanks. Speak soon.", "Thanks, speak soon."));
        assert_eq!(&text[joined.start..joined.end], joined.original);
        assert!(single.chunks[0].narrowed().is_some() && Chunk { proposed: "x".into(), original: "x".into(), ..single.chunks[0].clone() }.narrowed().is_none());
        // Remembered notes become part of the style.
        engine.add_note("Keep my sign-off").unwrap();
        assert!(engine.style_for(&CheckRequest::new("x")).ends_with("The author's preferences: Keep my sign-off."));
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
        assert!(accept_correction("Ready?", "Yes").is_none());
        // The real fix survives a "?" turned into "." (James's email, 2026-10-24).
        let o = "you are more than welcome to meet our robotsss in our lab at King\u{2019}s Cross?";
        let e = accept_correction(o, "You are more than welcome to meet our robots in our lab at King\u{2019}s Cross.").unwrap();
        assert_eq!(super::diff::apply_edits(o, &e), "You are more than welcome to meet our robots in our lab at King\u{2019}s Cross?");
    }
}
