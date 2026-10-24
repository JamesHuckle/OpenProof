//! Grammarly-style wavy underlines under each mistake, drawn in a
//! transparent, click-through window over the field, and the logic that
//! opens the suggestion card: a right-click on an underline (the default),
//! or the mouse resting on one (`show_fixes = "hover"`).

use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, AtomicIsize, Ordering};
use std::time::{Duration, Instant};

use windows::Win32::Foundation::{COLORREF, HWND, LPARAM, LRESULT, POINT, RECT, SIZE, WPARAM};
use windows::Win32::Graphics::Gdi::*;
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::HiDpi::GetDpiForMonitor;
use windows::Win32::UI::WindowsAndMessaging::*;
use windows::core::w;

use super::cardhost;
use crate::card::{CardData, category_colour};
use openproof_core::Category;

/// One underlined mistake: where it is on screen (a rectangle per line)
/// and what its card says.
#[derive(Clone, PartialEq)]
pub struct Mark {
    pub rects: Vec<RECT>,
    pub card: CardData,
}

/// A mistake to underline, by its place in the field's text. The tracker
/// thread finds it on screen once and keeps it there as the field scrolls.
#[derive(Clone, PartialEq)]
pub struct Spot {
    pub start_utf16: usize,
    pub end_utf16: usize,
    pub original: String,
    pub card: CardData,
}

/// The mistakes to keep underlined in one field (by UI Automation runtime id).
pub struct Tracked {
    pub field: Vec<i32>,
    pub spots: Vec<Spot>,
    /// Changes whenever `field` or `spots` do.
    pub generation: u64,
}

static TRACKED: Mutex<Option<std::sync::Arc<Tracked>>> = Mutex::new(None);

const WM_APP_LINES: u32 = WM_APP + 2;
static HWND_LINES: AtomicIsize = AtomicIsize::new(0);
static PENDING: Mutex<Option<Vec<Mark>>> = Mutex::new(None);
/// What is drawn now; read by the hover check on the UI thread.
static MARKS: Mutex<Vec<Mark>> = Mutex::new(Vec::new());

/// Asks the tracker to underline `spots` in `field`. Cheap when nothing
/// changed, so the worker can call it on every poll.
pub fn track(field: Vec<i32>, spots: Vec<Spot>) {
    if spots.is_empty() {
        hide();
        return;
    }
    let mut tracked = TRACKED.lock().unwrap();
    if tracked.as_ref().is_some_and(|t| t.field == field && t.spots == spots) {
        return;
    }
    let generation = tracked.as_ref().map_or(1, |t| t.generation + 1);
    *tracked = Some(std::sync::Arc::new(Tracked { field, spots, generation }));
}

/// What the tracker should underline now.
pub fn tracked() -> Option<std::sync::Arc<Tracked>> {
    TRACKED.lock().unwrap().clone()
}

/// Draws the tracker's marks unless the worker has moved on meanwhile.
pub fn set_tracked(generation: u64, marks: Vec<Mark>) {
    let tracked = TRACKED.lock().unwrap();
    if tracked.as_ref().is_some_and(|t| t.generation == generation) {
        set(marks);
    }
}

struct Hover {
    /// Mark under the mouse and since when.
    candidate: Option<(String, Instant)>,
    /// Card on screen: mark id and the card's rectangle.
    shown: Option<(String, RECT)>,
    outside_since: Option<Instant>,
}
static HOVER: Mutex<Hover> = Mutex::new(Hover { candidate: None, shown: None, outside_since: None });

const SHOW_AFTER: Duration = Duration::from_millis(220);
const HIDE_AFTER: Duration = Duration::from_millis(450);
/// Hover mode: no card this soon after a key press, so one doesn't pop up
/// under a mouse left resting on the text while typing.
const QUIET_AFTER_KEY_MS: u64 = 1500;

/// Cards open on hover rather than on a right-click.
static HOVER_MODE: AtomicBool = AtomicBool::new(false);
/// A right-click landed on this mark (its id): open its card.
static CLICKED: Mutex<Option<(String, RECT)>> = Mutex::new(None);
/// A key was pressed: close the card.
static CLOSE: AtomicBool = AtomicBool::new(false);

