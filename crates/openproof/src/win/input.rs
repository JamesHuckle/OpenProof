//! Keyboard hook (notices finished sentences and remembers what was typed
//! in the current field), simulated shortcuts, clipboard-safe pasting and
//! focus restoration.

use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, AtomicIsize, AtomicU64, Ordering};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, WPARAM};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::System::Threading::{AttachThreadInput, GetCurrentThreadId};
use windows::Win32::UI::Input::KeyboardAndMouse::*;
use windows::Win32::UI::WindowsAndMessaging::*;

static HOOK: AtomicIsize = AtomicIsize::new(0);
static MOUSE_HOOK: AtomicIsize = AtomicIsize::new(0);
/// Marks input that OpenProof sends itself, so the hooks ignore it.
const OUR_INPUT: usize = 0x4F50_524F; // "OPRO"
/// Tests set OPENPROOF_ACCEPT_INJECTED=1 so simulated typing counts.
static ACCEPT_INJECTED: AtomicBool = AtomicBool::new(false);
/// Milliseconds since the epoch of the last real key press.
pub static LAST_KEY_MS: AtomicU64 = AtomicU64::new(0);
/// Set when a sentence-ending key was typed since the last check.
pub static SENTENCE_ENDED: AtomicBool = AtomicBool::new(false);
/// Set on any typing since the last check (Backspace edits too).
pub static TYPED: AtomicBool = AtomicBool::new(false);

/// What the user has typed in the current field since the caret last
/// moved some other way. Used for apps that hide their text from UI
/// Automation: the text before the caret is exactly this, so fixes can be
/// applied by selecting it back. Kept in memory only, never logged.
pub struct Typed {
    /// Foreground window the text was typed into.
    pub hwnd: isize,
    pub text: String,
}

static TYPED_TEXT: Mutex<Typed> = Mutex::new(Typed { hwnd: 0, text: String::new() });
const TYPED_LIMIT: usize = 4000;

/// A copy of the typed text for the current foreground window.
pub fn typed_text(hwnd: HWND) -> Option<String> {
    let t = TYPED_TEXT.lock().unwrap();
    (t.hwnd == hwnd.0 as isize && !t.text.trim().is_empty()).then(|| t.text.clone())
}

/// Window and length of the typed text, for the log (never the text itself).
pub fn typed_debug() -> String {
    let t = TYPED_TEXT.lock().unwrap();
    format!("typed {} chars in window {:#x}, foreground {:#x}", t.text.chars().count(), t.hwnd, unsafe { GetForegroundWindow() }.0 as isize)
}

/// After applying fixes, the field ends with `text`.
pub fn set_typed_text(hwnd: HWND, text: &str) {
    let mut t = TYPED_TEXT.lock().unwrap();
    t.hwnd = hwnd.0 as isize;
    t.text = text.to_string();
}

fn forget_typed() {
    let mut t = TYPED_TEXT.lock().unwrap();
    t.hwnd = 0;
    t.text.clear();
}

fn delete_previous_word(text: &mut String) {
    let trimmed = text.trim_end().len();
    let start = text[..trimmed].char_indices().rev().find(|(_, c)| c.is_whitespace()).map_or(0, |(i, c)| i + c.len_utf8());
    text.truncate(start);
}

