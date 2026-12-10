//! The windows OpenProof draws over other apps on macOS (the counterpart of
//! `win/badge.rs`): the badge at the corner of the field you type in. It
//! is a borderless, non-activating panel on every Space, so it never takes
//! focus from the app you type in.
//!
//! AppKit windows may only be touched on the main thread. Other threads
//! say what they want shown through the `PENDING` state here; a run-loop
//! timer on the main thread applies it about 30 times a second and also
//! watches the mouse for clicks on the badge.
//!
//! Positions are macOS global points with the origin at the top-left of
//! the main display, y down, as the Accessibility API reports them.

use std::cell::RefCell;
use std::ffi::c_void;
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Instant;

use core_foundation::date::CFAbsoluteTimeGetCurrent;
use core_foundation::runloop::{CFRunLoop, CFRunLoopTimer, CFRunLoopTimerRef, kCFRunLoopCommonModes};
use objc2::rc::Retained;
use objc2::runtime::AnyObject;
use objc2::{class, msg_send};
use objc2_foundation::{NSPoint, NSRect, NSSize, NSString};

pub use crate::live::BadgeState;

/// Set when the user clicks the badge (open the review); the app polls it.
pub static CLICKED: AtomicBool = AtomicBool::new(false);
/// Set when the badge is right-clicked (rephrase the whole text).
pub static RIGHT_CLICKED: AtomicBool = AtomicBool::new(false);

/// The badge's diameter, in points.
const SIZE: f64 = 16.0;
/// Gap between the badge and the field's bottom-right corner.
const MARGIN: f64 = 4.0;
/// Opacity while the mouse is elsewhere, so what is underneath shows through.
const RESTING_ALPHA: f64 = 0.6;
/// A green tick goes away by itself after this long.
const CLEAN_HIDE_SECS: f64 = 1.8;

/// What the badge should show, and on which field (its frame).
#[derive(Clone, Copy, PartialEq)]
struct Badge {
    state: BadgeState,
    field: [f64; 4],
}

static PENDING: Mutex<Option<Badge>> = Mutex::new(None);
static CURRENT: Mutex<BadgeState> = Mutex::new(BadgeState::Hidden);

/// Shows `state` at the bottom-right corner of `field` (its frame on
/// screen). Safe to call from any thread.
pub fn show(state: BadgeState, field: [f64; 4]) {
    *CURRENT.lock().unwrap() = state;
    *PENDING.lock().unwrap() = Some(Badge { state, field });
}

pub fn hide() {
    show(BadgeState::Hidden, [0.0; 4]);
}

pub fn current() -> BadgeState {
    *CURRENT.lock().unwrap()
}

/// The main-thread side: the panel and what it shows now.
struct Drawn {
    panel: Retained<AnyObject>,
    disc: Retained<AnyObject>,
    label: Retained<AnyObject>,
    badge: Option<Badge>,
    /// Where the badge is on screen (top-left origin), when shown.
    rect: Option<[f64; 4]>,
    shown_at: Instant,
    /// Mouse buttons down at the last tick, and whether they went down on the badge.
    buttons: usize,
    pressed_on_badge: bool,
    hover: bool,
}

thread_local! {
    static DRAWN: RefCell<Option<Drawn>> = const { RefCell::new(None) };
}

/// Creates the (hidden) badge and starts the main-thread timer that
/// draws it. Call on the main thread before the app runs.
pub fn create() {
    let panel = panel(true);
    unsafe {
        let content: Retained<AnyObject> = msg_send![&*panel, contentView];
        // The disc: a box filled with the badge colour, fully rounded.
        let disc: Retained<AnyObject> = msg_send![msg_send![class!(NSBox), alloc], initWithFrame: rect(0.0, 0.0, SIZE, SIZE)];
        let _: () = msg_send![&*disc, setBoxType: 4usize]; // NSBoxCustom
        let _: () = msg_send![&*disc, setBorderWidth: 0.0f64];
        let _: () = msg_send![&*disc, setCornerRadius: SIZE / 2.0];
        let _: () = msg_send![&*disc, setTitlePosition: 0usize]; // NSNoTitle
        let _: () = msg_send![&*content, addSubview: &*disc];
        let label: Retained<AnyObject> = msg_send![class!(NSTextField), labelWithString: &*NSString::from_str("")];
        let white: Retained<AnyObject> = msg_send![class!(NSColor), whiteColor];
        let _: () = msg_send![&*label, setTextColor: &*white];
        let font: Retained<AnyObject> = msg_send![class!(NSFont), boldSystemFontOfSize: 10.0f64];
        let _: () = msg_send![&*label, setFont: &*font];
        let _: () = msg_send![&*label, setAlignment: 2isize]; // NSTextAlignmentCenter (macOS)
        let _: () = msg_send![&*label, setFrame: rect(0.0, 1.5, SIZE, 13.0)];
        let _: () = msg_send![&*content, addSubview: &*label];
        DRAWN.with(|d| {
            *d.borrow_mut() = Some(Drawn { panel, disc, label, badge: None, rect: None, shown_at: Instant::now(), buttons: 0, pressed_on_badge: false, hover: false })
        });
    }
    every_frame(|| DRAWN.with(|d| d.borrow_mut().as_mut().map(Drawn::tick)).unwrap_or_default());
}

