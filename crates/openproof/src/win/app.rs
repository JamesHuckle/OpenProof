//! The always-on desktop app: tray icon, global shortcut, check-as-you-type
//! and applying accepted fixes back into the original app.

use std::collections::VecDeque;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, RecvTimeoutError};
use std::time::{Duration, Instant};

use global_hotkey::hotkey::HotKey;
use global_hotkey::{GlobalHotKeyEvent, GlobalHotKeyManager, HotKeyState};
use openproof_core::config::{Config, Paths};
use openproof_core::{CheckRequest, CheckResult, Engine, ProofreadResult, Suggestion, diff, text, usage};
use tray_icon::menu::{CheckMenuItem, Menu, MenuEvent, MenuItem, PredefinedMenuItem};
use tray_icon::{Icon, TrayIconBuilder};
use windows::Win32::Foundation::{HWND, RECT};
use windows::Win32::UI::Accessibility::IUIAutomationElement;
use windows::Win32::Graphics::Gdi::{GetMonitorInfoW, MONITOR_DEFAULTTONEAREST, MONITORINFO, MonitorFromRect};
use windows::Win32::System::Threading::CreateMutexW;
use windows::Win32::UI::HiDpi::{DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2, GetDpiForMonitor, GetDpiForWindow, MDT_EFFECTIVE_DPI, SetProcessDpiAwarenessContext};
use windows::Win32::UI::Input::KeyboardAndMouse::{VK_A, VK_RIGHT};
use windows::Win32::UI::WindowsAndMessaging::*;
use windows::core::w;

use super::badge::{self, BadgeState};
use super::input;
use super::notice;
use super::underline::{self, Spot};
use super::uia::{Focused, Uia, Unreadable};
use super::watchdog;
use crate::card::{CardData, Event};
use crate::review::{ReviewInput, ReviewOutput};
use crate::server;

enum Job {
    /// Shortcut pressed: check the focused field (or selection) now.
    Manual,
    /// Badge clicked: review the last check.
    Review,
    /// The review panel was closed.
    ReviewClosed,
    /// A background whole-passage proofread finished.
    Passages(ProofreadResult),
    SetAuto(bool),
    ReloadConfig,
    /// Accept / Ignore / Add to dictionary clicked in a hover card.
    Card(Event),
    /// The badge was right-clicked: rephrase the whole text.
    Rephrase,
}

impl Job {
    /// Something the user clicked or pressed and is waiting for.
    fn user_waits(&self) -> bool {
        self.user_label().is_some()
    }

    /// What the worker is doing for the user while it handles this job.
    fn user_label(&self) -> Option<&'static str> {
        match self {
            Job::Manual => Some("checking the text you asked for"),
            Job::Review => Some("opening the review"),
            Job::Rephrase => Some("opening the rephrase"),
            Job::ReviewClosed => Some("finishing the review"),
            Job::Card(_) => Some("acting on your click on a suggestion"),
            Job::Passages(_) | Job::SetAuto(_) | Job::ReloadConfig => None,
        }
    }
}

/// Sends a job to the worker, counting the ones the user waits for (so a
/// restart while they are queued can say they were not done).
fn send(tx: &mpsc::Sender<Job>, job: Job) {
    if job.user_waits() {
        watchdog::USER_JOBS.fetch_add(1, Ordering::Relaxed);
    }
    let _ = tx.send(job);
}

/// Where checked text came from, so fixes go back to the same place.
enum Source {
    Field(Focused),
    Selection(Focused),
    Clipboard { hwnd: HWND, selected_all: bool },
    /// An app that hides its text: what the user typed before the caret.
    Typed { hwnd: HWND, text: String },
}

const ALREADY_RUNNING: &str = "OpenProof is already running (see the tray)";

pub fn run() -> Result<(), String> {
    let key_env = Config::load(&Paths::discover().config()).unwrap_or_default().llm.api_key_env;
    load_user_variable(&key_env);
    // The app runs under a supervisor that starts it again if it stops.
    if !watchdog::supervised() {
        return watchdog::supervise(log);
    }
    log_panics();
    let result = run_inner();
    if let Err(e) = &result {
        let paths = Paths::discover();
        let _ = std::fs::create_dir_all(paths.logs());
        let _ = std::fs::write(paths.logs().join("openproof-error.log"), e);
        if e == ALREADY_RUNNING {
            std::process::exit(watchdog::EXIT_ALREADY_RUNNING);
        }
    }
    result
}

/// Takes a variable missing from this process's environment (the API key)
/// from the user's saved environment variables. A program started before
/// the key was saved passes on its old environment, and every check would
/// fail without it.
fn load_user_variable(name: &str) {
    use windows::Win32::System::Registry::{HKEY_CURRENT_USER, RRF_RT_REG_EXPAND_SZ, RRF_RT_REG_SZ, RegGetValueW};
    if name.is_empty() || std::env::var_os(name).is_some() {
        return;
    }
    let name_w = windows::core::HSTRING::from(name);
    let mut buf = vec![0u16; 4096];
    let mut bytes = (buf.len() * 2) as u32;
    let ok = unsafe { RegGetValueW(HKEY_CURRENT_USER, w!("Environment"), &name_w, RRF_RT_REG_SZ | RRF_RT_REG_EXPAND_SZ, None, Some(buf.as_mut_ptr().cast()), Some(&mut bytes)) }.is_ok();
    let value = String::from_utf16_lossy(&buf[..(bytes as usize / 2).saturating_sub(1)]);
    if ok && !value.is_empty() {
        // Safe: called first thing, before any other thread starts.
        unsafe { std::env::set_var(name, value) };
    }
}

/// Writes panics to the log. The background threads recover from them,
/// so this is the only trace they leave.
fn log_panics() {
    std::panic::set_hook(Box::new(|info| {
        let thread = std::thread::current();
        let message = info
            .payload()
            .downcast_ref::<&str>()
            .map(|s| s.to_string())
            .or_else(|| info.payload().downcast_ref::<String>().cloned())
            .unwrap_or_default();
        let at = info.location().map(|l| l.to_string()).unwrap_or_default();
        log(&format!("panic in {} at {at}: {message}\n{}", thread.name().unwrap_or("a thread"), std::backtrace::Backtrace::force_capture()));
    }));
}

fn run_inner() -> Result<(), String> {
    let paths = Paths::discover();
    unsafe {
        let _ = SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);
        // One instance per settings folder (tests run their own beside yours).
        let mut h = std::hash::DefaultHasher::new();
        std::hash::Hash::hash(&paths.root, &mut h);
        let name = windows::core::HSTRING::from(format!("Local\\OpenProofSingleInstance-{:x}", std::hash::Hasher::finish(&h)));
        let _mutex = CreateMutexW(None, true, &name);
        if windows::Win32::Foundation::GetLastError() == windows::Win32::Foundation::ERROR_ALREADY_EXISTS {
            return Err(ALREADY_RUNNING.into());
        }
    }
    let config = Config::load(&paths.config()).unwrap_or_default();
    if !paths.config().exists() {
        let _ = config.save(&paths.config());
    }
    let engine = Arc::new(Engine::from_config(config.clone(), paths.clone()));

    let (http, port) = server::bind(&engine, server::DEFAULT_PORT)?;
    {
        let engine = engine.clone();
        std::thread::Builder::new()
            .name("openproof-http".into())
            .spawn(move || {
                let _ = server::serve(engine, http);
            })
            .map_err(|e| e.to_string())?;
    }
    std::thread::Builder::new().name("openproof-keys".into()).spawn(input::run_keyboard_hook).map_err(|e| e.to_string())?;
    std::thread::Builder::new().name("openproof-track".into()).spawn(super::track::run).map_err(|e| e.to_string())?;

    let (tx, rx) = mpsc::channel::<Job>();
    let worker = {
        let engine = engine.clone();
        let auto = config.auto_check;
        let tx = tx.clone();
        std::thread::Builder::new()
            .name("openproof-worker".into())
            .spawn(move || Worker::new(engine, auto, port, rx, tx).run())
            .map_err(|e| e.to_string())?
    };

    // UI thread: badge window, tray icon and shortcut.
    badge::create(paths.root.join("badge-position.txt")).map_err(|e| e.to_string())?;
    notice::create().map_err(|e| e.to_string())?;
    show_restart_notice(&paths.root.join(RESTART_NOTICE));
    underline::create().map_err(|e| e.to_string())?;
    underline::set_hover_mode(config.hover_cards());
    {
        let tx = tx.clone();
        super::cardhost::on_event(move |ev| {
            send(&tx, Job::Card(ev));
        });
    }
    let hotkeys = GlobalHotKeyManager::new().map_err(|e| e.to_string())?;
    let hotkey: HotKey = config.hotkey.parse().unwrap_or_else(|_| "Ctrl+Alt+Q".parse().unwrap());
    let hotkey_ok = hotkeys.register(hotkey).is_ok();

    let check_now = MenuItem::new(format!("Check now\t{}", config.hotkey), true, None);
    let auto_item = CheckMenuItem::new("Check as I type", true, config.auto_check, None);
    let chunk_item = CheckMenuItem::new("Chunk-level highlighting", true, config.chunk_mode(), None);
    let hover_item = CheckMenuItem::new("Show fixes on hover (else right-click)", true, config.hover_cards(), None);
    let startup_item = CheckMenuItem::new("Start with Windows", true, autostart_enabled(), None);
    let reset_badge = MenuItem::new("Reset badge position", true, None);
    let settings = MenuItem::new("Settings and app styles\u{2026}", true, None);
    let dictionary = MenuItem::new("Dictionary\u{2026}", true, None);
    let memory = MenuItem::new("Style memory\u{2026}", true, None);
    let quit = MenuItem::new("Quit OpenProof", true, None);
    let menu = Menu::new();
    let model_line = MenuItem::new(
        engine.llm().map_or("Model: off (rules only)".to_string(), |l| format!("Model: {}", l.describe())),
        false,
        None,
    );
    // Clicking it opens every day's spend in usage.csv.
    let spend_line = MenuItem::new(usage::today_line(&paths.usage()), true, None);
    menu.append_items(&[
        &check_now,
        &auto_item,
        &chunk_item,
        &hover_item,
        &startup_item,
        &reset_badge,
        &PredefinedMenuItem::separator(),
        &settings,
        &dictionary,
        &memory,
        &model_line,
        &spend_line,
        &PredefinedMenuItem::separator(),
        &quit,
    ])
        .map_err(|e| e.to_string())?;
    let tooltip = if hotkey_ok {
        format!("OpenProof \u{2013} {} to check", config.hotkey)
    } else {
        format!("OpenProof \u{2013} shortcut {} is taken; use the tray menu", config.hotkey)
    };
    let _tray = TrayIconBuilder::new()
        .with_icon(tray_icon_image())
        .with_tooltip(tooltip)
        .with_menu(Box::new(menu))
        .build()
        .map_err(|e| e.to_string())?;

    let mut config_mtime = std::fs::metadata(paths.config()).and_then(|m| m.modified()).ok();
    let mut lists_mtime = [paths.dictionary(), paths.notes()].map(|p| std::fs::metadata(p).and_then(|m| m.modified()).ok());
    let mut monitor = watchdog::Monitor::new();
    let mut last_watch = Instant::now();
    let mut restart: Option<String> = None;
    unsafe {
        SetTimer(None, 1, 50, None);
        let mut msg = MSG::default();
        while GetMessageW(&mut msg, None, 0, 0).as_bool() {
            let _ = TranslateMessage(&msg);
            DispatchMessageW(&msg);
            if msg.message != WM_TIMER {
                continue;
            }
            // A stuck or stopped checker leaves the app on screen doing
            // nothing: quit, and the supervisor starts a fresh one.
            if restart.is_none() && last_watch.elapsed() >= Duration::from_secs(1) {
                last_watch = Instant::now();
                restart = if worker.is_finished() { Some("the checker stopped".into()) } else { monitor.check() };
                let spend = usage::today_line(&paths.usage());
                if spend != spend_line.text() {
                    spend_line.set_text(spend);
                }
                if restart.is_some() {
                    PostQuitMessage(0);
                }
            }
            underline::poll_hover();
            while let Ok(ev) = GlobalHotKeyEvent::receiver().try_recv() {
                if ev.id == hotkey.id() && ev.state == HotKeyState::Pressed {
                    send(&tx, Job::Manual);
                }
            }
            while let Ok(ev) = MenuEvent::receiver().try_recv() {
                if ev.id == check_now.id() {
                    send(&tx, Job::Manual);
                } else if ev.id == auto_item.id() {
                    let on = auto_item.is_checked();
                    let _ = tx.send(Job::SetAuto(on));
                    let mut cfg = engine.config();
                    cfg.auto_check = on;
                    let _ = cfg.save(&paths.config());
                    config_mtime = std::fs::metadata(paths.config()).and_then(|m| m.modified()).ok();
                } else if ev.id == chunk_item.id() {
                    let mut cfg = engine.config();
                    cfg.highlighting = if chunk_item.is_checked() { "chunk" } else { "word" }.into();
                    let _ = cfg.save(&paths.config());
                    config_mtime = std::fs::metadata(paths.config()).and_then(|m| m.modified()).ok();
                    let _ = tx.send(Job::ReloadConfig);
                } else if ev.id == hover_item.id() {
                    let mut cfg = engine.config();
                    cfg.show_fixes = if hover_item.is_checked() { "hover" } else { "right_click" }.into();
                    underline::set_hover_mode(cfg.hover_cards());
                    let _ = cfg.save(&paths.config());
                    config_mtime = std::fs::metadata(paths.config()).and_then(|m| m.modified()).ok();
                    let _ = tx.send(Job::ReloadConfig);
                } else if ev.id == memory.id() {
                    if !paths.notes().exists() {
                        let _ = std::fs::write(
                            paths.notes(),
                            "# How you like your writing, one note per line, e.g. \"Sign off with Kind regards\".\n# OpenProof follows these when it rewrites, or proofreads following your instruction.\n",
                        );
                    }
                    open_file(&paths.notes());
                } else if ev.id == reset_badge.id() {
                    badge::unpin();
                } else if ev.id == startup_item.id() {
                    set_autostart(startup_item.is_checked());
                } else if ev.id == spend_line.id() {
                    if paths.usage().exists() {
                        open_file(&paths.usage());
                    }
                } else if ev.id == settings.id() {
                    open_file(&paths.config());
                } else if ev.id == dictionary.id() {
                    if !paths.dictionary().exists() {
                        let _ = std::fs::write(paths.dictionary(), "# One word per line. Words here are never flagged.\n");
                    }
                    open_file(&paths.dictionary());
                } else if ev.id == quit.id() {
                    super::cardhost::stop();
                    PostQuitMessage(0);
                }
            }
            while tray_icon::TrayIconEvent::receiver().try_recv().is_ok() {}
            if badge::CLICKED.swap(false, Ordering::Relaxed) {
                send(&tx, Job::Review);
            }
            if badge::RIGHT_CLICKED.swap(false, Ordering::Relaxed) {
                send(&tx, Job::Rephrase);
            }
            // Pick up edits to config.toml (styles, dialect), the dictionary
            // and the style memory without a restart.
            let mtime = std::fs::metadata(paths.config()).and_then(|m| m.modified()).ok();
            if mtime != config_mtime {
                config_mtime = mtime;
                let _ = tx.send(Job::ReloadConfig);
            }
            let lists = [paths.dictionary(), paths.notes()].map(|p| std::fs::metadata(p).and_then(|m| m.modified()).ok());
            if lists != lists_mtime {
                lists_mtime = lists;
                engine.reload_lists();
            }
        }
    }
    if let Some(why) = restart {
        drop(_tray); // or its icon lingers in the tray
        log(&format!("{why}; restarting OpenProof"));
        // Tell the user, after the restart, when it lost something they did.
        let queued = watchdog::USER_JOBS.load(Ordering::Relaxed) > 0;
        let body = match watchdog::WORKER.doing() {
            Some((what, true)) => Some(format!("It froze while {what}. The change may not have been made. Check the text, then try again.")),
            _ if queued => Some("It was busy and did not act on your last click. Try again.".to_string()),
            _ => None,
        };
        if let Some(body) = body {
            let _ = std::fs::write(paths.root.join(RESTART_NOTICE), format!("OpenProof stopped responding and restarted\n{body}"));
        }
        std::process::exit(watchdog::EXIT_RESTART);
    }
    Ok(())
}

