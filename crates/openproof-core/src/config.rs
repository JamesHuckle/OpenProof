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
    /// Offer a corrected sentence when one makes no sense as written (only
    /// asked about sentences with several mistakes). Wording is never
    /// polished: OpenProof flags spelling and grammar mistakes only.
    pub clarity: bool,
    /// How suggestions are shown: "word" (an underline per mistake, accepted
    /// one by one; the default) or "chunk" (one mark per passage of about
    /// `chunk_words` words, shown as a before-and-after diff and accepted as
    /// a whole).
    pub highlighting: String,
    /// Words per passage in chunk-level highlighting and the proofreader.
    pub chunk_words: usize,
    /// How a mistake's card opens: "right_click" on its underline (the
    /// default; the app's own menu is skipped there) or "hover" (rest the
    /// mouse on it).
    pub show_fixes: String,
    pub llm: LlmConfig,
    /// Per-application overrides, matched in order.
    #[serde(rename = "app")]
    pub apps: Vec<AppProfile>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct LlmConfig {
    /// "off" disables checking; anything else calls `endpoint`.
    pub mode: String,
    /// OpenAI-compatible base URL.
    pub endpoint: String,
    /// Model name sent to the endpoint.
    pub remote_model: String,
    /// Environment variable holding the API key.
    pub api_key_env: String,
    /// `reasoning_effort` sent to the model ("none", "minimal", "low"...);
    /// empty sends nothing. Thinking costs seconds per sentence.
    pub reasoning_effort: String,
    /// The model's price in US dollars per million input and output
    /// (including thinking) tokens, for the spend shown in the tray and
    /// recorded in usage.csv. Defaults: Gemini 3.8 Flash's introductory
    /// rate, which Google doubles to $1.50 and $7.50 on 1 January 2027.
    pub usd_per_million_input: f64,
    pub usd_per_million_output: f64,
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
            // macOS: Z, as Option+Q sits next to Cmd+Q, which quits the app in front.
            hotkey: if cfg!(target_os = "macos") { "Ctrl+Alt+Z" } else { "Ctrl+Alt+Q" }.into(),
            default_style: "Polite, direct and easy to understand. Keep my voice.".into(),
            clarity: true,
            highlighting: "word".into(),
            chunk_words: 100,
            show_fixes: "right_click".into(),
            llm: LlmConfig::default(),
            apps: default_apps(),
        }
    }
}

impl Default for LlmConfig {
    fn default() -> Self {
        Self {
            mode: "remote".into(),
            endpoint: "https://generativelanguage.googleapis.com/v1beta/openai".into(),
            remote_model: "gemini-flash-latest".into(),
            api_key_env: "GEMINI_API_KEY".into(),
            reasoning_effort: "low".into(),
            usd_per_million_input: 0.75,
            usd_per_million_output: 3.75,
        }
    }
}

impl LlmConfig {
    pub fn prices(&self) -> crate::usage::Prices {
        crate::usage::Prices { input: self.usd_per_million_input, output: self.usd_per_million_output }
    }
}

fn default_apps() -> Vec<AppProfile> {
    let p = |process: &str, style: &str| AppProfile { process: process.into(), style: style.into(), ..Default::default() };
    let off = |process: &str| AppProfile { process: process.into(), disabled: true, ..Default::default() };
    vec![
        p("slack", "Casual team chat. Short and friendly; lowercase starts and missing full stops are fine."),
        p("whatsapp.root","Casual personal chat. Keep it relaxed; final full stops are optional. Preserve existing full stops and leave missing final full stops absent."),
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
    /// Cards open when the mouse rests on an underline, not on a right-click.
    pub fn hover_cards(&self) -> bool {
        self.show_fixes == "hover"
    }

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
    pub fn logs(&self) -> PathBuf {
        self.root.join("logs")
    }
    /// Model calls, tokens and estimated cost per day.
    pub fn usage(&self) -> PathBuf {
        self.root.join("usage.csv")
    }
    /// The API key as `GEMINI_API_KEY=...`, for apps that do not see shell
    /// settings (a Mac app started from Finder or at login).
    pub fn secrets(&self) -> PathBuf {
        self.root.join("secrets.env")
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
