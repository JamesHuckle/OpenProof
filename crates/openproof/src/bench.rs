//! `openproof bench`: accuracy, false positives and latency per model.

use std::sync::Arc;
use std::time::{Duration, Instant};

use openproof_core::config::{Config, Paths};
use openproof_core::llm::{Llm, RemoteLlm};
use openproof_core::{Category, CheckRequest, Engine};
use serde::{Deserialize, Serialize};

#[derive(Deserialize)]
struct Case {
    input: String,
    expected: Vec<String>,
    tags: Vec<String>,
}

#[derive(Serialize, Default)]
struct Score {
    fixed: usize,
    errors: usize,
    false_positives: usize,
    clean: usize,
    /// Garbled sentences that got a clarity rewrite, out of `nonsense`.
    clarity_flagged: usize,
    nonsense: usize,
    /// Every other sentence that got a clarity rewrite.
    clarity_false: usize,
}

impl Score {
    fn add(&mut self, case: &Case, output: &str, clarity: bool) {
        if case.tags.iter().any(|t| t == "nonsense") {
            self.nonsense += 1;
            self.clarity_flagged += usize::from(clarity);
            return;
        }
        self.clarity_false += usize::from(clarity);
        let ok = case.expected.iter().any(|e| e.trim() == output.trim());
        if case.tags.iter().any(|t| t == "clean") {
            self.clean += 1;
            if !ok {
                self.false_positives += 1;
            }
        } else {
            self.errors += 1;
            if ok {
                self.fixed += 1;
            }
        }
    }
    fn line(&self) -> String {
        format!(
            "fixed {:>2}/{:<2} ({:>3.0}%)  false alarms {:>2}/{:<2} ({:>3.0}%)  clarity: {}/{} garbled rewritten, {} other sentences flagged",
            self.fixed,
            self.errors,
            100.0 * self.fixed as f32 / self.errors.max(1) as f32,
            self.false_positives,
            self.clean,
            100.0 * self.false_positives as f32 / self.clean.max(1) as f32,
            self.clarity_flagged,
            self.nonsense,
            self.clarity_false
        )
    }
}

#[derive(Serialize)]
struct ModelReport {
    model: String,
    backend: String,
    mean_ms: f32,
    p95_ms: u128,
    score: Score,
    misses: Vec<(String, String)>,
}

pub fn run(args: &[String]) -> Result<(), String> {
    let defaults = Config::default().llm;
    let mut models: Vec<String> = vec![defaults.remote_model];
    let mut cases_path = "bench/cases.jsonl".to_string();
    let mut out_path: Option<String> = None;
    let mut endpoint = defaults.endpoint;
    let mut key_env = defaults.api_key_env;
    let mut reasoning = defaults.reasoning_effort;
    let mut it = args.iter();
    while let Some(a) = it.next() {
        match a.as_str() {
            // `--remote` is the old name.
            "--models" | "--remote" => models = it.next().ok_or("--models needs a list")?.split(',').map(str::to_string).collect(),
            "--endpoint" => endpoint = it.next().ok_or("--endpoint needs a URL")?.clone(),
            "--key-env" => key_env = it.next().ok_or("--key-env needs a variable name")?.clone(),
            "--reasoning" => reasoning = it.next().ok_or("--reasoning needs a value")?.clone(),
            "--cases" => cases_path = it.next().ok_or("--cases needs a path")?.clone(),
            "--out" => out_path = Some(it.next().ok_or("--out needs a path")?.clone()),
            other => return Err(format!("unknown bench option {other}")),
        }
    }
    let cases: Vec<Case> = std::fs::read_to_string(&cases_path)
        .map_err(|e| format!("{cases_path}: {e}"))?
        .lines()
        .filter(|l| !l.trim().is_empty())
        .map(|l| serde_json::from_str(l).map_err(|e| format!("{l}: {e}")))
        .collect::<Result<_, _>>()?;

    // Isolated dictionary/ignore lists so a user's own words don't skew results.
    let scratch = std::env::temp_dir().join(format!("openproof-bench-{}", std::process::id()));
    let bench_paths = Paths { root: scratch.clone() };

    let mut reports = Vec::new();
    for model in &models {
        let llm: Arc<dyn Llm> = Arc::new(RemoteLlm::new(&endpoint, model, std::env::var(&key_env).ok(), &reasoning));
        let engine = Engine::with_llm(Config::default(), bench_paths.clone(), Some(llm));
        let mut score = Score::default();
        let mut times = Vec::new();
        let mut misses = Vec::new();
        for c in &cases {
            let t = Instant::now();
            let mut r = engine.check(&CheckRequest::new(c.input.clone()));
            if r.model_error.is_some() {
                // Hosted APIs fail now and then (500, timeouts); failures aren't cached.
                std::thread::sleep(Duration::from_secs(1));
                r = engine.check(&CheckRequest::new(c.input.clone()));
            }
            times.push(t.elapsed().as_millis());
            if let Some(e) = &r.model_error {
                return Err(format!("{model}: {e}"));
            }
            let rewrite = r.suggestions.iter().find(|s| s.category == Category::Clarity).map(|s| s.replacements[0].clone());
            score.add(c, &r.corrected, rewrite.is_some());
            if let Some(rw) = &rewrite {
                misses.push((c.input.clone(), format!("[clarity] {rw}")));
            } else if c.tags.iter().any(|t| t == "nonsense") {
                misses.push((c.input.clone(), "[clarity] (no rewrite)".into()));
            } else if !c.expected.iter().any(|e| e == &r.corrected) {
                misses.push((c.input.clone(), r.corrected.clone()));
            }
        }
        times.sort();
        let mean_ms = times.iter().sum::<u128>() as f32 / times.len().max(1) as f32;
        let p95_ms = times[(times.len() * 95 / 100).min(times.len() - 1)];
        println!("{:<34} {}", model, score.line());
        println!("{:<34} {:.0} ms/sentence (p95 {} ms)", "", mean_ms, p95_ms);
        reports.push(ModelReport {
            model: model.clone(),
            backend: format!("remote {endpoint} reasoning={reasoning}"),
            mean_ms,
            p95_ms,
            score,
            misses,
        });
    }
    if let Some(out) = out_path {
        let body = serde_json::json!({ "cases": cases_path, "models": reports });
        std::fs::write(&out, serde_json::to_string_pretty(&body).unwrap()).map_err(|e| e.to_string())?;
        println!("wrote {out}");
    }
    let _ = std::fs::remove_dir_all(scratch);
    Ok(())
}