/// A message for the user that the next start shows (see `run_inner`).
const RESTART_NOTICE: &str = "restart-notice.txt";

/// Shows (once) the message an earlier copy left when it restarted.
fn show_restart_notice(path: &std::path::Path) {
    let fresh = std::fs::metadata(path).and_then(|m| m.modified()).is_ok_and(|t| t.elapsed().is_ok_and(|e| e < Duration::from_secs(120)));
    let text = std::fs::read_to_string(path).unwrap_or_default();
    let _ = std::fs::remove_file(path);
    if fresh && let Some((title, body)) = text.split_once('\n') {
        log(&format!("told the user: {title}: {body}"));
        notice::show(title, body, RECT::default());
    }
}

const RUN_KEY: windows::core::PCWSTR = w!(r"Software\Microsoft\Windows\CurrentVersion\Run");

fn autostart_enabled() -> bool {
    use windows::Win32::System::Registry::{HKEY_CURRENT_USER, RRF_RT_REG_SZ, RegGetValueW};
    unsafe { RegGetValueW(HKEY_CURRENT_USER, RUN_KEY, w!("OpenProof"), RRF_RT_REG_SZ, None, None, None).is_ok() }
}

/// Adds or removes OpenProof from the current user's startup programs.
fn set_autostart(on: bool) {
    use windows::Win32::System::Registry::*;
    unsafe {
        let mut key = HKEY::default();
        if RegOpenKeyExW(HKEY_CURRENT_USER, RUN_KEY, None, KEY_SET_VALUE, &mut key).is_err() {
            return;
        }
        if on {
            let exe = std::env::current_exe().unwrap_or_default();
            let value: Vec<u16> = format!("\"{}\"", exe.display()).encode_utf16().chain([0]).collect();
            let bytes = std::slice::from_raw_parts(value.as_ptr() as *const u8, value.len() * 2);
            let _ = RegSetValueExW(key, w!("OpenProof"), None, REG_SZ, Some(bytes));
        } else {
            let _ = RegDeleteValueW(key, w!("OpenProof"));
        }
        let _ = RegCloseKey(key);
    }
}

fn open_file(path: &std::path::Path) {
    let _ = std::process::Command::new("notepad.exe").arg(path).spawn();
}

struct Worker {
    engine: Arc<Engine>,
    uia: Uia,
    auto: bool,
    /// The field the badge currently refers to.
    last: Option<(Source, CheckResult)>,
    last_focus_poll: Instant,
    port: u16,
    rx: mpsc::Receiver<Job>,
    /// Jobs that arrived while a long check was running.
    queued: VecDeque<Job>,
    /// The focused field's text as last polled, and since when it has
    /// looked like that.
    seen: Option<(String, Instant)>,
    /// The text last checked to the end, and whether that included the
    /// unfinished last sentence.
    checked: Option<(String, bool)>,
    /// The readable field focused at the last poll.
    field: Option<IUIAutomationElement>,
    /// The containers that clip the badge's field: (runtime id, chain).
    chain: std::cell::RefCell<Option<(Vec<i32>, Vec<IUIAutomationElement>)>>,
    tx: mpsc::Sender<Job>,
    /// The review panel open now, if any.
    review: Option<OpenReview>,
    /// Field text whose check panicked; not checked again until it changes.
    skip: Option<String>,
    /// The field's text at the previous poll (see `prefetch_finished`).
    polled: String,
    /// Finished sentences already sent ahead to the model (see `prefetch_finished`).
    asked: std::collections::HashSet<String>,
    /// The field's passages proofread as a whole (chunk-level highlighting).
    passages: Option<ProofreadResult>,
    /// Passage cards the user ignored.
    dismissed: std::collections::HashSet<String>,
}

/// A review panel waiting for the user; the worker keeps checking meanwhile.
struct OpenReview {
    source: Source,
    original: String,
    out_path: std::path::PathBuf,
}

fn field_request(f: &Focused, only_complete: bool) -> CheckRequest {
    CheckRequest { text: f.text.clone(), app: f.process.clone(), title: f.title.clone(), only_complete, ..Default::default() }
}

/// What a right-click on the badge asks the proofreader to do with the
/// whole text.
const REPHRASE: &str = "Rephrase it so it reads clearly and naturally. Keep my meaning, facts and voice.";

/// How long an app has to show a pasted fix (ms).
const PASTE_SHOWS_MS: u64 = 4000;
/// Pause after typing before an automatic check (ms).
const TYPING_PAUSE_MS: u64 = 900;
/// After this long without changes the unfinished last sentence is
/// checked too: the user has stopped typing it (ms).
const SETTLED_MS: u64 = 2500;

impl Worker {
    fn new(engine: Arc<Engine>, auto: bool, port: u16, rx: mpsc::Receiver<Job>, tx: mpsc::Sender<Job>) -> Self {
        Self {
            engine,
            uia: Uia::new().expect("UI Automation unavailable"),
            auto,
            last: None,
            last_focus_poll: Instant::now(),
            port,
            rx,
            queued: VecDeque::new(),
            seen: None,
            checked: None,
            field: None,
            chain: Default::default(),
            tx,
            review: None,
            skip: None,
            polled: String::new(),
            asked: Default::default(),
            passages: None,
            dismissed: Default::default(),
        }
    }

    /// Checks text, letting the watchdog know a model call may take a while.
    fn check(&self, req: &CheckRequest) -> CheckResult {
        let r = watchdog::WORKER.in_model(|| self.engine.check(req));
        if let Some(e) = &r.model_error {
            // Shown when the mouse is on the "!" badge.
            notice::remember("OpenProof could not check the text", e);
        }
        r
    }

    /// After a panic (the panic hook has logged it): start afresh from
    /// the next poll, without checking the same text again.
    fn recover(&mut self) {
        self.skip = self.seen.as_ref().map(|(t, _)| t.clone());
        self.last = None;
        self.field = None;
        self.checked = None;
        *self.chain.borrow_mut() = None;
        badge::follow(None);
        badge::hide();
        underline::hide();
    }

    /// True when a job (a badge click, a shortcut) is waiting, so a long
    /// check should stop and let it run.
    fn interrupted(&mut self) -> bool {
        while let Ok(job) = self.rx.try_recv() {
            self.queued.push_back(job);
        }
        !self.queued.is_empty()
    }

