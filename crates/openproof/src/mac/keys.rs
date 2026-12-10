//! Pasting through the clipboard (Cmd+V), for apps that refuse an
//! Accessibility edit, with the clipboard's text put back afterwards. The
//! same approach as OpenWhisper's `mac_text_inserter.rs`.

use std::ffi::c_void;
use std::time::{Duration, Instant};

const KEY_V: u16 = 9;
const FLAG_COMMAND: u64 = 0x0010_0000;
const HID_EVENT_TAP: u32 = 0;
/// The app reads the clipboard a moment after Cmd+V; keep our text there
/// until the change shows, and a little longer.
const PASTE_SETTLE: Duration = Duration::from_millis(300);

#[link(name = "CoreGraphics", kind = "framework")]
unsafe extern "C" {
    fn CGEventCreateKeyboardEvent(source: *const c_void, key: u16, down: bool) -> *mut c_void;
    fn CGEventSetFlags(event: *mut c_void, flags: u64);
    fn CGEventPost(tap: u32, event: *mut c_void);
    fn CFRelease(cf: *const c_void);
}

fn cmd_v() {
    for down in [true, false] {
        unsafe {
            let e = CGEventCreateKeyboardEvent(std::ptr::null(), KEY_V, down);
            if e.is_null() {
                continue;
            }
            CGEventSetFlags(e, FLAG_COMMAND);
            CGEventPost(HID_EVENT_TAP, e);
            CFRelease(e);
        }
        std::thread::sleep(Duration::from_millis(15));
    }
}

/// Pastes `text` over the selection and waits (up to 1.5 s) until `shown`
/// says the app shows it. The clipboard's earlier text comes back either way.
pub fn paste(text: &str, shown: impl Fn() -> bool) -> Result<(), String> {
    let mut clipboard = arboard::Clipboard::new().map_err(|e| format!("the clipboard is busy ({e})"))?;
    let saved = clipboard.get_text().ok();
    clipboard.set_text(text.to_string()).map_err(|e| format!("the clipboard is busy ({e})"))?;
    cmd_v();
    let deadline = Instant::now() + Duration::from_millis(1500);
    let mut ok = shown();
    while !ok && Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(50));
        ok = shown();
    }
    std::thread::sleep(PASTE_SETTLE);
    if let Some(saved) = saved {
        let _ = clipboard.set_text(saved);
    }
    if ok { Ok(()) } else { Err("the app did not show the pasted text".into()) }
}
