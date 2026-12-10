//! Wavy underlines under each mistake on macOS (the counterpart of
//! `win/underline.rs`): drawn into a see-through panel that every click
//! passes through, with the same pixels as on Windows (`live::underline_pixels`).
//! A right-click on an underline opens its suggestion card; an event tap
//! takes that click so the app's own menu doesn't cover the card. Typing
//! closes the card.
//!
//! Positions are points from the main display's top-left corner.

use std::cell::RefCell;
use std::ffi::c_void;
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, AtomicPtr, AtomicU64, Ordering};
use std::time::{Duration, Instant};

use objc2::rc::Retained;
use objc2::runtime::AnyObject;
use objc2::{class, msg_send};
use objc2_foundation::{NSPoint, NSSize, NSString};
use openproof_core::Category;

use super::overlay::{self, every_frame, main_display_height};
use crate::card::{CardData, category_colour};
use crate::cardhost;
use crate::live::{Line, mark_at, underline_pixels};

/// One underlined mistake: a rectangle per line it covers, and its card.
#[derive(Clone, PartialEq)]
pub struct Mark {
    pub rects: Vec<[i32; 4]>,
    pub card: CardData,
}

static PENDING: Mutex<Option<Vec<Mark>>> = Mutex::new(None);
/// What is drawn now; read by the event tap.
static MARKS: Mutex<Vec<Mark>> = Mutex::new(Vec::new());
/// A right-click landed on this mark (its id, and the line hit).
static CLICKED: Mutex<Option<(String, [i32; 4])>> = Mutex::new(None);
/// The right-button release that belongs to a click taken by the tap.
static SWALLOW_RELEASE: AtomicBool = AtomicBool::new(false);
/// A key was pressed: close the card.
static CLOSE: AtomicBool = AtomicBool::new(false);
/// When a key was last pressed (ms since 1970).
pub static LAST_KEY_MS: AtomicU64 = AtomicU64::new(0);
static TAP: AtomicPtr<c_void> = AtomicPtr::new(std::ptr::null_mut());

/// The card closes this long after the mouse has left it and its underline.
const HIDE_AFTER: Duration = Duration::from_millis(450);

/// Replaces the underlines. Safe to call from any thread.
pub fn set(marks: Vec<Mark>) {
    *PENDING.lock().unwrap() = Some(marks);
}

pub fn hide() {
    set(Vec::new());
}

/// Closes the card (after a choice in it).
pub fn close_card() {
    CLOSE.store(true, Ordering::Relaxed);
}

struct Drawn {
    panel: Retained<AnyObject>,
    image: Retained<AnyObject>,
    /// The card on screen: its mark's id and its rectangle.
    card: Option<(String, [i32; 4])>,
    outside_since: Option<Instant>,
}

thread_local! {
    static DRAWN: RefCell<Option<Drawn>> = const { RefCell::new(None) };
}

/// Creates the (hidden) underline panel and the event tap. Call on the
/// main thread before the app runs.
pub fn create() {
    let panel = overlay::panel(false);
    unsafe {
        let image: Retained<AnyObject> = msg_send![msg_send![class!(NSImageView), alloc], initWithFrame: overlay::rect(0.0, 0.0, 1.0, 1.0)];
        let _: () = msg_send![&*image, setImageScaling: 1usize]; // NSImageScaleAxesIndependently
        let _: () = msg_send![&*panel, setContentView: &*image];
        DRAWN.with(|d| *d.borrow_mut() = Some(Drawn { panel, image, card: None, outside_since: None }));
    }
    every_frame(|| DRAWN.with(|d| d.borrow_mut().as_mut().map(Drawn::tick)).unwrap_or_default());
    if !start_tap() {
        crate::desktop::log("underlines: the mouse and keyboard tap could not start; right-click cards are off");
    }
}

