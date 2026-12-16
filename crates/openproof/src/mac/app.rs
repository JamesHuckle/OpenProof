//! The macOS desktop app (the counterpart of `win/app.rs`): a menu-bar
//! icon, the Ctrl+Option+Z shortcut, the review panel, and accepted fixes
//! written back into the app the text came from.
//!
//! It checks the focused text box as you type (see `live.rs` for when) and
//! shows the badge at its corner (`overlay.rs`); clicking the badge opens
//! the review, right-clicking it rephrases the whole text.

use std::collections::VecDeque;
use std::sync::Arc;
use std::sync::atomic::Ordering;
use std::sync::mpsc::{self, RecvTimeoutError};
use std::time::{Duration, Instant};

use global_hotkey::hotkey::HotKey;
use global_hotkey::{GlobalHotKeyEvent, GlobalHotKeyManager, HotKeyState};
use objc2::MainThreadMarker;
use objc2_app_kit::{NSApplication, NSApplicationActivationOptions, NSApplicationActivationPolicy, NSRunningApplication, NSWorkspace};
use openproof_core::config::{Config, Paths};
use openproof_core::{CheckRequest, CheckResult, Engine, text};
use tray_icon::menu::{CheckMenuItem, Menu, MenuEvent, MenuItem, PredefinedMenuItem};
use tray_icon::{Icon, TrayIconBuilder};

