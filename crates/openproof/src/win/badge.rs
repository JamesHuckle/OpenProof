//! The small round indicator at the corner of the field you are typing in:
//! grey while checking, green when clean, red with a count when there are
//! suggestions, orange "!" when something failed (hover it to read why).
//! It never takes focus; clicking it opens the review, and
//! right-clicking it rephrases the whole text.
//! It is see-through until the mouse is on it, and can be dragged anywhere.
//! Each app remembers its own spot, kept relative to the nearest corner of
//! the app's window (saved across restarts); in apps where it was never
//! dragged it sits on the field. "Reset badge position" forgets them all.

use std::path::PathBuf;
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, AtomicIsize, AtomicU32, Ordering};

use windows::Win32::Foundation::{COLORREF, HWND, LPARAM, LRESULT, POINT, RECT, SIZE, WPARAM};
use windows::Win32::Graphics::Gdi::*;
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::HiDpi::GetDpiForWindow;
use windows::Win32::UI::Input::KeyboardAndMouse::{ReleaseCapture, SetCapture, TME_LEAVE, TRACKMOUSEEVENT, TrackMouseEvent};
use windows::Win32::UI::WindowsAndMessaging::*;
use windows::core::w;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BadgeState {
    Hidden,
    Checking,
    Clean,
    Issues(usize),
    Error,
}

const WM_APP_BADGE: u32 = WM_APP + 1;
/// From Win32_UI_Controls, which the crate doesn't otherwise need.
const WM_MOUSELEAVE: u32 = 0x02A3;
static HWND_BADGE: AtomicIsize = AtomicIsize::new(0);
static PENDING: Mutex<Option<(BadgeState, RECT)>> = Mutex::new(None);
static CURRENT: Mutex<BadgeState> = Mutex::new(BadgeState::Hidden);
/// Set when the user clicks the badge; the app polls it.
pub static CLICKED: AtomicBool = AtomicBool::new(false);
/// Set when the badge is right-clicked (rephrase).
pub static RIGHT_CLICKED: AtomicBool = AtomicBool::new(false);
const CLEAN_HIDE_TIMER: usize = 1;
/// Drives the "checking" animation (about 30 frames a second).
const ANIM_TIMER: usize = 2;
static FRAME: AtomicU32 = AtomicU32::new(0);
static LAST_ANCHOR: Mutex<RECT> = Mutex::new(RECT { left: 0, top: 0, right: 0, bottom: 0 });
/// A new position from the tracker, applied to whatever state is current.
static MOVE: Mutex<Option<RECT>> = Mutex::new(None);
/// Runtime id of the field the badge belongs to; the tracker keeps the
/// badge on that field's visible part while it scrolls or moves.
static FIELD: Mutex<Option<Vec<i32>>> = Mutex::new(None);
/// Where the badge is drawn on screen (zero when not shown).
static DRAWN: Mutex<RECT> = Mutex::new(RECT { left: 0, top: 0, right: 0, bottom: 0 });
/// Diameter at 96 DPI.
const SIZE: u32 = 15;
/// Opacity while the mouse is elsewhere, so what is underneath shows through.
const RESTING_ALPHA: u8 = 140;
/// The mouse is over the badge (drawn fully opaque).
static HOVER: AtomicBool = AtomicBool::new(false);
/// Where the user dragged the badge, per app (process name).
static PINS: Mutex<Vec<(String, Pin)>> = Mutex::new(Vec::new());
/// File that keeps `PINS` across restarts.
static PIN_FILE: Mutex<Option<PathBuf>> = Mutex::new(None);
/// A press on the badge: (cursor, badge corner) when it went down, and
/// whether it has moved far enough to count as a drag rather than a click.
static PRESS: Mutex<Option<(POINT, POINT, bool)>> = Mutex::new(None);
/// Top-left corner of the badge while it is being dragged.
static DRAG_AT: Mutex<Option<POINT>> = Mutex::new(None);
/// The foreground window and its process name, looked up once per window.
static APP: Mutex<Option<(isize, String)>> = Mutex::new(None);

/// A dragged badge's place in an app: the distance from the nearest
/// left/right and top/bottom edges of the app's window to the badge, so it
/// stays put when the window moves or is resized.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Pin {
    right: bool,
    bottom: bool,
    dx: i32,
    dy: i32,
}

