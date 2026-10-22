//! The small round indicator at the corner of the field you are typing in:
//! grey while checking, green when clean, red with a count when there are
//! suggestions. It never takes focus; clicking it opens the review.

use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, AtomicIsize, AtomicU32, Ordering};

use windows::Win32::Foundation::{COLORREF, HWND, LPARAM, LRESULT, POINT, RECT, SIZE, WPARAM};
use windows::Win32::Graphics::Gdi::*;
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::HiDpi::GetDpiForWindow;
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
static HWND_BADGE: AtomicIsize = AtomicIsize::new(0);
static PENDING: Mutex<Option<(BadgeState, RECT)>> = Mutex::new(None);
static CURRENT: Mutex<BadgeState> = Mutex::new(BadgeState::Hidden);
/// Set when the user clicks the badge; the app polls it.
pub static CLICKED: AtomicBool = AtomicBool::new(false);
const CLEAN_HIDE_TIMER: usize = 1;
/// Drives the "checking" animation (about 30 frames a second).
const ANIM_TIMER: usize = 2;
static FRAME: AtomicU32 = AtomicU32::new(0);
static LAST_ANCHOR: Mutex<RECT> = Mutex::new(RECT { left: 0, top: 0, right: 0, bottom: 0 });

/// Creates the (hidden) badge window. Call on the UI thread.
pub fn create() -> windows::core::Result<HWND> {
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
            if let Some((state, anchor)) = PENDING.lock().unwrap().take() {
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
        WM_LBUTTONUP => {
            CLICKED.store(true, Ordering::Relaxed);
            LRESULT(0)
        }
        _ => unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) },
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
            return;
        }
        let dpi = GetDpiForWindow(hwnd).max(96);
        let size = (22 * dpi / 96) as i32;
        let margin = (6 * dpi / 96) as i32;
        // Inside the field's bottom-right corner, clamped to the visible monitor.
        let mut x = anchor.right - size - margin;
        let mut y = anchor.bottom - size - margin;
        let mon = MonitorFromRect(&anchor, MONITOR_DEFAULTTONEAREST);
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
        paint_layered(hwnd, x, y, size, color, &label, dpi, dots);
        let _ = SetWindowPos(hwnd, Some(HWND_TOPMOST), 0, 0, 0, 0, SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE | SWP_SHOWWINDOW);
        if state == BadgeState::Clean {
            SetTimer(Some(hwnd), CLEAN_HIDE_TIMER, 1800, None);
        }
    }
}

/// Draws an anti-aliased disc with centred white text into a per-pixel
/// alpha bitmap and hands it to the layered window.
/// With `dots`, draws three white dots bouncing in a wave (animation frame
/// number) instead of the label.
#[allow(clippy::too_many_arguments)]
unsafe fn paint_layered(hwnd: HWND, x: i32, y: i32, size: i32, (r, g, b): (u8, u8, u8), label: &str, dpi: u32, dots: Option<u32>) {
    unsafe {
        let screen = GetDC(None);
        let mem = CreateCompatibleDC(Some(screen));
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
            return;
        };
        let old = SelectObject(mem, dib.into());

        // 1. Render the label as a white-on-black coverage mask.
        let font = CreateFontW(
            -((if label.chars().count() > 1 { 11 } else { 13 }) * dpi as i32 / 96),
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
        let old_font = SelectObject(mem, font.into());
        SetBkMode(mem, TRANSPARENT);
        SetTextColor(mem, COLORREF(0x00FF_FFFF));
        let mut rc = RECT { left: 0, top: 0, right: size, bottom: size };
        let mut wide: Vec<u16> = label.encode_utf16().collect();
        DrawTextW(mem, &mut wide, &mut rc, DT_CENTER | DT_VCENTER | DT_SINGLELINE | DT_NOPREFIX);
        let _ = GdiFlush();

        // 2. Composite: AA disc in the badge colour, white text on top, premultiplied.
        let px = std::slice::from_raw_parts_mut(bits as *mut u32, (size * size) as usize);
        let c = (size as f32 - 1.0) / 2.0;
        let radius = size as f32 / 2.0 - 0.5;
        let s = dpi as f32 / 96.0;
        // Three dots, each lifting in turn: (centre x, centre y, radius).
        let dot_list: Vec<(f32, f32, f32)> = dots.map_or_else(Vec::new, |f| {
            (0..3)
                .map(|k| {
                    let phase = f as f32 * 0.21 - k as f32 * 0.85;
                    let lift = phase.sin().max(0.0);
                    (c + (k as f32 - 1.0) * 5.0 * s, c + 1.0 * s - lift * 3.2 * s, (1.6 + 0.35 * lift) * s)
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
        let blend = BLENDFUNCTION { BlendOp: AC_SRC_OVER as u8, BlendFlags: 0, SourceConstantAlpha: 255, AlphaFormat: AC_SRC_ALPHA as u8 };
        let _ = UpdateLayeredWindow(hwnd, Some(screen), Some(&dst), Some(&sz), Some(mem), Some(&src), COLORREF(0), Some(&blend), ULW_ALPHA);

        SelectObject(mem, old_font);
        let _ = DeleteObject(font.into());
        SelectObject(mem, old);
        let _ = DeleteObject(dib.into());
        let _ = DeleteDC(mem);
        ReleaseDC(None, screen);
    }
}