use super::ax::{self, Focused, Unreadable};
use super::keys;
use super::overlay::{self, BadgeState};
use super::{track, underline};
use crate::card::Event;
use crate::desktop::{app_name, changed_blocks, log, moved_caret, review_request};
use crate::live::{NextStep, REPHRASE, SentencesAhead, Spot, next_step, state_for, suggestion_from_card};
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
    let auto_item = CheckMenuItem::new("Check as I type", true, config.auto_check, None);
    let autostart = CheckMenuItem::new("Start at login", true, autostart_enabled(), None);
    let settings = MenuItem::new("Settings and app styles…", true, None);
    let dictionary = MenuItem::new("Dictionary…", true, None);
    let api_key = MenuItem::new("Set Gemini API key…", true, None);
    let open_log = MenuItem::new("Open log", true, None);
    let quit = MenuItem::new("Quit OpenProof", true, None);
    let menu = Menu::new();
    menu.append_items(&[&check_now, &auto_item, &PredefinedMenuItem::separator(), &autostart, &settings, &dictionary, &api_key, &open_log, &PredefinedMenuItem::separator(), &quit])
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

    overlay::create();
    underline::create();
    if let Some(why) = engine.llm().and_then(|l| l.missing_setup()) {
        log(&why);
        tell("OpenProof needs a Gemini API key", "Click the OpenProof icon in the menu bar, then Set Gemini API key…. A free key is at aistudio.google.com/apikey.", None);
    }
    std::thread::Builder::new().name("openproof-track".into()).spawn(track::run).map_err(|e| e.to_string())?;
    let (tx, rx) = mpsc::channel::<Job>();
    {
        let tx = tx.clone();
        crate::cardhost::on_event(move |ev| {
            let _ = tx.send(Job::Card(ev));
        });
    }
    {
        let engine = engine.clone();
        let auto = config.auto_check;
        std::thread::Builder::new()
            .name("openproof-worker".into())
            .spawn(move || Worker::new(engine, port, auto, rx).run())
            .map_err(|e| e.to_string())?;
    }
    // Turns shortcut, menu and badge clicks into jobs for the worker; the
    // menu's own items are handled here.
    let ids = (check_now.id().clone(), auto_item.id().clone(), autostart.id().clone(), settings.id().clone(), dictionary.id().clone(), open_log.id().clone(), quit.id().clone(), api_key.id().clone());
    let hotkey_id = hotkey.id();
    let paths = engine.paths().clone();
    let api_key_name = config.llm.api_key_env.clone();
    std::thread::Builder::new()
        .name("openproof-events".into())
        .spawn(move || {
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
                        let _ = tx.send(Job::Manual);
                    }
                }
                if overlay::CLICKED.swap(false, Ordering::Relaxed) {
                    let _ = tx.send(Job::Review);
                }
                if overlay::RIGHT_CLICKED.swap(false, Ordering::Relaxed) {
                    let _ = tx.send(Job::Rephrase);
                }
                while let Ok(ev) = MenuEvent::receiver().try_recv() {
                    let id = ev.id;
                    if id == ids.0 {
                        let _ = tx.send(Job::Manual);
                    } else if id == ids.1 {
                        let mut cfg = Config::load(&paths.config()).unwrap_or_default();
                        cfg.auto_check = !cfg.auto_check;
                        let _ = cfg.save(&paths.config());
                        let _ = tx.send(Job::SetAuto(cfg.auto_check));
                    } else if id == ids.2 {
                        if let Err(e) = set_autostart(!autostart_enabled()) {
                            log(&format!("could not change Start at login: {e}"));
                        }
                    } else if id == ids.3 {
                        open(&paths.config());
                    } else if id == ids.4 {
                        let p = paths.dictionary();
                        if !p.exists() {
                            let _ = std::fs::write(&p, "");
                        }
                        open(&p);
                    } else if id == ids.5 {
                        open(&paths.logs().join("openproof.log"));
                    } else if id == ids.7 {
                        open(&key_file(&paths, &api_key_name));
                    } else if id == ids.6 {
                        log("quit from the menu");
                        crate::cardhost::stop();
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

/// The API key file, created readable only by you, with instructions, when missing.
fn key_file(paths: &Paths, name: &str) -> std::path::PathBuf {
    use std::io::Write;
    use std::os::unix::fs::OpenOptionsExt;
    let file = paths.secrets();
    let template = format!(
        "# OpenProof's Gemini API key. Get a free key at https://aistudio.google.com/apikey\n# Paste it after the = on the last line and save. No restart needed.\n{name}=\n"
    );
    if let Ok(mut f) = std::fs::OpenOptions::new().write(true).create_new(true).mode(0o600).open(&file) {
        let _ = f.write_all(template.as_bytes());
    }
    file
}

fn open(path: &std::path::Path) {
    let _ = std::process::Command::new("/usr/bin/open").arg("-t").arg(path).spawn();
}

/// Tells the user why something did not work: the orange "!" badge on
/// `field` (when known) and a notice beside it; and logs it.
fn tell(title: &str, body: &str, field: Option<[f64; 4]>) {
    log(&format!("told the user: {title}: {body}"));
    overlay::tell(title, body, field);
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

enum Job {
    /// The shortcut or "Check now": review the focused text box (or selection).
    Manual,
    /// The badge was clicked: review the field it is on.
    Review,
    /// The badge was right-clicked: rephrase the whole text.
    Rephrase,
    SetAuto(bool),
    /// Accept / Ignore / Add to dictionary clicked in a suggestion card.
    Card(Event),
}

struct Worker {
    engine: Arc<Engine>,
    port: u16,
    me: i32,
    rx: mpsc::Receiver<Job>,
    /// Jobs that arrived while a check was running.
    queued: VecDeque<Job>,
    auto: bool,
    last_poll: Instant,
    /// Apps already asked to build their accessibility tree.
    woken: std::collections::HashSet<i32>,
    /// The readable field focused at the last poll.
    field: Option<ax::Element>,
    /// The field's text as last polled, and since when it has looked like that.
    seen: Option<(String, Instant)>,
    /// The text last checked to the end, and whether that included the
    /// unfinished last sentence.
    checked: Option<(String, bool)>,
    ahead: SentencesAhead,
    /// The field the badge and underlines are on, and its last check.
    last: Option<(Focused, CheckResult)>,
}

impl Worker {
    fn new(engine: Arc<Engine>, port: u16, auto: bool, rx: mpsc::Receiver<Job>) -> Self {
        Self {
            engine,
            port,
            me: std::process::id() as i32,
            rx,
            queued: VecDeque::new(),
            auto,
            last_poll: Instant::now(),
            woken: Default::default(),
            field: None,
            seen: None,
            checked: None,
            ahead: SentencesAhead::default(),
            last: None,
        }
    }

    /// Runs jobs, and checks the focused field in between, until the app
    /// quits. A panic in one job is logged and forgotten.
    fn run(mut self) {
        loop {
            let job = match self.queued.pop_front() {
                Some(job) => Ok(job),
                None => self.rx.recv_timeout(Duration::from_millis(100)),
            };
            if matches!(job, Err(RecvTimeoutError::Disconnected)) {
                break;
            }
            let outcome = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| match job {
                Ok(job) => self.handle(job),
                Err(_) => self.tick(),
            }));
            if outcome.is_err() {
                log("the checker recovered from a panic");
                self.forget_field();
            }
        }
    }

    fn handle(&mut self, job: Job) {
        match job {
            Job::Manual => self.manual(None),
            Job::Review => self.manual(None),
            Job::Rephrase => self.manual(Some(REPHRASE.into())),
            Job::Card(ev) => self.card_event(ev),
            Job::SetAuto(on) => {
                self.auto = on;
                if !on {
                    self.forget_field();
                }
            }
        }
    }

    fn forget_field(&mut self) {
        self.field = None;
        self.seen = None;
        self.checked = None;
        self.last = None;
        overlay::hide();
        track::clear();
    }

    /// True when a job (a badge click, the shortcut) is waiting, so a long
    /// check should stop and let it run.
    fn interrupted(&mut self) -> bool {
        while let Ok(job) = self.rx.try_recv() {
            self.queued.push_back(job);
        }
        !self.queued.is_empty()
    }

    fn tick(&mut self) {
        if !self.auto || self.last_poll.elapsed() < Duration::from_millis(250) {
            return;
        }
        self.last_poll = Instant::now();
        self.poll_field();
    }

    /// The focused text box of the app in front, unless it is one of
    /// OpenProof's own windows (then `None` and nothing changes).
    fn read_front(&mut self) -> Option<Result<Focused, Unreadable>> {
        let (pid, process) = frontmost()?;
        // OpenProof itself, or its card or review panel.
        if pid == self.me || process == "openproof" {
            return None;
        }
        // Chrome and Electron apps build their tree once asked; ask once per app.
        if self.woken.insert(pid) {
            ax::wake_web_accessibility(pid);
        }
        Some(ax::read_focused(pid, &process))
    }

    /// Checks the focused field as soon as it is focused (whatever is
    /// already in it) and again whenever its text changes and settles.
    fn poll_field(&mut self) {
        let Some(read) = self.read_front() else { return };
        let f = match read {
            Ok(f) => f,
            Err(why) => {
                if self.field.is_some() || overlay::current() != BadgeState::Hidden {
                    log(&format!("left the text box: {} ({why:?})", frontmost().map(|(_, p)| p).unwrap_or_default()));
                    self.forget_field();
                }
                return;
            }
        };
        let cfg = self.engine.config();
        if cfg.profile_for(&f.process, &f.title).is_some_and(|p| p.disabled || p.auto_check == Some(false)) {
            return;
        }
        if self.field.as_ref() != Some(&f.element) {
            self.field = Some(f.element.clone());
            self.seen = Some((f.text.clone(), Instant::now()));
            self.checked = None;
            overlay::hide();
            if !f.text.trim().is_empty() {
                self.check_and_draw(f, false);
            }
            return;
        }
        if self.seen.as_ref().is_none_or(|(t, _)| *t != f.text) {
            self.seen = Some((f.text.clone(), Instant::now()));
            // A tick for text that has changed since would be a promise
            // the next check may not keep.
            if overlay::current() == BadgeState::Clean {
                overlay::hide();
            }
        }
        // Keep the badge on the field as its window moves.
        if let (Some(frame), state) = (f.frame, overlay::current())
            && state != BadgeState::Hidden
        {
            overlay::show(state, frame);
        }
        if f.text.trim().is_empty() {
            return;
        }
        self.prefetch_finished(&f);
        let unchanged = self.seen.as_ref().map_or(0, |(_, since)| since.elapsed().as_millis() as u64);
        match next_step(&f.text, unchanged, self.checked.as_ref()) {
            NextStep::Nothing | NextStep::DrawCached => {}
            NextStep::Check { only_complete } => self.check_and_draw(f, only_complete),
        }
    }

    /// While the user is still typing, finished sentences that have stayed
    /// the same go to the model in the background (see `SentencesAhead`).
    fn prefetch_finished(&mut self, f: &Focused) {
        let steady = self.ahead.steady(&f.text);
        if !self.ahead.polled(&f.text) || steady.is_empty() {
            return;
        }
        let req = CheckRequest { text: steady.join("\n"), app: f.process.clone(), title: f.title.clone(), only_complete: true, ..Default::default() };
        if !self.engine.needs_model(&req) {
            return;
        }
        self.ahead.asked(steady);
        let engine = self.engine.clone();
        let _ = std::thread::Builder::new().name("openproof-ahead".into()).spawn(move || {
            let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| engine.prefetch(&req)));
        });
    }

    /// Checks the field and shows what it finds as it comes in: every
    /// unchecked sentence goes to the model at once on another thread while
    /// this one reads the cache, so the badge counts up sentence by
    /// sentence and a click is served straight away. The green tick only
    /// shows once nothing is left to check, the unfinished last sentence
    /// included.
    fn check_and_draw(&mut self, f: Focused, only_complete: bool) {
        let req = CheckRequest { text: f.text.clone(), app: f.process.clone(), title: f.title.clone(), only_complete, ..Default::default() };
        let full = CheckRequest { clarity: true, model_budget: None, ..req.clone() };
        let everything = CheckRequest { only_complete: false, ..full.clone() };
        let mut drawn: Option<(BadgeState, Vec<String>)> = None;
        loop {
            let asking = if self.engine.needs_model(&full) {
                let (engine, r) = (self.engine.clone(), full.clone());
                std::thread::Builder::new().name("openproof-prefetch".into()).spawn(move || engine.prefetch(&r)).ok()
            } else {
                None
            };
            loop {
                let done = asking.as_ref().is_none_or(|h| h.is_finished());
                // Cache only while the model is busy; once it is done, one
                // more call is allowed, which reports a model that failed.
                let result = self.engine.check(&CheckRequest { model_budget: Some(usize::from(done)), ..full.clone() });
                // Typing again, or focus moved: the next poll takes over.
                let Some(Ok(now)) = self.read_front() else { return };
                if now.element != f.element || now.text != req.text {
                    return;
                }
                let more = !done || self.engine.needs_model(&full);
                let failed = result.model_error.clone();
                let state = match state_for(&result) {
                    BadgeState::Clean if more || self.engine.needs_model(&everything) => BadgeState::Checking,
                    s => s,
                };
                let ids: Vec<String> = result.suggestions.iter().map(|s| s.id.clone()).collect();
                if drawn.as_ref().is_none_or(|(s, i)| *s != state || *i != ids) {
                    if let Some(frame) = now.frame {
                        overlay::show(state, frame);
                    }
                    track::track(now.element.clone(), result.suggestions.iter().map(|s| Spot::of(&result.text, s)).collect());
                    self.last = Some((now.clone(), result.clone()));
                    log_state(&now.process, state, &result);
                    drawn = Some((state, ids));
                }
                if let Some(e) = failed {
                    log(&format!("check failed in {}: {e}", now.process));
                    // Shown when the mouse is on the "!" badge.
                    crate::live::remember_problem("OpenProof could not check the text", &e);
                    self.checked = Some((req.text, !only_complete)); // the next edit retries
                    return;
                }
                if done && !more {
                    self.checked = Some((req.text, !only_complete));
                    return;
                }
                if done {
                    break; // something the model was not asked yet
                }
                if self.interrupted() {
                    return; // the model carries on; the next check reads its answers
                }
                std::thread::sleep(Duration::from_millis(100));
            }
        }
    }

    /// A choice in a suggestion card: accept the fix (only its sentence is
    /// replaced), ignore it, add the word to the dictionary, ignore every
    /// suggestion, or open the review. Then the field is checked again.
    fn card_event(&mut self, ev: Event) {
        underline::close_card();
        let Some((f, result)) = self.last.clone() else { return };
        let id = match ev {
            Event::Accept { ref id } | Event::Ignore { ref id } | Event::Word { ref id, .. } => id.clone(),
            Event::Review { .. } => return self.manual(None),
            Event::IgnoreAll { .. } => {
                for s in &result.suggestions {
                    let _ = self.engine.ignore(&s.id);
                }
                log(&format!("ignored all {} suggestion(s) in {}", result.suggestions.len(), f.process));
                self.checked = None;
                return;
            }
            Event::Size { .. } => return,
        };
        // The check behind the card may have been replaced since it opened:
        // then find the card's mistake again in the text as it is now.
        let now = f.element.value().unwrap_or_default();
        let found = match result.suggestions.iter().find(|s| s.id == id) {
            Some(s) if now == result.text => {
                // Cache the changed sentence with its other suggestions, so the
                // check after this is instant and the other underlines stay.
                if matches!(ev, Event::Accept { .. }) {
                    let _ = self.engine.accept(&CheckRequest { app: f.process.clone(), title: f.title.clone(), ..Default::default() }, &result, std::slice::from_ref(s));
                }
                Some((s.clone(), result.text.clone()))
            }
            _ => crate::cardhost::shown(&id).and_then(|c| suggestion_from_card(&c, &now)).map(|s| (s, now.clone())),
        };
        let Some((s, text)) = found else {
            log(&format!("card: the suggestion behind {id} is gone from {}; nothing done", f.process));
            self.checked = None;
            return;
        };
        match ev {
            Event::Accept { .. } => {
                activate(f.pid);
                std::thread::sleep(Duration::from_millis(120));
                let fixed = format!("{}{}{}", &text[..s.start], s.replacements[0], &text[s.end..]);
                let base = Focused { text: text.clone(), selection: (0, 0), ..f.clone() };
                match apply(&base, &text, &fixed) {
                    Ok(()) => log(&format!("accepted one {:?} fix in {}", s.category, f.process)),
                    Err(why) => {
                        log(&format!("accept: FAILED in {}: {why}", f.process));
                        tell("The fix was not applied", &why, f.frame);
                    }
                }
            }
            Event::Ignore { .. } => {
                let _ = self.engine.ignore(&s.id);
            }
            Event::Word { ref word, .. } => {
                let _ = self.engine.add_word(word);
            }
            _ => {}
        }
        self.checked = None; // check again (from the cache: instant)
    }

    /// The shortcut: check the focused text box (or just the selection)
    /// and open the review panel.
    fn manual(&mut self, instruction: Option<String>) {
        let Some((pid, process)) = frontmost() else { return };
        if pid == self.me {
            return;
        }
        if !ax::trusted(false) {
            tell("OpenProof needs Accessibility access", "System Settings > Privacy & Security > Accessibility: switch on OpenProof.", None);
            return;
        }
        let f = match ax::focused(pid, &process) {
            Ok(f) => f,
            Err(Unreadable::Password) => return,
            Err(why) => {
                log(&format!("manual: nothing readable in {process}: {why:?}"));
                tell("Nothing to check here", &format!("OpenProof could not read a text box in {}. Click in the text, then press the shortcut again.", app_name(&process)), None);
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
            tell("Nothing to check here", "The text box is empty.", f.frame);
            return;
        }
        log(&format!("manual: {} chars from {process} ({})", text.chars().count(), if selected { "selection" } else { "whole field" }));
        let result = self.engine.check(&review_request(text.clone(), &process, &f.title));
        overlay::hide();
        track::clear();
        // Check the field afresh once the panel closes.
        self.field = None;
        let Some(output) = self.review(result, &f, instruction) else { return };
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
        let applied = apply(&f, &text, &final_text);
        log(&format!("review apply in {process}: success={}, {} ms", applied.is_ok(), started.elapsed().as_millis()));
        match applied {
            Ok(()) => {
                let fresh: Vec<&str> = text::split_sentences(&final_text).into_iter().map(|s| &final_text[s.range]).filter(|s| !text.contains(s)).collect();
                self.engine.seed_clean(&CheckRequest { app: process, title: f.title.clone(), ..Default::default() }, &fresh.join("\n"));
            }
            Err(why) => tell("Your change was not applied", &format!("{why} Click the badge to try again."), f.frame),
        }
    }

    /// Runs the review panel (its own process) and returns what was accepted.
    fn review(&self, result: CheckResult, f: &Focused, instruction: Option<String>) -> Option<ReviewOutput> {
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
            instruction,
        };
        let [w, h] = crate::review::panel_size(&input);
        input.pos = f.frame.map(|field| panel_position(field, w + 20.0, h + 20.0));
        std::fs::write(&in_path, serde_json::to_string(&input).unwrap()).ok()?;
        let exe = std::env::current_exe().ok()?;
        let status = std::process::Command::new(exe).arg("review").arg(&in_path).arg(&out_path).status();
        let _ = std::fs::remove_file(&in_path);
        if let Err(e) = status {
            tell("The review did not open", &format!("OpenProof could not start the review window ({e})."), f.frame);
            return None;
        }
        let out = std::fs::read_to_string(&out_path).ok().and_then(|s| serde_json::from_str(&s).ok());
        let _ = std::fs::remove_file(&out_path);
        out
    }
}