impl Drawn {
    fn tick(&mut self) {
        if let Some(marks) = PENDING.lock().unwrap().take() {
            let changed = *MARKS.lock().unwrap() != marks;
            if changed {
                self.draw(&marks);
                if let Some((id, _)) = &self.card
                    && !marks.iter().any(|m| &m.card.id == id)
                {
                    self.close();
                }
                *MARKS.lock().unwrap() = marks;
            }
        }
        if CLOSE.swap(false, Ordering::Relaxed) {
            self.close();
        }
        if let Some((id, line)) = CLICKED.lock().unwrap().take()
            && let Some(m) = MARKS.lock().unwrap().iter().find(|m| m.card.id == id)
        {
            self.card = Some((id, cardhost::show(&m.card, line)));
            self.outside_since = None;
        }
        // The mouse has left the card and its underline for a moment: close it.
        if let Some((id, card)) = &self.card {
            let mouse: NSPoint = unsafe { msg_send![class!(NSEvent), mouseLocation] };
            let p = [mouse.x as i32, (main_display_height() - mouse.y) as i32];
            let inside = |r: &[i32; 4]| p[0] >= r[0] && p[0] < r[2] && p[1] >= r[1] && p[1] < r[3];
            let on_mark = hit(&MARKS.lock().unwrap(), p).is_some_and(|(m, _)| &m.card.id == id);
            if inside(card) || on_mark {
                self.outside_since = None;
            } else if self.outside_since.get_or_insert_with(Instant::now).elapsed() >= HIDE_AFTER {
                self.close();
            }
        }
    }

    fn close(&mut self) {
        if self.card.take().is_some() {
            cardhost::hide();
        }
        self.outside_since = None;
    }

    /// Draws a line under every rectangle, at the screen's pixel density.
    fn draw(&self, marks: &[Mark]) {
        let s: f64 = unsafe {
            let screen: Option<Retained<AnyObject>> = msg_send![class!(NSScreen), mainScreen];
            screen.map_or(2.0, |screen| msg_send![&*screen, backingScaleFactor])
        };
        let px = |v: i32| (v as f64 * s).round() as i32;
        let lines: Vec<Line> = marks
            .iter()
            .flat_map(|m| {
                let c = category_colour(m.card.category);
                let straight = m.card.category == Category::Clarity || m.card.chunk;
                m.rects.iter().map(move |r| Line { rect: r.map(px), rgb: (c.r(), c.g(), c.b()), straight })
            })
            .collect();
        let Some(([left, top, right, bottom], pixels)) = underline_pixels(&lines, s as f32) else {
            overlay::order_out(&self.panel);
            return;
        };
        let (w, h) = (right - left, bottom - top);
        // Premultiplied 0xAARRGGBB to the bitmap's R, G, B, A bytes.
        let rgba: Vec<u8> = pixels.iter().flat_map(|p| [(p >> 16) as u8, (p >> 8) as u8, *p as u8, (p >> 24) as u8]).collect();
        unsafe {
            let planes: *mut *mut u8 = std::ptr::null_mut();
            let rep: Retained<AnyObject> = msg_send![msg_send![class!(NSBitmapImageRep), alloc],
                initWithBitmapDataPlanes: planes, pixelsWide: w as isize, pixelsHigh: h as isize, bitsPerSample: 8isize, samplesPerPixel: 4isize,
                hasAlpha: true, isPlanar: false, colorSpaceName: &*NSString::from_str("NSDeviceRGBColorSpace"), bitmapFormat: 0usize,
                bytesPerRow: (w * 4) as isize, bitsPerPixel: 32isize];
            let data: *mut u8 = msg_send![&*rep, bitmapData];
            std::ptr::copy_nonoverlapping(rgba.as_ptr(), data, rgba.len());
            let size = NSSize::new(w as f64 / s, h as f64 / s);
            let image: Retained<AnyObject> = msg_send![msg_send![class!(NSImage), alloc], initWithSize: size];
            let _: () = msg_send![&*image, addRepresentation: &*rep];
            let _: () = msg_send![&*self.image, setImage: &*image];
            let _: () = msg_send![&*self.image, setFrame: overlay::rect(0.0, 0.0, size.width, size.height)];
        }
        overlay::place(&self.panel, [left as f64 / s, top as f64 / s, w as f64 / s, h as f64 / s]);
    }
}

