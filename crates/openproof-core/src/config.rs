//! User configuration: dialect, model, per-app writing styles.

use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct Config {
    /// "british", "american", "canadian", "australian" or "indian".
    pub dialect: String,
    /// Check each sentence automatically after it is finished.
    pub auto_check: bool,
    /// Global shortcut that proofreads the focused field or selection.
    pub hotkey: String,
    /// Default instruction for how text should read.
    pub default_style: String,
    /// Offer a rewrite when a whole sentence is hard to follow.
    pub clarity: bool,
    /// Which sentences get a rewrite offered: "garbled" (only ones with
    /// several mistakes) or "helpful" (any sentence a clearer, more precise
    /// wording would improve; costs a second model call per sentence).
    pub suggestions: String,
    /// How suggestions are shown: "word" (an underline per mistake, accepted
    /// one by one) or "chunk" (one mark per passage of about `chunk_words`
    /// words, shown as a before-and-after diff and accepted as a whole; the
    /// default, so OpenProof proofreads rather than spell-checks).
    pub highlighting: String,
    /// Words per passage in chunk-level highlighting and the proofreader.
    pub chunk_words: usize,
    pub llm: LlmConfig,
    /// Per-application overrides, matched in order.
    #[serde(rename = "app")]
    pub apps: Vec<AppProfile>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct LlmConfig {
    /// "local" runs llama-server on demand, "remote" calls `endpoint`,
    /// "off" disables checking.
    pub mode: String,
    /// GGUF file name (inside the models folder) or absolute path.
    pub model: String,
    /// llama-server executable; empty means the bundled runtime.
    pub server: String,
    /// Offload layers to the GPU (Vulkan build). About 25% faster on an
    /// integrated GPU but needs ~5x the private RAM, so it is off by default.
    pub gpu: bool,
    /// Unload the model after this many idle seconds, freeing its RAM.
    pub idle_unload_secs: u64,
    /// OpenAI-compatible base URL used when mode = "remote".
    pub endpoint: String,
    /// Model name sent to the remote endpoint.
    pub remote_model: String,
    /// Environment variable holding the remote API key.
    pub api_key_env: String,
    /// `reasoning_effort` sent to the remote model ("none", "minimal",
    /// "low"...); empty sends nothing. Thinking costs seconds per sentence.
    pub reasoning_effort: String,
    /// In remote mode, use the local model while the endpoint can't be
    /// reached (offline, or a bad key).
    pub offline_fallback: bool,
    pub threads: u32,
    /// Context window in tokens (one sentence needs a few hundred).
    pub ctx: u32,
    /// Extra llama-server arguments.
    pub extra_args: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
#[serde(default)]
pub struct AppProfile {
    /// Process name without ".exe", case-insensitive, e.g. "slack".
    pub process: String,
    /// Optional substring of the window title, e.g. "Gmail".
    pub title_contains: String,
    /// How text in this app should read.
    pub style: String,
    /// Override auto-checking for this app (e.g. off in terminals).
    pub auto_check: Option<bool>,
    /// Skip this app entirely.
    pub disabled: bool,
}

impl Default for Config {
    fn default() -> Self {
        Self {
            dialect: "british".into(),
            auto_check: true,
            hotkey: "Ctrl+Alt+Q".into(),
            default_style: "Polite, direct and easy to understand. Keep my voice.".into(),
            clarity: true,
            suggestions: "garbled".into(),
            highlighting: "chunk".into(),
            chunk_words: 100,
            llm: LlmConfig::default(),
            apps: default_apps(),
        }
    }
}

impl Default for LlmConfig {
    fn default() -> Self {
        Self {
            mode: "local".into(),
            model: crate::models::DEFAULT_MODEL.file.into(),
            server: String::new(),
            gpu: false,
            idle_unload_secs: 600,
            endpoint: "https://api.openai.com/v1".into(),
            remote_model: "gpt-5-mini".into(),
            api_key_env: "OPENAI_API_KEY".into(),
            reasoning_effort: String::new(),
            offline_fallback: true,
            threads: 4,
            ctx: 2048,
            extra_args: Vec::new(),
        }
    }
}

fn default_apps() -> Vec<AppProfile> {
    let p = |process: &str, style: &str| AppProfile { process: process.into(), style: style.into(), ..Default::default() };
    let off = |process: &str| AppProfile { process: process.into(), disabled: true, ..Default::default() };
    vec![
        p("slack", "Casual team chat. Short and friendly; lowercase starts and missing full stops are fine."),
        p("whatsapp.root","Casual personal chat. Keep it relaxed; don't add full stops to one-line messages."),
        p("outlook", "Professional email. Clear, warm and concise."),
        AppProfile { process: "chrome".into(), title_contains: "Gmail".into(), style: "Professional email. Clear, warm and concise.".into(), ..Default::default() },
        AppProfile { process: "chrome".into(), title_contains: "LinkedIn".into(), style: "Professional and confident, plain English, no jargon.".into(), ..Default::default() },
        off("windowsterminal"),
        off("powershell"),
        off("cmd"),
        off("code"),
        off("cursor"),
        off("keepass"),
        off("1password"),
        off("bitwarden"),
    ]
}

impl Config {
    pub fn load(path: &Path) -> Result<Self, String> {
        match std::fs::read_to_string(path) {
            Ok(s) => toml::from_str(&s).map_err(|e| format!("{}: {e}", path.display())),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(Self::default()),
            Err(e) => Err(format!("{}: {e}", path.display())),
        }
    }

    pub fn save(&self, path: &Path) -> Result<(), String> {
        if let Some(dir) = path.parent() {
            std::fs::create_dir_all(dir).map_err(|e| e.to_string())?;
        }
        let body = toml::to_string_pretty(self).map_err(|e| e.to_string())?;
        std::fs::write(path, format!("{HEADER}{body}")).map_err(|e| e.to_string())
    }

    /// The profile for an application, if one matches.
    pub fn profile_for(&self, process: &str, title: &str) -> Option<&AppProfile> {
        let process = process.trim_end_matches(".exe").to_lowercase();
        let title = title.to_lowercase();
        self.apps.iter().find(|a| {
            a.process.to_lowercase() == process
                && (a.title_contains.is_empty() || title.contains(&a.title_contains.to_lowercase()))
        })
    }

    /// Style instruction for an app (falls back to the default style).
    pub fn style_for(&self, process: &str, title: &str) -> String {
        self.profile_for(process, title)
            .filter(|p| !p.style.is_empty())
            .map_or_else(|| self.default_style.clone(), |p| p.style.clone())
    }

    /// Chunk-level highlighting: passages, not single words.
    pub fn chunk_mode(&self) -> bool {
        self.highlighting.eq_ignore_ascii_case("chunk")
    }

    pub fn dialect_name(&self) -> &'static str {
        match self.dialect.to_lowercase().as_str() {
            "american" | "us" | "en-us" => "American",
            "canadian" | "ca" => "Canadian",
            "australian" | "au" => "Australian",
            "indian" | "in" => "Indian",
            _ => "British",
        }
    }
}

const HEADER: &str = "# OpenProof settings. Edit and save; the app reloads this file automatically.\n\
# [[app]] entries match a process name (without .exe) and optionally part of the window title.\n\n";

/// Standard data locations.
#[derive(Debug, Clone)]
pub struct Paths {
    pub root: PathBuf,
}

impl Paths {
    /// `%LOCALAPPDATA%\OpenProof` on Windows, `~/.local/share/openproof` elsewhere.
    /// `OPENPROOF_HOME` overrides it (tests, portable installs).
    pub fn discover() -> Self {
        if let Ok(home) = std::env::var("OPENPROOF_HOME") {
            return Self { root: PathBuf::from(home) };
        }
        #[cfg(windows)]
        let root = std::env::var("LOCALAPPDATA").map(|d| PathBuf::from(d).join("OpenProof"));
        #[cfg(not(windows))]
        let root = std::env::var("XDG_DATA_HOME")
            .map(PathBuf::from)
            .or_else(|_| std::env::var("HOME").map(|h| PathBuf::from(h).join(".local/share")))
            .map(|d| d.join("openproof"));
        Self { root: root.unwrap_or_else(|_| PathBuf::from(".openproof")) }
    }

    pub fn config(&self) -> PathBuf {
        self.root.join("config.toml")
    }
    pub fn dictionary(&self) -> PathBuf {
        self.root.join("dictionary.txt")
    }
    pub fn ignored(&self) -> PathBuf {
        self.root.join("ignored.txt")
    }
    /// Style memory: notes on how the user likes their writing, one per line.
    pub fn notes(&self) -> PathBuf {
        self.root.join("style-notes.txt")
    }
    /// Changes the user turned down for good: "original<TAB>replacement".
    pub fn rejected(&self) -> PathBuf {
        self.root.join("rejected.txt")
    }
    pub fn models(&self) -> PathBuf {
        self.root.join("models")
    }
    pub fn runtime(&self) -> PathBuf {
        self.root.join("runtime")
    }
    pub fn logs(&self) -> PathBuf {
        self.root.join("logs")
    }

    pub fn model_path(&self, model: &str) -> PathBuf {
        let p = PathBuf::from(model);
        if p.is_absolute() { p } else { self.models().join(model) }
    }

    /// The llama-server binary: configured path, else the GPU (Vulkan) build
    /// when wanted and present, else the CPU build.
    pub fn server_path(&self, cfg: &LlmConfig) -> PathBuf {
        if !cfg.server.is_empty() {
            return PathBuf::from(&cfg.server);
        }
        let exe = if cfg!(windows) { "llama-server.exe" } else { "llama-server" };
        let gpu = self.runtime().join("vulkan").join(exe);
        if cfg.gpu && gpu.exists() {
            return gpu;
        }
        self.runtime().join("cpu").join(exe)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn profiles_match_process_and_title() {
        let cfg = Config::default();
        assert!(cfg.style_for("Slack.exe", "general").starts_with("Casual team chat"));
        assert!(cfg.style_for("chrome", "Inbox - Gmail").starts_with("Professional email"));
        assert_eq!(cfg.style_for("chrome", "News"), cfg.default_style);
        assert!(cfg.profile_for("WindowsTerminal", "").unwrap().disabled);
        let round: Config = toml::from_str(&toml::to_string_pretty(&cfg).unwrap()).unwrap();
        assert_eq!(round.apps.len(), cfg.apps.len());
    }
}