/// Writes the accepted text back, sentence by sentence: select the
/// sentence and replace it through Accessibility (formatting elsewhere
/// is untouched), else paste over it. Stops at the first surprise.
fn apply(f: &Focused, original: &str, final_text: &str) -> Result<(), String> {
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
    // How far earlier changes moved the text after them.
    let mut shift = 0isize;
    for (i, (from, old, new)) in blocks.iter().enumerate() {
        let current = f.element.value().unwrap_or_default();
        // The copy of the sentence where it was reviewed, not an
        // identical one elsewhere.
        let Some(at) = crate::desktop::nearest(&current, old, from.saturating_add_signed(shift)) else {
            return Err(format!("A sentence to change is no longer there ({i} of {} changes made). Check the text.", blocks.len()));
        };
        shift += new.len() as isize - old.len() as isize;
        let expected = format!("{}{}{}", &current[..at], new, &current[at + old.len()..]);
        let u_at = ax::utf16_at(&current, at);
        // Never write over a selection that does not hold exactly the
        // words to change.
        let not_selected = |e: String| {
            log(&format!("apply: change {} of {} in {}: {e}", i + 1, blocks.len(), f.process));
            format!("{app} did not let OpenProof select the right words ({i} of {} changes made), so they were not changed.", blocks.len())
        };
        let asked = f.element.select_checked(&current, u_at, old, u_at).map_err(&not_selected)?;
        let shows = || f.element.value().as_deref() == Some(expected.as_str());
        let mut done = f.element.replace_selection(new) && wait_for(&shows, 400);
        if !done && f.element.value().as_deref() == Some(current.as_str()) {
            // Unchanged (Chrome takes the edit without making it): paste
            // over the words, once they are certainly selected again.
            f.element.select_checked(&current, u_at, old, asked).map_err(&not_selected)?;
            done = keys::paste(new, shows).is_ok();
        }
        if !done {
            let now = f.element.value().unwrap_or_default();
            let (held, wanted) = crate::desktop::difference(&now, &expected);
            log(&format!("apply: change {} of {} not shown in {}: holds {held:?} where {wanted:?} was expected", i + 1, blocks.len(), f.process));
            return Err(if i == 0 && now == current {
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

/// One line per badge change, so a test can follow what happened.
fn log_state(process: &str, state: BadgeState, result: &CheckResult) {
    log(&format!("badge in {process}: {state:?} ({} chars, {} suggestion(s))", result.text.chars().count(), result.suggestions.len()));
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
pub fn screen_of(x: f64, y: f64) -> [f64; 4] {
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
    use super::*;

    /// In the macOS VM, with tests/macos-vm/gmail-draft.html open and in
    /// front in Chrome (see tests/macos-vm/README.md): the second change is
    /// past where Chrome's selections land off by a character.
    #[test]
    #[ignore]
    fn applies_a_review_in_a_gmail_shaped_draft_in_chrome() {
        let (pid, process) = frontmost().expect("an app in front");
        ax::wake_web_accessibility(pid);
        let mut read = ax::read_focused(pid, &process);
        for _ in 0..20 {
            if read.is_ok() {
                break;
            }
            std::thread::sleep(Duration::from_millis(250));
            read = ax::read_focused(pid, &process);
        }
        let Ok(f) = read else { panic!("no readable text box in {process}") };
        let fixed = f.text.replace("check if you", "check whether you").replace("Thanks a lot,", "Thanks so much,");
        assert_ne!(fixed, f.text, "the draft is not the test page");
        apply(&f, &f.text, &fixed).unwrap();
        assert_eq!(f.element.value().unwrap(), fixed);
    }

    #[test]
    fn mac_app_names_match_the_app_styles() {
        assert_eq!(super::process_name("Google Chrome"), "chrome");
        assert_eq!(super::process_name("Slack"), "slack");
        assert_eq!(super::process_name("T3 Code"), "t3 code");
    }
}
