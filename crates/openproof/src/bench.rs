//! `openproof bench`: accuracy, false positives, latency and memory per model.

use std::sync::Arc;
use std::time::{Duration, Instant};

use openproof_core::config::{Config, Paths};
use openproof_core::diff::{Edit, apply_edits};
use openproof_core::llm::{LocalLlm, LocalLlmSettings, Llm};
use openproof_core::{CheckRequest, Engine, Source, models};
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
}

impl Score {
    fn add(&mut self, case: &Case, output: &str) {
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
            "fixed {:>2}/{:<2} ({:>3.0}%)  false alarms {:>2}/{:<2} ({:>3.0}%)",
            self.fixed,
            self.errors,
            100.0 * self.fixed as f32 / self.errors.max(1) as f32,
            self.false_positives,
            self.clean,
            100.0 * self.false_positives as f32 / self.clean.max(1) as f32
        )
    }
}

#[derive(Serialize)]
struct ModelReport {
    model: String,
    backend: String,
    size_mb: u64,
    load_ms: u128,
    mean_ms: f32,
    p95_ms: u128,
    working_set_mb: Option<u64>,
    private_mb: Option<u64>,
    model_only: Score,
    combined: Score,
    misses: Vec<(String, String)>,
}

pub fn run(args: &[String]) -> Result<(), String> {
    let paths = Paths::discover();
    let mut model_ids: Vec<String> = models::MODELS.iter().map(|m| m.file.to_string()).collect();
    let mut gpu = true;
    let mut cases_path = "bench/cases.jsonl".to_string();
    let mut out_path: Option<String> = None;
    let mut extra_args: Vec<String> = Vec::new();
    let mut ctx = 2048;
    let mut it = args.iter();
    while let Some(a) = it.next() {
        match a.as_str() {
            "--models" => model_ids = it.next().ok_or("--models needs a list")?.split(',').map(|m| models::find(m).map_or(m.to_string(), |i| i.file.to_string())).collect(),
            "--cpu" => gpu = false,
            "--cases" => cases_path = it.next().ok_or("--cases needs a path")?.clone(),
            "--server-args" => extra_args = it.next().ok_or("--server-args needs a value")?.split_whitespace().map(str::to_string).collect(),
            "--ctx" => ctx = it.next().and_then(|c| c.parse().ok()).ok_or("--ctx needs a number")?,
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

    let mut rules = Score::default();
    let engine = Engine::with_llm(Config::default(), bench_paths.clone(), None);
    for c in &cases {
        rules.add(c, &engine.check(&CheckRequest::new(c.input.clone())).corrected);
    }
    println!("{:<34} {}", "Harper rules only", rules.line());

    let mut reports = Vec::new();
    for file in &model_ids {
        let mut cfg = Config::default();
        cfg.llm.gpu = gpu;
        let model_path = paths.model_path(file);
        let size_mb = std::fs::metadata(&model_path).map(|m| m.len() / 1_000_000).unwrap_or(0);
        let local = LocalLlm::new(LocalLlmSettings {
            server: paths.server_path(&cfg.llm),
            model: model_path,
            gpu,
            threads: cfg.llm.threads,
            ctx,
            idle_unload: Duration::from_secs(600),
            log_file: Some(scratch.join(format!("{file}.log"))),
            extra_args: extra_args.clone(),
        });
        let t = Instant::now();
        if let Err(e) = local.warm() {
            println!("{file:<34} failed to load: {e}");
            continue;
        }
        let load_ms = t.elapsed().as_millis();
        let llm: Arc<dyn Llm> = local.clone();
        let engine = Engine::with_llm(cfg, bench_paths.clone(), Some(llm));
        let mut model_only = Score::default();
        let mut combined = Score::default();
        let mut times = Vec::new();
        let mut misses = Vec::new();
        for c in &cases {
            let t = Instant::now();
            let r = engine.check(&CheckRequest::new(c.input.clone()));
            times.push(t.elapsed().as_millis());
            if let Some(e) = &r.model_error {
                return Err(format!("{file}: {e}"));
            }
            let model_edits: Vec<Edit> = r
                .suggestions
                .iter()
                .filter(|s| s.source == Source::Model)
                .map(|s| Edit { range: s.range(), replacement: s.replacements[0].clone() })
                .collect();
            model_only.add(c, &apply_edits(&c.input, &model_edits));
            combined.add(c, &r.corrected);
            if !c.expected.iter().any(|e| e == &r.corrected) {
                misses.push((c.input.clone(), r.corrected.clone()));
            }
        }
        let (working_set_mb, private_mb) = local.pid().map(process_memory_mb).unwrap_or((None, None));
        local.unload();
        times.sort();
        let mean_ms = times.iter().sum::<u128>() as f32 / times.len().max(1) as f32;
        let p95_ms = times[(times.len() * 95 / 100).min(times.len() - 1)];
        println!("{:<34} model {}", file, model_only.line());
        println!(
            "{:<34} +rules {}  | {:.0} ms/sentence (p95 {} ms), load {} ms, RAM {} MB ws / {} MB private",
            "",
            combined.line(),
            mean_ms,
            p95_ms,
            load_ms,
            working_set_mb.map_or("?".into(), |m| m.to_string()),
            private_mb.map_or("?".into(), |m| m.to_string())
        );
        reports.push(ModelReport {
            model: file.clone(),
            backend: if gpu { "vulkan".into() } else { "cpu".into() },
            size_mb,
            load_ms,
            mean_ms,
            p95_ms,
            working_set_mb,
            private_mb,
            model_only,
            combined,
            misses,
        });
    }
    if let Some(out) = out_path {
        let body = serde_json::json!({ "rules_only": rules, "models": reports });
        std::fs::write(&out, serde_json::to_string_pretty(&body).unwrap()).map_err(|e| e.to_string())?;
        println!("wrote {out}");
    }
    let _ = std::fs::remove_dir_all(scratch);
    Ok(())
}

/// Working set and private bytes of a process, in MB.
fn process_memory_mb(pid: u32) -> (Option<u64>, Option<u64>) {
    #[cfg(windows)]
    {
        let out = std::process::Command::new("powershell")
            .args(["-NoProfile", "-Command", &format!("$p=Get-Process -Id {pid}; \"$($p.WorkingSet64) $($p.PrivateMemorySize64)\"")])
            .output();
        if let Ok(o) = out {
            let s = String::from_utf8_lossy(&o.stdout);
            let mut n = s.split_whitespace().filter_map(|v| v.parse::<u64>().ok());
            return (n.next().map(|v| v / 1_048_576), n.next().map(|v| v / 1_048_576));
        }
        (None, None)
    }
    #[cfg(not(windows))]
    {
        let status = std::fs::read_to_string(format!("/proc/{pid}/status")).unwrap_or_default();
        let field = |name: &str| {
            status.lines().find(|l| l.starts_with(name)).and_then(|l| l.split_whitespace().nth(1)).and_then(|v| v.parse::<u64>().ok()).map(|kb| kb / 1024)
        };
        (field("VmRSS:"), field("RssAnon:"))
    }
}
