//! A small message beside the badge that says, in plain words, why
//! something did not work ("Your change was not applied: WhatsApp did not
//! accept the paste…"). It never takes focus, fades after a few seconds,
//! closes on a click, and comes back when the mouse is on the "!" badge.

use std::sync::Mutex;
use std::sync::atomic::{AtomicIsize, Ordering};

use windows::Win32::Foundation::{COLORREF, HWND, LPARAM, LRESULT, RECT, WPARAM};
use windows::Win32::Graphics::Gdi::*;
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::HiDpi::GetDpiForWindow;
use windows::Win32::UI::WindowsAndMessaging::*;
use windows::core::w;

const WM_APP_NOTICE: u32 = WM_APP + 7;
const HIDE_TIMER: usize = 1;
static HWND_NOTICE: AtomicIsize = AtomicIsize::new(0);
/// What to show next: (title, body, anchor). `None` hides it.
static PENDING: Mutex<Option<Option<(String, String, RECT)>>> = Mutex::new(None);
/// The last problem (for the "!" badge's hover).
static LAST: Mutex<Option<(String, String)>> = Mutex::new(None);
/// The message on screen now.
static SHOWN: Mutex<Option<(String, String)>> = Mutex::new(None);
/// Width of the text at 96 DPI.
const WIDTH: i32 = 300;
const PAD: i32 = 10;