/// The mark under point `p` and the line hit.
fn hit(marks: &[Mark], p: [i32; 2]) -> Option<(&Mark, [i32; 4])> {
    let lines: Vec<(Vec<[i32; 4]>, Category)> = marks.iter().map(|m| (m.rects.clone(), m.card.category)).collect();
    let (i, line) = mark_at(&lines, p, |_| 1.0)?;
    Some((&marks[i], line))
}

type CGEventRef = *mut c_void;
type CFMachPortRef = *mut c_void;

#[repr(C)]
#[derive(Clone, Copy)]
struct CGPoint {
    x: f64,
    y: f64,
}

const RIGHT_MOUSE_DOWN: u32 = 3;
const RIGHT_MOUSE_UP: u32 = 4;
const KEY_DOWN: u32 = 10;
const TAP_DISABLED_BY_TIMEOUT: u32 = 0xFFFF_FFFE;
const TAP_DISABLED_BY_USER_INPUT: u32 = 0xFFFF_FFFF;

#[link(name = "ApplicationServices", kind = "framework")]
unsafe extern "C" {
    fn CGEventTapCreate(
        tap: u32,
        place: u32,
        options: u32,
        events: u64,
        callback: extern "C" fn(*mut c_void, u32, CGEventRef, *mut c_void) -> CGEventRef,
        info: *mut c_void,
    ) -> CFMachPortRef;
    fn CGEventTapEnable(tap: CFMachPortRef, enable: bool);
    fn CGEventGetLocation(event: CGEventRef) -> CGPoint;
    fn CFMachPortCreateRunLoopSource(allocator: *const c_void, port: CFMachPortRef, order: isize) -> *mut c_void;
    fn CFRunLoopGetMain() -> *mut c_void;
    fn CFRunLoopAddSource(run_loop: *mut c_void, source: *mut c_void, mode: *const c_void);
    static kCFRunLoopCommonModes: *const c_void;
}

/// Watches right-clicks and key presses for the whole session (needs the
/// Accessibility permission OpenProof already has). Runs on the main thread.
fn start_tap() -> bool {
    let mask = (1u64 << RIGHT_MOUSE_DOWN) | (1 << RIGHT_MOUSE_UP) | (1 << KEY_DOWN);
    unsafe {
        // Session tap, at the head, able to drop events.
        let port = CGEventTapCreate(1, 0, 0, mask, on_event, std::ptr::null_mut());
        if port.is_null() {
            return false;
        }
        TAP.store(port, Ordering::Relaxed);
        let source = CFMachPortCreateRunLoopSource(std::ptr::null(), port, 0);
        CFRunLoopAddSource(CFRunLoopGetMain(), source, kCFRunLoopCommonModes);
        CGEventTapEnable(port, true);
    }
    true
}

extern "C" fn on_event(_: *mut c_void, kind: u32, event: CGEventRef, _: *mut c_void) -> CGEventRef {
    match kind {
        // macOS switches a slow tap off; switch it back on.
        TAP_DISABLED_BY_TIMEOUT | TAP_DISABLED_BY_USER_INPUT => unsafe { CGEventTapEnable(TAP.load(Ordering::Relaxed), true) },
        KEY_DOWN => {
            LAST_KEY_MS.store(crate::desktop::now_ms(), Ordering::Relaxed);
            CLOSE.store(true, Ordering::Relaxed);
        }
        RIGHT_MOUSE_DOWN => {
            let p = unsafe { CGEventGetLocation(event) };
            let marks = MARKS.lock().unwrap();
            if let Some((m, line)) = hit(&marks, [p.x as i32, p.y as i32]) {
                *CLICKED.lock().unwrap() = Some((m.card.id.clone(), line));
                SWALLOW_RELEASE.store(true, Ordering::Relaxed);
                return std::ptr::null_mut(); // the app never sees it, so its menu doesn't open
            }
        }
        RIGHT_MOUSE_UP if SWALLOW_RELEASE.swap(false, Ordering::Relaxed) => return std::ptr::null_mut(),
        _ => {}
    }
    event
}
