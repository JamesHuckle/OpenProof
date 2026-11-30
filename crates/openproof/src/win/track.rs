//! Keeps the badge and underlines on the field while the page scrolls or
//! the window moves. Runs on its own thread with its own UI Automation
//! client, so it never waits for a check in progress.
//!
//! Each mistake's text range is found once per check result (the slow
//! part). While the field scrolls only one range is measured each tick and
//! every underline moves by the same amount; once scrolling stops, all of
//! them are measured once more to pick up anything that came into view.

use std::collections::{HashMap, VecDeque};
use std::sync::Arc;
use std::time::{Duration, Instant};

use windows::Win32::Foundation::RECT;
use windows::Win32::UI::Accessibility::{IUIAutomationElement, IUIAutomationTextRange};

use super::badge::{self, BadgeState};
use super::uia::Uia;
use super::underline::{self, Mark, Spot, Tracked};
use super::watchdog;

/// How often the badge and underlines follow their field (about 30 times a second).
const EVERY: Duration = Duration::from_millis(33);
/// Re-measure every underline this long after the text stops moving.
const SETTLE: Duration = Duration::from_millis(200);
/// With nothing on screen to follow, re-measure everything this often.
const NO_ANCHOR_EVERY: Duration = Duration::from_millis(150);
/// Log how long finding the marks took when it was longer than this.
const SLOW: Duration = Duration::from_millis(1000);
/// Look for words that were not found again after this long.
const FIND_AGAIN: Duration = Duration::from_secs(2);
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
    /// When the ranges were looked up.
    found: Instant,
}

impl Followed {
    /// Finds every mistake's range. Ranges move with the text as it is
    /// edited, so those of `before` are kept where they still hold their
    /// words; the rest are found from the nearest one before them, so a long
    /// document is walked through once, not once for every mistake.
    fn new(uia: &Uia, el: &IUIAutomationElement, tracked: Arc<Tracked>, before: Option<Followed>) -> Self {
        let begun = Instant::now();
        let mut known: HashMap<String, VecDeque<IUIAutomationTextRange>> = HashMap::new();
        for (spot, range) in before.iter().flat_map(|f| f.tracked.spots.iter().zip(&f.ranges)) {
            if let Some(range) = range {
                known.entry(spot.card.id.clone()).or_default().push_back(range.clone());
            }
        }
        let document = uia.document(el);
        // The last range found, and the offset it starts at.
        let mut at = document.clone().map(|d| (d, 0));
        let mut ranges = Vec::with_capacity(tracked.spots.len());
        for spot in &tracked.spots {
            watchdog::TRACKER.beat();
            let kept = known.get_mut(&spot.card.id).and_then(VecDeque::pop_front).filter(|r| holds(uia, r, spot));
            let range = kept.or_else(|| {
                let (from, offset) = at.as_ref()?;
                let (from, skip) = match spot.start_utf16.checked_sub(*offset) {
                    Some(skip) => (from, skip),
                    None => (document.as_ref()?, spot.start_utf16), // marks can overlap
                };
                uia.range_after(from, skip, spot.end_utf16 - spot.start_utf16, &spot.original)
                    .or_else(|| uia.find_after(document.as_ref()?, from, &spot.original))
            });
            if let Some(range) = &range {
                at = Some((range.clone(), spot.start_utf16));
            }
            ranges.push(range);
        }
        let took = begun.elapsed();
        let mut f = Self { tracked, ranges, rects: Vec::new(), moved: None, measured: Instant::now(), found: Instant::now() };
        f.measure_all(uia);
        if begun.elapsed() > SLOW {
            super::app::log(&format!("tracker: finding {} marks took {} ms, measuring them {} ms", f.ranges.len(), took.as_millis(), (begun.elapsed() - took).as_millis()));
        }
        f
    }

    fn measure_all(&mut self, uia: &Uia) {
        let measure = |r: &Option<IUIAutomationTextRange>| {
            watchdog::TRACKER.beat();
            r.as_ref().map(|r| uia.range_rects(r)).unwrap_or_default()
        };
        self.rects = self.ranges.iter().map(measure).collect();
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
            if !holds(uia, range, spot) {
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

/// Whether a mistake's range still holds its words.
fn holds(uia: &Uia, range: &IUIAutomationTextRange, spot: &Spot) -> bool {
    uia.range_text(range).is_some_and(|now| now.trim() == spot.original.trim())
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
            // A word can be missed while the app is still taking in an edit:
            // look for it again once typing stops.
            Some(f) if f.tracked.generation == tracked.generation && (typing || f.found.elapsed() < FIND_AGAIN || f.ranges.iter().all(Option::is_some)) => {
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
            _ => {
                let before = self.followed.take().filter(|f| f.tracked.field == tracked.field);
                self.followed.insert(Followed::new(uia, &el, tracked, before))
            }
        };
        underline::set_tracked(f.tracked.generation, f.marks(visible));
    }
}