/// Creates the (hidden) notice window. Call on the UI thread.
pub fn create() -> windows::core::Result<HWND> {
    unsafe {
        let instance = GetModuleHandleW(None)?;
        let class = WNDCLASSW {
            lpfnWndProc: Some(wnd_proc),
            hInstance: instance.into(),
            lpszClassName: w!("OpenProofNotice"),
            hCursor: LoadCursorW(None, IDC_ARROW)?,
            ..Default::default()
        };
        RegisterClassW(&class);
        let hwnd = CreateWindowExW(
            WS_EX_LAYERED | WS_EX_TOPMOST | WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE,
            w!("OpenProofNotice"),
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
        let _ = SetLayeredWindowAttributes(hwnd, COLORREF(0), 242, LWA_ALPHA);
        HWND_NOTICE.store(hwnd.0 as isize, Ordering::Relaxed);
        Ok(hwnd)
    }
}

/// Shows `title` (bold) and `body` next to `anchor` (the badge or the field;
/// an empty rectangle means the bottom-right of the screen). Safe to call
/// from any thread.
pub fn show(title: &str, body: &str, anchor: RECT) {
    remember(title, body);
    post(Some((title.to_string(), body.to_string(), anchor)));
}

/// Keeps a problem to show when the mouse is on the "!" badge, without
/// showing it now (a check that could not reach the model).
pub fn remember(title: &str, body: &str) {
    *LAST.lock().unwrap() = Some((title.to_string(), body.to_string()));
}

/// Shows the last message again, if there was one (the "!" badge is hovered).
pub fn show_last(anchor: RECT) {
    let last = LAST.lock().unwrap().clone();
    if let Some((title, body)) = last {
        post(Some((title, body, anchor)));
    }
}

fn post(next: Option<(String, String, RECT)>) {
    *PENDING.lock().unwrap() = Some(next);
    let hwnd = HWND(HWND_NOTICE.load(Ordering::Relaxed) as *mut _);
    if !hwnd.0.is_null() {
        unsafe {
            let _ = PostMessageW(Some(hwnd), WM_APP_NOTICE, WPARAM(0), LPARAM(0));
        }
    }
}

fn font(dpi: u32, bold: bool) -> HFONT {
    unsafe {
        CreateFontW(
            -(12 * dpi as i32 / 96),
            0,
            0,
            0,
            if bold { FW_SEMIBOLD.0 as i32 } else { FW_NORMAL.0 as i32 },
            0,
            0,
            0,
            DEFAULT_CHARSET,
            OUT_DEFAULT_PRECIS,
            CLIP_DEFAULT_PRECIS,
            CLEARTYPE_QUALITY,
            (DEFAULT_PITCH.0 | FF_SWISS.0) as u32,
            w!("Segoe UI"),
        )
    }
}

/// Measures (with `DT_CALCRECT`) or draws `text` wrapped to `rc`'s width.
fn text(dc: HDC, text: &str, rc: &mut RECT, measure: bool) {
    if text.is_empty() {
        rc.bottom = rc.top;
        return;
    }
    let mut wide: Vec<u16> = text.encode_utf16().chain(std::iter::once(0)).collect();
    let len = wide.len() - 1;
    let flags = DT_WORDBREAK | DT_NOPREFIX | DT_LEFT | if measure { DT_CALCRECT } else { DRAW_TEXT_FORMAT(0) };
    unsafe {
        DrawTextW(dc, &mut wide[..len], rc, flags);
    }
}

/// Lays the message out: the window's size and where the body starts.
fn layout(dc: HDC, dpi: u32, title: &str, body: &str) -> (i32, i32, i32) {
    let s = |v: i32| v * dpi as i32 / 96;
    unsafe {
        let bold = font(dpi, true);
        let old = SelectObject(dc, bold.into());
        let mut t = RECT { left: 0, top: 0, right: s(WIDTH), bottom: 0 };
        text(dc, title, &mut t, true);
        let normal = font(dpi, false);
        SelectObject(dc, normal.into());
        let mut b = RECT { left: 0, top: 0, right: s(WIDTH), bottom: 0 };
        text(dc, body, &mut b, true);
        SelectObject(dc, old);
        let _ = DeleteObject(bold.into());
        let _ = DeleteObject(normal.into());
        let gap = if body.is_empty() { 0 } else { s(4) };
        let width = t.right.max(b.right).max(s(120)) + 2 * s(PAD);
        let height = (t.bottom - t.top) + gap + (b.bottom - b.top) + 2 * s(PAD);
        (width, height, s(PAD) + (t.bottom - t.top) + gap)
    }
}

/// Where the message goes: under the anchor, or above it near the bottom of
/// the screen, kept on the anchor's monitor.
fn place(anchor: RECT, width: i32, height: i32, dpi: u32) -> (i32, i32) {
    let gap = 6 * dpi as i32 / 96;
    unsafe {
        let mon = if anchor.right > anchor.left { MonitorFromRect(&anchor, MONITOR_DEFAULTTONEAREST) } else { MonitorFromWindow(GetForegroundWindow(), MONITOR_DEFAULTTOPRIMARY) };
        let mut info = MONITORINFO { cbSize: std::mem::size_of::<MONITORINFO>() as u32, ..Default::default() };
        let wa = if GetMonitorInfoW(mon, &mut info).as_bool() { info.rcWork } else { RECT { left: 0, top: 0, right: 1920, bottom: 1080 } };
        if anchor.right <= anchor.left {
            return (wa.right - width - 2 * gap, wa.bottom - height - 2 * gap);
        }
        let x = (anchor.right - width).clamp(wa.left, (wa.right - width).max(wa.left));
        let below = anchor.bottom + gap;
        let y = if below + height <= wa.bottom { below } else { (anchor.top - gap - height).max(wa.top) };
        (x, y)
    }
}

/// Draws the message into `dc`, which covers `rc`.
fn paint(dc: HDC, rc: RECT, dpi: u32, title: &str, body: &str) {
    unsafe {
        let bg = CreateSolidBrush(COLORREF(0x0030_2C2C)); // dark grey (BGR)
        FillRect(dc, &rc, bg);
        let _ = DeleteObject(bg.into());
        // An orange edge, the "!" badge's colour.
        let edge = CreateSolidBrush(COLORREF(0x0000_95FF));
        FillRect(dc, &RECT { left: 0, top: 0, right: (3 * dpi / 96) as i32, bottom: rc.bottom }, edge);
        let _ = DeleteObject(edge.into());
        let (_, _, body_top) = layout(dc, dpi, title, body);
        let pad = PAD * dpi as i32 / 96;
        SetBkMode(dc, TRANSPARENT);
        SetTextColor(dc, COLORREF(0x00FF_FFFF));
        let bold = font(dpi, true);
        let old = SelectObject(dc, bold.into());
        let mut t = RECT { left: pad, top: pad, right: rc.right - pad, bottom: body_top };
        text(dc, title, &mut t, false);
        let normal = font(dpi, false);
        SelectObject(dc, normal.into());
        SetTextColor(dc, COLORREF(0x00E0_E0E0));
        let mut b = RECT { left: pad, top: body_top, right: rc.right - pad, bottom: rc.bottom - pad };
        text(dc, body, &mut b, false);
        SelectObject(dc, old);
        let _ = DeleteObject(bold.into());
        let _ = DeleteObject(normal.into());
    }
}

unsafe extern "system" fn wnd_proc(hwnd: HWND, msg: u32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    match msg {
        WM_APP_NOTICE => {
            let Some(next) = PENDING.lock().unwrap().take() else { return LRESULT(0) };
            unsafe {
                let _ = KillTimer(Some(hwnd), HIDE_TIMER);
                let Some((title, body, anchor)) = next else {
                    let _ = ShowWindow(hwnd, SW_HIDE);
                    return LRESULT(0);
                };
                let dpi = GetDpiForWindow(hwnd).max(96);
                let dc = GetDC(Some(hwnd));
                let (width, height, _) = layout(dc, dpi, &title, &body);
                ReleaseDC(Some(hwnd), dc);
                let (x, y) = place(anchor, width, height, dpi);
                *SHOWN.lock().unwrap() = Some((title.clone(), body.clone()));
                let r = 8 * dpi as i32 / 96;
                let region = CreateRoundRectRgn(0, 0, width + 1, height + 1, r, r);
                let _ = SetWindowRgn(hwnd, Some(region), false);
                let _ = SetWindowPos(hwnd, Some(HWND_TOPMOST), x, y, width, height, SWP_NOACTIVATE | SWP_SHOWWINDOW);
                let _ = InvalidateRect(Some(hwnd), None, true);
                // Long enough to read: about 4 words a second, at least 6 s.
                let words = (title.split_whitespace().count() + body.split_whitespace().count()) as u32;
                SetTimer(Some(hwnd), HIDE_TIMER, (words * 250).clamp(6000, 20000), None);
            }
            LRESULT(0)
        }
        WM_PAINT => unsafe {
            let mut ps = PAINTSTRUCT::default();
            let dc = BeginPaint(hwnd, &mut ps);
            let mut rc = RECT::default();
            let _ = GetClientRect(hwnd, &mut rc);
            if let Some((title, body)) = SHOWN.lock().unwrap().clone() {
                paint(dc, rc, GetDpiForWindow(hwnd).max(96), &title, &body);
            }
            let _ = EndPaint(hwnd, &ps);
            LRESULT(0)
        },
        WM_TIMER if wparam.0 == HIDE_TIMER => unsafe {
            let _ = KillTimer(Some(hwnd), HIDE_TIMER);
            let _ = ShowWindow(hwnd, SW_HIDE);
            LRESULT(0)
        },
        WM_MOUSEACTIVATE => LRESULT(MA_NOACTIVATE as isize),
        WM_LBUTTONUP | WM_RBUTTONUP => unsafe {
            let _ = KillTimer(Some(hwnd), HIDE_TIMER);
            let _ = ShowWindow(hwnd, SW_HIDE);
            LRESULT(0)
        },
        _ => unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) },
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Lays out and draws a real message into an off-screen bitmap (no
    /// window is shown), checks the text wraps inside it, and saves it as
    /// a BMP in the temp folder (OPENPROOF_NOTICE_BMP) to look at.
    #[test]
    fn notice_wraps_and_draws_its_text_off_screen() {
        let title = "Your change was not applied";
        let body = "OpenProof pasted the change, but WhatsApp did not show it within 1.5 seconds. Check the message. Click the badge to try again.";
        unsafe {
            let screen = GetDC(None);
            let dc = CreateCompatibleDC(Some(screen));
            for dpi in [96u32, 192] {
                let (width, height, body_top) = layout(dc, dpi, title, body);
                let s = |v: i32| v * dpi as i32 / 96;
                assert!(width <= s(WIDTH + 2 * PAD) && width >= s(120), "width {width} at {dpi} DPI");
                // The body wraps onto several lines below the title.
                assert!(body_top > s(PAD) && height - body_top > s(3 * 14), "height {height}, body at {body_top}, {dpi} DPI");
                let bmi = BITMAPINFO {
                    bmiHeader: BITMAPINFOHEADER { biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32, biWidth: width, biHeight: -height, biPlanes: 1, biBitCount: 32, biCompression: BI_RGB.0, ..Default::default() },
                    ..Default::default()
                };
                let mut bits: *mut core::ffi::c_void = std::ptr::null_mut();
                let dib = CreateDIBSection(Some(dc), &bmi, DIB_RGB_COLORS, &mut bits, None, 0).expect("DIB");
                let old = SelectObject(dc, dib.into());
                paint(dc, RECT { left: 0, top: 0, right: width, bottom: height }, dpi, title, body);
                let _ = GdiFlush();
                let px = std::slice::from_raw_parts(bits as *const u32, (width * height) as usize);
                let light = px.iter().filter(|p| (**p & 0xFF) > 0xC0).count();
                assert!(light > 200, "only {light} text pixels drawn at {dpi} DPI");
                if let Some(dir) = std::env::var_os("OPENPROOF_NOTICE_BMP") {
                    let mut file = Vec::new();
                    let data = (width * height * 4) as u32;
                    file.extend_from_slice(b"BM");
                    file.extend_from_slice(&(54 + data).to_le_bytes());
                    file.extend_from_slice(&[0; 4]);
                    file.extend_from_slice(&54u32.to_le_bytes());
                    file.extend_from_slice(&40u32.to_le_bytes());
                    file.extend_from_slice(&width.to_le_bytes());
                    file.extend_from_slice(&(-height).to_le_bytes());
                    file.extend_from_slice(&1u16.to_le_bytes());
                    file.extend_from_slice(&32u16.to_le_bytes());
                    file.extend_from_slice(&[0; 24]);
                    for p in px {
                        file.extend_from_slice(&(p | 0xFF00_0000).to_le_bytes());
                    }
                    std::fs::write(std::path::Path::new(&dir).join(format!("notice-{dpi}.bmp")), file).unwrap();
                }
                SelectObject(dc, old);
                let _ = DeleteObject(dib.into());
            }
            let _ = DeleteDC(dc);
            ReleaseDC(None, screen);
        }
    }
}