    /// Runs jobs until the app quits. A panic in one job is logged and
    /// forgotten; it never stops checking.
    fn run(mut self) {
        loop {
            watchdog::WORKER.beat();
            let job = match self.queued.pop_front() {
                Some(job) => Ok(job),
                None => self.rx.recv_timeout(Duration::from_millis(150)),
            };
            if matches!(job, Err(RecvTimeoutError::Disconnected)) {
                break;
            }
            let outcome = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| match job {
                Ok(job) => {
                    let _step = job.user_label().map(|label| {
                        let _ = watchdog::USER_JOBS.try_update(Ordering::Relaxed, Ordering::Relaxed, |n| n.checked_sub(1));
                        watchdog::WORKER.step(label, true)
                    });
                    self.handle(job)
                }
                Err(_) => {
                    let _step = watchdog::WORKER.step("following the focused text box", false);
                    self.tick()
                }
            }));
            if outcome.is_err() {
                self.recover();
            }
        }
    }

    fn handle(&mut self, job: Job) {
        match job {
            Job::Manual => self.manual(),
            Job::Review | Job::Rephrase if self.review.is_some() => {} // one panel at a time
            Job::Review => self.review_last(None),
            Job::Rephrase => self.review_last(Some(REPHRASE.into())),
            Job::ReviewClosed => self.review_closed(),
            Job::Passages(r) => self.passages_done(r),
            Job::Card(ev) => self.card_event(ev),
            Job::SetAuto(on) => {
                self.auto = on;
                if !on {
                    badge::hide();
                    underline::hide();
                }
            }
            Job::ReloadConfig => {
                let paths = self.engine.paths().clone();
                if let Ok(cfg) = Config::load(&paths.config()) {
                    self.auto = cfg.auto_check;
                    underline::set_hover_mode(cfg.hover_cards());
                    self.engine.set_config(cfg);
                    self.draw_marks(None); // word or chunk-level highlighting
                }
            }
        }
    }

    /// Background loop: follow focus, check fields as they change, and
    /// check finished sentences typed into apps that hide their text.
    fn tick(&mut self) {
        if self.last_focus_poll.elapsed() > Duration::from_millis(250) {
            self.last_focus_poll = Instant::now();
            self.follow_focus();
            if self.auto {
                self.poll_field();
            }
        }
        if !self.auto {
            return;
        }
        let idle = input::now_ms().saturating_sub(input::LAST_KEY_MS.load(Ordering::Relaxed));
        if idle < TYPING_PAUSE_MS || !input::TYPED.load(Ordering::Relaxed) {
            return;
        }
        let had_issues = matches!(self.last, Some((Source::Typed { .. }, _))) && matches!(badge::current(), BadgeState::Issues(_));
        // Check after a finished sentence, or re-count while fixing things by hand.
        if !(input::SENTENCE_ENDED.swap(false, Ordering::Relaxed) || had_issues) {
            return;
        }
        input::TYPED.store(false, Ordering::Relaxed);
        // Readable fields are polled; this is only for apps that hide their text.
        if let Err(Unreadable::Opaque) = self.uia.read_focused_or_why() {
            self.auto_check_typed();
        }
    }

    /// Checks the focused field as soon as it is focused (whatever is
    /// already in it) and again whenever its text changes and settles,
    /// however it changed: typing, pasting, deleting or dictation.
    fn poll_field(&mut self) {
        let Ok(f) = self.uia.poll_focused() else {
            self.field = None;
            return;
        };
        let cfg = self.engine.config();
        if cfg.profile_for(&f.process, &f.title).is_some_and(|p| p.disabled || p.auto_check == Some(false)) {
            return;
        }
        if self.skip.as_ref().is_some_and(|t| *t == f.text) {
            return;
        }
        let same_field =self.field.as_ref().is_some_and(|e| self.uia.same_element(e, &f.element));
        if !same_field {
            self.field = Some(f.element.clone());
            self.seen = Some((f.text.clone(), Instant::now()));
            self.checked = None;
            self.passages = None;
            self.preload();
            if !f.text.trim().is_empty() {
                let req = field_request(&f, false);
                self.check_and_draw(f, req);
            }
            return;
        }
        if self.seen.as_ref().is_none_or(|(t, _)| *t != f.text) {
            self.seen = Some((f.text.clone(), Instant::now()));
            // A tick for text that has changed since would be a promise
            // the next check may not keep.
            if badge::current() == BadgeState::Clean {
                badge::hide();
            }
        }
        if f.text.trim().is_empty() {
            return;
        }
        self.prefetch_finished(&f);
        let key_idle = input::now_ms().saturating_sub(input::LAST_KEY_MS.load(Ordering::Relaxed));
        let unchanged = self.seen.as_ref().map_or(0, |(_, since)| since.elapsed().as_millis() as u64);
        let stable = key_idle.min(unchanged);
        let settled = stable >= SETTLED_MS;
        let done = self.checked.as_ref().is_some_and(|(t, whole)| *t == f.text && (*whole || !settled));
        if done {
            return;
        }
        if stable < TYPING_PAUSE_MS {
            self.draw_cached(f);
            return;
        }
        let req = field_request(&f, !settled);
        self.check_and_draw(f, req);
    }

    /// While the user types: underlines for the finished sentences whose
    /// answers are already in (asked by `prefetch_finished`), the way
    /// Grammarly marks earlier sentences as you write the next. Reads the
    /// cache only, and touches the screen only when something new comes in.
    fn draw_cached(&mut self, f: Focused) {
        if self.engine.config().chunk_mode() {
            return; // passages wait for the text to settle
        }
        let result = self.engine.check(&CheckRequest { model_budget: Some(0), ..field_request(&f, true) });
        if result.suggestions.is_empty() || result.model_error.is_some() {
            return;
        }
        let ids = |r: &CheckResult| r.suggestions.iter().map(|s| s.id.clone()).collect::<Vec<_>>();
        // Typing after the marks leaves them where they are; any other edit redraws.
        let end = result.suggestions.iter().map(|s| s.end).max().unwrap_or(0);
        let same = matches!(&self.last, Some((Source::Field(l), r))
            if self.uia.same_element(&l.element, &f.element) && ids(r) == ids(&result) && r.text.get(..end) == result.text.get(..end));
        let n = result.suggestions.len();
        self.last = Some((Source::Field(f.clone()), result));
        if !same {
            self.badge_on(BadgeState::Issues(n), &f);
            self.draw_marks(None);
        }
    }

    /// While the user is still typing: finished sentences that have stayed
    /// the same since the last poll go to the model now, in the background,
    /// so their underlines are ready the moment typing stops instead of a
    /// model call later. A sentence being edited changes between polls and
    /// waits until it settles.
    fn prefetch_finished(&mut self, f: &Focused) {
        let before = std::mem::replace(&mut self.polled, f.text.clone());
        if before == f.text {
            return;
        }
        let finished = |t: &str| -> Vec<String> { text::split_sentences(t).into_iter().filter(|s| s.complete).map(|s| t[s.range].to_string()).collect() };
        let was: std::collections::HashSet<String> = finished(&before).into_iter().collect();
        // Each sentence is sent once, as soon as it is steady: a second
        // sentence doesn't wait for the first one's answer.
        let steady: Vec<String> = finished(&f.text).into_iter().filter(|s| was.contains(s) && !self.asked.contains(s)).collect();
        let cfg = self.engine.config();
        if steady.is_empty() || cfg.profile_for(&f.process, &f.title).is_some_and(|p| p.disabled || p.auto_check == Some(false)) {
            return;
        }
        let req = CheckRequest { text: steady.join("\n"), app: f.process.clone(), title: f.title.clone(), only_complete: true, ..Default::default() };
        if !self.engine.needs_model(&req) {
            return;
        }
        if self.asked.len() > 2000 {
            self.asked.clear();
        }
        self.asked.extend(steady);
        let engine = self.engine.clone();
        let _ = std::thread::Builder::new().name("openproof-ahead".into()).spawn(move || {
            let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| engine.prefetch(&req)));
        });
    }

    /// Starts loading the model in the background, so the first check
    /// after a while doesn't wait for it.
    fn preload(&self) {
        static LOADING: AtomicBool = AtomicBool::new(false);
        if let Some(llm) = self.engine.llm().cloned()
            && !LOADING.swap(true, Ordering::Relaxed)
        {
            std::thread::spawn(move || {
                llm.preload();
                LOADING.store(false, Ordering::Relaxed);
            });
        }
    }

    /// Checks what was typed into an app that hides its text.
    fn auto_check_typed(&mut self) {
        badge::follow(None);
        let (hwnd, app) = super::uia::foreground_process();
        let Some(text) = input::typed_text(hwnd) else {
            log(&format!("no typed text for {app} ({})", input::typed_debug()));
            return;
        };
        let title = super::uia::window_title(hwnd);
        let cfg = self.engine.config();
        if cfg.profile_for(&app, &title).is_some_and(|p| p.disabled || p.auto_check == Some(false)) {
            return;
        }
        let rect = typed_anchor(hwnd);
        let req = CheckRequest { text: text.clone(), app, title, only_complete: true, ..Default::default() };
        if self.engine.needs_model(&req) {
            badge::show(BadgeState::Checking, rect);
        }
        let result = self.check(&req);
        if super::uia::foreground_process().0 == hwnd {
            badge::show(state_for(&result), typed_anchor(hwnd));
        }
        underline::hide();
        self.last = Some((Source::Typed { hwnd, text }, result));
    }

    fn still_in(&self, element: &windows::Win32::UI::Accessibility::IUIAutomationElement) -> bool {
        self.uia.focused_element().is_some_and(|now| self.uia.same_element(&now, element))
    }

    /// Checks the field and draws what it finds as it comes in. Every
    /// unchecked sentence goes to the model at once, on another thread (word
    /// fixes first, then wording); meanwhile this thread redraws from the
    /// cache, so underlines fill in sentence by sentence, and an Accept or a
    /// badge click is served straight away instead of after a model call.
    /// The green tick only shows once nothing is left to check, the
    /// unfinished last sentence included.
    fn check_and_draw(&mut self, mut f: Focused, mut req: CheckRequest) {
        let element = f.element.clone();
        let whole = !req.only_complete;
        let mut drawn: Option<(BadgeState, Vec<String>)> = None;
        'text: loop {
            let full = CheckRequest { clarity: true, model_budget: None, ..req.clone() };
            let asking = if self.engine.needs_model(&full) {
                let (engine, r) = (self.engine.clone(), full.clone());
                std::thread::Builder::new().name("openproof-prefetch".into()).spawn(move || engine.prefetch(&r)).ok()
            } else {
                None
            };
            loop {
                watchdog::WORKER.beat();
                let done = asking.as_ref().is_none_or(|h| h.is_finished());
                // Cache only while the model is busy; once it is done, one
                // more call is allowed, which reports a model that failed.
                let result = self.check(&CheckRequest { model_budget: Some(usize::from(done)), ..full.clone() });
                if !self.still_in(&element) {
                    return;
                }
                // The text changed meanwhile (typing, or a fix just went in):
                // follow it, unless the user is still typing.
                if let Some(now) = self.read_same(&element)
                    && now.text != req.text
                {
                    let key_idle = input::now_ms().saturating_sub(input::LAST_KEY_MS.load(Ordering::Relaxed));
                    if key_idle < TYPING_PAUSE_MS {
                        return;
                    }
                    req.text = now.text.clone();
                    f = now;
                    continue 'text;
                }
                let more = !done || self.engine.needs_model(&full);
                let failed = result.model_error.is_some();
                let everything = CheckRequest { clarity: true, only_complete: false, model_budget: None, ..req.clone() };
                let state = match state_for(&result) {
                    BadgeState::Clean if more || self.engine.needs_model(&everything) => BadgeState::Checking,
                    // Chunk mode: passages that only change as a whole still count.
                    BadgeState::Clean if self.engine.config().chunk_mode() => match self.chunk_marks(&result).len() {
                        0 => BadgeState::Clean,
                        n => BadgeState::Issues(n),
                    },
                    s => s,
                };
                let ids: Vec<String> = result.suggestions.iter().map(|s| s.id.clone()).collect();
                let changed = drawn.as_ref().is_none_or(|(s, i)| *s != state || *i != ids);
                self.last = Some((Source::Field(f.clone()), result));
                if changed {
                    self.badge_on(state, &f);
                    self.draw_marks(None);
                    drawn = Some((state, ids));
                }
                if failed {
                    break 'text; // don't hammer a broken model; the next edit retries
                }
                if done {
                    if more {
                        continue 'text; // something the model was not asked yet
                    }
                    break 'text;
                }
                if self.interrupted() || self.wait_for_job(Duration::from_millis(100)) {
                    return; // the model carries on; the next check reads its answers
                }
            }
        }
        self.checked = Some((req.text, whole));
        if whole {
            self.proofread_later();
        }
    }

    /// Waits up to `d` for a job (a click, the shortcut); true if one came.
    fn wait_for_job(&mut self, d: Duration) -> bool {
        match self.rx.recv_timeout(d) {
            Ok(job) => {
                self.queued.push_back(job);
                true
            }
            Err(_) => false,
        }
    }

    /// The focused field, if it is still `element`.
    fn read_same(&self, element: &IUIAutomationElement) -> Option<Focused> {
        self.uia.read_focused().filter(|n| self.uia.same_element(&n.element, element))
    }

    /// The visible part of a field (see `Uia::visible_rect`), remembering
    /// the containers that clip it.
    fn visible(&self, element: &IUIAutomationElement) -> Option<RECT> {
        let id = self.uia.runtime_id(element);
        let mut chain = self.chain.borrow_mut();
        if chain.as_ref().is_none_or(|(cid, _)| *cid != id) {
            *chain = Some((id, self.uia.clip_chain(element)));
        }
        self.uia.visible_rect(element, &chain.as_ref().unwrap().1)
    }

    /// Shows the badge inside the visible part of the field and has the
    /// tracker keep it there.
    fn badge_on(&self, state: BadgeState, f: &Focused) {
        badge::follow(Some(self.uia.runtime_id(&f.element)));
        badge::show(state, self.visible(&f.element).unwrap_or_default());
    }

    /// Underlines every suggestion in the current field. With `now`, the
    /// field's current text: suggestions whose text has moved (typing
    /// earlier in the field) are left out until the next check. The tracker
    /// thread finds them on screen and keeps them in place while scrolling.
    fn draw_marks(&self, now: Option<&str>) {
        let Some((Source::Field(f), result)) = &self.last else {
            underline::hide();
            return;
        };
        if !f.text_pattern {
            underline::hide();
            return;
        }
        let unmoved = |end: usize| now.is_none_or(|t| t.get(..end) == result.text.get(..end));
        let cfg = self.engine.config();
        let spots: Vec<Spot> = if cfg.chunk_mode() {
            // One mark per passage that changes, from its first changed
            // sentence to its last; the card shows the passage as a diff.
            self.chunk_marks(result)
                .iter()
                .filter(|c| unmoved(c.end))
                .map(|c| Spot {
                    start_utf16: text::utf16_offset(&result.text, c.start),
                    end_utf16: text::utf16_offset(&result.text, c.end),
                    original: c.original.clone(),
                    card: CardData::from_chunk(c),
                })
                .collect()
        } else {
            result
                .suggestions
                .iter()
                .filter(|s| unmoved(s.end))
                .map(|s| Spot { start_utf16: s.start_utf16, end_utf16: s.end_utf16, original: s.original.clone(), card: CardData::from_suggestion(&result.text, s) })
                .collect()
        };
        underline::track(self.uia.runtime_id(&f.element), spots);
    }

    /// The passages to mark in chunk-level highlighting. Where the whole
    /// passage has been proofread (in the background, once the text
    /// settled) that version is used, so changes can span sentences; the
    /// rest of the text shows its sentence-by-sentence changes meanwhile.
    fn chunk_marks(&self, result: &CheckResult) -> Vec<openproof_core::Chunk> {
        let text = &result.text;
        let mut covered: Vec<std::ops::Range<usize>> = Vec::new();
        let mut marks = Vec::new();
        if let Some(p) = &self.passages {
            for c in p.chunks.iter().filter(|c| c.holistic) {
                // Typing elsewhere moves a passage; find it again by its text.
                let start = if text.get(c.start..c.end) == Some(c.original.as_str()) { Some(c.start) } else { text.find(c.original.as_str()) };
                let Some(start) = start else { continue };
                let moved = openproof_core::Chunk { start, end: start + c.original.len(), ..c.clone() };
                covered.push(moved.start..moved.end);
                marks.extend(moved.narrowed());
            }
        }
        let sentence_level = openproof_core::chunks(result, self.engine.config().chunk_words, true);
        marks.extend(sentence_level.into_iter().filter(|c| !covered.iter().any(|r| r.start < c.end && c.start < r.end)));
        marks.retain(|c| !self.dismissed.contains(&CardData::from_chunk(c).id));
        marks.sort_by_key(|c| c.start);
        marks
    }

    /// The passage behind a chunk card, and the suggestions inside it.
    fn chunk_for(&self, card_id: &str) -> Option<(openproof_core::Chunk, Vec<Suggestion>)> {
        let Some((Source::Field(_), result)) = &self.last else { return None };
        let c = self.chunk_marks(result).into_iter().find(|c| CardData::from_chunk(c).id == card_id)?;
        let inside = result.suggestions.iter().filter(|s| c.start <= s.start && s.end <= c.end).cloned().collect();
        Some((c, inside))
    }

    /// Proofreads the field's passages on another thread, once its text has
    /// settled (chunk-level highlighting). Without an instruction this only
    /// groups the sentence fixes into passages; nothing is reworded. One at
    /// a time; when it finishes on outdated text it starts again.
    fn proofread_later(&self) {
        static RUNNING: AtomicBool = AtomicBool::new(false);
        let Some((Source::Field(f), result)) = &self.last else { return };
        if !self.engine.config().chunk_mode() || result.model_error.is_some() || self.passages.as_ref().is_some_and(|p| p.text == result.text) {
            return;
        }
        if RUNNING.swap(true, Ordering::Relaxed) {
            return;
        }
        let (engine, tx) = (self.engine.clone(), self.tx.clone());
        let req = CheckRequest { text: result.text.clone(), app: f.process.clone(), title: f.title.clone(), ..Default::default() };
        let spawned = std::thread::Builder::new().name("openproof-passages".into()).spawn(move || {
            let r = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| engine.proofread(&req, "")));
            RUNNING.store(false, Ordering::Relaxed);
            if let Ok(r) = r {
                let _ = tx.send(Job::Passages(r));
            }
        });
        if spawned.is_err() {
            RUNNING.store(false, Ordering::Relaxed);
        }
    }

    /// A background proofread finished: mark its passages, or start again
    /// if the text has moved on meanwhile.
    fn passages_done(&mut self, r: ProofreadResult) {
        let Some((Source::Field(_), result)) = &self.last else { return };
        let current = r.text == result.text;
        if current || self.passages.as_ref().is_none_or(|p| p.text != result.text) {
            self.passages = Some(r);
        }
        if current {
            self.draw_marks(None);
            // Passages that only change as a whole: no tick next to their marks.
            if let Some((Source::Field(f), result)) = &self.last
                && result.suggestions.is_empty()
                && matches!(badge::current(), BadgeState::Clean | BadgeState::Hidden)
                && self.still_in(&f.element)
            {
                let n = self.chunk_marks(result).len();
                if n > 0 {
                    self.badge_on(BadgeState::Issues(n), f);
                }
            }
        } else if self.checked.as_ref().is_some_and(|(t, whole)| *whole && *t == result.text) {
            self.proofread_later();
        }
    }

    /// Re-checks the focused field (cached sentences are instant) and
    /// redraws the badge and underlines. The whole text, the unfinished
    /// last sentence included: it was checked
    /// before (or its suggestions could not have been accepted), so leaving
    /// it out would only make its underlines vanish and come back.
    fn recheck_field(&mut self) {
        let Some((Source::Field(f), _)) = &self.last else { return };
        let Some(now) = self.uia.read_focused().filter(|n| self.uia.same_element(&n.element, &f.element)) else { return };
        self.seen = Some((now.text.clone(), Instant::now()));
        let req = CheckRequest { text: now.text.clone(), app: now.process.clone(), title: now.title.clone(), only_complete: false, ..Default::default() };
        self.check_and_draw(now, req);
    }

    /// "Ignore all" (the card's link): every
    /// suggestion in the badge's field is ignored for good, its passages
    /// dismissed, and the field shows as clean.
    fn ignore_all(&mut self) {
        underline::close_card();
        let Some((source, result)) = &self.last else { return };
        let ids: Vec<String> = result.suggestions.iter().map(|s| s.id.clone()).collect();
        let field = matches!(source, Source::Field(_));
        let passages: Vec<String> = if field { self.chunk_marks(result).iter().map(|c| CardData::from_chunk(c).id).collect() } else { Vec::new() };
        for id in &ids {
            let _ = self.engine.ignore(id);
        }
        self.dismissed.extend(passages);
        log(&format!("ignored all {} suggestion(s)", ids.len()));
        if field {
            self.recheck_field();
        } else {
            underline::hide();
            badge::hide();
        }
    }

    fn card_event(&mut self, ev: Event) {
        underline::close_card();
        let id = match &ev {
            Event::Accept { id } | Event::Ignore { id } | Event::Word { id, .. } | Event::Review { id } => id.clone(),
            Event::IgnoreAll { .. } => return self.ignore_all(),
            Event::Size { .. } => return,
        };
        if matches!(ev, Event::Review { .. }) {
            self.review_last(None);
            return;
        }
        if let Some((chunk, inside)) = self.chunk_for(&id) {
            match ev {
                Event::Accept { .. } => self.accept_chunk(&chunk, &inside),
                _ => {
                    for s in &inside {
                        let _ = self.engine.ignore(&s.id);
                    }
                    self.dismissed.insert(id);
                }
            }
            self.recheck_field();
            return;
        }
        let Some((Source::Field(f), result)) = &self.last else { return };
        // The check behind the card may have been replaced since it opened
        // (another sentence came back): then act on the card itself.
        let (s, base) = match result.suggestions.iter().find(|s| s.id == id).cloned() {
            Some(s) => (s, None),
            None => match super::cardhost::shown(&id).and_then(|c| self.read_same(&f.element).and_then(|now| suggestion_from_card(&c, &now.text).map(|s| (s, now.text)))) {
                Some((s, text)) => (s, Some(text)),
                None => {
                    log(&format!("card: the suggestion behind {id} is gone from {}; nothing done", f.process));
                    tell("This suggestion is out of date", "The text changed after the check, so nothing was changed. OpenProof is checking the text again.", f.rect);
                    self.recheck_field();
                    return;
                }
            },
        };
        match ev {
            Event::Accept { .. } => {
                let _step = watchdog::WORKER.step(format!("accepting a fix in {}", app_name(&f.process)), true);
                self.accept_one(&s, base)
            }
            Event::Ignore { .. } => {
                let _ = self.engine.ignore(&id);
            }
            Event::Word { word, .. } => {
                let _ = self.engine.add_word(&word);
            }
            Event::Size { .. } | Event::Review { .. } | Event::IgnoreAll { .. } => {}
        }
        self.recheck_field();
    }

    /// Accepts every change in a passage (chunk-level highlighting).
    fn accept_chunk(&mut self, chunk: &openproof_core::Chunk, inside: &[Suggestion]) {
        let Some((Source::Field(f), result)) = &self.last else { return };
        let req = CheckRequest { app: f.process.clone(), title: f.title.clone(), ..Default::default() };
        let final_text = if chunk.holistic {
            // Proofread as a whole: the model's passage, its sentences taken as checked.
            self.engine.seed_clean(&req, &chunk.proposed);
            format!("{}{}{}", &result.text[..chunk.start], chunk.proposed, &result.text[chunk.end..])
        } else {
            self.engine.accept(&req, result, inside)
        };
        let (f, original) = (f.clone(), result.text.clone());
        let _step = watchdog::WORKER.step(format!("accepting a passage in {}", app_name(&f.process)), true);
        input::restore_focus(f.hwnd);
        if let Err(why) = self.apply(&Source::Field(f.clone()), &original, &final_text) {
            log(&format!("accept: the passage failed in {}: {why}", f.process));
            tell("The fix was not applied", &why, f.rect);
            return;
        }
        // Apps apply a paste a moment later; re-check what is really there.
        let changed = self.uia.wait_for_change(&f.element, &original, 1500).is_some();
        log(&format!("accepted a passage of {} change(s) in {} ({} bytes){}", inside.len(), f.process, chunk.original.len(), if changed { "" } else { "; the text did not change" }));
    }

    /// Applies one suggestion in place: replaces just its sentence, then
    /// puts the caret back where the user left it.
    /// `base`: the text `s` refers to, when it is not the last check's.
    fn accept_one(&mut self, s: &Suggestion, base: Option<String>) {
        let Some((Source::Field(f), result)) = &self.last else { return };
        let text = base.clone().unwrap_or_else(|| result.text.clone());
        let sentence = text::split_sentences(&text)
            .into_iter()
            .find(|x| x.range.start <= s.start && s.end <= x.range.end)
            .map_or(s.start..s.end, |x| x.range);
        let old = text[sentence.clone()].to_string();
        let new = format!("{}{}{}", &text[sentence.start..s.start], s.replacements[0], &text[s.end..sentence.end]);
        // Cache the changed sentence with its other suggestions, so the
        // re-check after this is instant and nothing on screen reloads.
        if base.is_none() {
            let req = CheckRequest { app: f.process.clone(), title: f.title.clone(), ..Default::default() };
            let _ = self.engine.accept(&req, result, std::slice::from_ref(s));
        }
        let f = f.clone();
        if !input::restore_focus(f.hwnd) {
            log(&format!("accept: could not bring {} back to the front", f.process));
        }
        let current = self.read_same(&f.element).map_or(text.clone(), |n| n.text);
        // Where the mistake is now: typing elsewhere may have moved its
        // sentence since the check.
        let Some(at) = locate(&text, &current, sentence.clone()) else {
            log(&format!("accept: the sentence changed in {}; nothing done", f.process));
            tell("The fix was not applied", "The sentence changed after OpenProof checked it, so nothing was changed. OpenProof is checking it again.", f.rect);
            return;
        };
        let (start, end) = (at + s.start - sentence.start, at + s.end - sentence.start);
        let expected = format!("{}{}{}", &current[..start], s.replacements[0], &current[end..]);
        if !f.text_pattern {
            if let Err(e) = self.uia.set_value(&f.element, &expected) {
                log(&format!("SetValue failed in {}: {e}", f.process));
                tell("The fix was not applied", &format!("{} did not let OpenProof change the text. Nothing was changed.", app_name(&f.process)), f.rect);
            }
            return;
        }
        // A caret out of view stays at the fix: putting it back would scroll
        // the page away from what the user is reading.
        let caret = self.uia.caret_offset(&f.element).filter(|_| self.uia.caret_in_view(&f.element));
        // Replace the flagged words with enough of their neighbours to be
        // found by their text (a missing comma has none of its own); failing
        // that, the whole sentence.
        let span = widen(&current, start..end, at..at + old.len());
        let (old_words, new_words) = (&current[span.clone()], format!("{}{}{}", &current[span.start..start], s.replacements[0], &current[end..span.end]));
        let done = match self.replace_in_field(&f, &current, span.start, old_words, &new_words) {
            Ok(r) => Ok(r),
            // Only while nothing has changed: `at` is a place in `current`.
            Err(why) if self.uia.element_text(&f.element).is_some_and(|now| super::uia::same_text(&now, &current)) => {
                log(&format!("accept: replacing the words failed in {} ({why}); replacing the sentence", f.process));
                self.replace_in_field(&f, &current, at, &old, &new)
            }
            failed => failed,
        };
        match done {
            Ok((how, now, by_offsets)) => {
                // Put the caret back where the user left it (offsets are only
                // trusted when they found the words).
                if let Some(c) = caret.filter(|_| by_offsets) {
                    let (start16, end16) = (text::utf16_offset(&current, start), text::utf16_offset(&current, end));
                    let (old16, new16) = (end16 - start16, s.replacements[0].encode_utf16().count());
                    let target = if c >= end16 { c + new16 - old16 } else if c <= start16 { c } else { start16 + new16 };
                    self.uia.set_caret(&f.element, target);
                }
                let note = if now == expected { "" } else { " (the app changed a space or a line ending)" };
                log(&format!("accepted one {:?} fix in {} ({how}){note}", s.category, f.process));
            }
            Err(e) => {
                log(&format!("accept: FAILED in {}: {e}", f.process));
                tell("The fix was not applied", &e, f.rect);
            }
        }
    }

    /// Replaces `old`, which starts at byte `at` of `current` (the field's
    /// text now), with `new`, and makes sure the field really changed:
    /// selects it (checked), pastes, and if the paste does not land types
    /// it instead. Returns how, the field's new text, and whether the
    /// field's character offsets could be trusted. An error is a sentence
    /// for the user (the details go to the log).
    fn replace_in_field(&self, f: &Focused, current: &str, at: usize, old: &str, new: &str) -> Result<(String, String, bool), String> {
        let app = app_name(&f.process);
        let lost_focus = || format!("The cursor is no longer in {app}'s text box, so nothing was changed. Click in it, then try again.");
        if !input::restore_keyboard_focus(f.hwnd, f.keyboard_hwnd) {
            return Err(lost_focus());
        }
        watchdog::WORKER.now(format!("changing the text in {app}: finding the words"));
        let (range, by_offsets) = self.uia.find_range(&f.element, current, at, old).map_err(|e| {
            log(&format!("replace: could not find {old:?} in {}: {e}", f.process));
            format!("OpenProof could not find the words in {app}'s text box, so nothing was changed.")
        })?;
        let found = if by_offsets { "" } else { "found by its text, " };
        watchdog::WORKER.now(format!("changing the text in {app}: selecting the words"));
        let how = self.uia.select_checked(&f.element, &range, old).map_err(|e| {
            log(&format!("replace: could not select {old:?} in {}: {e}", f.process));
            format!("{app} did not let OpenProof select the words, so nothing was changed.")
        })?;
        if super::uia::foreground_process().0 != f.hwnd {
            return Err(format!("{app} was no longer in front after OpenProof selected the words, so nothing was changed."));
        }
        watchdog::WORKER.now(format!("changing the text in {app}: pasting"));
        let expected = format!("{}{new}{}", &current[..at], &current[at + old.len()..]);
        // The fix stays on the clipboard until the app shows it: an app that
        // is busy reads the clipboard late, and would paste whatever the user
        // had copied before instead (James's bid in Chrome, 2026-11-30).
        let mut seen = None;
        if !super::uia::test_flaky()
            && let Err(input::PasteError::Clipboard(e)) = input::paste_verified(new, || {
                seen = self.uia.wait_for_text(&f.element, current, &expected, PASTE_SHOWS_MS);
                seen.as_deref().is_some_and(|now| super::uia::same_text(now, &expected))
            })
        {
            log(&format!("accept: the clipboard is busy ({e}); typing instead"));
        }
        if let Some(now) = seen {
            return if super::uia::same_text(&now, &expected) {
                Ok((format!("{found}{how}, pasted"), now, by_offsets))
            } else {
                let (held, wanted) = difference(&now, &expected);
                log(&format!("replace: after pasting {new:?} over {old:?} {} holds {held:?} where {wanted:?} was expected", f.process));
                Err(format!("The text in {app} changed in an unexpected way after the paste. Check it."))
            };
        }
        // Nothing changed: type it over the selection, once it is certain
        // the words are still there and selected, and that the paste is not
        // merely late (never twice).
        let refused = format!("{app} did not accept the paste, so nothing was changed.");
        if new.contains('\n') {
            return Err(refused);
        }
        if !input::restore_keyboard_focus(f.hwnd, f.keyboard_hwnd) {
            return Err(lost_focus());
        }
        let how = self.uia.select_checked(&f.element, &range, old).and_then(|how| self.uia.selection_copies_as(old).map(|()| how)).map_err(|e| {
            log(&format!("replace: the paste did not land in {}, then the words could not be selected again: {e}", f.process));
            refused.clone()
        })?;
        watchdog::WORKER.now(format!("changing the text in {app}: typing"));
        input::type_text(new);
        match self.uia.wait_for_text(&f.element, current, &expected, 1500) {
            Some(now) if super::uia::same_text(&now, &expected) => Ok((format!("{found}{how}, typed"), now, by_offsets)),
            _ => Err(format!("{app} did not accept the paste or the typed text. Check the text.")),
        }
    }

    fn follow_focus(&mut self) {
        if let Some((Source::Typed { hwnd, .. }, _)) = &self.last {
            if super::uia::foreground_process().0 != *hwnd && badge::current() != BadgeState::Hidden {
                badge::hide();
            }
            return;
        }
        let Some((Source::Field(f) | Source::Selection(f), _)) = &self.last else { return };
        let same = self.uia.focused_element().filter(|now| self.uia.same_element(now, &f.element));
        if same.is_some() && super::uia::foreground_process().0 == f.hwnd {
            // Keep underlines on their words as the user scrolls or types.
            if matches!(&self.last, Some((Source::Field(_), r)) if !r.suggestions.is_empty()) {
                let now = self.uia.read_focused().map(|n| n.text);
                self.draw_marks(now.as_deref());
            }
        } else if underline::is_shown() {
            underline::hide();
        }
        // The tracker keeps the badge on the field; hide it once focus leaves.
        if same.is_none() && badge::current() != BadgeState::Hidden {
            badge::hide();
        }
    }

    fn manual(&mut self) {
        if self.review.is_some() {
            return; // one panel at a time
        }
        input::wait_for_modifiers_released();
        badge::follow(None);
        let (source, text, app, title, rect) = match self.uia.read_focused_or_why() {
            Err(Unreadable::Skip) => return,
            Ok(f) if f.selection.is_some() => {
                let t = f.selection.clone().unwrap();
                let (a, ti, r) = (f.process.clone(), f.title.clone(), f.rect);
                (Source::Selection(f), t, a, ti, r)
            }
            Ok(f) if !f.text.trim().is_empty() => {
                let t = f.text.clone();
                let (a, ti, r) = (f.process.clone(), f.title.clone(), f.rect);
                (Source::Field(f), t, a, ti, r)
            }
            _ => {
                // Apps without UI Automation text: a selection, else what was
                // typed here, else the whole field through the clipboard.
                let (hwnd, app) = super::uia::foreground_process();
                let title = super::uia::window_title(hwnd);
                if let Some(t) = input::copy_selection().filter(|t| !t.trim().is_empty()) {
                    (Source::Clipboard { hwnd, selected_all: false }, t, app, title, cursor_rect())
                } else if let Some(t) = input::typed_text(hwnd) {
                    (Source::Typed { hwnd, text: t.clone() }, t, app, title, typed_anchor(hwnd))
                } else {
                let Some((t, selected_all)) = input::copy_selection_or_all() else {
                    let hotkey = self.engine.config().hotkey;
                    tell("Nothing to check here", &format!("OpenProof could not read any text in {}. Select the text, then press {hotkey}.", app_name(&app)), cursor_rect());
                    return;
                };
                (Source::Clipboard { hwnd, selected_all }, t, app, title, cursor_rect())
                }
            }
        };
        badge::show(BadgeState::Checking, rect);
        let result = self.check(&review_request(text, &app, &title));
        self.open_review(source, result, app, title, rect, None);
    }

    /// Opens the review panel for the badge's field (a click on the badge).
    /// With an `instruction` (a right-click: rephrase) it opens on the
    /// Proofread tab and rewrites every passage following it at once.
    fn review_last(&mut self, instruction: Option<String>) {
        let Some((source, _)) = self.last.take() else { return };
        // Re-check so the review reflects edits made since (cached, so fast).
        if let Source::Typed { hwnd, .. } = source {
            let Some(text) = input::typed_text(hwnd) else {
                badge::hide();
                return;
            };
            let (app, title) = (super::uia::process_of(hwnd), super::uia::window_title(hwnd));
            let result = self.check(&review_request(text.clone(), &app, &title));
            self.open_review(Source::Typed { hwnd, text }, result, app, title, typed_anchor(hwnd), instruction);
            return;
        }
        let Source::Field(f) = source else { return };
        let Some(fresh) = self.uia.read_focused().filter(|n| self.uia.same_element(&n.element, &f.element)) else {
            // The field can't be read just now: start afresh from the next
            // poll (cached, so instant) rather than leave the field unwatched.
            log(&format!("review: could not read the field in {}; checking it again", f.process));
            self.field = None;
            self.checked = None;
            tell("The review did not open", &format!("OpenProof could not read {}'s text box just now. Click in it, then click the badge again.", app_name(&f.process)), f.rect);
            return;
        };
        let (app, title, rect) = (fresh.process.clone(), fresh.title.clone(), fresh.rect);
        // A red count was clicked, or a rephrase asked for (the panel checks
        // the rest itself): open at once with what has been found (every
        // checked sentence, from the cache), not after checking the rest.
        let result = self.check(&review_request(fresh.text.clone(), &app, &title));
        self.open_review(Source::Field(fresh), result, app, title, rect, instruction);
    }

    fn open_review(&mut self, source: Source, result: CheckResult, app: String, title: String, anchor: RECT, instruction: Option<String>) {
        let hwnd = match &source {
            Source::Field(f) | Source::Selection(f) => f.hwnd,
            Source::Clipboard { hwnd, .. } | Source::Typed { hwnd, .. } => *hwnd,
        };
        let cfg = self.engine.config();
        let style = cfg.style_for(&app, &title);
        let dir = std::env::temp_dir();
        let stamp = input::now_ms();
        let in_path = dir.join(format!("openproof-review-{stamp}.json"));
        let out_path = dir.join(format!("openproof-review-{stamp}.out.json"));
        // Next to the badge that was clicked, when it is showing.
        let anchor = badge::screen_rect().unwrap_or(anchor);
        let mut input = ReviewInput {
            result: result.clone(),
            app,
            title,
            style,
            pos: None,
            target_hwnd: hwnd.0 as isize,
            port: self.port,
            proofread_first: true,
            chunk_words: cfg.chunk_words,
            passages: self.passages.clone().filter(|p| p.text == result.text && instruction.is_none()),
            instruction,
        };
        let [width, height] = crate::review::panel_size(&input);
        input.pos = review_position(anchor, width + 20.0, height + 20.0);
        if let Err(e) = std::fs::write(&in_path, serde_json::to_string(&input).unwrap()) {
            log(&format!("review: could not write {}: {e}", in_path.display()));
            tell("The review did not open", &format!("OpenProof could not save a temporary file ({e})."), anchor);
            return;
        }
        underline::hide();
        unsafe {
            let _ = AllowSetForegroundWindow(ASFW_ANY);
        }
        let exe = std::env::current_exe().unwrap_or_else(|_| "openproof.exe".into());
        let mut child = match std::process::Command::new(exe).arg("review").arg(&in_path).arg(&out_path).spawn() {
            Ok(child) => child,
            Err(e) => {
                let _ = std::fs::remove_file(&in_path);
                log(&format!("review: could not start the panel: {e}"));
                tell("The review did not open", &format!("OpenProof could not start the review window ({e})."), anchor);
                return;
            }
        };
        // Wait for the panel on another thread: the badge, underlines and
        // checks carry on while it is open.
        let tx = self.tx.clone();
        std::thread::spawn(move || {
            let _ = child.wait();
            let _ = std::fs::remove_file(&in_path);
            send(&tx, Job::ReviewClosed);
        });
        self.review = Some(OpenReview { source, original: result.text, out_path });
    }

    /// The review panel closed: apply what was accepted, then check again.
    fn review_closed(&mut self) {
        let Some(OpenReview { source, original, out_path }) = self.review.take() else { return };
        let output: ReviewOutput = std::fs::read_to_string(&out_path).ok().and_then(|s| serde_json::from_str(&s).ok()).unwrap_or_default();
        let _ = std::fs::remove_file(&out_path);
        badge::hide();
        self.field = None; // check the field afresh when focus is back
        let (app, title) = match &source {
            Source::Field(f) | Source::Selection(f) => (f.process.clone(), f.title.clone()),
            Source::Clipboard { hwnd, .. } | Source::Typed { hwnd, .. } => (app_of(*hwnd), super::uia::window_title(*hwnd)),
        };
        if output.ignore_all && output.final_text.is_none() {
            // "Ignore all": the panel ignored what it showed; also whatever the
            // rest of the text turns up (sentences the model hadn't answered
            // yet when it opened), so the field ends up clean for good.
            let r = self.check(&CheckRequest { text: original.clone(), app: app.clone(), title: title.clone(), clarity: true, ..Default::default() });
            for s in &r.suggestions {
                let _ = self.engine.ignore(&s.id);
            }
            if self.engine.config().chunk_mode() {
                let passages: Vec<String> = self.chunk_marks(&r).iter().map(|c| CardData::from_chunk(c).id).collect();
                self.dismissed.extend(passages);
            }
            log(&format!("ignored all {} suggestion(s) from the review in {app}", r.suggestions.len()));
        }
        if let Some(final_text) = output.final_text {
            if output.accepted_at_ms != 0 {
                log(&format!("review handoff in {app}: {} ms", input::now_ms().saturating_sub(output.accepted_at_ms)));
            }
            let started = Instant::now();
            let applied = {
                let _step = watchdog::WORKER.step(format!("applying your change in {}", app_name(&app)), true);
                self.apply(&source, &original, &final_text)
            };
            log(&format!("review apply in {app}: success={}, {} ms", applied.is_ok(), started.elapsed().as_millis()));
            if let Err(why) = applied {
                log(&format!("review: could not apply the accepted text in {app}: {why}"));
                let anchor = match &source {
                    Source::Field(f) | Source::Selection(f) => f.rect,
                    Source::Clipboard { hwnd, .. } | Source::Typed { hwnd, .. } => typed_anchor(*hwnd),
                };
                tell("Your change was not applied", &format!("{why} Click the badge to try again."), anchor);
                return;
            }
            // The new sentences are the model's own proofreading, or what the
            // user chose from it: don't check them again (and reload) at once.
            let fresh: Vec<&str> = text::split_sentences(&final_text).into_iter().map(|s| &final_text[s.range]).filter(|s| !original.contains(s)).collect();
            self.engine.seed_clean(&CheckRequest { app, title, ..Default::default() }, &fresh.join("\n"));
        }
        // Refresh the badge for the field we just edited.
        if let Source::Field(f) | Source::Selection(f) = &source
            && let Some(now) = self.uia.read_focused().filter(|n| self.uia.same_element(&n.element, &f.element))
        {
            let req = field_request(&now, false);
            self.check_and_draw(now, req);
        }
        if let Source::Typed { hwnd, .. } = &source
            && let Some(text) = input::typed_text(*hwnd)
        {
            let r = self.check(&CheckRequest { text: text.clone(), app: app_of(*hwnd), only_complete: true, ..Default::default() });
            badge::show(state_for(&r), typed_anchor(*hwnd));
            self.last = Some((Source::Typed { hwnd: *hwnd, text }, r));
        }
    }

    /// Writes accepted changes back: sentence by sentence through UI
    /// Automation when possible (keeps formatting elsewhere in the document),
    /// otherwise by pasting over the selection or the whole field.
    /// An error says, for the user, what went wrong.
    fn apply(&self, source: &Source, original: &str, final_text: &str) -> Result<(), String> {
        if original == final_text {
            return Ok(());
        }
        input::wait_for_modifiers_released();
        let unexpected = "Part of the text changed in an unexpected way, so OpenProof stopped. Check the text.";
        match source {
            Source::Field(f) => {
                let app = app_name(&f.process);
                if !input::restore_focus(f.hwnd) {
                    return Err(format!("OpenProof could not bring {app} back to the front, so nothing was changed."));
                }
                self.uia.focus(&f.element);
                if !input::restore_keyboard_focus(f.hwnd, f.keyboard_hwnd) {
                    log("review: focus changed; leaving the field untouched");
                    return Err(format!("The cursor is no longer in {app}'s text box, so nothing was changed."));
                }
                match self.read_same(&f.element) {
                    None => {
                        log("review: the field can no longer be read; leaving it untouched");
                        return Err(format!("OpenProof can no longer read {app}'s text box, so nothing was changed."));
                    }
                    Some(now) if now.text != original => {
                        log("review: draft changed; leaving the field untouched");
                        return Err("The text changed while the review was open, so nothing was changed.".into());
                    }
                    Some(_) => {}
                }
                if f.process == "whatsapp.root" {
                    return self.apply_whatsapp(f, original, final_text);
                }
                if f.text_pattern {
                    let blocks = changed_blocks(original, final_text);
                    let caret = self.uia.caret_offset(&f.element);
                    let mut done = 0;
                    let mut failed = String::new();
                    for (old, new) in &blocks {
                        // Re-read: earlier replacements shift the text.
                        let Some(current) = self.read_same(&f.element).map(|n| n.text) else {
                            return Err(if done == 0 {
                                format!("OpenProof can no longer read {app}'s text box, so nothing was changed.")
                            } else {
                                format!("OpenProof lost {app}'s text box after {done} of {} changes. Check the text.", blocks.len())
                            });
                        };
                        let result = match current.find(old.as_str()) {
                            Some(at) => self.replace_in_field(f, &current, at, old, new),
                            None => Err("A sentence to change is no longer there.".into()),
                        };
                        match result {
                            Ok(_) => done += 1,
                            Err(e) => {
                                log(&format!("select failed in {}: {e}", f.process));
                                failed = e;
                                break;
                            }
                        }
                    }
                    if done == blocks.len() {
                        // Put the caret back where the user left it, not after the last paste.
                        if let Some(c) = caret {
                            self.uia.set_caret(&f.element, moved_caret(original, final_text, c));
                        }
                        log(&format!("applied {done} sentence(s) in {} via selection", f.process));
                        return if self.read_same(&f.element).is_some_and(|now| now.text == final_text) {
                            Ok(())
                        } else {
                            Err(format!("The changes were made, but the text in {app} is not exactly as expected. Check it."))
                        };
                    }
                    if done > 0 {
                        // Partly applied; don't risk replacing the whole field.
                        return Err(format!("Only {done} of {} changes were made. Then: {failed} Check the text.", blocks.len()));
                    }
                }
                // WebView2 can return success from SetValue without editing.
                // A failed replacement may still have changed part of the
                // field. Never overwrite that (or intervening user typing).
                if self.read_same(&f.element).is_none_or(|now| now.text != original) {
                    return Err(unexpected.into());
                }
                if self.uia.set_value(&f.element, final_text).is_ok()
                    && self.uia.wait_for_text(&f.element, original, final_text, 500).as_deref() == Some(final_text)
                {
                    log(&format!("applied in {} via verified SetValue", f.process));
                    return Ok(());
                }
                // Only retry if absolutely nothing changed, and Ctrl+A really
                // selected this draft (never a page or another field).
                if original.len() > 8000 {
                    return Err(format!("{app} did not accept the change, and the text is too long to replace in one go. Nothing was changed."));
                }
                if self.read_same(&f.element).is_none_or(|now| now.text != original) {
                    return Err(unexpected.into());
                }
                if !input::restore_keyboard_focus(f.hwnd, f.keyboard_hwnd) {
                    return Err(format!("The cursor is no longer in {app}'s text box, so nothing was changed."));
                }
                watchdog::WORKER.now(format!("changing the text in {app}: selecting all of it"));
                input::ctrl(VK_A);
                if input::copy_selection().as_deref() != Some(original) {
                    return Err(format!("{app} did not accept the change, and Ctrl+A did not select exactly this text. Nothing was changed."));
                }
                input::paste_verified(final_text, || {
                    self.uia.wait_for_text(&f.element, original, final_text, PASTE_SHOWS_MS).is_some_and(|now| super::uia::same_text(&now, final_text))
                })
                .map_err(|e| match e {
                    input::PasteError::Clipboard(e) => format!("The clipboard is busy ({e}), so nothing was changed."),
                    input::PasteError::Blocked => "Windows blocked the paste keystroke, so nothing was changed.".into(),
                    input::PasteError::NotShown => format!("OpenProof pasted the change, but {app} did not show it. Check the text."),
                })
            }
            Source::Selection(f) => {
                let app = app_name(&f.process);
                if !input::restore_focus(f.hwnd) {
                    return Err(format!("OpenProof could not bring {app} back to the front, so nothing was changed."));
                }
                self.uia.focus(&f.element);
                if !input::restore_keyboard_focus(f.hwnd, f.keyboard_hwnd) {
                    return Err(format!("The cursor is no longer in {app}'s text box, so nothing was changed."));
                }
                let Some(now) = self.read_same(&f.element) else {
                    return Err(format!("OpenProof can no longer read {app}'s text box, so nothing was changed."));
                };
                if f.process == "whatsapp.root" && super::uia::same_text(&now.text, original) {
                    return self.apply_whatsapp(f, original, final_text);
                }
                let Some(at) = now.text.find(original) else {
                    return Err("The selected text changed while the review was open, so nothing was changed.".into());
                };
                self.replace_in_field(f, &now.text, at, original, final_text).map(|_| ())
            }
            Source::Typed { hwnd, text } => {
                // The caret sits right after the typed text: select back from
                // the first changed sentence, make sure the selection is what
                // we expect, then paste the fix over it.
                let app = app_name(&app_of(*hwnd));
                if !input::restore_focus(*hwnd) {
                    return Err(format!("OpenProof could not bring {app} back to the front, so nothing was changed."));
                }
                std::thread::sleep(Duration::from_millis(80));
                let start = changed_tail_start(text, final_text);
                let (old_tail, new_tail) = (&text[start..], &final_text[start..]);
                input::select_back(old_tail.chars().count());
                std::thread::sleep(Duration::from_millis(60));
                let norm = |s: &str| s.replace("\r\n", "\n");
                match input::copy_selection() {
                    Some(sel) if norm(&sel) == norm(old_tail) => {
                        input::paste_text(new_tail).map_err(|e| format!("The clipboard is busy ({e}), so nothing was changed."))?;
                        input::set_typed_text(*hwnd, final_text);
                        log(&format!("applied {} chars in {} via typed text", old_tail.chars().count(), app_of(*hwnd)));
                        Ok(())
                    }
                    other => {
                        input::press(VK_RIGHT);
                        log(&format!(
                            "typed text did not match the field in {} (expected {} chars, selection {:?} chars); nothing changed",
                            app_of(*hwnd),
                            old_tail.chars().count(),
                            other.map(|s| s.chars().count())
                        ));
                        Err(format!("The text before the cursor in {app} is not what OpenProof expected, so nothing was changed. Put the cursor at the end of your text, then try again."))
                    }
                }
            }
            Source::Clipboard { hwnd, selected_all } => {
                let app = app_name(&app_of(*hwnd));
                if !input::restore_focus(*hwnd) {
                    return Err(format!("OpenProof could not bring {app} back to the front, so nothing was changed."));
                }
                if *selected_all {
                    input::ctrl(VK_A);
                    std::thread::sleep(Duration::from_millis(40));
                }
                if input::copy_selection().as_deref() != Some(original) {
                    return Err(format!("The selected text in {app} changed while the review was open, so nothing was changed."));
                }
                input::paste_text(final_text).map_err(|e| format!("The clipboard is busy ({e}), so nothing was changed."))
            }
        }
    }

    /// WhatsApp's composition WebView can report a UIA selection without
    /// routing keyboard input to it. Use the native selection and verify its
    /// contents before one whole-message paste, preserving all plain-text
    /// formatting and avoiding a separate timeout for every sentence.
    fn apply_whatsapp(&self, f: &Focused, original: &str, final_text: &str) -> Result<(), String> {
        let started = Instant::now();
        let mut why = String::new();
        for attempt in 0..2 {
            if attempt > 0 {
                self.uia.focus(&f.element);
                if !input::restore_keyboard_focus(f.hwnd, f.keyboard_hwnd) {
                    return Err("The cursor is no longer in WhatsApp's message box, so nothing was changed.".into());
                }
            }
            if super::uia::foreground_process().0 != f.hwnd {
                return Err("WhatsApp is no longer the window in front, so nothing was changed.".into());
            }
            watchdog::WORKER.now("applying your change in WhatsApp: selecting the message");
            input::ctrl(VK_A);
            match input::copy_selection() {
                None => why = "nothing was copied".into(),
                Some(selected) => match whatsapp_replacement(original, &selected, final_text) {
                    None => why = format!("{} characters were selected, the draft has {}", selected.chars().count(), original.chars().count()),
                    Some(replacement) => {
                        let selected_ms = started.elapsed().as_millis();
                        watchdog::WORKER.now("applying your change in WhatsApp: pasting");
                        let result = input::paste_verified(&replacement, || {
                            self.uia.wait_for_text(&f.element, original, final_text, 1500)
                                .is_some_and(|now| super::uia::same_text(&now, final_text))
                        });
                        log(&format!("WhatsApp native apply: selection={selected_ms} ms, total={} ms, result={result:?}", started.elapsed().as_millis()));
                        return result.map_err(|e| match e {
                            input::PasteError::Clipboard(e) => format!("The clipboard is busy ({e}), so nothing was changed."),
                            input::PasteError::Blocked => "Windows blocked the paste keystroke, so nothing was changed.".into(),
                            input::PasteError::NotShown => "OpenProof pasted the change, but WhatsApp did not show it within 1.5 seconds. Check the message.".into(),
                        });
                    }
                },
            }
        }
        log(&format!("WhatsApp native selection did not match the draft after {} ms ({why}); no paste", started.elapsed().as_millis()));
        Err("OpenProof could not select the whole message in WhatsApp, so nothing was changed. Click in the message, then try again.".into())
    }
}