/// Updates the typed text for one key press.
fn track_key(vk: VIRTUAL_KEY, scan: u32) {
    let down = |k: VIRTUAL_KEY| unsafe { GetAsyncKeyState(k.0 as i32) } < 0;
    let (shift, ctrl, alt) = (down(VK_SHIFT), down(VK_CONTROL), down(VK_MENU));
    let win = down(VK_LWIN) || down(VK_RWIN);
    let fg = unsafe { GetForegroundWindow() }.0 as isize;
    let mut t = TYPED_TEXT.lock().unwrap();
    if t.hwnd != fg {
        t.hwnd = fg;
        t.text.clear();
    }
    match vk {
        VK_SHIFT | VK_LSHIFT | VK_RSHIFT | VK_CONTROL | VK_LCONTROL | VK_RCONTROL | VK_MENU | VK_LMENU | VK_RMENU | VK_CAPITAL => {}
        VK_BACK if ctrl && !alt => {
            // Ctrl+Backspace deletes the previous word.
            delete_previous_word(&mut t.text);
        }
        VK_BACK => {
            t.text.pop();
        }
        // Shift+Enter is a line break; Enter on its own often sends a chat
        // message, so start afresh.
        VK_RETURN if shift => t.text.push('\n'),
        _ if win || (ctrl && !alt) => t.text.clear(), // a shortcut (paste, undo, select all...)
        VK_RETURN | VK_TAB | VK_ESCAPE | VK_LEFT | VK_RIGHT | VK_UP | VK_DOWN | VK_HOME | VK_END | VK_PRIOR | VK_NEXT | VK_INSERT => {
            t.text.clear();
        }
        _ => {
            let mut state = [0u8; 256];
            if shift {
                state[VK_SHIFT.0 as usize] = 0x80;
            }
            if ctrl && alt {
                // AltGr
                state[VK_CONTROL.0 as usize] = 0x80;
                state[VK_MENU.0 as usize] = 0x80;
            }
            if unsafe { GetKeyState(VK_CAPITAL.0 as i32) } & 1 != 0 {
                state[VK_CAPITAL.0 as usize] = 1;
            }
            let layout = unsafe { GetKeyboardLayout(GetWindowThreadProcessId(HWND(fg as *mut _), None)) };
            let mut buf = [0u16; 8];
            // Flag 4: don't change the keyboard state (keeps dead keys working).
            let n = unsafe { ToUnicodeEx(vk.0 as u32, scan, &state, &mut buf, 4, Some(layout)) };
            if n > 0 {
                let s = String::from_utf16_lossy(&buf[..n as usize]);
                if s.chars().all(|c| !c.is_control()) {
                    t.text.push_str(&s);
                }
            }
        }
    }
    if t.text.len() > TYPED_LIMIT {
        let cut = t.text.len() - TYPED_LIMIT;
        let cut = (cut..t.text.len()).find(|&i| t.text.is_char_boundary(i)).unwrap_or(t.text.len());
        t.text.drain(..cut);
    }
}

#[cfg(test)]
mod tests {
    use super::delete_previous_word;

    #[test]
    fn ctrl_backspace_preserves_utf8_boundaries() {
        for (before, after) in [
            ("one two ", "one "),
            ("one\u{00a0}two", "one\u{00a0}"),
            ("caf\u{00e9}\u{2003}words\u{3000}", "caf\u{00e9}\u{2003}"),
            ("\u{1f600} words", "\u{1f600} "),
            ("\u{00e9}clair", ""),
            ("\u{00a0}\u{2003}", ""),
            ("", ""),
        ] {
            let mut text = before.to_owned();
            delete_previous_word(&mut text);
            assert_eq!(text, after, "Ctrl+Backspace for {before:?}");
        }
    }
}

/// The right button went down on an underline: its release is ours too.
static SWALLOW_RIGHT_UP: AtomicBool = AtomicBool::new(false);

unsafe extern "system" fn mouse_proc(code: i32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    if code >= 0 {
        let msg = wparam.0 as u32;
        let info = unsafe { &*(lparam.0 as *const MSLLHOOKSTRUCT) };
        // A right-click on an underline opens its card instead of the
        // app's menu.
        if msg == WM_RBUTTONDOWN && super::underline::right_click(info.pt) {
            SWALLOW_RIGHT_UP.store(true, Ordering::Relaxed);
            return LRESULT(1);
        }
        if msg == WM_RBUTTONUP && SWALLOW_RIGHT_UP.swap(false, Ordering::Relaxed) {
            return LRESULT(1);
        }
        if msg == WM_LBUTTONDOWN || msg == WM_RBUTTONDOWN || msg == WM_MBUTTONDOWN {
            // A click inside the window being typed in may move the caret.
            let under = unsafe { GetAncestor(WindowFromPoint(info.pt), GA_ROOT) };
            let typed_in = TYPED_TEXT.lock().unwrap().hwnd;
            if under.0 as isize == typed_in {
                forget_typed();
            }
        }
    }
    unsafe { CallNextHookEx(Some(HHOOK(MOUSE_HOOK.load(Ordering::Relaxed) as *mut _)), code, wparam, lparam) }
}

pub fn now_ms() -> u64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_millis() as u64).unwrap_or(0)
}