impl Pin {
    fn new(at: POINT, win: RECT, size: i32) -> Self {
        let right = at.x + size / 2 > (win.left + win.right) / 2;
        let bottom = at.y + size / 2 > (win.top + win.bottom) / 2;
        Pin {
            right,
            bottom,
            dx: if right { win.right - size - at.x } else { at.x - win.left },
            dy: if bottom { win.bottom - size - at.y } else { at.y - win.top },
        }
    }

    /// Top-left corner of the badge in `win`, kept inside it.
    fn place(&self, win: RECT, size: i32) -> POINT {
        let x = if self.right { win.right - size - self.dx } else { win.left + self.dx };
        let y = if self.bottom { win.bottom - size - self.dy } else { win.top + self.dy };
        POINT { x: x.min(win.right - size).max(win.left), y: y.min(win.bottom - size).max(win.top) }
    }

    fn parse(line: &str) -> Option<(String, Pin)> {
        let mut it = line.split('\t');
        let (app, corner, dx, dy) = (it.next()?, it.next()?, it.next()?.trim().parse().ok()?, it.next()?.trim().parse().ok()?);
        let pin = Pin { right: corner.contains('r'), bottom: corner.contains('b'), dx, dy };
        (!app.is_empty()).then(|| (app.to_string(), pin))
    }

    fn line(&self, app: &str) -> String {
        format!("{app}\t{}{}\t{}\t{}\n", if self.bottom { 'b' } else { 't' }, if self.right { 'r' } else { 'l' }, self.dx, self.dy)
    }
}

/// The app the badge is showing for (the foreground window): its window,
/// process name and window rectangle.
fn app_window() -> (String, RECT) {
    unsafe {
        let fg = GetForegroundWindow();
        let mut win = RECT::default();
        let _ = GetWindowRect(fg, &mut win);
        let mut app = APP.lock().unwrap();
        if app.as_ref().is_none_or(|(h, _)| *h != fg.0 as isize) {
            *app = Some((fg.0 as isize, super::uia::process_of(fg)));
        }
        (app.as_ref().unwrap().1.clone(), win)
    }
}

/// Sets (or clears) the field the badge follows.
pub fn follow(field: Option<Vec<i32>>) {
    *FIELD.lock().unwrap() = field;
}

pub fn following() -> Option<Vec<i32>> {
    FIELD.lock().unwrap().clone()
}

/// Moves the badge to the visible part of its field, or hides it while the
/// field is scrolled out of view (`None`), keeping its state.
pub fn move_to(anchor: Option<RECT>) {
    *MOVE.lock().unwrap() = Some(anchor.unwrap_or_default());
    let hwnd = HWND(HWND_BADGE.load(Ordering::Relaxed) as *mut _);
    if !hwnd.0.is_null() {
        unsafe {
            let _ = PostMessageW(Some(hwnd), WM_APP_BADGE, WPARAM(0), LPARAM(0));
        }
    }
}

/// The badge's rectangle on screen, if it is showing.
pub fn screen_rect() -> Option<RECT> {
    let r = *DRAWN.lock().unwrap();
    (r.right > r.left).then_some(r)
}

/// Forgets where the badge was dragged to in every app; it follows the
/// field again.
pub fn unpin() {
    PINS.lock().unwrap().clear();
    if let Some(path) = PIN_FILE.lock().unwrap().as_ref() {
        let _ = std::fs::remove_file(path);
    }
    let anchor = *LAST_ANCHOR.lock().unwrap();
    move_to(Some(anchor));
}

