//! The macOS desktop app (the counterpart of `win/app.rs`): a menu-bar
//! icon, the Ctrl+Option+Z shortcut, the review panel, and accepted fixes
//! written back into the app the text came from.
//!
//! First version: a check runs when you press the shortcut (or "Check
//! now"), not yet as you type; there is no badge or underlines yet.

use std::sync::Arc;
use std::time::{Duration, Instant};

use global_hotkey::hotkey::HotKey;
use global_hotkey::{GlobalHotKeyEvent, GlobalHotKeyManager, HotKeyState};
use objc2::MainThreadMarker;
use objc2_app_kit::{NSApplication, NSApplicationActivationOptions, NSApplicationActivationPolicy, NSRunningApplication, NSWorkspace};
use openproof_core::config::{Config, Paths};
use openproof_core::{CheckRequest, Engine, text};
use tray_icon::menu::{CheckMenuItem, Menu, MenuEvent, MenuItem, PredefinedMenuItem};
use tray_icon::{Icon, TrayIconBuilder};

use super::ax::{self, Focused, Unreadable};
use super::keys;
use crate::desktop::{app_name, changed_blocks, log, moved_caret, review_request};
use crate::review::{ReviewInput, ReviewOutput};
use crate::server;

/// The login item that starts OpenProof (`openproof autostart on|off`).
const LAUNCH_AGENT: &str = "com.openproof.app";

pub fn run() -> Result<(), String> {
    let paths = Paths::discover();
    let _ = std::fs::create_dir_all(&paths.root);
    // One instance per settings folder.
    let lock = std::fs::File::create(paths.root.join("app.lock")).map_err(|e| e.to_string())?;
    if lock.try_lock().is_err() {
        return Err("OpenProof is already running (see the menu bar)".into());
    }
    load_env_file(&paths.root.join("secrets.env"));
    let mut config = Config::load(&paths.config()).unwrap_or_default();
    // The first Mac builds used Windows' Ctrl+Option+Q; James asked for Z (10 Dec 2026).
    if !paths.config().exists() || config.hotkey == "Ctrl+Alt+Q" {
        config.hotkey = Config::default().hotkey;
        let _ = config.save(&paths.config());
    }
    let engine = Arc::new(Engine::from_config(config.clone(), paths.clone()));
    let (http, port) = server::bind(&engine, server::DEFAULT_PORT)?;
    {
        let engine = engine.clone();
        std::thread::Builder::new().name("openproof-http".into()).spawn(move || server::serve(engine, http)).map_err(|e| e.to_string())?;
    }

    let mtm = MainThreadMarker::new().ok_or("the app must start on the main thread")?;
    let app = NSApplication::sharedApplication(mtm);
    // A menu-bar app: no Dock icon.
    app.setActivationPolicy(NSApplicationActivationPolicy::Accessory);

    let hotkeys = GlobalHotKeyManager::new().map_err(|e| e.to_string())?;
    let hotkey: HotKey = config.hotkey.parse().unwrap_or_else(|_| Config::default().hotkey.parse().unwrap());
    let hotkey_ok = hotkeys.register(hotkey).is_ok();
    let shown_hotkey = config.hotkey.replace("Alt", "Option");
    let check_now = MenuItem::new(format!("Check now ({shown_hotkey})"), true, None);
    let autostart = CheckMenuItem::new("Start at login", true, autostart_enabled(), None);
    let settings = MenuItem::new("Settings and app styles…", true, None);
    let dictionary = MenuItem::new("Dictionary…", true, None);
    let open_log = MenuItem::new("Open log", true, None);
    let quit = MenuItem::new("Quit OpenProof", true, None);
    let menu = Menu::new();
    menu.append_items(&[&check_now, &PredefinedMenuItem::separator(), &autostart, &settings, &dictionary, &open_log, &PredefinedMenuItem::separator(), &quit])
        .map_err(|e| e.to_string())?;
    let (rgba, size) = crate::desktop::tray_icon_rgba();
    let tooltip = if hotkey_ok { format!("OpenProof: {shown_hotkey} to check") } else { format!("OpenProof: {shown_hotkey} is taken; use this menu") };
    let _tray = TrayIconBuilder::new()
        .with_icon(Icon::from_rgba(rgba, size, size).map_err(|e| e.to_string())?)
        .with_tooltip(tooltip)
        .with_menu(Box::new(menu))
        .build()
        .map_err(|e| e.to_string())?;

    let trusted = ax::trusted(true);
    log(&format!("macOS app started: Accessibility trusted={trusted}, shortcut {} registered={hotkey_ok}, API port {port}", config.hotkey));

    let ids = (check_now.id().clone(), autostart.id().clone(), settings.id().clone(), dictionary.id().clone(), open_log.id().clone(), quit.id().clone());
    let hotkey_id = hotkey.id();
    std::thread::Builder::new()
        .name("openproof-worker".into())
        .spawn(move || {
            let worker = Worker { engine, port, me: std::process::id() as i32 };
            let mut trusted = trusted;
            let mut trust_checked = Instant::now();
            loop {
                // Say when Accessibility is switched on (no restart needed).
                if !trusted && trust_checked.elapsed() > Duration::from_secs(2) {
                    trust_checked = Instant::now();
                    trusted = ax::trusted(false);
                    if trusted {
                        log("Accessibility switched on: OpenProof can read and fix text boxes now");
                    }
                }
                while let Ok(ev) = GlobalHotKeyEvent::receiver().try_recv() {
                    if ev.id == hotkey_id && ev.state == HotKeyState::Pressed {
                        worker.manual();
                    }
                }
                while let Ok(ev) = MenuEvent::receiver().try_recv() {
                    let id = ev.id;
                    if id == ids.0 {
                        worker.manual();
                    } else if id == ids.1 {
                        let on = !autostart_enabled();
                        if let Err(e) = set_autostart(on) {
                            log(&format!("could not change Start at login: {e}"));
                        }
                    } else if id == ids.2 {
                        open(&worker.engine.paths().config());
                    } else if id == ids.3 {
                        let p = worker.engine.paths().dictionary();
                        if !p.exists() {
                            let _ = std::fs::write(&p, "");
                        }
                        open(&p);
                    } else if id == ids.4 {
                        open(&worker.engine.paths().logs().join("openproof.log"));
                    } else if id == ids.5 {
                        log("quit from the menu");
                        std::process::exit(0);
                    }
                }
                std::thread::sleep(Duration::from_millis(30));
            }
        })
        .map_err(|e| e.to_string())?;
    app.run();
    Ok(())
}

