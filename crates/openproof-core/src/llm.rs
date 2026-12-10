//! The language model: any OpenAI-compatible endpoint (Gemini by default).

use std::path::PathBuf;
use std::time::{Duration, Instant};

use serde_json::{Value, json};

use crate::usage::Meter;

pub trait Llm: Send + Sync {
    /// Runs one chat completion and returns the assistant text.
    fn complete(&self, system: &str, user: &str, max_tokens: u32) -> Result<String, String>;
    fn describe(&self) -> String;
    /// Gets ready ahead of the first check. Default: nothing to do.
    fn preload(&self) {}
    /// Why no call can work yet (no API key), if so.
    fn missing_setup(&self) -> Option<String> {
        None
    }
}

fn chat(agent: &ureq::Agent, url: &str, api_key: Option<&str>, body: &Value, meter: Option<&Meter>) -> Result<String, String> {
    let mut req = agent.post(url).header("Content-Type", "application/json");
    if let Some(key) = api_key {
        req = req.header("Authorization", &format!("Bearer {key}"));
    }
    let mut resp = req.send_json(body).map_err(|e| format!("request failed: {e}"))?;
    let status = resp.status();
    let v: Value = resp.body_mut().read_json().map_err(|e| format!("bad response ({status}): {e}"))?;
    if !status.is_success() {
        return Err(format!("model error {status}: {}", error_message(&v)));
    }
    if let Some(meter) = meter {
        // Gemini leaves thinking out of completion_tokens and counts it only
        // in total_tokens; it bills as output.
        let usage = &v["usage"];
        let input = usage["prompt_tokens"].as_u64().unwrap_or(0);
        let output = usage["total_tokens"].as_u64().unwrap_or(0).saturating_sub(input);
        meter.record(input, output.max(usage["completion_tokens"].as_u64().unwrap_or(0)));
    }
    v["choices"][0]["message"]["content"]
        .as_str()
        .map(str::to_string)
        .ok_or_else(|| format!("no content in response: {v}"))
}

/// The readable part of an error body: `error.message`, which Gemini wraps
/// in a list (a spent cap reads "Your project has exceeded its monthly
/// spending cap..."), or the whole body when there is none.
fn error_message(v: &Value) -> String {
    let body = if v.is_array() { &v[0] } else { v };
    body["error"]["message"].as_str().map_or_else(|| v.to_string(), |m| m.trim().to_string())
}

pub struct RemoteLlm {
    pub base_url: String,
    pub model: String,
    pub api_key: Option<String>,
    /// Without `api_key`: the file holding `NAME=key`, and the NAME.
    key_file: Option<(PathBuf, String)>,
    /// Sent as `reasoning_effort` when not empty.
    pub reasoning_effort: String,
    /// Set once the model rejected `reasoning_effort` (an alias such as
    /// gemini-flash-latest moved to a model without that level).
    skip_reasoning: std::sync::atomic::AtomicBool,
    /// Seconds since the epoch of the last request (calls or warm-ups).
    last_call: std::sync::atomic::AtomicU64,
    /// Records each call's tokens and estimated cost, when set.
    meter: Option<Meter>,
    agent: ureq::Agent,
}

impl RemoteLlm {
    pub fn new(base_url: &str, model: &str, api_key: Option<String>, reasoning_effort: &str) -> Self {
        // A short deadline: a check that waits longer is no use.
        // Sentences are checked many at a time: keep that many connections
        // open between checks, so the next ones skip the TLS handshake.
        let agent = ureq::Agent::config_builder()
            .timeout_connect(Some(Duration::from_secs(3)))
            .timeout_global(Some(Duration::from_secs(15)))
            .http_status_as_error(false)
            .max_idle_connections(32)
            .max_idle_connections_per_host(16)
            .max_idle_age(Duration::from_secs(120))
            .build()
            .into();
        Self {
            base_url: base_url.trim_end_matches('/').into(),
            model: model.into(),
            api_key,
            key_file: None,
            reasoning_effort: reasoning_effort.trim().into(),
            skip_reasoning: Default::default(),
            last_call: Default::default(),
            meter: None,
            agent,
        }
    }

    pub fn with_meter(mut self, meter: Meter) -> Self {
        self.meter = Some(meter);
        self
    }

    /// Reads the key from `file` (a `NAME=key` line) when none was given.
    pub fn with_key_file(mut self, file: PathBuf, name: &str) -> Self {
        self.key_file = Some((file, name.to_string()));
        self
    }

    /// The API key: the one given, else the key file's, read on every call
    /// so a key saved while the app runs works at once. An error says where
    /// to put it.
    fn key(&self) -> Result<Option<String>, String> {
        let Some((file, name)) = self.key_file.as_ref().filter(|_| self.api_key.is_none()) else { return Ok(self.api_key.clone()) };
        let saved = std::fs::read_to_string(file).ok().and_then(|s| key_in(&s, name));
        saved.map(Some).ok_or_else(|| format!("no API key: set {name}, or put {name}=your-key in {} (get a free Gemini key at https://aistudio.google.com/apikey)", file.display()))
    }