/// WhatsApp's UIA text collapses consecutive paragraph breaks, whereas
/// Ctrl+C preserves them. Match every non-newline character exactly and
/// carry the clipboard's separators into the corrected text. Never just
/// trim/collapse whitespace and paste the UIA draft: that loses blank lines.
fn whatsapp_replacement(original: &str, selected: &str, corrected: &str) -> Option<String> {
    fn parts(s: &str) -> (Vec<&str>, Vec<&str>) {
        let (mut lines, mut breaks) = (Vec::new(), Vec::new());
        let mut rest = s;
        while let Some(at) = rest.find('\n') {
            lines.push(&rest[..at]);
            rest = &rest[at..];
            let len = rest.bytes().take_while(|b| *b == b'\n').count();
            breaks.push(&rest[..len]);
            rest = &rest[len..];
        }
        lines.push(rest);
        (lines, breaks)
    }
    let original = original.replace("\r\n", "\n");
    let selected = selected.replace("\r\n", "\n");
    let corrected = corrected.replace("\r\n", "\n");
    let (before, _) = parts(&original);
    let (actual, separators) = parts(&selected);
    let (after, _) = parts(&corrected);
    if before != actual || before.len() != after.len() { return None; }
    let mut result = String::new();
    for (i, line) in after.iter().enumerate() {
        result.push_str(line);
        if let Some(separator) = separators.get(i) { result.push_str(separator); }
    }
    Some(result)
}