/// Sets variables missing from the environment (the API key) from a
/// `NAME=value` file: an app started at login does not see shell settings.
fn load_env_file(path: &std::path::Path) {
    let Ok(s) = std::fs::read_to_string(path) else { return };
    for line in s.lines() {
        let line = line.trim();
        if let Some((k, v)) = line.split_once('=')
            && !k.starts_with('#')
            && std::env::var_os(k.trim()).is_none()
        {
            // Safe: called before any other thread starts.
            unsafe { std::env::set_var(k.trim(), v.trim().trim_matches('"')) };
        }
    }
}

fn open(path: &std::path::Path) {
    let _ = std::process::Command::new("/usr/bin/open").arg("-t").arg(path).spawn();
}

/// Tells the user why something did not work (a macOS notification) and logs it.
fn tell(title: &str, body: &str) {
    log(&format!("told the user: {title}: {body}"));
    let quote = |s: &str| s.replace('\\', "\\\\").replace('"', "\\\"");
    let script = format!("display notification \"{}\" with title \"OpenProof\" subtitle \"{}\"", quote(body), quote(title));
    let _ = std::process::Command::new("/usr/bin/osascript").arg("-e").arg(script).spawn();
}

/// The app in front: (pid, name as config.toml's app styles name it).
fn frontmost() -> Option<(i32, String)> {
    let app = NSWorkspace::sharedWorkspace().frontmostApplication()?;
    let name = app.localizedName().map(|n| n.to_string()).unwrap_or_default();
    Some((app.processIdentifier(), process_name(&name)))
}

/// macOS app names as the Windows process names the app styles use.
fn process_name(app: &str) -> String {
    let lower = app.to_lowercase();
    let known = [
        ("google chrome", "chrome"),
        ("microsoft edge", "msedge"),
        ("microsoft outlook", "outlook"),
        ("microsoft word", "winword"),
        ("microsoft teams", "ms-teams"),
        ("microsoft onenote", "onenote"),
    ];
    known.iter().find(|(m, _)| *m == lower).map_or(lower, |(_, p)| p.to_string())
}

