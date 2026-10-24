//! Small-LLM backends: an on-demand local llama-server, or any
//! OpenAI-compatible endpoint.

use std::fs::File;
use std::net::TcpListener;
use std::path::PathBuf;
use std::process::{Child, Command, Stdio};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use serde_json::{Value, json};

pub trait Llm: Send + Sync {
    /// Runs one chat completion and returns the assistant text.
    fn complete(&self, system: &str, user: &str, max_tokens: u32) -> Result<String, String>;
    /// Like `complete`, on a given server slot. Each slot keeps its own
    /// prompt cache, so alternating between two prompts stays fast.
    fn complete_in(&self, _slot: u32, system: &str, user: &str, max_tokens: u32) -> Result<String, String> {
        self.complete(system, user, max_tokens)
    }
    fn describe(&self) -> String;
    /// Frees resources (unloads a local model). Default: nothing to do.
    fn unload(&self) {}
    /// Whether a model is currently loaded in memory.
    fn is_loaded(&self) -> bool {
        true
    }
    /// Loads the model ahead of the first check. Default: nothing to do.
    fn preload(&self) {}
}

fn agent() -> ureq::Agent {
    ureq::Agent::config_builder()
        .timeout_global(Some(Duration::from_secs(60)))
        .http_status_as_error(false)
        .build()
        .into()
}

/// Token counts and timings reported by llama-server, summed over requests.
#[derive(Debug, Clone, Copy, Default, serde::Serialize)]
pub struct Usage {
    pub requests: u64,
    pub prompt_tokens: u64,
    pub prompt_ms: f64,
    pub generated_tokens: u64,
    pub generated_ms: f64,
}

fn chat(agent: &ureq::Agent, url: &str, api_key: Option<&str>, body: &Value) -> Result<(String, Value), String> {
    let mut req = agent.post(url).header("Content-Type", "application/json");
    if let Some(key) = api_key {
        req = req.header("Authorization", &format!("Bearer {key}"));
    }
    let mut resp = req.send_json(body).map_err(|e| format!("request failed: {e}"))?;
    let status = resp.status();
    let v: Value = resp.body_mut().read_json().map_err(|e| format!("bad response ({status}): {e}"))?;
    if !status.is_success() {
        return Err(format!("model error {status}: {v}"));
    }
    let content = v["choices"][0]["message"]["content"]
        .as_str()
        .map(str::to_string)
        .ok_or_else(|| format!("no content in response: {v}"))?;
    Ok((content, v))
}

/// A remote OpenAI-compatible endpoint (OpenAI, Gemini, Ollama, LM Studio, a home server).
pub struct RemoteLlm {
    pub base_url: String,
    pub model: String,
    pub api_key: Option<String>,
    /// Sent as `reasoning_effort` when not empty.
    pub reasoning_effort: String,
    /// Set once the model rejected `reasoning_effort` (an alias such as
    /// gemini-flash-latest moved to a model without that level).
    skip_reasoning: std::sync::atomic::AtomicBool,
    /// Seconds since the epoch of the last request (calls or warm-ups).
    last_call: std::sync::atomic::AtomicU64,
    agent: ureq::Agent,
}