unsafe extern "system" fn hook_proc(code: i32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    if code >= 0 {
        let info = unsafe { &*(lparam.0 as *const KBDLLHOOKSTRUCT) };
        let msg = wparam.0 as u32;
        let ours = info.dwExtraInfo == OUR_INPUT;
        let injected = ours || info.flags.0 & LLKHF_INJECTED.0 != 0 && !ACCEPT_INJECTED.load(Ordering::Relaxed);
        if !injected && (msg == WM_KEYDOWN || msg == WM_SYSKEYDOWN) {
            LAST_KEY_MS.store(now_ms(), Ordering::Relaxed);
            super::underline::key_pressed();
            TYPED.store(true, Ordering::Relaxed);
            let vk = VIRTUAL_KEY(info.vkCode as u16);
            track_key(vk, info.scanCode);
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
        if let Ok(h) = SetWindowsHookExW(WH_MOUSE_LL, Some(mouse_proc), module.map(|m| m.into()), 0) {
            MOUSE_HOOK.store(h.0 as isize, Ordering::Relaxed);
        }
        let mut msg = MSG::default();
        while GetMessageW(&mut msg, None, 0, 0).as_bool() {}
    }
}

fn key(vk: VIRTUAL_KEY, up: bool) -> INPUT {
    INPUT {
        r#type: INPUT_KEYBOARD,
        Anonymous: INPUT_0 {
            ki: KEYBDINPUT { wVk: vk, wScan: 0, dwFlags: if up { KEYEVENTF_KEYUP } else { KEYBD_EVENT_FLAGS(0) }, time: 0, dwExtraInfo: OUR_INPUT },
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

/// Selects the `chars` characters before the caret (Shift+Left).
pub fn select_back(chars: usize) {
    let mut inputs = vec![key(VK_SHIFT, false)];
    for _ in 0..chars {
        inputs.push(key(VK_LEFT, false));
        inputs.push(key(VK_LEFT, true));
    }
    inputs.push(key(VK_SHIFT, true));
    unsafe {
        SendInput(&inputs, std::mem::size_of::<INPUT>() as i32);
    }
}

/// Presses a single key.
pub fn press(vk: VIRTUAL_KEY) {
    unsafe {
        SendInput(&[key(vk, false), key(vk, true)], std::mem::size_of::<INPUT>() as i32);
    }
}

/// Types `text` as if on the keyboard (over the selection, if any). For
/// when a paste does not land: the clipboard was busy, or the page ignored it.
pub fn type_text(text: &str) {
    let mut inputs = Vec::new();
    for unit in text.encode_utf16() {
        for up in [false, true] {
            let flags = if up { KEYEVENTF_UNICODE | KEYEVENTF_KEYUP } else { KEYEVENTF_UNICODE };
            inputs.push(INPUT {
                r#type: INPUT_KEYBOARD,
                Anonymous: INPUT_0 { ki: KEYBDINPUT { wVk: VIRTUAL_KEY(0), wScan: unit, dwFlags: flags, time: 0, dwExtraInfo: OUR_INPUT } },
            });
        }
    }
    unsafe {
        SendInput(&inputs, std::mem::size_of::<INPUT>() as i32);
    }
}

/// Copies the current selection without disturbing the clipboard.
pub fn copy_selection() -> Option<String> {
    let mut cb = arboard::Clipboard::new().ok()?;
    let previous = cb.get_text().ok();
    let marker = format!("openproof-{}", now_ms());
    cb.set_text(marker.clone()).ok()?;
    ctrl(VK_C);
    let deadline = Instant::now() + Duration::from_millis(400);
    let mut got = None;
    while Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(30));
        if let Ok(t) = cb.get_text()
            && t != marker
        {
            got = Some(t);
            break;
        }
    }
    match previous {
        Some(p) => {
            let _ = cb.set_text(p);
        }
        None => {
            let _ = cb.clear();
        }
    }
    got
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

/// Brings `hwnd` back to the front with keyboard focus. False if it
/// could not be (keys sent now would go to another window).
pub fn restore_focus(hwnd: HWND) -> bool {
    unsafe {
        if hwnd.0.is_null() || !IsWindow(Some(hwnd)).as_bool() {
            return false;
        }
        if GetForegroundWindow() == hwnd {
            return true;
        }
        let target = GetWindowThreadProcessId(hwnd, None);
        let me = GetCurrentThreadId();
        let attached = target != 0 && target != me && AttachThreadInput(me, target, true).as_bool();
        let _ = SetForegroundWindow(hwnd);
        if attached {
            let _ = AttachThreadInput(me, target, false);
        }
        std::thread::sleep(Duration::from_millis(60));
        GetForegroundWindow() == hwnd
    }
}

/// Captures the host's native keyboard target before opening the review.
pub fn keyboard_focus(hwnd: HWND) -> HWND {
    unsafe {
        let thread = GetWindowThreadProcessId(hwnd, None);
        let mut info = GUITHREADINFO { cbSize: std::mem::size_of::<GUITHREADINFO>() as u32, ..Default::default() };
        if thread != 0 && GetGUIThreadInfo(thread, &mut info).is_ok() {
            info.hwndFocus
        } else {
            HWND::default()
        }
    }
}

/// UIA can select text in a composition WebView without restoring the
/// host's native keyboard target after the review window closes.
pub fn restore_keyboard_focus(hwnd: HWND, keyboard: HWND) -> bool {
    unsafe {
        if !restore_focus(hwnd) {
            return false;
        }
        if keyboard.0.is_null() {
            return true; // no native child was exposed when captured
        }
        if !IsWindow(Some(keyboard)).as_bool() || GetAncestor(keyboard, GA_ROOT) != hwnd {
            return false;
        }
        if keyboard_focus(hwnd) == keyboard {
            return true;
        }
        let target = GetWindowThreadProcessId(keyboard, None);
        let me = GetCurrentThreadId();
        let attached = target != me && AttachThreadInput(me, target, true).as_bool();
        let _ = SetFocus(Some(keyboard));
        if attached {
            let _ = AttachThreadInput(me, target, false);
        }
        keyboard_focus(hwnd) == keyboard && GetForegroundWindow() == hwnd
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

/// Why `paste_verified` failed.
#[derive(Debug)]
pub enum PasteError {
    /// The clipboard could not be opened or written.
    Clipboard(String),
    /// Windows rejected the Ctrl+V keystroke.
    Blocked,
    /// The editor did not show the pasted text in time.
    NotShown,
}

impl From<String> for PasteError {
    fn from(e: String) -> Self {
        PasteError::Clipboard(e)
    }
}

/// Keep the paste payload available until the editor acknowledges it,
/// rather than restoring the old clipboard after an arbitrary delay.
pub fn paste_verified(text: &str, confirm: impl FnOnce() -> bool) -> Result<(), PasteError> {
    let mut cb = arboard::Clipboard::new().map_err(|e| PasteError::Clipboard(e.to_string()))?;
    paste_transaction(&mut cb, text, |_| {
        let inputs = [key(VK_CONTROL, false), key(VK_V, false), key(VK_V, true), key(VK_CONTROL, true)];
        let sent = unsafe { SendInput(&inputs, std::mem::size_of::<INPUT>() as i32) };
        if sent != inputs.len() as u32 {
            return Err(PasteError::Blocked);
        }
        if confirm() { Ok(()) } else { Err(PasteError::NotShown) }
    })
}

trait PasteClipboard {
    fn read(&mut self) -> Option<String>;
    fn write(&mut self, text: &str) -> Result<(), String>;
    fn clear(&mut self);
}

impl PasteClipboard for arboard::Clipboard {
    fn read(&mut self) -> Option<String> { self.get_text().ok() }
    fn write(&mut self, text: &str) -> Result<(), String> { self.set_text(text.to_owned()).map_err(|e| e.to_string()) }
    fn clear(&mut self) { let _ = arboard::Clipboard::clear(self); }
}

fn paste_transaction<C: PasteClipboard, T, E: From<String>>(cb: &mut C, text: &str, consume: impl FnOnce(&mut C) -> Result<T, E>) -> Result<T, E> {
    let previous = cb.read();
    cb.write(text)?;
    let result = consume(cb);
    // Preserve a new clipboard value copied by the user during the paste.
    if cb.read().as_deref() == Some(text) {
        if let Some(previous) = previous { let _ = cb.write(&previous); } else { cb.clear(); }
    }
    result
}

#[cfg(test)]
mod paste_tests {
    use super::*;
    #[derive(Default)]
    struct Clipboard { text: Option<String>, writes: Vec<String> }
    impl PasteClipboard for Clipboard {
        fn read(&mut self) -> Option<String> { self.text.clone() }
        fn write(&mut self, text: &str) -> Result<(), String> {
            self.text = Some(text.into()); self.writes.push(text.into()); Ok(())
        }
        fn clear(&mut self) { self.text = None; }
    }

    #[test]
    fn delayed_editor_consumes_first_paste_before_clipboard_restoration() {
        let mut cb = Clipboard { text: Some("previous clipboard".into()), ..Default::default() };
        let mut draft = "I recieved it.".to_string();
        paste_transaction(&mut cb, "I received it.", |cb| {
            // Reproduce a WebView that reads after the old 250 ms deadline.
            std::thread::sleep(Duration::from_millis(350));
            draft = cb.read().unwrap();
            assert_eq!(draft, "I received it.");
            Ok::<(), String>(())
        }).unwrap();
        assert_eq!(cb.read().as_deref(), Some("previous clipboard"));
        assert_eq!(cb.writes, ["I received it.", "previous clipboard"]);
    }

    #[test]
    fn failed_paste_restores_clipboard_without_retrying() {
        let mut cb = Clipboard::default();
        let result: Result<(), String> = paste_transaction(&mut cb, "corrected", |_| Err("no change".into()));
        assert!(result.is_err());
        assert_eq!(cb.read(), None);
        assert_eq!(cb.writes, ["corrected"]);
    }

    #[test]
    fn concurrent_user_copy_is_preserved() {
        let mut cb = Clipboard::default();
        paste_transaction(&mut cb, "corrected", |cb| cb.write("user copied this")).unwrap();
        assert_eq!(cb.read().as_deref(), Some("user copied this"));
    }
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