fn activate(pid: i32) -> bool {
    let Some(app) = NSRunningApplication::runningApplicationWithProcessIdentifier(pid) else { return false };
    #[allow(deprecated)]
    app.activateWithOptions(NSApplicationActivationOptions::ActivateIgnoringOtherApps)
}

struct Worker {
    engine: Arc<Engine>,
    port: u16,
    me: i32,
}

impl Worker {
    /// The shortcut: check the focused text box (or just the selection)
    /// and open the review panel.
    fn manual(&self) {
        let Some((pid, process)) = frontmost() else { return };
        if pid == self.me {
            return;
        }
        if !ax::trusted(false) {
            tell("OpenProof needs Accessibility access", "System Settings > Privacy & Security > Accessibility: switch on OpenProof.");
            return;
        }
        let f = match ax::focused(pid, &process) {
            Ok(f) => f,
            Err(Unreadable::Password) => return,
            Err(why) => {
                log(&format!("manual: nothing readable in {process}: {why:?}"));
                tell("Nothing to check here", &format!("OpenProof could not read a text box in {}. Click in the text, then press the shortcut again.", app_name(&process)));
                return;
            }
        };
        let (start, len) = f.selection;
        let selected = len > 0;
        let text = if selected {
            let (a, b) = (ax::byte_at(&f.text, start), ax::byte_at(&f.text, start + len));
            f.text[a..b].to_string()
        } else {
            f.text.clone()
        };
        if text.trim().is_empty() {
            tell("Nothing to check here", "The text box is empty.");
            return;
        }
        log(&format!("manual: {} chars from {process} ({})", text.chars().count(), if selected { "selection" } else { "whole field" }));
        let result = self.engine.check(&review_request(text.clone(), &process, &f.title));
        let Some(output) = self.review(result, &f) else { return };
        if output.ignore_all && output.final_text.is_none() {
            let r = self.engine.check(&CheckRequest { text: text.clone(), app: process.clone(), title: f.title.clone(), clarity: true, ..Default::default() });
            for s in &r.suggestions {
                let _ = self.engine.ignore(&s.id);
            }
        }
        activate(pid);
        let Some(final_text) = output.final_text else { return };
        std::thread::sleep(Duration::from_millis(150));
        let started = Instant::now();
        let applied = self.apply(&f, &text, &final_text);
        log(&format!("review apply in {process}: success={}, {} ms", applied.is_ok(), started.elapsed().as_millis()));
        match applied {
            Ok(()) => {
                let fresh: Vec<&str> = text::split_sentences(&final_text).into_iter().map(|s| &final_text[s.range]).filter(|s| !text.contains(s)).collect();
                self.engine.seed_clean(&CheckRequest { app: process, title: f.title.clone(), ..Default::default() }, &fresh.join("\n"));
            }
            Err(why) => tell("Your change was not applied", &why),
        }
    }

    /// Runs the review panel (its own process) and returns what was accepted.
    fn review(&self, result: openproof_core::CheckResult, f: &Focused) -> Option<ReviewOutput> {
        let cfg = self.engine.config();
        let stamp = crate::desktop::now_ms();
        let dir = std::env::temp_dir();
        let in_path = dir.join(format!("openproof-review-{stamp}.json"));
        let out_path = dir.join(format!("openproof-review-{stamp}.out.json"));
        let mut input = ReviewInput {
            style: cfg.style_for(&f.process, &f.title),
            result,
            app: f.process.clone(),
            title: f.title.clone(),
            pos: None,
            target_hwnd: 0,
            port: self.port,
            proofread_first: true,
            chunk_words: cfg.chunk_words,
            passages: None,
            instruction: None,
        };
        let [w, h] = crate::review::panel_size(&input);
        input.pos = f.frame.map(|field| panel_position(field, w + 20.0, h + 20.0));
        std::fs::write(&in_path, serde_json::to_string(&input).unwrap()).ok()?;
        let exe = std::env::current_exe().ok()?;
        let status = std::process::Command::new(exe).arg("review").arg(&in_path).arg(&out_path).status();
        let _ = std::fs::remove_file(&in_path);
        if let Err(e) = status {
            tell("The review did not open", &format!("OpenProof could not start the review window ({e})."));
            return None;
        }
        let out = std::fs::read_to_string(&out_path).ok().and_then(|s| serde_json::from_str(&s).ok());
        let _ = std::fs::remove_file(&out_path);
        out
    }

