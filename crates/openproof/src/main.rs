//! OpenProof command line and desktop app.

#![cfg_attr(all(windows, not(debug_assertions)), windows_subsystem = "windows")]

mod bench;
mod card;
mod desktop;
mod live;
mod png;
mod review;
mod server;
#[cfg(target_os = "macos")]
mod mac;
#[cfg(windows)]
mod win;

use std::io::Read;

use openproof_core::config::{Config, Paths};
use openproof_core::{CheckRequest, Engine};

const USAGE: &str = "OpenProof: spelling and grammar checking for every app.

Usage:
  openproof                       Start the desktop app (tray, shortcut, checks as you type)
  openproof check [TEXT|-]        Check text (or stdin) and print suggestions
        --json                    Print the full result as JSON
        --app NAME                Use the style profile for an app, e.g. slack
  openproof rewrite [TEXT|-]      Rewrite text in an app's style (--app, --style)
  openproof proofread [TEXT|-]    Proofread in passages of about 100 words (--app, --json,
        --instruction 'friendlier, keep my sign-off')
  openproof add-word WORD         Add a word to your dictionary
  openproof bench [--models a,b] [--cases FILE] [--out FILE]
  openproof serve [PORT]          Run only the local HTTP API (default port 38111)
  openproof usage                 Show model calls, tokens and estimated spend per day
  openproof paths                 Show where settings and the dictionary live
  openproof autostart [on|off]    macOS: start at login (LaunchAgent com.openproof.app)
";

#[cfg(windows)]
fn run_app() -> Result<(), String> {
    win::app::run()
}

#[cfg(target_os = "macos")]
fn run_app() -> Result<(), String> {
    mac::app::run()
}

#[cfg(not(any(windows, target_os = "macos")))]
fn run_app() -> Result<(), String> {
    eprintln!("The desktop app is for Windows and macOS; serving the API instead.");
    let engine = std::sync::Arc::new(engine());
    let (srv, port) = server::bind(&engine, server::DEFAULT_PORT)?;
    eprintln!("OpenProof API on http://127.0.0.1:{port}");
    server::serve(engine, srv)
}

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    // Release builds are GUI-subsystem (no console window for the tray app);
    // reconnect to the terminal for command-line use.
    #[cfg(windows)]
    if !args.is_empty() && args[0] != "review" && args[0] != "card" {
        unsafe {
            let _ = windows::Win32::System::Console::AttachConsole(windows::Win32::System::Console::ATTACH_PARENT_PROCESS);
        }
    }
    let result = match args.first().map(String::as_str) {
        Some("check") => cmd_check(&args[1..], "check"),
        Some("rewrite") => cmd_check(&args[1..], "rewrite"),
        Some("proofread") => cmd_check(&args[1..], "proofread"),
        Some("add-word") => engine().add_word(args.get(1).map(String::as_str).unwrap_or("")),
        Some("bench") => bench::run(&args[1..]),
        #[cfg(target_os = "macos")]
        Some("autostart") => match args.get(1).map(String::as_str) {
            Some("on") => mac::app::set_autostart(true),
            Some("off") => mac::app::set_autostart(false),
            _ => {
                println!("{}", if mac::app::autostart_enabled() { "on" } else { "off" });
                Ok(())
            }
        },
        #[cfg(target_os = "macos")]
        Some("ax-probe") => mac::app::ax_probe(&args[1..]),
        Some("review") => review::run(&args[1..]),
        Some("card") => card::run(),
        Some("serve") => {
            let port = args.get(1).and_then(|p| p.parse().ok()).unwrap_or(server::DEFAULT_PORT);
            let engine = std::sync::Arc::new(engine());
            server::bind(&engine, port).and_then(|(srv, port)| {
                eprintln!("OpenProof API on http://127.0.0.1:{port}");
                server::serve(engine, srv)
            })
        }
        Some("usage") => {
            let p = Paths::discover();
            println!("{:<10} {:>7} {:>12} {:>12} {:>9}", "date", "calls", "input tok", "output tok", "spend");
            for d in openproof_core::usage::read(&p.usage()) {
                println!("{:<10} {:>7} {:>12} {:>12} {:>9}", d.date, d.calls, d.input_tokens, d.output_tokens, format!("${:.2}", d.usd));
            }
            println!("({})", p.usage().display());
            Ok(())
        }
        Some("paths") => {
            let p = Paths::discover();
            println!("settings:   {}\ndictionary: {}", p.config().display(), p.dictionary().display());
            Ok(())
        }
        Some("-h" | "--help" | "help") => {
            print!("{USAGE}");
            Ok(())
        }
        None => run_app(),
        Some(other) => Err(format!("unknown command {other}

{USAGE}")),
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

fn cmd_check(args: &[String], mode: &str) -> Result<(), String> {
    let mut req = CheckRequest::default();
    let mut json = false;
    let mut instruction = String::new();
    let mut text: Option<String> = None;
    let mut it = args.iter();
    while let Some(a) = it.next() {
        match a.as_str() {
            "--json" => json = true,
            "--app" => req.app = it.next().cloned().unwrap_or_default(),
            "--style" => req.style = it.next().cloned(),
            "--instruction" => instruction = it.next().cloned().unwrap_or_default(),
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
    if mode == "proofread" {
        let r = engine.proofread(&req, &instruction);
        if json {
            println!("{}", serde_json::to_string_pretty(&r).unwrap());
            return Ok(());
        }
        for c in &r.chunks {
            let how = if c.holistic { "as a whole" } else { "sentence by sentence" };
            let note = c.note.as_ref().map(|n| format!(" ({n})")).unwrap_or_default();
            println!("--- {how}{note}\n{}\n+++\n{}\n", c.original, c.proposed);
        }
        if let Some(e) = &r.model_error {
            eprintln!("model unavailable: {e}");
        }
        println!("({} ms, {} ms of it sentence by sentence)", r.millis, r.check_millis);
        return Ok(());
    }
    if mode == "rewrite" {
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