/// Creates the (hidden) badge window. Call on the UI thread. `pin_file`
/// remembers where the user dragged the badge in each app.
pub fn create(pin_file: PathBuf) -> windows::core::Result<HWND> {
    // (A single "x y" line from the first version doesn't parse and is dropped.)
    let saved = std::fs::read_to_string(&pin_file).unwrap_or_default().lines().filter_map(Pin::parse).collect();
    *PINS.lock().unwrap() = saved;
    *PIN_FILE.lock().unwrap() = Some(pin_file);
    unsafe {
        let instance = GetModuleHandleW(None)?;
        let class = WNDCLASSW {
            lpfnWndProc: Some(wnd_proc),
            hInstance: instance.into(),
            lpszClassName: w!("OpenProofBadge"),
            hCursor: LoadCursorW(None, IDC_HAND)?,
            ..Default::default()
        };
        RegisterClassW(&class);
        let hwnd = CreateWindowExW(
            WS_EX_LAYERED | WS_EX_TOPMOST | WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE,
            w!("OpenProofBadge"),
            w!("OpenProof"),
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
        HWND_BADGE.store(hwnd.0 as isize, Ordering::Relaxed);
        Ok(hwnd)
    }
}

/// Shows `state` anchored to the bottom-right of `anchor`. Safe to call
/// from any thread.
pub fn show(state: BadgeState, anchor: RECT) {
    *PENDING.lock().unwrap() = Some((state, anchor));
    let hwnd = HWND(HWND_BADGE.load(Ordering::Relaxed) as *mut _);
    if !hwnd.0.is_null() {
        unsafe {
            let _ = PostMessageW(Some(hwnd), WM_APP_BADGE, WPARAM(0), LPARAM(0));
        }
    }
}

pub fn hide() {
    show(BadgeState::Hidden, RECT::default());
}

pub fn current() -> BadgeState {
    *CURRENT.lock().unwrap()
}

unsafe extern "system" fn wnd_proc(hwnd: HWND, msg: u32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    match msg {
        WM_APP_BADGE => {
            let pending = PENDING.lock().unwrap().take();
            let moved = MOVE.lock().unwrap().take();
            if pending.is_some() || moved.is_some() {
                let (state, mut anchor) = pending.unwrap_or_else(|| (current(), *LAST_ANCHOR.lock().unwrap()));
                if let Some(m) = moved
                    && state != BadgeState::Hidden
                {
                    anchor = m;
                }
                render(hwnd, state, anchor);
            }
            LRESULT(0)
        }
        WM_TIMER if wparam.0 == CLEAN_HIDE_TIMER => {
            unsafe {
                let _ = KillTimer(Some(hwnd), CLEAN_HIDE_TIMER);
            }
            if current() == BadgeState::Clean {
                render(hwnd, BadgeState::Hidden, RECT::default());
            }
            LRESULT(0)
        }
        WM_TIMER if wparam.0 == ANIM_TIMER => {
            if current() == BadgeState::Checking {
                FRAME.fetch_add(1, Ordering::Relaxed);
                let anchor = *LAST_ANCHOR.lock().unwrap();
                render(hwnd, BadgeState::Checking, anchor);
            } else {
                unsafe {
                    let _ = KillTimer(Some(hwnd), ANIM_TIMER);
                }
            }
            LRESULT(0)
        }
        WM_MOUSEACTIVATE => LRESULT(MA_NOACTIVATE as isize),
        WM_LBUTTONDOWN => {
            let drawn = *DRAWN.lock().unwrap();
            *PRESS.lock().unwrap() = Some((cursor(), POINT { x: drawn.left, y: drawn.top }, false));
            unsafe {
                let _ = SetCapture(hwnd);
            }
            LRESULT(0)
        }
        WM_MOUSEMOVE => {
            if !HOVER.swap(true, Ordering::Relaxed) {
                let mut tme = TRACKMOUSEEVENT { cbSize: std::mem::size_of::<TRACKMOUSEEVENT>() as u32, dwFlags: TME_LEAVE, hwndTrack: hwnd, dwHoverTime: 0 };
                unsafe {
                    let _ = TrackMouseEvent(&mut tme);
                }
                redraw(hwnd);
                // The "!" badge: say again what went wrong.
                if current() == BadgeState::Error {
                    super::notice::show_last(*DRAWN.lock().unwrap());
                }
            }
            drag_step(hwnd);
            LRESULT(0)
        }
        WM_MOUSELEAVE => {
            HOVER.store(false, Ordering::Relaxed);
            redraw(hwnd);
            LRESULT(0)
        }
        WM_LBUTTONUP => {
            // The last mouse move can arrive after the release: drop the
            // badge where the cursor is now.
            drag_step(hwnd);
            let press = PRESS.lock().unwrap().take();
            unsafe {
                let _ = ReleaseCapture();
            }
            match press {
                Some((_, _, true)) => save_pin(),
                _ => CLICKED.store(true, Ordering::Relaxed),
            }
            redraw(hwnd);
            LRESULT(0)
        }
        WM_CAPTURECHANGED => {
            // Capture taken away mid-drag (Alt+Tab, a menu): keep the spot.
            if let Some((_, _, true)) = PRESS.lock().unwrap().take() {
                save_pin();
            }
            LRESULT(0)
        }
        WM_RBUTTONUP => {
            RIGHT_CLICKED.store(true, Ordering::Relaxed);
            LRESULT(0)
        }
        _ => unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) },
    }
}