/// Opening a review never waits for the model. The panel requests the
/// complete proofread asynchronously and displays cached fixes meanwhile.
fn review_request(text: String, app: &str, title: &str) -> CheckRequest {
    CheckRequest { text, app: app.into(), title: title.into(), model_budget: Some(0), ..Default::default() }
}

/// Appends a line to logs/openproof.log (kept under 1 MB).
pub(super) fn log(line: &str) {
    use std::io::Write;
    let path = Paths::discover().logs().join("openproof.log");
    let _ = std::fs::create_dir_all(Paths::discover().logs());
    if std::fs::metadata(&path).map(|m| m.len() > 1_000_000).unwrap_or(false) {
        let _ = std::fs::remove_file(&path);
    }
    if let Ok(mut f) = std::fs::OpenOptions::new().create(true).append(true).open(&path) {
        let _ = writeln!(f, "{} {line}", input::now_ms());
    }
}

/// Tells the user why something did not work: the "!" badge, a short
/// message beside it (shown again when the mouse is on the badge), and a
/// line in the log.
fn tell(title: &str, body: &str, anchor: RECT) {
    log(&format!("told the user: {title}: {body}"));
    badge::show(BadgeState::Error, anchor);
    notice::show(title, body, badge::screen_rect().unwrap_or(anchor));
}