pub fn set_hover_mode(on: bool) {
    HOVER_MODE.store(on, Ordering::Relaxed);
}

/// The mark under screen point `p` (a word's own mistake before the
/// sentence-wide clarity mark), with the line it was hit on.
fn hit(marks: &[Mark], p: POINT) -> Option<(&Mark, RECT)> {
    let ordered = marks.iter().filter(|m| m.card.category != Category::Clarity).chain(marks.iter().filter(|m| m.card.category == Category::Clarity));
    ordered.into_iter().find_map(|m| {
        m.rects.iter().find_map(|r| {
            let s = scale_at(r);
            let grow = RECT { left: r.left - 1, top: r.top - (2.0 * s) as i32, right: r.right + 1, bottom: r.bottom + (5.0 * s) as i32 };
            contains(&grow, p).then_some((m, *r))
        })
    })
}

/// A right-click at `p` (from the mouse hook). True if it was on an
/// underline: its card opens and the click goes no further, so the app's
/// own menu doesn't cover it. Works the same in every app, Word included.
pub fn right_click(p: POINT) -> bool {
    if HOVER_MODE.load(Ordering::Relaxed) {
        return false;
    }
    let marks = MARKS.lock().unwrap();
    let Some((m, r)) = hit(&marks, p) else { return false };
    *CLICKED.lock().unwrap() = Some((m.card.id.clone(), r));
    true
}

/// A key was pressed: the user is typing, so the card gets out of the way.
pub fn key_pressed() {
    CLOSE.store(true, Ordering::Relaxed);
}

/// Creates the (hidden) overlay window. Call on the UI thread.
pub fn create() -> windows::core::Result<()> {
    unsafe {
        let instance = GetModuleHandleW(None)?;
        let class = WNDCLASSW { lpfnWndProc: Some(wnd_proc), hInstance: instance.into(), lpszClassName: w!("OpenProofUnderlines"), ..Default::default() };
        RegisterClassW(&class);
        // Layered + transparent: drawn on top, but every click and key goes to the app below.
        let hwnd = CreateWindowExW(
            WS_EX_LAYERED | WS_EX_TRANSPARENT | WS_EX_TOPMOST | WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE,
            w!("OpenProofUnderlines"),
            w!("OpenProof underlines"),
            WS_POPUP,
            0,
            0,
            1,
            1,
            None,
            None,
            Some(instance.into()),
            None,
        )?;
        HWND_LINES.store(hwnd.0 as isize, Ordering::Relaxed);
        Ok(())
    }
}

/// Replaces the underlines. Safe to call from any thread.
pub fn set(marks: Vec<Mark>) {
    *PENDING.lock().unwrap() = Some(marks);
    let hwnd = HWND(HWND_LINES.load(Ordering::Relaxed) as *mut _);
    if !hwnd.0.is_null() {
        unsafe {
            let _ = PostMessageW(Some(hwnd), WM_APP_LINES, WPARAM(0), LPARAM(0));
        }
    }
}

pub fn hide() {
    let mut tracked = TRACKED.lock().unwrap();
    if let Some(t) = tracked.as_ref().filter(|t| !t.spots.is_empty()) {
        // Keep the generation counting up, so a stale tracker draw is refused.
        *tracked = Some(std::sync::Arc::new(Tracked { field: Vec::new(), spots: Vec::new(), generation: t.generation + 1 }));
    }
    set(Vec::new());
}

pub fn is_shown() -> bool {
    !MARKS.lock().unwrap().is_empty()
}

unsafe extern "system" fn wnd_proc(hwnd: HWND, msg: u32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    if msg == WM_APP_LINES {
        if let Some(marks) = PENDING.lock().unwrap().take() {
            if *MARKS.lock().unwrap() == marks {
                return LRESULT(0); // nothing moved
            }
            render(hwnd, &marks);
            crate::server::set_underlines(serde_json::json!(marks
                .iter()
                .map(|m| serde_json::json!({
                    "original": m.card.original,
                    "rects": m.rects.iter().map(|r| [r.left, r.top, r.right, r.bottom]).collect::<Vec<_>>(),
                    "at_ms": super::input::now_ms(),
                }))
                .collect::<Vec<_>>()));
            // Close the card if its mistake is gone.
            let mut hover = HOVER.lock().unwrap();
            if let Some((id, _)) = &hover.shown
                && !marks.iter().any(|m| &m.card.id == id)
            {
                cardhost::hide();
                hover.shown = None;
            }
            *MARKS.lock().unwrap() = marks;
        }
        return LRESULT(0);
    }
    unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) }
}