fn cursor() -> POINT {
    let mut p = POINT::default();
    unsafe {
        let _ = GetCursorPos(&mut p);
    }
    p
}

/// While the badge is pressed, moves it with the cursor once it has gone
/// further than a click's wobble.
fn drag_step(hwnd: HWND) {
    let moved_to = PRESS.lock().unwrap().as_mut().and_then(|(start, corner, dragging)| {
        let now = cursor();
        let (dx, dy) = (now.x - start.x, now.y - start.y);
        let slop = unsafe { GetSystemMetrics(SM_CXDRAG) }.max(2);
        *dragging |= dx.abs() > slop || dy.abs() > slop;
        dragging.then_some(POINT { x: corner.x + dx, y: corner.y + dy })
    });
    if let Some(p) = moved_to {
        *DRAG_AT.lock().unwrap() = Some(p);
        redraw(hwnd);
    }
}

/// Draws the current state again (after a hover change or a drag step).
fn redraw(hwnd: HWND) {
    let anchor = *LAST_ANCHOR.lock().unwrap();
    render(hwnd, current(), anchor);
}

/// Remembers where the badge was dropped, for the app it is showing in.
fn save_pin() {
    if DRAG_AT.lock().unwrap().take().is_none() {
        return;
    }
    // Where it was drawn last (the drag position kept on screen).
    let r = *DRAWN.lock().unwrap();
    let (app, win) = app_window();
    if app.is_empty() || r.right <= r.left {
        return;
    }
    let pin = Pin::new(POINT { x: r.left, y: r.top }, win, r.right - r.left);
    let mut pins = PINS.lock().unwrap();
    pins.retain(|(a, _)| *a != app);
    pins.push((app, pin));
    if let Some(path) = PIN_FILE.lock().unwrap().as_ref() {
        let _ = std::fs::write(path, pins.iter().map(|(a, p)| p.line(a)).collect::<String>());
    }
}