    fn request(&self, system: &str, user: &str, max_tokens: u32, reasoning: bool) -> Result<String, String> {
        let mut body = json!({
            "model": self.model,
            "messages": [{"role": "system", "content": system}, {"role": "user", "content": user}],
            "temperature": 0.0,
        });
        // Thinking tokens count against the limit; leave room for them.
        body["max_completion_tokens"] = json!(if reasoning && self.reasoning_effort == "none" { max_tokens } else { max_tokens + 4096 });
        if reasoning {
            body["reasoning_effort"] = json!(self.reasoning_effort);
        }
        chat(&self.agent, &format!("{}/chat/completions", self.base_url), self.key()?.as_deref(), &body, self.meter.as_ref())
    }
}

/// The value of `name` in `NAME=value` lines (`#` comments, optional quotes); empty is none.
fn key_in(env_file: &str, name: &str) -> Option<String> {
    env_file.lines().filter_map(|l| l.trim().split_once('=')).find(|(k, _)| k.trim() == name).map(|(_, v)| v.trim().trim_matches('"').to_string()).filter(|v| !v.is_empty())
}

/// Appends one line per model call to `OPENPROOF_TRACE_FILE`, when set
/// (tests and performance work): when it started, how long it took, which
/// prompt, how long the sentence was and whether it worked. Never the text.
fn trace(system: &str, user: &str, started: std::time::SystemTime, took: Duration, ok: bool) {
    static FILE: std::sync::OnceLock<Option<PathBuf>> = std::sync::OnceLock::new();
    let Some(path) = FILE.get_or_init(|| std::env::var_os("OPENPROOF_TRACE_FILE").map(PathBuf::from)) else { return };
    let at = started.duration_since(std::time::UNIX_EPOCH).map(|d| d.as_millis()).unwrap_or(0);
    let prompt: String = system.split_whitespace().take(3).collect::<Vec<_>>().join(" ");
    let line = json!({"at_ms": at, "ms": took.as_millis() as u64, "prompt": prompt, "chars": user.chars().count(), "ok": ok}).to_string();
    use std::io::Write;
    if let Ok(mut f) = std::fs::OpenOptions::new().create(true).append(true).open(path) {
        let _ = writeln!(f, "{line}");
    }
}

impl Llm for RemoteLlm {
    fn complete(&self, system: &str, user: &str, max_tokens: u32) -> Result<String, String> {
        let (started, clock) = (std::time::SystemTime::now(), Instant::now());
        self.last_call.store(started.duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_secs()), std::sync::atomic::Ordering::Relaxed);
        let out = self.complete_untraced(system, user, max_tokens);
        trace(system, user, started, clock.elapsed(), out.is_ok());
        out
    }
    fn describe(&self) -> String {
        format!("{} at {}", self.model, self.base_url)
    }
    fn missing_setup(&self) -> Option<String> {
        self.key().err()
    }
    /// Opens a connection ahead of the first check (a text box was just
    /// focused): listing the models costs no tokens.
    fn preload(&self) {
        // A connection used in the last minute is still open.
        let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_secs());
        if now.saturating_sub(self.last_call.swap(now, std::sync::atomic::Ordering::Relaxed)) < 60 {
            return;
        }
        let mut req = self.agent.get(&format!("{}/models", self.base_url));
        if let Ok(Some(key)) = self.key() {
            req = req.header("Authorization", &format!("Bearer {key}"));
        }
        let _ = req.call().map(|mut r| r.body_mut().read_to_vec());
    }
}

impl RemoteLlm {
    fn complete_untraced(&self, system: &str, user: &str, max_tokens: u32) -> Result<String, String> {
        use std::sync::atomic::Ordering::Relaxed;
        let reasoning = !self.reasoning_effort.is_empty() && !self.skip_reasoning.load(Relaxed);
        match self.request(system, user, max_tokens, reasoning) {
            // The model no longer accepts this thinking level: use its default from now on.
            Err(e) if reasoning && e.contains("400") && ["reasoning", "thinking"].iter().any(|w| e.to_lowercase().contains(w)) => {
                self.skip_reasoning.store(true, Relaxed);
                self.request(system, user, max_tokens, false)
            }
            other => other,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn error_message_reads_gemini_and_openai_bodies() {
        let gemini = json!([{"error": {"code": 429, "message": "Your project has exceeded its monthly spending cap. ", "status": "RESOURCE_EXHAUSTED"}}]);
        assert_eq!(error_message(&gemini), "Your project has exceeded its monthly spending cap.");
        let openai = json!({"error": {"message": "Unsupported value: 'reasoning_effort'"}});
        assert_eq!(error_message(&openai), "Unsupported value: 'reasoning_effort'");
        assert_eq!(error_message(&json!({"detail": "x"})), r#"{"detail":"x"}"#);
    }

    #[test]
    fn a_missing_key_names_the_file_to_put_it_in() {
        let file = std::env::temp_dir().join(format!("openproof-key-test-{}.env", std::process::id()));
        let llm = RemoteLlm::new("https://example.invalid/v1", "m", None, "").with_key_file(file.clone(), "GEMINI_API_KEY");
        std::fs::write(&file, "# Paste your key after the =\nGEMINI_API_KEY=\n").unwrap();
        let err = llm.complete("s", "u", 10).unwrap_err();
        assert!(err.contains("GEMINI_API_KEY=your-key in") && err.contains(&file.display().to_string()) && err.contains("aistudio.google.com"), "{err}");
        std::fs::write(&file, "GEMINI_API_KEY=\"abc\"\n").unwrap();
        assert_eq!(llm.key(), Ok(Some("abc".into())));
        let _ = std::fs::remove_file(&file);
    }
}