    /// Writes the accepted text back, sentence by sentence: select the
    /// sentence and replace it through Accessibility (formatting elsewhere
    /// is untouched), else paste over it. Stops at the first surprise.
    fn apply(&self, f: &Focused, original: &str, final_text: &str) -> Result<(), String> {
        let app = app_name(&f.process);
        let now = f.element.value().ok_or_else(|| format!("OpenProof can no longer read {app}'s text box, so nothing was changed."))?;
        if now != f.text {
            return Err("The text changed while the review was open, so nothing was changed.".into());
        }
        // The whole field before and after (a selection is part of it).
        let (start, len) = f.selection;
        let (whole_before, whole_after) = if len > 0 {
            let (a, b) = (ax::byte_at(&now, start), ax::byte_at(&now, start + len));
            (now.clone(), format!("{}{}{}", &now[..a], final_text, &now[b..]))
        } else {
            (original.to_string(), final_text.to_string())
        };
        let blocks = changed_blocks(&whole_before, &whole_after);
        for (i, (old, new)) in blocks.iter().enumerate() {
            let current = f.element.value().unwrap_or_default();
            let Some(at) = current.find(old.as_str()) else {
                return Err(format!("A sentence to change is no longer there ({i} of {} changes made). Check the text.", blocks.len()));
            };
            let expected = format!("{}{}{}", &current[..at], new, &current[at + old.len()..]);
            let (u_at, u_len) = (ax::utf16_at(&current, at), ax::utf16_len(old));
            if !f.element.select(u_at, u_len) {
                return Err(format!("{app} did not let OpenProof select the text ({i} of {} changes made).", blocks.len()));
            }
            let shows = || f.element.value().as_deref() == Some(expected.as_str());
            let mut done = f.element.replace_selection(new) && wait_for(&shows, 400);
            if !done && f.element.value().as_deref() == Some(current.as_str()) {
                // Unchanged: paste over the selection instead.
                f.element.select(u_at, u_len);
                done = keys::paste(new, shows).is_ok();
            }
            if !done {
                log(&format!("apply: change {} of {} not shown in {}", i + 1, blocks.len(), f.process));
                return Err(if i == 0 && f.element.value().as_deref() == Some(current.as_str()) {
                    format!("{app} did not accept the change, so nothing was changed.")
                } else {
                    format!("{app} did not show the change as expected ({i} of {} made). Check the text.", blocks.len())
                });
            }
        }
        // The caret back where the user left it, moved past the changes.
        f.element.select(moved_caret(&whole_before, &whole_after, start), 0);
        log(&format!("applied {} sentence(s) in {}", blocks.len(), f.process));
        Ok(())
    }
}

fn wait_for(ok: &impl Fn() -> bool, ms: u64) -> bool {
    let deadline = Instant::now() + Duration::from_millis(ms);
    loop {
        if ok() {
            return true;
        }
        if Instant::now() >= deadline {
            return false;
        }
        std::thread::sleep(Duration::from_millis(40));
    }
}

/// Below the text box, or above it when there is no room below, kept on
/// the screen the text box is on (top-left origin, points).
fn panel_position(field: [f64; 4], width: f32, height: f32) -> [f32; 2] {
    let [x, y, _, h] = field;
    let [sx, sy, sw, sh] = screen_of(x, y);
    // Room for the menu bar at the top and the Dock at the bottom.
    let (top, bottom) = (sy + 30.0, sy + sh - 80.0);
    let (width, height) = (width as f64, height as f64);
    let panel_y = if y + h + 8.0 + height <= bottom {
        y + h + 8.0
    } else if y - 8.0 - height >= top {
        y - 8.0 - height
    } else {
        (bottom - height).max(top)
    };
    let panel_x = x.clamp(sx, (sx + sw - width).max(sx));
    [panel_x as f32, panel_y as f32]
}