/// Functions the main thread runs about 30 times a second.
static EVERY_FRAME: Mutex<Vec<fn()>> = Mutex::new(Vec::new());

/// Runs `f` on the main thread about 30 times a second, for the life of
/// the app. Call on the main thread, with its run loop about to run.
pub fn every_frame(f: fn()) {
    let mut list = EVERY_FRAME.lock().unwrap();
    if list.is_empty() {
        let timer = CFRunLoopTimer::new(unsafe { CFAbsoluteTimeGetCurrent() }, 1.0 / 30.0, 0, 0, tick, std::ptr::null_mut());
        CFRunLoop::get_main().add_timer(&timer, unsafe { kCFRunLoopCommonModes });
        std::mem::forget(timer);
    }
    list.push(f);
}

pub(super) fn rect(x: f64, y: f64, w: f64, h: f64) -> NSRect {
    NSRect::new(NSPoint::new(x, y), NSSize::new(w, h))
}

/// A borderless, see-through panel that floats over every app on every
/// Space (full-screen apps included) and never activates OpenProof.
/// `clickable`: false lets every click through to the app below.
pub(super) fn panel(clickable: bool) -> Retained<AnyObject> {
    unsafe {
        // Borderless | NSWindowStyleMaskNonactivatingPanel.
        let panel: Retained<AnyObject> =
            msg_send![msg_send![class!(NSPanel), alloc], initWithContentRect: rect(0.0, 0.0, SIZE, SIZE), styleMask: 1usize << 7, backing: 2usize, defer: false];
        let clear: Retained<AnyObject> = msg_send![class!(NSColor), clearColor];
        let _: () = msg_send![&*panel, setBackgroundColor: &*clear];
        let _: () = msg_send![&*panel, setOpaque: false];
        let _: () = msg_send![&*panel, setHasShadow: false];
        let _: () = msg_send![&*panel, setHidesOnDeactivate: false];
        let _: () = msg_send![&*panel, setFloatingPanel: true];
        let _: () = msg_send![&*panel, setBecomesKeyOnlyIfNeeded: true];
        let _: () = msg_send![&*panel, setReleasedWhenClosed: false];
        let _: () = msg_send![&*panel, setIgnoresMouseEvents: !clickable];
        let _: () = msg_send![&*panel, setLevel: 25isize]; // NSStatusWindowLevel
        // CanJoinAllSpaces | Stationary | IgnoresCycle | FullScreenAuxiliary.
        let _: () = msg_send![&*panel, setCollectionBehavior: 1usize | 16 | 64 | 256];
        panel
    }
}

/// Height of the main display: AppKit's y goes up from its bottom edge.
pub fn main_display_height() -> f64 {
    #[repr(C)]
    struct Rect {
        x: f64,
        y: f64,
        w: f64,
        h: f64,
    }
    #[link(name = "CoreGraphics", kind = "framework")]
    unsafe extern "C" {
        fn CGMainDisplayID() -> u32;
        fn CGDisplayBounds(display: u32) -> Rect;
    }
    unsafe { CGDisplayBounds(CGMainDisplayID()).h }
}

/// Moves `panel` to `r` (top-left origin) and shows it.
pub(super) fn place(panel: &AnyObject, r: [f64; 4]) {
    let flipped = rect(r[0], main_display_height() - r[1] - r[3], r[2], r[3]);
    unsafe {
        let _: () = msg_send![panel, setFrame: flipped, display: true];
        let _: () = msg_send![panel, orderFrontRegardless];
    }
}

