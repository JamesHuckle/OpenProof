//! Keeps the badge and underlines on the field while the page scrolls or
//! the window moves. Runs on its own thread with its own UI Automation
//! client, so it never waits for a check in progress.

use std::time::Duration;

use windows::Win32::Foundation::RECT;
use windows::Win32::UI::Accessibility::IUIAutomationElement;

use super::badge::{self, BadgeState};
use super::uia::Uia;
use super::underline;

/// How often the badge follows its field (about 20 times a second).
const EVERY: Duration = Duration::from_millis(50);

pub fn run() {
    let Ok(uia) = Uia::new() else { return };
    // The followed field and the containers that clip it, looked up once.
    let mut chain: Option<(Vec<i32>, Vec<IUIAutomationElement>)> = None;
    let mut last: Option<Option<RECT>> = None;
    loop {
        std::thread::sleep(EVERY);
        let Some(id) = badge::following() else {
            chain = None;
            last = None;
            continue;
        };
        if badge::current() == BadgeState::Hidden {
            last = None;
            continue;
        }
        let Some(el) = uia.focused_element() else { continue };
        if uia.runtime_id(&el) != id {
            continue; // focus moved on; the worker hides the badge
        }
        if chain.as_ref().is_none_or(|(cid, _)| *cid != id) {
            chain = Some((id.clone(), uia.clip_chain(&el)));
            last = None;
        }
        let visible = uia.visible_rect(&el, &chain.as_ref().unwrap().1);
        if last != Some(visible) {
            if last.is_some() {
                // Underlines are redrawn in place by the worker shortly.
                underline::hide();
            }
            badge::move_to(visible);
            last = Some(visible);
        }
    }
}