/// The bounds of the display holding point (x, y), else the main display.
fn screen_of(x: f64, y: f64) -> [f64; 4] {
    #[repr(C)]
    struct Point {
        x: f64,
        y: f64,
    }
    #[repr(C)]
    struct Rect {
        x: f64,
        y: f64,
        w: f64,
        h: f64,
    }
    #[link(name = "CoreGraphics", kind = "framework")]
    unsafe extern "C" {
        fn CGGetDisplaysWithPoint(point: Point, max: u32, displays: *mut u32, count: *mut u32) -> i32;
        fn CGMainDisplayID() -> u32;
        fn CGDisplayBounds(display: u32) -> Rect;
    }
    let (mut display, mut count) = (0u32, 0u32);
    unsafe {
        if CGGetDisplaysWithPoint(Point { x: x + 1.0, y: y + 1.0 }, 1, &mut display, &mut count) != 0 || count == 0 {
            display = CGMainDisplayID();
        }
        let r = CGDisplayBounds(display);
        [r.x, r.y, r.w, r.h]
    }
}

/// Probe: where the focused text box's words are on screen (`AXBoundsForRange`).
pub fn ax_probe(args: &[String]) -> Result<(), String> {
    let out = args.first().ok_or("usage: openproof ax-probe OUT_FILE")?;
    let mut report = String::new();
    let (pid, process) = frontmost().ok_or("no app in front")?;
    report += &format!("wake={}\n", ax::wake_web_accessibility(pid));
    std::thread::sleep(Duration::from_millis(1500));
    let f = ax::focused(pid, &process).map_err(|e| {
        let _ = std::fs::write(out, format!("{process}: {e:?}"));
        format!("{process}: {e:?}")
    })?;
    report += &format!("app={process} role={:?} frame={:?} chars={} selection={:?}\n", f.element.role(), f.frame, ax::utf16_len(&f.text), f.selection);
    let mut at = 0;
    for (i, word) in f.text.split_inclusive(char::is_whitespace).enumerate().take(40) {
        let len = ax::utf16_len(word.trim_end());
        report += &format!("{i:2} {:?} @{at}+{len}: {:?}\n", word.trim_end(), f.element.bounds_for_range(at, len));
        at += ax::utf16_len(word);
    }
    report += &f.element.probe_names();
    f.element.probe_children(0, &mut report);
    report += &format!("whole: {:?}\n", f.element.bounds_for_range(0, ax::utf16_len(&f.text)));
    std::fs::write(out, report).map_err(|e| e.to_string())
}

fn launch_agent_path() -> std::path::PathBuf {
    std::path::PathBuf::from(std::env::var("HOME").unwrap_or_default()).join(format!("Library/LaunchAgents/{LAUNCH_AGENT}.plist"))
}

pub fn autostart_enabled() -> bool {
    launch_agent_path().exists()
}

/// Adds or removes the login item (a LaunchAgent that starts this app at
/// login and again if it crashes).
pub fn set_autostart(on: bool) -> Result<(), String> {
    let path = launch_agent_path();
    if !on {
        return match std::fs::remove_file(&path) {
            Err(e) if e.kind() != std::io::ErrorKind::NotFound => Err(e.to_string()),
            _ => Ok(()),
        };
    }
    let exe = std::env::current_exe().map_err(|e| e.to_string())?;
    let plist = format!(
        r#"<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
  <key>Label</key><string>{LAUNCH_AGENT}</string>
  <key>ProgramArguments</key><array><string>{}</string></array>
  <key>RunAtLoad</key><true/>
  <key>KeepAlive</key><dict><key>SuccessfulExit</key><false/></dict>
  <key>ProcessType</key><string>Interactive</string>
</dict>
</plist>
"#,
        exe.display()
    );
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir).map_err(|e| e.to_string())?;
    }
    std::fs::write(&path, plist).map_err(|e| e.to_string())
}

#[cfg(test)]
mod tests {
    #[test]
    fn mac_app_names_match_the_app_styles() {
        assert_eq!(super::process_name("Google Chrome"), "chrome");
        assert_eq!(super::process_name("Slack"), "slack");
        assert_eq!(super::process_name("T3 Code"), "t3 code");
    }
}