pub(super) fn order_out(panel: &AnyObject) {
    unsafe {
        let _: () = msg_send![panel, orderOut: std::ptr::null::<AnyObject>()];
    }
}

extern "C" fn tick(_: CFRunLoopTimerRef, _: *mut c_void) {
    let list = EVERY_FRAME.lock().unwrap().clone();
    for f in list {
        // A panic must not cross into the run loop.
        let _ = std::panic::catch_unwind(f);
    }
}

impl Drawn {
    fn tick(&mut self) {
        if let Some(next) = PENDING.lock().unwrap().take() {
            if self.badge.is_none_or(|b| b.state != next.state) {
                self.shown_at = Instant::now();
            }
            self.badge = Some(next);
            self.draw();
        }
        match self.badge.map(|b| b.state) {
            // The checking dots move.
            Some(BadgeState::Checking) => self.set_label(&dots(self.shown_at.elapsed().as_secs_f64())),
            Some(BadgeState::Clean) if self.shown_at.elapsed().as_secs_f64() > CLEAN_HIDE_SECS => {
                self.badge = None;
                *CURRENT.lock().unwrap() = BadgeState::Hidden;
                self.draw();
            }
            _ => {}
        }
        self.watch_mouse();
    }

    fn draw(&mut self) {
        let Some(Badge { state, field }) = self.badge else {
            self.rect = None;
            order_out(&self.panel);
            return;
        };
        let Some(((r, g, b), label)) = state.look() else {
            self.badge = None;
            self.rect = None;
            order_out(&self.panel);
            return;
        };
        if field[2] < 8.0 || field[3] < 8.0 {
            self.rect = None;
            order_out(&self.panel);
            return;
        }
        unsafe {
            let colour: Retained<AnyObject> = msg_send![class!(NSColor), colorWithSRGBRed: r as f64 / 255.0, green: g as f64 / 255.0, blue: b as f64 / 255.0, alpha: 1.0f64];
            let _: () = msg_send![&*self.disc, setFillColor: &*colour];
        }
        self.set_label(if state == BadgeState::Checking { "" } else { &label });
        let at = [field[0] + field[2] - SIZE - MARGIN, field[1] + field[3] - SIZE - MARGIN, SIZE, SIZE];
        self.rect = Some(at);
        self.set_alpha();
        place(&self.panel, at);
        crate::server::set_status(serde_json::json!({
            "badge": format!("{state:?}"),
            "anchor": field,
            "rect": at,
            "at_ms": crate::desktop::now_ms(),
        }));
    }

    fn set_label(&self, text: &str) {
        unsafe {
            let _: () = msg_send![&*self.label, setStringValue: &*NSString::from_str(text)];
        }
    }

    fn set_alpha(&self) {
        let alpha = if self.hover { 1.0 } else { RESTING_ALPHA };
        unsafe {
            let _: () = msg_send![&*self.panel, setAlphaValue: alpha];
        }
    }

    /// Clicks on the badge (the panel takes them, so the app below doesn't),
    /// and full opacity while the mouse is on it.
    fn watch_mouse(&mut self) {
        let (buttons, mouse): (usize, NSPoint) = unsafe { (msg_send![class!(NSEvent), pressedMouseButtons], msg_send![class!(NSEvent), mouseLocation]) };
        let (x, y) = (mouse.x, main_display_height() - mouse.y);
        let on_badge = self.rect.is_some_and(|r| x >= r[0] && x < r[0] + r[2] && y >= r[1] && y < r[1] + r[3]);
        if on_badge != self.hover {
            self.hover = on_badge;
            self.set_alpha();
        }
        let (pressed, released) = (buttons & !self.buttons, self.buttons & !buttons);
        if pressed != 0 {
            self.pressed_on_badge = on_badge;
        }
        if released != 0 && self.pressed_on_badge && on_badge {
            if released & 1 != 0 {
                CLICKED.store(true, Ordering::Relaxed);
            } else if released & 2 != 0 {
                RIGHT_CLICKED.store(true, Ordering::Relaxed);
            }
        }
        self.buttons = buttons;
    }
}

/// The checking animation: one to three dots, changing three times a second.
fn dots(seconds: f64) -> String {
    "\u{2022}".repeat(1 + (seconds * 3.0) as usize % 3)
}
