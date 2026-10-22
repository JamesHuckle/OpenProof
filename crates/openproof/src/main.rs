//! OpenProof command line and desktop app.

mod bench;

use std::io::Read;

use openproof_core::config::{Config, Paths};
use openproof_core::{CheckRequest, Engine};

const USAGE: &str = "OpenProof: local spelling, grammar and style checking for every app.

Usage:
  openproof                       Start the desktop app (tray, shortcut, checks as you type)
  openproof check [TEXT|-]        Check text (or stdin) and print suggestions
        --json                    Print the full result as JSON
        --rules                   Rules only (no model)
        --app NAME                Use the style profile for an app, e.g. slack
  openproof rewrite [TEXT|-]      Rewrite text in an app's style (--app, --style)
  openproof add-word WORD         Add a word to your dictionary
  openproof bench [--models a,b] [--cpu] [--out FILE]
  openproof paths                 Show where settings, dictionary and models live
";

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let result = match args.first().map(String::as_str) {
        Some("check") => cmd_check(&args[1..], false),
        Some("rewrite") => cmd_check(&args[1..], true),
        Some("add-word") => engine().add_word(args.get(1).map(String::as_str).unwrap_or("")),
        Some("bench") => bench::run(&args[1..]),
        Some("paths") => {
            let p = Paths::discover();
            println!("settings:   {}\ndictionary: {}\nmodels:     {}\nruntime:    {}", p.config().display(), p.dictionary().display(), p.models().display(), p.runtime().display());
            Ok(())
        }
        Some("-h" | "--help" | "help") => {
            print!("{USAGE}");
            Ok(())
        }
        _ => {
            print!("{USAGE}");
            Ok(())
        }
    };
    if let Err(e) = result {
        eprintln!("openproof: {e}");
        std::process::exit(1);
    }
}

fn load_config(paths: &Paths) -> Config {
    Config::load(&paths.config()).unwrap_or_else(|e| {
        eprintln!("openproof: {e}; using defaults");
        Config::default()
    })
}

fn engine() -> Engine {
    let paths = Paths::discover();
    Engine::from_config(load_config(&paths), paths)
}

fn cmd_check(args: &[String], rewrite: bool) -> Result<(), String> {
    let mut req = CheckRequest::default();
    let mut json = false;
    let mut text: Option<String> = None;
    let mut it = args.iter();
    while let Some(a) = it.next() {
        match a.as_str() {
            "--json" => json = true,
            "--rules" => req.use_model = false,
            "--app" => req.app = it.next().cloned().unwrap_or_default(),
            "--style" => req.style = it.next().cloned(),
            "-" => text = None,
            t => text = Some(t.to_string()),
        }
    }
    req.text = match text {
        Some(t) => t,
        None => {
            let mut s = String::new();
            std::io::stdin().read_to_string(&mut s).map_err(|e| e.to_string())?;
            s
        }
    };
    let engine = engine();
    if rewrite {
        let r = engine.rewrite(&req)?;
        if json {
            println!("{}", serde_json::to_string_pretty(&r).unwrap());
        } else {
            println!("{}", r.rewritten);
        }
        return Ok(());
    }
    let r = engine.check(&req);
    if json {
        println!("{}", serde_json::to_string_pretty(&r).unwrap());
        return Ok(());
    }
    for s in &r.suggestions {
        println!("{:>12}  \"{}\" -> \"{}\"   ({:?}: {})", format!("{:?}", s.category).to_lowercase(), s.original, s.replacements.join("\" | \""), s.source, s.message);
    }
    if let Some(e) = &r.model_error {
        eprintln!("model unavailable: {e}");
    }
    println!("\n{}\n({} ms{})", r.corrected, r.millis, r.model.map(|m| format!(", {m}")).unwrap_or_default());
    Ok(())
}
