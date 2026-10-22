//! Keyboard hook (notices finished sentences), simulated shortcuts,
//! clipboard-safe pasting and focus restoration.

use std::sync::atomic::{AtomicBool, AtomicIsize, AtomicU64, Ordering};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, WPARAM};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::System::Threading::{AttachThreadInput, GetCurrentThreadId};
use windows::Win32::UI::Input::KeyboardAndMouse::*;
use windows::Win32::UI::WindowsAndMessaging::*;

static HOOK: AtomicIsize = AtomicIsize::new(0);
/// Tests set OPENPROOF_ACCEPT_INJECTED=1 so simulated typing counts.
static ACCEPT_INJECTED: AtomicBool = AtomicBool::new(false);
/// Milliseconds since the epoch of the last real key press.
pub static LAST_KEY_MS: AtomicU64 = AtomicU64::new(0);
/// Set when a sentence-ending key was typed since the last check.
pub static SENTENCE_ENDED: AtomicBool = AtomicBool::new(false);
/// Set on any typing since the last check (Backspace edits too).
pub static TYPED: AtomicBool = AtomicBool::new(false);

pub fn now_ms() -> u64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_millis() as u64).unwrap_or(0)
}

unsafe extern "system" fn hook_proc(code: i32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    if code >= 0 {
        let info = unsafe { &*(lparam.0 as *const KBDLLHOOKSTRUCT) };
        let msg = wparam.0 as u32;
        let injected = info.flags.0 & LLKHF_INJECTED.0 != 0 && !ACCEPT_INJECTED.load(Ordering::Relaxed);
        if !injected && (msg == WM_KEYDOWN || msg == WM_SYSKEYDOWN) {
            LAST_KEY_MS.store(now_ms(), Ordering::Relaxed);
            TYPED.store(true, Ordering::Relaxed);
            let vk = VIRTUAL_KEY(info.vkCode as u16);
            let shift = unsafe { GetKeyState(VK_SHIFT.0 as i32) } < 0;
            // . ! ? and Enter end a sentence (US and UK layouts).
            let ends = vk == VK_RETURN
                || (vk == VK_OEM_PERIOD && !shift)
                || (vk == VK_1 && shift)
                || (vk == VK_OEM_2 && shift);
            if ends {
                SENTENCE_ENDED.store(true, Ordering::Relaxed);
            }
        }
    }
    unsafe { CallNextHookEx(Some(HHOOK(HOOK.load(Ordering::Relaxed) as *mut _)), code, wparam, lparam) }
}

/// Installs the low-level keyboard hook and pumps messages. Blocks; run it
/// on its own thread. The hook only flips atomics, so typing never lags.
pub fn run_keyboard_hook() {
    ACCEPT_INJECTED.store(std::env::var_os("OPENPROOF_ACCEPT_INJECTED").is_some(), Ordering::Relaxed);
    unsafe {
        let module = GetModuleHandleW(None).ok();
        match SetWindowsHookExW(WH_KEYBOARD_LL, Some(hook_proc), module.map(|m| m.into()), 0) {
            Ok(h) => HOOK.store(h.0 as isize, Ordering::Relaxed),
            Err(e) => {
                eprintln!("keyboard hook failed: {e}");
                return;
            }
        }
        let mut msg = MSG::default();
        while GetMessageW(&mut msg, None, 0, 0).as_bool() {}
    }
}

fn key(vk: VIRTUAL_KEY, up: bool) -> INPUT {
    INPUT {
        r#type: INPUT_KEYBOARD,
        Anonymous: INPUT_0 {
            ki: KEYBDINPUT { wVk: vk, wScan: 0, dwFlags: if up { KEYEVENTF_KEYUP } else { KEYBD_EVENT_FLAGS(0) }, time: 0, dwExtraInfo: 0 },
        },
    }
}

/// Presses Ctrl+<key>.
pub fn ctrl(vk: VIRTUAL_KEY) {
    let inputs = [key(VK_CONTROL, false), key(vk, false), key(vk, true), key(VK_CONTROL, true)];
    unsafe {
        SendInput(&inputs, std::mem::size_of::<INPUT>() as i32);
    }
}

/// Waits until the user lets go of the shortcut's modifier keys, so
/// simulated Ctrl+C is not seen as Ctrl+Alt+C.
pub fn wait_for_modifiers_released() {
    let deadline = Instant::now() + Duration::from_millis(1500);
    let held = || unsafe {
        [VK_CONTROL, VK_MENU, VK_SHIFT, VK_LWIN, VK_RWIN].iter().any(|k| GetAsyncKeyState(k.0 as i32) < 0)
    };
    while held() && Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(15));
    }
}

/// Brings `hwnd` back to the front with keyboard focus.
pub fn restore_focus(hwnd: HWND) {
    unsafe {
        if hwnd.0.is_null() || !IsWindow(Some(hwnd)).as_bool() {
            return;
        }
        if GetForegroundWindow() == hwnd {
            return;
        }
        let target = GetWindowThreadProcessId(hwnd, None);
        let me = GetCurrentThreadId();
        let attached = target != 0 && target != me && AttachThreadInput(me, target, true).as_bool();
        let _ = SetForegroundWindow(hwnd);
        if attached {
            let _ = AttachThreadInput(me, target, false);
        }
        std::thread::sleep(Duration::from_millis(60));
    }
}

/// Puts `text` on the clipboard, pastes it, then restores what was there.
pub fn paste_text(text: &str) -> Result<(), String> {
    let mut cb = arboard::Clipboard::new().map_err(|e| e.to_string())?;
    let previous = cb.get_text().ok();
    cb.set_text(text.to_string()).map_err(|e| e.to_string())?;
    std::thread::sleep(Duration::from_millis(30));
    ctrl(VK_V);
    // Give the target time to read the clipboard before restoring it.
    std::thread::sleep(Duration::from_millis(250));
    if let Some(prev) = previous {
        let _ = cb.set_text(prev);
    }
    Ok(())
}

/// Copies the selection (or, with nothing selected, the whole field) via
/// the clipboard, for apps UI Automation can't read. Restores the clipboard.
pub fn copy_selection_or_all() -> Option<(String, bool)> {
    let mut cb = arboard::Clipboard::new().ok()?;
    let previous = cb.get_text().ok();
    let marker = format!("openproof-{}", now_ms());
    cb.set_text(marker.clone()).ok()?;
    ctrl(VK_C);
    std::thread::sleep(Duration::from_millis(120));
    let mut selected_all = false;
    let mut got = cb.get_text().ok().filter(|t| *t != marker && !t.is_empty());
    if got.is_none() {
        ctrl(VK_A);
        std::thread::sleep(Duration::from_millis(40));
        ctrl(VK_C);
        std::thread::sleep(Duration::from_millis(120));
        got = cb.get_text().ok().filter(|t| *t != marker && !t.is_empty());
        selected_all = true;
    }
    match previous {
        Some(p) => {
            let _ = cb.set_text(p);
        }
        None => {
            let _ = cb.clear();
        }
    }
    got.map(|t| (t, selected_all))
}