fn scale_at(r: &RECT) -> f32 {
    unsafe {
        let mon = MonitorFromRect(r, MONITOR_DEFAULTTONEAREST);
        let (mut dx, mut dy) = (96u32, 96u32);
        let _ = GetDpiForMonitor(mon, windows::Win32::UI::HiDpi::MDT_EFFECTIVE_DPI, &mut dx, &mut dy);
        dx as f32 / 96.0
    }
}

/// Draws a wavy line under every rectangle into one per-pixel-alpha bitmap
/// covering them all.
fn render(hwnd: HWND, marks: &[Mark]) {
    // (line, colour, straight): clarity marks are a thin straight line under
    // the whole sentence; mistakes get the wavy line.
    let lines: Vec<(RECT, (u8, u8, u8), bool)> = marks
        .iter()
        .flat_map(|m| {
            let c = category_colour(m.card.category);
            let straight = m.card.category == Category::Clarity || m.card.chunk;
            m.rects.iter().map(move |r| (*r, (c.r(), c.g(), c.b()), straight))
        })
        .collect();
    unsafe {
        if lines.is_empty() {
            let _ = ShowWindow(hwnd, SW_HIDE);
            return;
        }
        let s = scale_at(&lines[0].0);
        let (amp, period, thick) = (1.1 * s, 4.0 * s, 1.3 * s);
        let pad = (3.0 * s).ceil() as i32;
        let mut b = RECT { left: i32::MAX, top: i32::MAX, right: i32::MIN, bottom: i32::MIN };
        for (r, _, _) in &lines {
            b.left = b.left.min(r.left - pad);
            b.right = b.right.max(r.right + pad);
            b.top = b.top.min(r.bottom - pad);
            b.bottom = b.bottom.max(r.bottom + 2 * pad);
        }
        let (w, h) = (b.right - b.left, b.bottom - b.top);
        if w <= 0 || h <= 0 || w > 16_000 || h > 16_000 {
            let _ = ShowWindow(hwnd, SW_HIDE);
            return;
        }
        let mut px = vec![0u32; (w * h) as usize];
        for (r, (cr, cg, cb), straight) in &lines {
            let base = (r.bottom - b.top) as f32 + 0.5 * s;
            for x in (r.left - b.left).max(0)..(r.right - b.left).min(w) {
                let phase = (x + b.left - r.left) as f32 / period * std::f32::consts::TAU;
                let yc = if *straight { base + 1.6 * s } else { base + amp * phase.sin() };
                let y0 = (yc - thick - 1.0).floor().max(0.0) as i32;
                let y1 = (yc + thick + 1.0).ceil().min((h - 1) as f32) as i32;
                for y in y0..=y1 {
                    let cov = (thick / 2.0 + 0.5 - (y as f32 + 0.5 - yc).abs()).clamp(0.0, 1.0);
                    if cov <= 0.0 {
                        continue;
                    }
                    let i = (y * w + x) as usize;
                    let a_old = (px[i] >> 24) as f32 / 255.0;
                    let a = a_old.max(cov);
                    let pm = |c: u8| ((c as f32) * a) as u32;
                    px[i] = ((a * 255.0) as u32) << 24 | pm(*cr) << 16 | pm(*cg) << 8 | pm(*cb);
                }
            }
        }
        let screen = GetDC(None);
        let mem = CreateCompatibleDC(Some(screen));
        let bmi = BITMAPINFO {
            bmiHeader: BITMAPINFOHEADER {
                biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32,
                biWidth: w,
                biHeight: -h,
                biPlanes: 1,
                biBitCount: 32,
                biCompression: BI_RGB.0,
                ..Default::default()
            },
            ..Default::default()
        };
        let mut bits: *mut core::ffi::c_void = std::ptr::null_mut();
        if let Ok(dib) = CreateDIBSection(Some(mem), &bmi, DIB_RGB_COLORS, &mut bits, None, 0) {
            std::ptr::copy_nonoverlapping(px.as_ptr(), bits as *mut u32, px.len());
            let old = SelectObject(mem, dib.into());
            let blend = BLENDFUNCTION { BlendOp: AC_SRC_OVER as u8, BlendFlags: 0, SourceConstantAlpha: 255, AlphaFormat: AC_SRC_ALPHA as u8 };
            let _ = UpdateLayeredWindow(
                hwnd,
                Some(screen),
                Some(&POINT { x: b.left, y: b.top }),
                Some(&SIZE { cx: w, cy: h }),
                Some(mem),
                Some(&POINT { x: 0, y: 0 }),
                COLORREF(0),
                Some(&blend),
                ULW_ALPHA,
            );
            SelectObject(mem, old);
            let _ = DeleteObject(dib.into());
            let _ = SetWindowPos(hwnd, Some(HWND_TOPMOST), 0, 0, 0, 0, SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE | SWP_SHOWWINDOW);
        }
        let _ = DeleteDC(mem);
        ReleaseDC(None, screen);
    }
}

