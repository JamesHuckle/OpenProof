//! Keeps the badge and underlines on the field while the page scrolls or
//! the window moves. Runs on its own thread with its own UI Automation
//! client, so it never waits for a check in progress.
//!
//! Each mistake's text range is found once per check result (the slow
//! part). While the field scrolls only one range is measured each tick and
//! every underline moves by the same amount; once scrolling stops, all of
//! them are measured once more to pick up anything that came into view.

use std::sync::Arc;
use std::time::{Duration, Instant};

use windows::Win32::Foundation::RECT;
use windows::Win32::UI::Accessibility::{IUIAutomationElement, IUIAutomationTextRange};

use super::badge::{self, BadgeState};
use super::uia::Uia;
use super::underline::{self, Mark, Tracked};
use super::watchdog;

/// How often the badge and underlines follow their field (about 30 times a second).
const EVERY: Duration = Duration::from_millis(33);
/// Re-measure every underline this long after the text stops moving.
const SETTLE: Duration = Duration::from_millis(200);
/// With nothing on screen to follow, re-measure everything this often.
const NO_ANCHOR_EVERY: Duration = Duration::from_millis(150);
/// For this long after a key press, check every tick that each underlined
/// word is still there, so an underline goes as soon as its word is
/// deleted or retyped instead of at the next check.
const WATCH_EDITS_MS: u64 = 3000;

/// The underlines being followed: each mistake's range and where it was last seen.
struct Followed {
    tracked: Arc<Tracked>,
    ranges: Vec<Option<IUIAutomationTextRange>>,
    rects: Vec<Vec<RECT>>,
    /// When the text last moved, until everything is re-measured.
    moved: Option<Instant>,
    measured: Instant,
}

impl Followed {
    fn new(uia: &Uia, el: &IUIAutomationElement, tracked: Arc<Tracked>) -> Self {
        let ranges = tracked.spots.iter().map(|s| uia.range_at(el, s.start_utf16, s.end_utf16, &s.original)).collect();
        let mut f = Self { tracked, ranges, rects: Vec::new(), moved: None, measured: Instant::now() };
        f.measure_all(uia);
        f
    }

    fn measure_all(&mut self, uia: &Uia) {
        self.rects = self.ranges.iter().map(|r| r.as_ref().map(|r| uia.range_rects(r)).unwrap_or_default()).collect();
        self.measured = Instant::now();
    }

    /// Follows a scroll by measuring one range. False when no range can
    /// serve as the anchor (all scrolled out of reach, or one changed shape).
    fn follow(&mut self, uia: &Uia) -> bool {
        let Some(i) = (0..self.ranges.len()).find(|&i| self.ranges[i].is_some() && !self.rects[i].is_empty()) else { return false };
        let now = uia.range_rects(self.ranges[i].as_ref().unwrap());
        let (Some(a), Some(b)) = (self.rects[i].first(), now.first()) else { return false };
        if now.len() != self.rects[i].len() || a.right - a.left != b.right - b.left || a.bottom - a.top != b.bottom - b.top {
            return false; // re-wrapped or clipped: measure everything
        }
        let (dx, dy) = (b.left - a.left, b.top - a.top);
        if dx != 0 || dy != 0 {
            for r in self.rects.iter_mut().flatten() {
                *r = RECT { left: r.left + dx, top: r.top + dy, right: r.right + dx, bottom: r.bottom + dy };
            }
            self.moved = Some(Instant::now());
        }
        true
    }

    /// Drops the underlines whose words have changed (deleted, retyped or
    /// fixed by hand). True if any went.
    fn drop_edited(&mut self, uia: &Uia) -> bool {
        let mut dropped = false;
        for (i, spot) in self.tracked.spots.iter().enumerate() {
            let Some(range) = &self.ranges[i] else { continue };
            if uia.range_text(range).is_none_or(|now| now.trim() != spot.original.trim()) {
                self.ranges[i] = None;
                self.rects[i].clear();
                dropped = true;
            }
        }
        dropped
    }

    /// The underlines inside the visible part of the field.
    fn marks(&self, visible: Option<RECT>) -> Vec<Mark> {
        let Some(v) = visible else { return Vec::new() };
        let inside = |r: &&RECT| r.left >= v.left - 2 && r.right <= v.right + 2 && r.top >= v.top - 2 && r.bottom <= v.bottom + 2;
        self.tracked
            .spots
            .iter()
            .zip(&self.rects)
            .filter_map(|(s, rects)| {
                let rects: Vec<RECT> = rects.iter().filter(inside).copied().collect();
                (!rects.is_empty()).then(|| Mark { rects, card: s.card.clone() })
            })
            .collect()
    }
}

/// What the tracker remembers between ticks.
#[derive(Default)]
struct State {
    /// The field and the containers that clip it, looked up once.
    chain: Option<(Vec<i32>, Vec<IUIAutomationElement>)>,
    last_badge: Option<Option<RECT>>,
    followed: Option<Followed>,
}

pub fn run() {
    let Ok(uia) = Uia::new() else { return };
    let mut state = State::default();
    loop {
        std::thread::sleep(EVERY);
        watchdog::TRACKER.beat();
        // A panic (logged by the app's hook) only costs this tick.
        if std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| state.step(&uia))).is_err() {
            state = State::default();
            std::thread::sleep(Duration::from_millis(500));
        }
    }
}

impl State {
    fn step(&mut self, uia: &Uia) {
        let tracked = underline::tracked().filter(|t| !t.spots.is_empty());
        let badge_id = badge::following().filter(|_| badge::current() != BadgeState::Hidden);
        if badge_id.is_none() {
            self.last_badge = None;
        }
        let Some(id) = tracked.as_ref().map(|t| t.field.clone()).or_else(|| badge_id.clone()) else {
            self.chain = None;
            self.followed = None;
            return;
        };
        let Some(el) = uia.focused_element() else { return };
        if uia.runtime_id(&el) != id {
            return; // focus moved on; the worker hides the badge and underlines
        }
        if self.chain.as_ref().is_none_or(|(cid, _)| *cid != id) {
            self.chain = Some((id.clone(), uia.clip_chain(&el)));
            self.last_badge = None;
        }
        let visible = uia.visible_rect(&el, &self.chain.as_ref().unwrap().1);
        if badge_id.as_ref() == Some(&id) && self.last_badge != Some(visible) {
            badge::move_to(visible);
            self.last_badge = Some(visible);
        }

        let Some(tracked) = tracked else {
            self.followed = None;
            return;
        };
        let typing = super::input::now_ms().saturating_sub(super::input::LAST_KEY_MS.load(std::sync::atomic::Ordering::Relaxed)) < WATCH_EDITS_MS;
        let f = match &mut self.followed {
            Some(f) if f.tracked.generation == tracked.generation => {
                if typing {
                    f.drop_edited(uia);
                }
                let anchored = f.follow(uia);
                let settled = f.moved.is_some_and(|t| t.elapsed() >= SETTLE);
                // Without an anchor, measure everything, but not on every tick.
                if settled || !anchored && f.measured.elapsed() >= NO_ANCHOR_EVERY {
                    f.measure_all(uia);
                    f.moved = None;
                }
                f
            }
            _ => self.followed.insert(Followed::new(uia, &el, tracked)),
        };
        underline::set_tracked(f.tracked.generation, f.marks(visible));
    }
}