/// An app's name as people know it, from its process name.
fn app_name(process: &str) -> String {
    let known = [
        ("whatsapp.root", "WhatsApp"),
        ("whatsapp", "WhatsApp"),
        ("chrome", "Chrome"),
        ("msedge", "Edge"),
        ("firefox", "Firefox"),
        ("slack", "Slack"),
        ("winword", "Word"),
        ("outlook", "Outlook"),
        ("olk", "Outlook"),
        ("onenote", "OneNote"),
        ("ms-teams", "Teams"),
        ("notepad", "Notepad"),
        ("t3 code (nightly)", "T3 Code"),
        ("t3 code", "T3 Code"),
    ];
    if let Some((_, name)) = known.iter().find(|(p, _)| *p == process) {
        return name.to_string();
    }
    let mut chars = process.chars();
    match chars.next() {
        Some(c) => c.to_uppercase().chain(chars).collect(),
        None => "the app".into(),
    }
}

fn state_for(r: &CheckResult) -> BadgeState {
    let n = r.suggestions.len();
    if r.model_error.is_some() && n == 0 {
        BadgeState::Error
    } else if n == 0 {
        BadgeState::Clean
    } else {
        BadgeState::Issues(n)
    }
}

/// Groups the differences between `original` and `final_text` into whole
/// sentences: (old sentence text, new sentence text).
pub fn changed_blocks(original: &str, final_text: &str) -> Vec<(String, String)> {
    let edits = diff::word_edits(original, final_text);
    let sentences = text::split_sentences(original);
    let mut blocks: Vec<std::ops::Range<usize>> = Vec::new();
    for e in &edits {
        let start = sentences.iter().find(|s| s.range.end >= e.range.start).map_or(e.range.start, |s| s.range.start.min(e.range.start));
        let end = sentences.iter().rev().find(|s| s.range.start <= e.range.end).map_or(e.range.end, |s| s.range.end.max(e.range.end));
        match blocks.last_mut() {
            Some(b) if start <= b.end => b.end = b.end.max(end),
            _ => blocks.push(start..end),
        }
    }
    blocks
        .into_iter()
        .map(|b| {
            let inside: Vec<diff::Edit> = edits
                .iter()
                .filter(|e| e.range.start >= b.start && e.range.end <= b.end)
                .map(|e| diff::Edit { range: e.range.start - b.start..e.range.end - b.start, replacement: e.replacement.clone() })
                .collect();
            let old = original[b.clone()].to_string();
            let new = diff::apply_edits(&old, &inside);
            (old, new)
        })
        .collect()
}