impl RemoteLlm {
    pub fn new(base_url: &str, model: &str, api_key: Option<String>, reasoning_effort: &str) -> Self {
        // A short deadline: a check that waits longer is no use, and an
        // offline laptop should fall back to the local model quickly.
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
            reasoning_effort: reasoning_effort.trim().into(),
            skip_reasoning: Default::default(),
            last_call: Default::default(),
            agent,
        }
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
        chat(&self.agent, &format!("{}/chat/completions", self.base_url), self.api_key.as_deref(), &body).map(|(c, _)| c)
    }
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
    /// Opens a connection ahead of the first check (a text box was just
    /// focused): listing the models costs no tokens.
    fn preload(&self) {
        // A connection used in the last minute is still open.
        let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_secs());
        if now.saturating_sub(self.last_call.swap(now, std::sync::atomic::Ordering::Relaxed)) < 60 {
            return;
        }
        let mut req = self.agent.get(&format!("{}/models", self.base_url));
        if let Some(key) = &self.api_key {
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

/// A remote model with a local one behind it for when the remote can't be
/// reached. After a failure the remote is skipped for a minute, so an
/// offline laptop doesn't wait for a timeout on every sentence.
pub struct FallbackLlm {
    remote: RemoteLlm,
    local: Arc<LocalLlm>,
    down: Mutex<Option<(Instant, String)>>,
}

const REMOTE_RETRY: Duration = Duration::from_secs(60);

impl FallbackLlm {
    pub fn new(remote: RemoteLlm, local: Arc<LocalLlm>) -> Self {
        Self { remote, local, down: Mutex::new(None) }
    }

    fn remote_down(&self) -> bool {
        self.down.lock().unwrap().as_ref().is_some_and(|(at, _)| at.elapsed() < REMOTE_RETRY)
    }

    fn run(&self, call: impl Fn(&dyn Llm) -> Result<String, String>) -> Result<String, String> {
        if !self.remote_down() {
            match call(&self.remote) {
                Ok(out) => {
                    *self.down.lock().unwrap() = None;
                    return Ok(out);
                }
                Err(e) => *self.down.lock().unwrap() = Some((Instant::now(), e.chars().take(120).collect())),
            }
        }
        call(self.local.as_ref())
    }
}

impl Llm for FallbackLlm {
    fn complete(&self, system: &str, user: &str, max_tokens: u32) -> Result<String, String> {
        self.run(|llm| llm.complete(system, user, max_tokens))
    }
    fn complete_in(&self, slot: u32, system: &str, user: &str, max_tokens: u32) -> Result<String, String> {
        self.run(|llm| llm.complete_in(slot, system, user, max_tokens))
    }
    fn describe(&self) -> String {
        match self.down.lock().unwrap().as_ref() {
            Some((at, e)) if at.elapsed() < REMOTE_RETRY => format!("{} (remote unavailable: {e})", self.local.describe()),
            _ => format!("{} (offline fallback: {})", self.remote.describe(), self.local.describe()),
        }
    }
    fn unload(&self) {
        self.local.unload();
    }
    fn is_loaded(&self) -> bool {
        self.local.is_loaded()
    }
    /// Loads the local model only while the remote is failing.
    /// Loads the local model while the remote is failing; otherwise opens
    /// a connection to the remote.
    fn preload(&self) {
        if self.remote_down() {
            self.local.preload();
        } else {
            self.remote.preload();
        }
    }
}

/// Settings for a llama-server child process.
#[derive(Debug, Clone)]
pub struct LocalLlmSettings {
    pub server: PathBuf,
    pub model: PathBuf,
    pub gpu: bool,
    pub threads: u32,
    pub ctx: u32,
    pub idle_unload: Duration,
    pub log_file: Option<PathBuf>,
    /// Extra llama-server arguments (e.g. `--no-repack`).
    pub extra_args: Vec<String>,
}

struct Running {
    child: Child,
    port: u16,
}

/// Starts llama-server the first time it is needed and stops it after an
/// idle period, so the model only occupies RAM while you are writing.
pub struct LocalLlm {
    settings: LocalLlmSettings,
    state: Mutex<Option<Running>>,
    last_used: Mutex<Instant>,
    usage: Mutex<Usage>,
    agent: ureq::Agent,
}

impl LocalLlm {
    pub fn new(settings: LocalLlmSettings) -> Arc<Self> {
        let me = Arc::new(Self { settings, state: Mutex::new(None), last_used: Mutex::new(Instant::now()), usage: Mutex::default(), agent: agent() });
        let weak = Arc::downgrade(&me);
        std::thread::Builder::new()
            .name("openproof-llm-reaper".into())
            .spawn(move || {
                loop {
                    std::thread::sleep(Duration::from_secs(5));
                    let Some(me) = weak.upgrade() else { break };
                    let idle = me.last_used.lock().unwrap().elapsed();
                    if idle >= me.settings.idle_unload && me.is_loaded() {
                        me.unload();
                    }
                }
            })
            .ok();
        me
    }

    fn free_port() -> Result<u16, String> {
        let l = TcpListener::bind("127.0.0.1:0").map_err(|e| e.to_string())?;
        Ok(l.local_addr().map_err(|e| e.to_string())?.port())
    }

    fn ensure_running(&self) -> Result<u16, String> {
        let mut state = self.state.lock().unwrap();
        if let Some(r) = state.as_mut() {
            if r.child.try_wait().map_err(|e| e.to_string())?.is_none() {
                return Ok(r.port);
            }
            *state = None; // crashed; restart below
        }
        let s = &self.settings;
        if !s.server.exists() {
            return Err(format!("llama-server not found at {} (run `openproof setup`)", s.server.display()));
        }
        if !s.model.exists() {
            return Err(format!("model not found at {} (run `openproof setup`)", s.model.display()));
        }
        let port = Self::free_port()?;
        let mut cmd = Command::new(&s.server);
        cmd.arg("-m").arg(&s.model)
            .args(["--host", "127.0.0.1", "--port", &port.to_string()])
            // Two slots: corrections and clarity checks each keep their own cache.
            .args(["-c", &(s.ctx * 2).to_string(), "-np", "2", "-t", &s.threads.to_string()])
            .args(["-ngl", if s.gpu { "99" } else { "0" }])
            // Small batches keep the logits buffer small (Qwen3.5 has a 248k
            // vocabulary); a sentence prompt is only a few hundred tokens.
            .args(["-b", "128", "-ub", "128"])
            .args(["--reasoning", "off", "--no-webui", "-cram", "64"])
            .args(if s.gpu { &[][..] } else { &["--no-repack"][..] }) // keep weights memory-mapped
            .args(&s.extra_args)
            .stdin(Stdio::null());
        match s.log_file.as_ref().and_then(|p| File::create(p).ok()) {
            Some(f) => {
                let f2 = f.try_clone().map_err(|e| e.to_string())?;
                cmd.stdout(Stdio::from(f)).stderr(Stdio::from(f2));
            }
            None => {
                cmd.stdout(Stdio::null()).stderr(Stdio::null());
            }
        }
        #[cfg(windows)]
        {
            use std::os::windows::process::CommandExt;
            const CREATE_NO_WINDOW: u32 = 0x0800_0000;
            const BELOW_NORMAL_PRIORITY_CLASS: u32 = 0x0000_4000;
            cmd.creation_flags(CREATE_NO_WINDOW | BELOW_NORMAL_PRIORITY_CLASS);
        }
        let child = cmd.spawn().map_err(|e| format!("could not start llama-server: {e}"))?;
        crate::process::kill_with_parent(&child);
        *state = Some(Running { child, port });

        // Wait for the model to load.
        let deadline = Instant::now() + Duration::from_secs(90);
        let health = format!("http://127.0.0.1:{port}/health");
        loop {
            if let Some(r) = state.as_mut()
                && let Ok(Some(code)) = r.child.try_wait()
            {
                *state = None;
                return Err(format!("llama-server exited during startup ({code}); see logs"));
            }
            if let Ok(resp) = self.agent.get(&health).call()
                && resp.status().is_success()
            {
                return Ok(port);
            }
            if Instant::now() > deadline {
                return Err("llama-server did not become ready in 90 s".into());
            }
            std::thread::sleep(Duration::from_millis(100));
        }
    }

    /// Loads the model now (e.g. when the user starts typing) to hide startup latency.
    pub fn warm(&self) -> Result<(), String> {
        *self.last_used.lock().unwrap() = Instant::now();
        self.ensure_running().map(|_| ())
    }

    /// Returns and resets the token counts since the last call.
    pub fn take_usage(&self) -> Usage {
        std::mem::take(&mut *self.usage.lock().unwrap())
    }

    pub fn pid(&self) -> Option<u32> {
        self.state.lock().unwrap().as_ref().map(|r| r.child.id())
    }
}

impl Llm for LocalLlm {
    fn complete(&self, system: &str, user: &str, max_tokens: u32) -> Result<String, String> {
        self.complete_in(0, system, user, max_tokens)
    }

    fn complete_in(&self, slot: u32, system: &str, user: &str, max_tokens: u32) -> Result<String, String> {
        *self.last_used.lock().unwrap() = Instant::now();
        let port = self.ensure_running()?;
        let body = json!({
            "messages": [{"role": "system", "content": system}, {"role": "user", "content": user}],
            "max_tokens": max_tokens,
            "temperature": 0.0,
            "top_k": 1,
            "cache_prompt": true,
            "id_slot": slot,
            "chat_template_kwargs": {"enable_thinking": false},
        });
        let out = chat(&self.agent, &format!("http://127.0.0.1:{port}/v1/chat/completions"), None, &body);
        *self.last_used.lock().unwrap() = Instant::now();
        let (content, v) = out?;
        let t = &v["timings"];
        let mut u = self.usage.lock().unwrap();
        u.requests += 1;
        u.prompt_tokens += t["prompt_n"].as_u64().unwrap_or(0);
        u.prompt_ms += t["prompt_ms"].as_f64().unwrap_or(0.0);
        u.generated_tokens += t["predicted_n"].as_u64().unwrap_or(0);
        u.generated_ms += t["predicted_ms"].as_f64().unwrap_or(0.0);
        Ok(content)
    }

    fn describe(&self) -> String {
        format!(
            "{} via {}",
            self.settings.model.file_name().map(|f| f.to_string_lossy().to_string()).unwrap_or_default(),
            if self.settings.gpu { "llama.cpp (GPU)" } else { "llama.cpp (CPU)" }
        )
    }

    fn unload(&self) {
        if let Some(mut r) = self.state.lock().unwrap().take() {
            let _ = r.child.kill();
            let _ = r.child.wait();
        }
    }

    fn is_loaded(&self) -> bool {
        self.state.lock().unwrap().is_some()
    }

    fn preload(&self) {
        let _ = self.warm();
    }
}

impl Drop for LocalLlm {
    fn drop(&mut self) {
        self.unload();
    }
}