fn contains(r: &RECT, p: POINT) -> bool {
    p.x >= r.left && p.x < r.right && p.y >= r.top && p.y < r.bottom
}

/// Called on the UI thread every 50 ms: opens the card after a
/// right-click on an underline (or when the mouse rests on one, in hover
/// mode), and closes it when the mouse has left both, or on typing.
pub fn poll_hover() {
    let mut p = POINT::default();
    unsafe {
        let _ = GetCursorPos(&mut p);
    }
    let marks = MARKS.lock().unwrap();
    let mut hover = HOVER.lock().unwrap();
    let clicked = CLICKED.lock().unwrap().take();
    if marks.is_empty() {
        if hover.shown.take().is_some() {
            cardhost::hide();
        }
        hover.candidate = None;
        return;
    }
    if CLOSE.swap(false, Ordering::Relaxed) && clicked.is_none() {
        if hover.shown.take().is_some() {
            cardhost::hide();
        }
        hover.candidate = None;
    }
    if let Some((id, r)) = clicked
        && let Some(m) = marks.iter().find(|m| m.card.id == id)
    {
        let card_rect = cardhost::show(&m.card, r);
        hover.shown = Some((m.card.id.clone(), card_rect));
        hover.candidate = None;
        hover.outside_since = None;
        return;
    }
    if let Some((_, card)) = &hover.shown
        && contains(card, p)
    {
        hover.outside_since = None;
        return;
    }
    let hovering = HOVER_MODE.load(Ordering::Relaxed);
    let typing = super::input::now_ms().saturating_sub(super::input::LAST_KEY_MS.load(Ordering::Relaxed)) < QUIET_AFTER_KEY_MS;
    match hit(&marks, p) {
        Some((m, r)) => {
            hover.outside_since = None;
            if !hovering || typing || hover.shown.as_ref().is_some_and(|(id, _)| id == &m.card.id) {
                return;
            }
            match &hover.candidate {
                Some((id, since)) if id == &m.card.id && since.elapsed() >= SHOW_AFTER => {
                    let card_rect = cardhost::show(&m.card, r);
                    hover.shown = Some((m.card.id.clone(), card_rect));
                    hover.candidate = None;
                }
                Some((id, _)) if id == &m.card.id => {}
                _ => hover.candidate = Some((m.card.id.clone(), Instant::now())),
            }
        }
        None => {
            hover.candidate = None;
            if hover.shown.is_some() {
                let since = *hover.outside_since.get_or_insert_with(Instant::now);
                if since.elapsed() >= HIDE_AFTER {
                    cardhost::hide();
                    hover.shown = None;
                    hover.outside_since = None;
                }
            }
        }
    }
}

/// Closes the card (e.g. after an action) without waiting for the mouse.
pub fn close_card() {
    let mut hover = HOVER.lock().unwrap();
    if hover.shown.take().is_some() {
        cardhost::hide();
    }
}