/// The parts of two texts that differ, with a little of what is around them
/// (for the log).
fn difference(a: &str, b: &str) -> (String, String) {
    let (a, b): (Vec<char>, Vec<char>) = (a.chars().collect(), b.chars().collect());
    let prefix = a.iter().zip(&b).take_while(|(x, y)| x == y).count();
    let suffix = a[prefix..].iter().rev().zip(b[prefix..].iter().rev()).take_while(|(x, y)| x == y).count();
    let part = |t: &[char]| t[prefix.saturating_sub(20)..(t.len() - suffix + 20).min(t.len())].iter().take(300).collect();
    (part(&a), part(&b))
}

/// Where a caret at UTF-16 offset `caret` in `original` belongs in
/// `final_text`: the same place before the changes, shifted after them,
/// and at the end of the changed stretch when it was inside it.
fn moved_caret(original: &str, final_text: &str, caret: usize) -> usize {
    let (a, b): (Vec<u16>, Vec<u16>) = (original.encode_utf16().collect(), final_text.encode_utf16().collect());
    let prefix = a.iter().zip(&b).take_while(|(x, y)| x == y).count();
    let suffix = a[prefix..].iter().rev().zip(b[prefix..].iter().rev()).take_while(|(x, y)| x == y).count();
    if caret <= prefix {
        caret
    } else if caret >= a.len() - suffix {
        (caret + b.len()).saturating_sub(a.len()).min(b.len())
    } else {
        b.len() - suffix
    }
}

/// The suggestion a card shows, found again in `text` by its sentence
/// (the card keeps the words either side of the change).
fn suggestion_from_card(card: &CardData, text: &str) -> Option<Suggestion> {
    if card.chunk {
        return None;
    }
    let sentence = format!("{}{}{}", card.before, card.original, card.after);
    let at = text.find(&sentence)?;
    let start = at + card.before.len();
    Some(Suggestion::new(text, start..start + card.original.len(), vec![card.replacement.clone()], String::new(), card.category, openproof_core::Source::Model))
}