fn render(hwnd: HWND, state: BadgeState, anchor: RECT) {
    let was = std::mem::replace(&mut *CURRENT.lock().unwrap(), state);
    *LAST_ANCHOR.lock().unwrap() = anchor;
    unsafe {
        if state == BadgeState::Checking && was != BadgeState::Checking {
            FRAME.store(0, Ordering::Relaxed);
            SetTimer(Some(hwnd), ANIM_TIMER, 33, None);
        } else if state != BadgeState::Checking {
            let _ = KillTimer(Some(hwnd), ANIM_TIMER);
        }
    }
    crate::server::set_status(serde_json::json!({
        "badge": format!("{state:?}"),
        "anchor": [anchor.left, anchor.top, anchor.right, anchor.bottom],
        "at_ms": super::input::now_ms(),
    }));
    unsafe {
        if state == BadgeState::Hidden || (anchor.right - anchor.left) < 8 {
            let _ = ShowWindow(hwnd, SW_HIDE);
            *DRAWN.lock().unwrap() = RECT::default();
            return;
        }
        let dpi = GetDpiForWindow(hwnd).max(96);
        let size = (SIZE * dpi / 96) as i32;
        let margin = (4 * dpi / 96) as i32;
        // A tall field scrolled partly out of view (a web page's text box)
        // reports its full size: use only the part inside the app's window.
        let anchor = visible_part(anchor);
        // Where it is being dragged, else where it was dropped in this app,
        // else inside the field's bottom-right corner; clamped to the
        // visible monitor.
        let pinned = DRAG_AT.lock().unwrap().or_else(|| {
            let (app, win) = app_window();
            PINS.lock().unwrap().iter().find(|(a, _)| *a == app).map(|(_, p)| p.place(win, size))
        });
        let (mut x, mut y) = match pinned {
            Some(p) => (p.x, p.y),
            None => (anchor.right - size - margin, anchor.bottom - size - margin),
        };
        let here = RECT { left: x, top: y, right: x + size, bottom: y + size };
        let mon = MonitorFromRect(&here, MONITOR_DEFAULTTONEAREST);
        let mut info = MONITORINFO { cbSize: std::mem::size_of::<MONITORINFO>() as u32, ..Default::default() };
        if GetMonitorInfoW(mon, &mut info).as_bool() {
            let wa = info.rcWork;
            x = x.clamp(wa.left, wa.right - size);
            y = y.clamp(wa.top, wa.bottom - size);
        }
        let (color, label): ((u8, u8, u8), String) = match state {
            BadgeState::Checking => ((10, 132, 255), String::new()),
            BadgeState::Clean => ((52, 199, 89), "\u{2713}".into()),
            BadgeState::Issues(n) => ((255, 59, 48), if n > 9 { "9+".into() } else { n.to_string() }),
            BadgeState::Error => ((255, 149, 0), "!".into()),
            BadgeState::Hidden => unreachable!(),
        };
        let dots = (state == BadgeState::Checking).then(|| FRAME.load(Ordering::Relaxed));
        let alpha = if HOVER.load(Ordering::Relaxed) || PRESS.lock().unwrap().is_some() { 255 } else { RESTING_ALPHA };
        let _ = paint_layered(hwnd, x, y, size, color, &label, dpi, dots, alpha);
        *DRAWN.lock().unwrap() = RECT { left: x, top: y, right: x + size, bottom: y + size };
        crate::server::set_status(serde_json::json!({
            "badge": format!("{state:?}"),
            "anchor": [anchor.left, anchor.top, anchor.right, anchor.bottom],
            "rect": [x, y, x + size, y + size],
            "at_ms": super::input::now_ms(),
        }));
        let _ = SetWindowPos(hwnd, Some(HWND_TOPMOST), 0, 0, 0, 0, SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE | SWP_SHOWWINDOW);
        if state == BadgeState::Clean {
            SetTimer(Some(hwnd), CLEAN_HIDE_TIMER, 1800, None);
        }
    }
}

/// `anchor` clipped to the foreground window, when they overlap.
fn visible_part(anchor: RECT) -> RECT {
    let mut win = RECT::default();
    unsafe {
        if GetWindowRect(GetForegroundWindow(), &mut win).is_err() {
            return anchor;
        }
    }
    let clipped = RECT { left: anchor.left.max(win.left), top: anchor.top.max(win.top), right: anchor.right.min(win.right), bottom: anchor.bottom.min(win.bottom) };
    if clipped.right - clipped.left >= 8 && clipped.bottom - clipped.top >= 8 { clipped } else { anchor }
}

