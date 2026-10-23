//! Keeps OpenProof running. The desktop app runs as a child of a small
//! supervisor process that starts it again if it crashes or freezes, and
//! the app's background threads report in, so a check that hangs (an app
//! that stops answering UI Automation, say) restarts OpenProof instead of
//! leaving it on screen doing nothing.

use std::collections::VecDeque;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::time::{Duration, Instant};

use super::input::now_ms;

/// Set in the app's environment by the supervisor.
const SUPERVISED: &str = "OPENPROOF_SUPERVISED";
/// The app quit because another copy is running: don't start it again.
pub const EXIT_ALREADY_RUNNING: i32 = 2;
/// The app found one of its threads stuck and wants a fresh start.
pub const EXIT_RESTART: i32 = 3;

/// A thread that has gone this long without reporting in is stuck.
const STUCK_MS: u64 = 45_000;
/// Model calls time out on their own, but a long text on the offline
/// model can take minutes.
const STUCK_IN_MODEL_MS: u64 = 10 * 60_000;
/// More restarts than this within `BURST` means something keeps failing:
/// wait longer before the next one.
const BURST_RESTARTS: usize = 5;
const BURST: Duration = Duration::from_secs(10 * 60);

pub struct Beat {
    name: &'static str,
    at: AtomicU64,
    in_model: AtomicBool,
}

impl Beat {
    const fn new(name: &'static str) -> Self {
        Self { name, at: AtomicU64::new(0), in_model: AtomicBool::new(false) }
    }

    /// The thread is alive and about to do something quick.
    pub fn beat(&self) {
        self.at.store(now_ms(), Ordering::Relaxed);
    }

    /// Runs a model call, which may legitimately take a while.
    pub fn in_model<T>(&self, f: impl FnOnce() -> T) -> T {
        struct Done<'a>(&'a Beat);
        impl Drop for Done<'_> {
            fn drop(&mut self) {
                self.0.in_model.store(false, Ordering::Relaxed);
                self.0.beat();
            }
        }
        self.beat();
        self.in_model.store(true, Ordering::Relaxed);
        let _done = Done(self);
        f()
    }

    /// How long the thread has been stuck, if it is.
    fn stuck_for(&self, now: u64) -> Option<u64> {
        let at = self.at.load(Ordering::Relaxed);
        let limit = if self.in_model.load(Ordering::Relaxed) { STUCK_IN_MODEL_MS } else { STUCK_MS };
        let quiet = now.saturating_sub(at);
        (at != 0 && quiet > limit).then_some(quiet)
    }
}

/// The worker: follows focus and runs checks.
pub static WORKER: Beat = Beat::new("checker");
/// The tracker: keeps the badge and underlines on their field.
pub static TRACKER: Beat = Beat::new("tracker");

/// Called by the UI thread about once a second. Returns why the app should
/// restart, if one of its threads is stuck.
pub struct Monitor {
    last: u64,
}

impl Monitor {
    pub fn new() -> Self {
        Self { last: now_ms() }
    }

    pub fn check(&mut self) -> Option<String> {
        let now = now_ms();
        // After sleep, hibernation or a clock change every thread looks
        // stuck: start counting again.
        if now < self.last || now - self.last > 5_000 {
            WORKER.beat();
            TRACKER.beat();
        }
        self.last = now;
        [&WORKER, &TRACKER].iter().find_map(|b| b.stuck_for(now).map(|ms| format!("the {} has not responded for {} s", b.name, ms / 1000)))
    }
}

/// Whether this process is the app under the supervisor.
pub fn supervised() -> bool {
    std::env::var_os(SUPERVISED).is_some()
}

/// Runs the desktop app as a child process and starts it again whenever
/// it stops other than by the user quitting it.
pub fn supervise(log: fn(&str)) -> Result<(), String> {
    let exe = std::env::current_exe().map_err(|e| e.to_string())?;
    let mut restarts: VecDeque<Instant> = VecDeque::new();
    loop {
        let started = Instant::now();
        let status = std::process::Command::new(&exe).env(SUPERVISED, "1").status().map_err(|e| format!("cannot start OpenProof: {e}"))?;
        match status.code() {
            Some(0) => return Ok(()),
            Some(EXIT_ALREADY_RUNNING) => return Err("OpenProof is already running (see the tray)".into()),
            code => log(&format!("OpenProof stopped (exit code {code:?}) after {} s; starting it again", started.elapsed().as_secs())),
        }
        restarts.push_back(Instant::now());
        while restarts.front().is_some_and(|t| t.elapsed() > BURST) {
            restarts.pop_front();
        }
        let wait = if restarts.len() > BURST_RESTARTS { Duration::from_secs(60) } else { Duration::from_secs(2) };
        std::thread::sleep(wait);
    }
}