/// Where `range` of `old` (a sentence) is in `now`, the field's text since:
/// the same place if it is still there, else its nearest copy. `None` once
/// the sentence itself has changed.
fn locate(old: &str, now: &str, range: std::ops::Range<usize>) -> Option<usize> {
    let needle = &old[range.clone()];
    if now.get(range.clone()) == Some(needle) {
        return Some(range.start);
    }
    now.match_indices(needle).map(|(i, _)| i).min_by_key(|i| i.abs_diff(range.start))
}

/// A short or empty mistake ("a", a missing comma) grown to whole words,
/// and then by a word either side (within `bounds`) until it holds a few
/// letters, so it can be found in the field by its text. Longer ones stay
/// as they are (pasting over neighbours could lose their formatting).
fn widen(text: &str, range: std::ops::Range<usize>, bounds: std::ops::Range<usize>) -> std::ops::Range<usize> {
    if text[range.clone()].trim().chars().count() >= 3 {
        return range;
    }
    let (mut s, mut e) = (range.start, range.end);
    let back = |mut i: usize, ws: bool| {
        while i > bounds.start && text[..i].chars().next_back().is_some_and(|c| c.is_whitespace() == ws) {
            i -= text[..i].chars().next_back().unwrap().len_utf8();
        }
        i
    };
    let fwd = |mut i: usize, ws: bool| {
        while i < bounds.end && text[i..].chars().next().is_some_and(|c| c.is_whitespace() == ws) {
            i += text[i..].chars().next().unwrap().len_utf8();
        }
        i
    };
    // Whole words first.
    s = back(s, false);
    e = fwd(e, false);
    while text[s..e].trim().chars().count() < 8 && (s > bounds.start || e < bounds.end) {
        s = back(back(s, true), false);
        e = fwd(fwd(e, true), false);
    }
    s..e
}

/// Byte offset where the sentence containing the first change starts.
/// `original` and `final_text` are identical before it.
fn changed_tail_start(original: &str, final_text: &str) -> usize {
    let first_diff = original
        .char_indices()
        .zip(final_text.chars())
        .find(|((_, a), b)| a != b)
        .map_or(original.len().min(final_text.len()), |((i, _), _)| i);
    let start = text::split_sentences(original)
        .into_iter()
        .find(|s| s.range.start <= first_diff && first_diff <= s.range.end)
        .map_or(first_diff, |s| s.range.start.min(first_diff));
    // Never split a character in either string.
    (0..=start).rev().find(|&i| original.is_char_boundary(i) && final_text.is_char_boundary(i)).unwrap_or(0)
}

fn app_of(hwnd: HWND) -> String {
    super::uia::process_of(hwnd)
}

/// Where the badge goes for typed text: just after the caret if the app
/// reports one, otherwise the window's bottom-right corner.
fn typed_anchor(hwnd: HWND) -> RECT {
    let dpi = unsafe { GetDpiForWindow(hwnd) }.max(96) as i32;
    let (size, margin) = (22 * dpi / 96, 6 * dpi / 96);
    if let Some(c) = super::uia::caret_rect(hwnd) {
        let mid = (c.top + c.bottom) / 2;
        return RECT { left: c.left, top: mid - size, right: c.right + 8 * dpi / 96 + size + margin, bottom: mid + size / 2 + margin };
    }
    let mut r = RECT::default();
    unsafe {
        let _ = GetWindowRect(hwnd, &mut r);
    }
    r
}

fn cursor_rect() -> RECT {
    let mut p = windows::Win32::Foundation::POINT::default();
    unsafe {
        let _ = GetCursorPos(&mut p);
    }
    RECT { left: p.x - 40, top: p.y - 40, right: p.x + 40, bottom: p.y + 40 }
}

/// Places the review panel next to the field, inside the monitor, in
/// logical points.
fn review_position(anchor: RECT, width: f32, height: f32) -> Option<[f32; 2]> {
    unsafe {
        let mon = MonitorFromRect(&anchor, MONITOR_DEFAULTTONEAREST);
        let mut info = MONITORINFO { cbSize: std::mem::size_of::<MONITORINFO>() as u32, ..Default::default() };
        if !GetMonitorInfoW(mon, &mut info).as_bool() {
            return None;
        }
        let (mut dx, mut dy) = (96u32, 96u32);
        let _ = GetDpiForMonitor(mon, MDT_EFFECTIVE_DPI, &mut dx, &mut dy);
        let scale = dx as f32 / 96.0;
        let wa = info.rcWork;
        let (w, h) = ((width * scale) as i32, (height * scale) as i32);
        let mut x = anchor.right - w;
        let mut y = anchor.bottom + (4.0 * scale) as i32;
        if y + h > wa.bottom {
            y = anchor.top - h - (4.0 * scale) as i32;
        }
        if y < wa.top {
            y = wa.bottom - h; // field fills the screen: sit at its bottom edge
        }
        x = x.clamp(wa.left, (wa.right - w).max(wa.left));
        y = y.clamp(wa.top, (wa.bottom - h).max(wa.top));
        Some([x as f32 / scale, y as f32 / scale])
    }
}

/// A blue rounded square with a white tick, drawn in code.
fn tray_icon_image() -> Icon {
    const S: usize = 32;
    let mut rgba = vec![0u8; S * S * 4];
    let tick = |x: f32, y: f32| -> f32 {
        // Distance to the two strokes of a tick.
        let seg = |ax: f32, ay: f32, bx: f32, by: f32| {
            let (vx, vy, wx, wy) = (bx - ax, by - ay, x - ax, y - ay);
            let t = ((wx * vx + wy * vy) / (vx * vx + vy * vy)).clamp(0.0, 1.0);
            ((wx - t * vx).powi(2) + (wy - t * vy).powi(2)).sqrt()
        };
        seg(9.0, 16.5, 14.0, 21.5).min(seg(14.0, 21.5, 23.5, 10.5))
    };
    for y in 0..S {
        for x in 0..S {
            let (fx, fy) = (x as f32 + 0.5, y as f32 + 0.5);
            // Rounded square, radius 8.
            let (cx, cy) = (fx.clamp(8.0, 24.0), fy.clamp(8.0, 24.0));
            let d = ((fx - cx).powi(2) + (fy - cy).powi(2)).sqrt();
            let a = (8.5 - d).clamp(0.0, 1.0);
            let t = (2.4 - tick(fx, fy)).clamp(0.0, 1.0);
            let mix = |bg: f32| (bg * (1.0 - t) + 255.0 * t) as u8;
            let i = (y * S + x) * 4;
            rgba[i] = mix(10.0);
            rgba[i + 1] = mix(132.0);
            rgba[i + 2] = mix(255.0);
            rgba[i + 3] = (a * 255.0) as u8;
        }
    }
    Icon::from_rgba(rgba, S as u32, S as u32).expect("tray icon")
}

#[cfg(test)]
mod tests {
    use super::{changed_blocks, changed_tail_start};

    #[test]
    fn messages_name_apps_as_people_know_them() {
        assert_eq!(super::app_name("whatsapp.root"), "WhatsApp");
        assert_eq!(super::app_name("t3 code (nightly)"), "T3 Code");
        assert_eq!(super::app_name("signal"), "Signal");
        assert_eq!(super::app_name(""), "the app");
    }

    #[test]
    fn whatsapp_apply_preserves_blank_paragraphs_from_native_selection() {
        let original = "I recieved teh report yesterday.\nWe recieved teh photos today.";
        let selected = "I recieved teh report yesterday.\r\n\r\nWe recieved teh photos today.";
        let corrected = "I received the report yesterday.\nWe received the photos today.";
        assert_eq!(super::whatsapp_replacement(original, selected, corrected).as_deref(),
            Some("I received the report yesterday.\n\nWe received the photos today."));
        assert_eq!(super::whatsapp_replacement(original, original, corrected).as_deref(), Some(corrected));
    }

    #[test]
    fn whatsapp_apply_rejects_changed_words_spaces_and_paragraph_boundaries() {
        for changed in ["Hello!\n\nNext.", "Hello. \n\nNext.", "Hello. Next.", "Hello.\n\nNext.\n"] {
            assert_eq!(super::whatsapp_replacement("Hello.\nNext.", changed, "Hi.\nNext."), None);
        }
        assert_eq!(super::whatsapp_replacement("Hello.\nNext.", "Hello.\n\nNext.", "Hi. Next."), None);
    }

    #[test]
    fn opening_review_never_calls_model_for_uncached_text() {
        use openproof_core::{Engine, config::{Config, Paths}, llm::Llm};
        use std::sync::Arc;
        struct NoCalls;
        impl Llm for NoCalls {
            fn complete(&self, _: &str, _: &str, _: u32) -> Result<String, String> {
                panic!("opening the review must not wait for a model call");
            }
            fn describe(&self) -> String { "no calls".into() }
        }
        let dir = std::env::temp_dir().join(format!("openproof-review-cache-{}", std::process::id()));
        let engine = Engine::with_llm(Config::default(), Paths { root: dir.clone() }, Some(Arc::new(NoCalls)));
        let req = super::review_request("I saw teh cat today. And teh dog.".into(), "whatsapp.root", "WhatsApp");
        let result = engine.check(&req);
        assert_eq!(result.text, req.text);
        assert!(result.suggestions.is_empty());
        assert!(engine.needs_model(&req), "the panel still needs to finish checking");
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn typed_tail_starts_at_the_changed_sentence() {
        let o = "All good here. i has a apple";
        let f = "All good here. I have an apple.";
        let start = changed_tail_start(o, f);
        assert_eq!(&o[start..], "i has a apple");
        assert_eq!(&f[start..], "I have an apple.");
        assert_eq!(changed_tail_start("caf\u{e9} ok", "caf\u{e9} OK"), 0);
    }

    #[test]
    fn caret_follows_the_text_around_changes() {
        use super::moved_caret;
        let (o, f) = ("Hi teh cat. Bye", "Hi the big cat. Bye");
        assert_eq!(moved_caret(o, f, 2), 2); // before the change
        assert_eq!(moved_caret(o, f, 15), 19); // at the end, after it
        assert_eq!(moved_caret(o, f, 5), 10); // inside: the end of the change
    }

    #[test]
    fn short_fixes_are_found_by_their_neighbours() {
        use super::widen;
        let t = "Hi Sam. Of course we can meet a day later.";
        let all = 8..t.len();
        // A missing comma after "course": grown to whole words around it.
        let at = t.find(" we").unwrap();
        assert_eq!(&t[widen(t, at..at, all.clone())], "Of course we");
        // "a" is short too; a real word stays as it is.
        let a = t.find(" a ").unwrap() + 1;
        assert_eq!(&t[widen(t, a..a + 1, all.clone())], "meet a day");
        let m = t.find("meet").unwrap();
        assert_eq!(widen(t, m..m + 4, all.clone()), m..m + 4);
        // Never past the sentence.
        assert_eq!(&t[widen(t, 8..8, 8..10)], "Of");
    }

    #[test]
    fn finds_a_sentence_again_after_edits_elsewhere() {
        use super::locate;
        let old = "Hi there. I has a apple. Bye.";
        let r = 10..24; // "I has a apple."
        assert_eq!(locate(old, old, r.clone()), Some(10));
        assert_eq!(locate(old, "Hi there, Sam. I has a apple. Bye.", r.clone()), Some(15));
        assert_eq!(locate(old, "Hi there. I have a apple. Bye.", r.clone()), None);
        // Two copies: the one nearest where it was.
        assert_eq!(locate("I has a apple. I has a apple.", "Yo. I has a apple. I has a apple.", 15..29), Some(19));
    }

    #[test]
    fn groups_changes_by_sentence() {
        let o = "Hello there. I has a apple. This is fine.\nTheir going home.";
        let f = "Hello there. I have an apple. This is fine.\nThey're going home.";
        assert_eq!(
            changed_blocks(o, f),
            vec![("I has a apple.".to_string(), "I have an apple.".to_string()), ("Their going home.".to_string(), "They're going home.".to_string())]
        );
    }
}