/// Draws an anti-aliased disc with centred white text into a per-pixel
/// alpha bitmap and hands it to the layered window.
/// With `dots`, draws three white dots bouncing in a wave (animation frame
/// number) instead of the label. `alpha` fades the whole badge.
#[allow(clippy::too_many_arguments)]
unsafe fn paint_layered(hwnd: HWND, x: i32, y: i32, size: i32, (r, g, b): (u8, u8, u8), label: &str, dpi: u32, dots: Option<u32>, alpha: u8) -> bool {
    unsafe {
        let Some(pixel_count) = size.checked_mul(size).filter(|&n| size > 0 && n > 0) else {
            return false;
        };
        let screen = GetDC(None);
        if screen.0.is_null() {
            return false;
        }
        let mem = CreateCompatibleDC(Some(screen));
        if mem.0.is_null() {
            ReleaseDC(None, screen);
            return false;
        }
        let bmi = BITMAPINFO {
            bmiHeader: BITMAPINFOHEADER {
                biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32,
                biWidth: size,
                biHeight: -size,
                biPlanes: 1,
                biBitCount: 32,
                biCompression: BI_RGB.0,
                ..Default::default()
            },
            ..Default::default()
        };
        let mut bits: *mut core::ffi::c_void = std::ptr::null_mut();
        let Ok(dib) = CreateDIBSection(Some(mem), &bmi, DIB_RGB_COLORS, &mut bits, None, 0) else {
            let _ = DeleteDC(mem);
            ReleaseDC(None, screen);
            return false;
        };
        if bits.is_null() {
            let _ = DeleteObject(dib.into());
            let _ = DeleteDC(mem);
            ReleaseDC(None, screen);
            return false;
        }
        let old = SelectObject(mem, dib.into());
        if old.0.is_null() || old.0 as isize == -1 {
            let _ = DeleteObject(dib.into());
            let _ = DeleteDC(mem);
            ReleaseDC(None, screen);
            return false;
        }
        let cleanup = || {
            SelectObject(mem, old);
            let _ = DeleteObject(dib.into());
            let _ = DeleteDC(mem);
            ReleaseDC(None, screen);
        };

        // A new DIB's contents are unspecified, including when no text is drawn.
        std::ptr::write_bytes(bits as *mut u32, 0, pixel_count as usize);

        // 1. Render the label as a white-on-black coverage mask.
        // Checking uses dots and an empty label. DrawTextW can dereference the
        // dangling pointer of an empty Vec even when its character count is 0.
        if !label.is_empty() {
            let font = CreateFontW(
                -((if label.chars().count() > 1 { 8 } else { 9 }) * dpi as i32 / 96),
                0,
                0,
                0,
                FW_SEMIBOLD.0 as i32,
                0,
                0,
                0,
                DEFAULT_CHARSET,
                OUT_DEFAULT_PRECIS,
                CLIP_DEFAULT_PRECIS,
                ANTIALIASED_QUALITY,
                (DEFAULT_PITCH.0 | FF_SWISS.0) as u32,
                w!("Segoe UI"),
            );
            if font.0.is_null() {
                cleanup();
                return false;
            }
            let old_font = SelectObject(mem, font.into());
            if old_font.0.is_null() || old_font.0 as isize == -1 {
                let _ = DeleteObject(font.into());
                cleanup();
                return false;
            }
            SetBkMode(mem, TRANSPARENT);
            SetTextColor(mem, COLORREF(0x00FF_FFFF));
            let mut rc = RECT { left: 0, top: 0, right: size, bottom: size };
            let mut wide: Vec<u16> = label.encode_utf16().chain(std::iter::once(0)).collect();
            let text_len = wide.len() - 1;
            // Keep the terminator in allocated storage, outside the explicit count.
            DrawTextW(mem, &mut wide[..text_len], &mut rc, DT_CENTER | DT_VCENTER | DT_SINGLELINE | DT_NOPREFIX);
            SelectObject(mem, old_font);
            let _ = DeleteObject(font.into());
        }
        let _ = GdiFlush();

        // 2. Composite: AA disc in the badge colour, white text on top, premultiplied.
        let px = std::slice::from_raw_parts_mut(bits as *mut u32, pixel_count as usize);
        let c = (size as f32 - 1.0) / 2.0;
        let radius = size as f32 / 2.0 - 0.5;
        let s = dpi as f32 / 96.0;
        // Three dots, each lifting in turn: (centre x, centre y, radius).
        let dot_list: Vec<(f32, f32, f32)> = dots.map_or_else(Vec::new, |f| {
            (0..3)
                .map(|k| {
                    let phase = f as f32 * 0.21 - k as f32 * 0.85;
                    let lift = phase.sin().max(0.0);
                    (c + (k as f32 - 1.0) * 3.5 * s, c + 0.7 * s - lift * 2.2 * s, (1.1 + 0.25 * lift) * s)
                })
                .collect()
        });
        for yy in 0..size {
            for xx in 0..size {
                let i = (yy * size + xx) as usize;
                let dot_a = dot_list
                    .iter()
                    .map(|(dx, dy, dr)| (dr - ((xx as f32 - dx).powi(2) + (yy as f32 - dy).powi(2)).sqrt() + 0.5).clamp(0.0, 1.0))
                    .fold(0.0f32, f32::max);
                let text_a = ((px[i] & 0xFF) as f32 / 255.0).max(dot_a); // blue channel of the white text
                let d = ((xx as f32 - c).powi(2) + (yy as f32 - c).powi(2)).sqrt();
                let disc_a = (radius - d + 0.5).clamp(0.0, 1.0);
                let a = disc_a;
                let mix = |bg: u8| ((bg as f32 * (1.0 - text_a) + 255.0 * text_a) * a) as u32;
                px[i] = ((a * 255.0) as u32) << 24 | mix(r) << 16 | mix(g) << 8 | mix(b);
            }
        }

        let dst = POINT { x, y };
        let src = POINT { x: 0, y: 0 };
        let sz = SIZE { cx: size, cy: size };
        let blend = BLENDFUNCTION { BlendOp: AC_SRC_OVER as u8, BlendFlags: 0, SourceConstantAlpha: alpha, AlphaFormat: AC_SRC_ALPHA as u8 };
        let updated = UpdateLayeredWindow(hwnd, Some(screen), Some(&dst), Some(&sz), Some(mem), Some(&src), COLORREF(0), Some(&blend), ULW_ALPHA).is_ok();

        cleanup();
        updated
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pins_keep_their_corner_when_the_window_changes() {
        let win = RECT { left: -13, top: -13, right: 2893, bottom: 1717 };
        // Near the bottom-left (beside T3 Code's message box).
        let pin = Pin::new(POINT { x: 667, y: 1397 }, win, 30);
        assert!(!pin.right && pin.bottom);
        assert_eq!(pin.place(win, 30), POINT { x: 667, y: 1397 });
        // The window shrinks to its left half: same distance from the bottom-left.
        let half = RECT { left: 0, top: 0, right: 1440, bottom: 900 };
        assert_eq!(pin.place(half, 30), POINT { x: 680, y: 900 - 30 - pin.dy });
        // Never outside the window.
        let tiny = RECT { left: 100, top: 100, right: 300, bottom: 200 };
        let p = pin.place(tiny, 30);
        assert!(p.x >= 100 && p.x <= 270 && p.y >= 100 && p.y <= 170);
        // Saved and read back, with spaces in the app's name.
        assert_eq!(Pin::parse(pin.line("t3 code (nightly)").trim_end()), Some(("t3 code (nightly)".to_string(), pin)));
        // The first version's "x y" file is dropped.
        assert_eq!(Pin::parse("667 1397"), None);
    }

    struct TestWindow(HWND);

    impl Drop for TestWindow {
        fn drop(&mut self) {
            unsafe {
                let _ = DestroyWindow(self.0);
            }
        }
    }

    /// Calls the real GDI/DIB/DrawTextW/UpdateLayeredWindow path without the
    /// app, model, hooks, global input, clipboard, timers or a visible window.
    #[test]
    fn layered_badge_renders_checking_frames_and_text_without_activation() {
        std::thread::spawn(|| unsafe {
            // The stock class avoids badge globals; WS_VISIBLE is never set.
            // paint_layered uploads pixels but does not show/activate windows.
            let window = TestWindow(CreateWindowExW(
                WS_EX_LAYERED | WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE,
                w!("STATIC"),
                w!("OpenProof badge renderer regression"),
                WS_POPUP,
                0, 0, 1, 1,
                None, None, None, None,
            ).expect("create hidden layered test window"));

            for dpi in [96, 144, 192] {
                let size = (SIZE * dpi / 96) as i32;
                // The original crash happened with this empty Checking label.
                for frame in 0..120 {
                    assert!(paint_layered(window.0, 0, 0, size, (10, 132, 255), "", dpi, Some(frame), RESTING_ALPHA), "Checking frame {frame}, DPI {dpi}");
                }
                // Also cover an empty mask without dots and every text shape:
                // Clean, zero/single-digit Issues, capped Issues, and Error.
                for (label, color) in [
                    ("", (10, 132, 255)),
                    ("\u{2713}", (52, 199, 89)),
                    ("0", (255, 59, 48)),
                    ("1", (255, 59, 48)),
                    ("9", (255, 59, 48)),
                    ("9+", (255, 59, 48)),
                    ("!", (255, 149, 0)),
                ] {
                    assert!(paint_layered(window.0, 0, 0, size, color, label, dpi, None, 255), "label {label:?}, DPI {dpi}");
                }
                assert!(!IsWindowVisible(window.0).as_bool(), "test window must stay hidden");
            }
        }).join().expect("badge renderer thread");
    }
}
