//! Reads and replaces text in the focused control through UI Automation,
//! without touching the clipboard.

use std::time::{Duration, Instant};

use windows::Win32::Foundation::{HWND, RECT};
use windows::Win32::System::Com::{CLSCTX_INPROC_SERVER, COINIT_MULTITHREADED, CoCreateInstance, CoInitializeEx};
use windows::Win32::UI::Accessibility::*;
use windows::Win32::UI::WindowsAndMessaging::{GetForegroundWindow, GetWindowTextW, GetWindowThreadProcessId};
use windows::core::BSTR;

/// Longest text read from a field. Fields are read whole: a text cut short
/// can't show whether a fix went in, and writing it back would lose the rest.
/// The engine limits how much of it goes to the model (`MAX_CHECKED`).
/// Reading is cheap (27,000 characters took 9 ms in Chrome).
const MAX_CHARS: i32 = 2_000_000;

pub struct Uia {
    automation: IUIAutomation,
    /// When each window was last asked to turn on its accessibility tree.
    woken: std::cell::RefCell<std::collections::HashMap<isize, Instant>>,
    /// The foreground window's hidden WebView2 content windows, and when
    /// they were looked up.
    webviews: std::cell::RefCell<Option<(isize, Instant, Vec<HWND>)>>,
    /// The last field found inside a WebView2, re-used while it keeps focus.
    webview_focus: std::cell::RefCell<Option<IUIAutomationElement>>,
}

/// How long the foreground window's WebView2 windows are remembered.
const WEBVIEWS_FOR: Duration = Duration::from_secs(5);

/// Chrome switches its accessibility tree off again when it thinks nobody
/// is using it, so an unreadable window is asked again after this long.
const REWAKE_AFTER: Duration = Duration::from_secs(10);

/// Tests set OPENPROOF_TEST_FLAKY_UIA=1 to act like Chromium at its worst:
/// character offsets one off from the text, selections never reported,
/// pastes that do not land.
pub fn test_flaky() -> bool {
    static FLAKY: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *FLAKY.get_or_init(|| std::env::var_os("OPENPROOF_TEST_FLAKY_UIA").is_some())
}

fn test_skew() -> usize {
    usize::from(test_flaky())
}

/// Why the focused control could not be read.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Unreadable {
    /// A password field, OpenProof's own window or a read-only control: leave it alone.
    Skip,
    /// The app does not expose its text; fall back to what the user typed.
    Opaque,
}

/// What the user is typing in, captured at check time.
#[derive(Clone)]
pub struct Focused {
    pub element: IUIAutomationElement,
    pub text: String,
    /// Selected text, if any.
    pub selection: Option<String>,
    /// Bounding box of the control, in physical pixels.
    pub rect: RECT,
    pub hwnd: HWND,
    /// Native input target in the host, distinct from WebView2's UIA focus.
    pub keyboard_hwnd: HWND,
    pub process: String,
    pub title: String,
    /// True when edits can be applied by selecting ranges (TextPattern).
    pub text_pattern: bool,
}

impl Uia {
    /// Must be called on the thread that will use it (COM, multithreaded).
    pub fn new() -> windows::core::Result<Self> {
        unsafe {
            let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
            let automation: IUIAutomation = CoCreateInstance(&CUIAutomation, None, CLSCTX_INPROC_SERVER)?;
            Ok(Self { automation, woken: Default::default(), webviews: Default::default(), webview_focus: Default::default() })
        }
    }

    /// The element with keyboard focus, looking inside WebView2 content
    /// that UI Automation cannot reach from the app's own window.
    pub fn focused_element(&self) -> Option<IUIAutomationElement> {
        let element = unsafe { self.automation.GetFocusedElement().ok()? };
        let in_web = unsafe { element.CurrentFrameworkId() }.is_ok_and(|f| f == "Chrome");
        if !in_web && let Some(inner) = self.webview_focused() {
            return Some(inner);
        }
        Some(element)
    }

    /// WinUI 3 apps such as WhatsApp host WebView2 in composition mode: the
    /// page lives in a hidden Chromium window of a `msedgewebview2` child
    /// process, and the app's own window shows UI Automation nothing of it.
    /// Finds the focused element in those windows instead.
    fn webview_focused(&self) -> Option<IUIAutomationElement> {
        let windows = self.webview_windows(unsafe { GetForegroundWindow() });
        if windows.is_empty() {
            return None;
        }
        unsafe {
            if let Some(last) = self.webview_focus.borrow().clone()
                && last.CurrentHasKeyboardFocus().is_ok_and(|b| b.as_bool())
            {
                return Some(last);
            }
            let cond = self.automation.CreatePropertyCondition(UIA_HasKeyboardFocusPropertyId, &windows::Win32::System::Variant::VARIANT::from(true)).ok()?;
            let found = windows.iter().find_map(|&w| self.automation.ElementFromHandle(w).ok()?.FindFirst(TreeScope_Descendants, &cond).ok());
            *self.webview_focus.borrow_mut() = found.clone();
            found
        }
    }

    /// The hidden WebView2 content windows of the app that owns `fg`.
    fn webview_windows(&self, fg: HWND) -> Vec<HWND> {
        if let Some((w, at, list)) = &*self.webviews.borrow()
            && *w == fg.0 as isize
            && at.elapsed() < WEBVIEWS_FOR
        {
            return list.clone();
        }
        let list = find_webview_windows(fg);
        *self.webviews.borrow_mut() = Some((fg.0 as isize, Instant::now(), list.clone()));
        list
    }

    pub fn same_element(&self, a: &IUIAutomationElement, b: &IUIAutomationElement) -> bool {
        unsafe { self.automation.CompareElements(a, b).map(|r| r.as_bool()).unwrap_or(false) }
    }

    /// Reads the focused editable control. Returns `None` for password
    /// fields, read-only controls, OpenProof's own windows and anything
    /// that is not a text field.
    pub fn read_focused(&self) -> Option<Focused> {
        self.read_focused_or_why().ok()
    }

    /// Like `read_focused`, but says whether the field should be skipped or
    /// is simply unreadable. Chromium and Electron apps (T3 Code, Slack,
    /// Discord, VS Code, Teams) keep their web content hidden from UI
    /// Automation until an assistive technology asks for it; when a
    /// window's field is unreadable we ask, the way a screen reader does,
    /// and read it again.
    pub fn read_focused_or_why(&self) -> Result<Focused, Unreadable> {
        self.read_waking(true)
    }

    /// Like `read_focused_or_why`, but never waits for a woken window, so
    /// it can run on every poll. The next poll reads the woken window.
    pub fn poll_focused(&self) -> Result<Focused, Unreadable> {
        self.read_waking(false)
    }

    fn read_waking(&self, wait: bool) -> Result<Focused, Unreadable> {
        // Tests set OPENPROOF_FORCE_TYPED=1 to exercise the typed-text path.
        static FORCE_TYPED: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
        if *FORCE_TYPED.get_or_init(|| std::env::var_os("OPENPROOF_FORCE_TYPED").is_some()) {
            return Err(Unreadable::Opaque);
        }
        match self.read_once() {
            Err(Unreadable::Opaque) => {
                let hwnd = unsafe { GetForegroundWindow() };
                let due = self.woken.borrow().get(&(hwnd.0 as isize)).is_none_or(|t| t.elapsed() >= REWAKE_AFTER);
                if due {
                    self.woken.borrow_mut().insert(hwnd.0 as isize, Instant::now());
                    let mut asked = wake_accessibility(hwnd);
                    for w in self.webview_windows(hwnd) {
                        asked |= wake_accessibility(w);
                    }
                    if asked && wait {
                        for _ in 0..6 {
                            std::thread::sleep(Duration::from_millis(120));
                            match self.read_once() {
                                Err(Unreadable::Opaque) => continue,
                                other => return other,
                            }
                        }
                    }
                }
                Err(Unreadable::Opaque)
            }
            other => other,
        }
    }

    fn read_once(&self) -> Result<Focused, Unreadable> {
        use Unreadable::{Opaque, Skip};
        unsafe {
            let element = self.focused_element().ok_or(Opaque)?;
            if element.CurrentIsPassword().map(|b| b.as_bool()).unwrap_or(false) {
                return Err(Skip);
            }
            let pid = element.CurrentProcessId().map_err(|_| Opaque)? as u32;
            if pid == std::process::id() || process_name(pid).is_some_and(|p| p == "openproof") {
                return Err(Skip);
            }
            let rect = element.CurrentBoundingRectangle().unwrap_or_default();
            let hwnd = GetForegroundWindow();
            let keyboard_hwnd = super::input::keyboard_focus(hwnd);
            // A WebView2 field belongs to the app hosting it (whatsapp.root).
            let process = process_name(pid).filter(|p| p != WEBVIEW_PROCESS).unwrap_or_else(|| process_of(hwnd));
            let title = window_title(hwnd);

            if let Ok(tp) = element.GetCurrentPatternAs::<IUIAutomationTextPattern>(UIA_TextPatternId) {
                // Read-only documents (web pages, PDFs) expose TextPattern too.
                let editable = element
                    .GetCurrentPatternAs::<IUIAutomationValuePattern>(UIA_ValuePatternId)
                    .map(|v| !v.CurrentIsReadOnly().map(|b| b.as_bool()).unwrap_or(false))
                    .unwrap_or(true);
                let control = element.CurrentControlType().unwrap_or_default();
                if editable && (control == UIA_EditControlTypeId || control == UIA_DocumentControlTypeId || control == UIA_GroupControlTypeId || control == UIA_PaneControlTypeId || control == UIA_CustomControlTypeId) {
                    let text = tp.DocumentRange().and_then(|r| r.GetText(MAX_CHARS)).map(|b| b.to_string()).unwrap_or_default();
                    let selection = tp
                        .GetSelection()
                        .ok()
                        .filter(|a| a.Length().unwrap_or(0) > 0)
                        .and_then(|a| a.GetElement(0).ok())
                        .and_then(|r| r.GetText(MAX_CHARS).ok())
                        .map(|b| b.to_string())
                        .filter(|s| !s.trim().is_empty());
                    return Ok(Focused { element, text, selection, rect, hwnd, keyboard_hwnd, process, title, text_pattern: true });
                }
            }
            if let Ok(vp) = element.GetCurrentPatternAs::<IUIAutomationValuePattern>(UIA_ValuePatternId) {
                let control = element.CurrentControlType().unwrap_or_default();
                if control == UIA_EditControlTypeId || control == UIA_DocumentControlTypeId || control == UIA_ComboBoxControlTypeId {
                    if vp.CurrentIsReadOnly().map(|b| b.as_bool()).unwrap_or(true) {
                        return Err(Skip);
                    }
                    let text = vp.CurrentValue().map(|b| b.to_string()).unwrap_or_default();
                    return Ok(Focused { element, text, selection: None, rect, hwnd, keyboard_hwnd, process, title, text_pattern: false });
                }
            }
            Err(Opaque)
        }
    }

    /// The text range holding `needle`, which starts at byte `at` of
    /// `full_text` (the field's text as just read), and whether the field's
    /// character offsets found it. Chromium has counted those offsets
    /// differently from the text it reports (seen in Gmail), so when they
    /// hold something else the same copy of `needle` is found by searching
    /// for its text instead.
    pub fn find_range(&self, element: &IUIAutomationElement, full_text: &str, at: usize, needle: &str) -> Result<(IUIAutomationTextRange, bool), String> {
        let norm = |s: &str| s.replace("\r\n", "\n");
        unsafe {
            let tp = element.GetCurrentPatternAs::<IUIAutomationTextPattern>(UIA_TextPatternId).map_err(|e| format!("no TextPattern: {e}"))?;
            let doc = tp.DocumentRange().map_err(|e| format!("DocumentRange: {e}"))?;
            let start = (full_text[..at].encode_utf16().count() + test_skew()) as i32;
            let len = needle.encode_utf16().count() as i32;
            let range = doc.Clone().map_err(|e| format!("Clone: {e}"))?;
            let _ = range.MoveEndpointByRange(TextPatternRangeEndpoint_End, &range, TextPatternRangeEndpoint_Start);
            let _ = move_on(&range, start, len);
            let held = range.GetText(MAX_CHARS).map(|b| b.to_string()).unwrap_or_default();
            if norm(&held) == norm(needle) && !needle.is_empty() {
                return Ok((range, true));
            }
            if needle.is_empty() {
                return Err("nothing to find".into());
            }
            // The n-th copy of the text in the field is the n-th the provider finds.
            let n = full_text.match_indices(needle).take_while(|(i, _)| *i < at).count();
            let search = doc.Clone().map_err(|e| format!("Clone: {e}"))?;
            for i in 0..=n {
                let found = search
                    .FindText(&BSTR::from(needle), false, false)
                    .map_err(|e| format!("offsets {start}..{} hold {held:?}; FindText found {i} of {} copies: {e}", start + len, n + 1))?;
                if i == n {
                    return Ok((found, false));
                }
                search.MoveEndpointByRange(TextPatternRangeEndpoint_Start, &found, TextPatternRangeEndpoint_End).map_err(|e| format!("FindText: {e}"))?;
            }
            unreachable!()
        }
    }

    /// Selects `range`, which holds `expect`, and makes sure the selection
    /// really is there before anything is pasted over it: UI Automation
    /// says so, or else copying it gives `expect` (Chromium can report a
    /// selection late, or not at all). Returns which of the two said so.
    pub fn select_checked(&self, element: &IUIAutomationElement, range: &IUIAutomationTextRange, expect: &str) -> Result<&'static str, String> {
        unsafe {
            let tp = element.GetCurrentPatternAs::<IUIAutomationTextPattern>(UIA_TextPatternId).map_err(|e| format!("no TextPattern: {e}"))?;
            // Focusing a field that has focus already can make a web editor
            // (Gmail's) put back the caret it remembered, over this selection.
            if !element.CurrentHasKeyboardFocus().is_ok_and(|b| b.as_bool()) {
                let _ = element.SetFocus();
            }
            range.Select().map_err(|e| format!("Select: {e}"))?;
            if !test_flaky() && self.selection_is(&tp, expect) {
                return Ok("selected");
            }
            self.selection_copies_as(expect).map(|()| "selected, checked by copying")
        }
    }

    /// Makes sure Ctrl+C copies `expect`. The app takes keys in order, so
    /// this also shows that keys sent before it have had their effect.
    pub fn selection_copies_as(&self, expect: &str) -> Result<(), String> {
        let norm = |s: &str| s.replace("\r\n", "\n").replace('\u{a0}', " ").trim().to_string();
        match super::input::copy_selection() {
            Some(c) if norm(&c) == norm(expect) => Ok(()),
            Some(c) => Err(format!("the selection holds {:?}, not {expect:?}", c.chars().take(60).collect::<String>())),
            None => Err("nothing was selected".into()),
        }
    }

    /// Waits up to `ms` for the field's text to differ from `before`
    /// (apps apply a paste a moment later); returns the new text.
    pub fn wait_for_change(&self, element: &IUIAutomationElement, before: &str, ms: u64) -> Option<String> {
        let deadline = Instant::now() + Duration::from_millis(ms);
        loop {
            if let Some(now) = self.read_focused().filter(|n| self.same_element(&n.element, element))
                && now.text != before
            {
                return Some(now.text);
            }
            if Instant::now() > deadline {
                return None;
            }
            std::thread::sleep(Duration::from_millis(25));
        }
    }

    /// Waits up to `ms` for the field to hold `expected` (typed text lands a
    /// character at a time); returns its text once it does, or else what it
    /// changed to (`None` if it never changed from `before`).
    pub fn wait_for_text(&self, element: &IUIAutomationElement, before: &str, expected: &str, ms: u64) -> Option<String> {
        let deadline = Instant::now() + Duration::from_millis(ms);
        let mut changed = None;
        loop {
            // Read the known editor directly. Rediscovering foreground focus
            // on every poll traverses WhatsApp's hidden WebView unnecessarily.
            if let Some(now) = self.element_text(element) {
                if same_text(&now, expected) {
                    return Some(now);
                }
                if !same_text(&now, before) {
                    changed = Some(now);
                }
            }
            if Instant::now() > deadline {
                return changed;
            }
            std::thread::sleep(Duration::from_millis(25));
        }
    }

    pub fn element_text(&self, element: &IUIAutomationElement) -> Option<String> {
        unsafe {
            if let Ok(tp) = element.GetCurrentPatternAs::<IUIAutomationTextPattern>(UIA_TextPatternId) {
                return tp.DocumentRange().and_then(|r| r.GetText(MAX_CHARS)).ok().map(|t| t.to_string());
            }
            element.GetCurrentPatternAs::<IUIAutomationValuePattern>(UIA_ValuePatternId).ok()?.CurrentValue().ok().map(|t| t.to_string())
        }
    }

    /// Chromium applies selections asynchronously, so give it a moment.
    fn selection_is(&self, tp: &IUIAutomationTextPattern, needle: &str) -> bool {
        let deadline = std::time::Instant::now() + std::time::Duration::from_millis(400);
        loop {
            if self.selection_now_is(tp, needle) {
                return true;
            }
            if std::time::Instant::now() > deadline {
                return false;
            }
            std::thread::sleep(std::time::Duration::from_millis(40));
        }
    }

    fn selection_now_is(&self, tp: &IUIAutomationTextPattern, needle: &str) -> bool {
        unsafe {
            tp.GetSelection()
                .ok()
                .filter(|a| a.Length().unwrap_or(0) > 0)
                .and_then(|a| a.GetElement(0).ok())
                .and_then(|r| r.GetText(MAX_CHARS).ok())
                .is_some_and(|t| t.to_string().replace("\r\n", "\n").trim() == needle.replace("\r\n", "\n").trim())
        }
    }

    /// The whole text of a field, as a range.
    pub fn document(&self, element: &IUIAutomationElement) -> Option<IUIAutomationTextRange> {
        unsafe { element.GetCurrentPatternAs::<IUIAutomationTextPattern>(UIA_TextPatternId).ok()?.DocumentRange().ok() }
    }

    /// The range of `len` UTF-16 units starting `skip` after the start of
    /// `from`, checked to hold `expect`. Chrome takes time for every
    /// character moved over (11 microseconds), on the thread that also
    /// handles its typing, so start from the nearest range known already.
    pub fn range_after(&self, from: &IUIAutomationTextRange, skip: usize, len: usize, expect: &str) -> Option<IUIAutomationTextRange> {
        unsafe {
            let range = from.Clone().ok()?;
            range.MoveEndpointByRange(TextPatternRangeEndpoint_End, &range, TextPatternRangeEndpoint_Start).ok()?;
            move_on(&range, skip as i32, len as i32).ok()?;
            (range.GetText(MAX_CHARS).ok()?.to_string().trim() == expect.trim()).then_some(range)
        }
    }

    /// The first copy of `expect` after the start of `from`, for when the
    /// offsets have drifted (embedded objects, line breaks).
    pub fn find_after(&self, document: &IUIAutomationTextRange, from: &IUIAutomationTextRange, expect: &str) -> Option<IUIAutomationTextRange> {
        unsafe {
            let rest = document.Clone().ok()?;
            rest.MoveEndpointByRange(TextPatternRangeEndpoint_Start, from, TextPatternRangeEndpoint_Start).ok()?;
            rest.FindText(&BSTR::from(expect), false, false).ok()
        }
    }

    /// Screen rectangles (one per line) of a text range, for drawing
    /// underlines. Finding the range is the slow part; keep it and ask again
    /// as the field scrolls.
    pub fn range_rects(&self, range: &IUIAutomationTextRange) -> Vec<RECT> {
        use windows::Win32::System::Ole::{SafeArrayAccessData, SafeArrayDestroy, SafeArrayGetUBound, SafeArrayUnaccessData};
        let mut out = Vec::new();
        unsafe {
            let Ok(arr) = range.GetBoundingRectangles() else { return out };
            if arr.is_null() {
                return out;
            }
            let n = SafeArrayGetUBound(arr, 1).map(|u| u + 1).unwrap_or(0).max(0) as usize;
            let mut data: *mut core::ffi::c_void = std::ptr::null_mut();
            if n >= 4 && SafeArrayAccessData(arr, &mut data).is_ok() {
                let v = std::slice::from_raw_parts(data as *const f64, n);
                for q in v.chunks_exact(4) {
                    if q[2] >= 1.0 && q[3] >= 1.0 {
                        out.push(RECT { left: q[0] as i32, top: q[1] as i32, right: (q[0] + q[2]) as i32, bottom: (q[1] + q[3]) as i32 });
                    }
                }
                let _ = SafeArrayUnaccessData(arr);
            }
            let _ = SafeArrayDestroy(arr);
        }
        out
    }

    /// The text a range covers now (it follows edits around it).
    pub fn range_text(&self, range: &IUIAutomationTextRange) -> Option<String> {
        unsafe { range.GetText(MAX_CHARS).ok().map(|t| t.to_string()) }
    }

    /// Identifies an element across threads (each thread has its own `Uia`).
    pub fn runtime_id(&self, element: &IUIAutomationElement) -> Vec<i32> {
        use windows::Win32::System::Ole::{SafeArrayAccessData, SafeArrayDestroy, SafeArrayGetUBound, SafeArrayUnaccessData};
        let mut out = Vec::new();
        unsafe {
            let Ok(arr) = element.GetRuntimeId() else { return out };
            if arr.is_null() {
                return out;
            }
            let n = SafeArrayGetUBound(arr, 1).map(|u| u + 1).unwrap_or(0).max(0) as usize;
            let mut data: *mut core::ffi::c_void = std::ptr::null_mut();
            if n > 0 && SafeArrayAccessData(arr, &mut data).is_ok() {
                out.extend_from_slice(std::slice::from_raw_parts(data as *const i32, n));
                let _ = SafeArrayUnaccessData(arr);
            }
            let _ = SafeArrayDestroy(arr);
        }
        out
    }

    /// The containers a field sits in, up to its web page or window: a
    /// text box in a scrolled page is only visible inside all of them.
    pub fn clip_chain(&self, element: &IUIAutomationElement) -> Vec<IUIAutomationElement> {
        let mut chain = Vec::new();
        unsafe {
            let Ok(walker) = self.automation.ControlViewWalker() else { return chain };
            let mut cur = element.clone();
            for _ in 0..40 {
                let Ok(parent) = walker.GetParentElement(&cur) else { break };
                let control = parent.CurrentControlType().unwrap_or_default();
                if control == UIA_WindowControlTypeId {
                    break; // the window itself is clipped against separately
                }
                chain.push(parent.clone());
                if control == UIA_DocumentControlTypeId {
                    break; // the web page's viewport
                }
                cur = parent;
            }
        }
        chain
    }

    /// The part of `element` the user can see: its box (less a vertical
    /// scrollbar) clipped by `chain` and the foreground window. `None`
    /// when it is scrolled out of view.
    pub fn visible_rect(&self, element: &IUIAutomationElement, chain: &[IUIAutomationElement]) -> Option<RECT> {
        unsafe {
            let mut r = element.CurrentBoundingRectangle().ok()?;
            let scrollable = element
                .GetCurrentPatternAs::<IUIAutomationScrollPattern>(UIA_ScrollPatternId)
                .is_ok_and(|s| s.CurrentVerticallyScrollable().is_ok_and(|b| b.as_bool()));
            if scrollable {
                let dpi = windows::Win32::UI::HiDpi::GetDpiForWindow(GetForegroundWindow()).max(96) as i32;
                r.right -= 16 * dpi / 96;
            }
            let mut clip = |c: RECT| {
                if c.right - c.left > 0 && c.bottom - c.top > 0 {
                    r = RECT { left: r.left.max(c.left), top: r.top.max(c.top), right: r.right.min(c.right), bottom: r.bottom.min(c.bottom) };
                }
            };
            for a in chain {
                if let Ok(c) = a.CurrentBoundingRectangle() {
                    clip(c);
                }
            }
            let mut win = RECT::default();
            if windows::Win32::UI::WindowsAndMessaging::GetWindowRect(GetForegroundWindow(), &mut win).is_ok() {
                clip(win);
            }
            (r.right - r.left >= 24 && r.bottom - r.top >= 16).then_some(r)
        }
    }

    /// The caret position as a UTF-16 offset from the start of the field.
    pub fn caret_offset(&self, element: &IUIAutomationElement) -> Option<usize> {
        unsafe {
            let tp = element.GetCurrentPatternAs::<IUIAutomationTextPattern>(UIA_TextPatternId).ok()?;
            let sel = tp.GetSelection().ok()?.GetElement(0).ok()?;
            let before = tp.DocumentRange().ok()?;
            before.MoveEndpointByRange(TextPatternRangeEndpoint_End, &sel, TextPatternRangeEndpoint_Start).ok()?;
            Some(before.GetText(-1).ok()?.to_string().encode_utf16().count())
        }
    }

    /// Whether the line the caret is on is in view.
    pub fn caret_in_view(&self, element: &IUIAutomationElement) -> bool {
        let line = || unsafe {
            let tp = element.GetCurrentPatternAs::<IUIAutomationTextPattern>(UIA_TextPatternId)?;
            let line = tp.GetSelection()?.GetElement(0)?.Clone()?;
            line.ExpandToEnclosingUnit(TextUnit_Line)?;
            windows::core::Result::Ok(line)
        };
        line().is_ok_and(|line| !self.range_rects(&line).is_empty())
    }

    /// Puts the caret at a UTF-16 offset.
    pub fn set_caret(&self, element: &IUIAutomationElement, offset: usize) {
        unsafe {
            let Ok(tp) = element.GetCurrentPatternAs::<IUIAutomationTextPattern>(UIA_TextPatternId) else { return };
            let Ok(range) = tp.DocumentRange() else { return };
            let _ = range.MoveEndpointByRange(TextPatternRangeEndpoint_End, &range, TextPatternRangeEndpoint_Start);
            let _ = range.Move(TextUnit_Character, offset as i32);
            let _ = range.Select();
        }
    }

    /// Replaces the whole value of a simple field (no TextPattern selection).
    pub fn set_value(&self, element: &IUIAutomationElement, value: &str) -> Result<(), String> {
        unsafe {
            let vp = element.GetCurrentPatternAs::<IUIAutomationValuePattern>(UIA_ValuePatternId).map_err(|e| format!("no ValuePattern: {e}"))?;
            vp.SetValue(&BSTR::from(value)).map_err(|e| format!("SetValue: {e}"))
        }
    }

    pub fn focus(&self, element: &IUIAutomationElement) {
        unsafe {
            let _ = element.SetFocus();
        }
    }
}

/// Moves an empty range `skip` characters on and grows it to `len`.
unsafe fn move_on(range: &IUIAutomationTextRange, skip: i32, len: i32) -> windows::core::Result<()> {
    unsafe {
        range.MoveEndpointByUnit(TextPatternRangeEndpoint_End, TextUnit_Character, skip + len)?;
        range.MoveEndpointByUnit(TextPatternRangeEndpoint_Start, TextUnit_Character, skip)?;
        Ok(())
    }
}

/// Windows clipboard and UIA may expose the same line break differently, and
/// web editors turn a space beside an edit into a no-break space and back.
/// Do not trim or collapse spaces: real user edits must still be detected.
pub fn same_text(left: &str, right: &str) -> bool {
    let norm = |s: &str| s.replace("\r\n", "\n").replace('\u{a0}', " ");
    left == right || norm(left) == norm(right)
}

#[cfg(test)]
mod text_tests {
    #[test]
    fn line_endings_match_but_actual_edits_do_not() {
        assert!(super::same_text("Hello.\r\nNext.", "Hello.\nNext."));
        assert!(super::same_text("one\u{a0}tool and", "one tool and"));
        assert!(!super::same_text("Hello. ", "Hello."));
        assert!(!super::same_text("Hello", "Hello."));
        assert!(!super::same_text("Hello.\nNext.", "Hello. Next."));
    }
}

/// Asks a window for its IAccessible2 service, which is how Chromium (and
/// so Electron and WebView apps) detects a screen reader and turns on its
/// accessibility tree. Harmless for other apps. Returns true if asked.
pub fn wake_accessibility(hwnd: HWND) -> bool {
    use windows::Win32::System::Com::IServiceProvider;
    use windows::core::{GUID, Interface};
    const OBJID_CLIENT: i32 = -4;
    const IID_IACCESSIBLE2: GUID = GUID::from_u128(0xE89F726E_C4F4_4c19_BB19_B647D7FA8478);
    if hwnd.0.is_null() {
        return false;
    }
    unsafe {
        // Asking sends the window a message and waits for it with no time
        // limit: skip windows that have stopped responding.
        use windows::Win32::UI::WindowsAndMessaging::{SMTO_ABORTIFHUNG, SendMessageTimeoutW, WM_NULL};
        if SendMessageTimeoutW(hwnd, WM_NULL, Default::default(), Default::default(), SMTO_ABORTIFHUNG, 1000, None).0 == 0 {
            return false;
        }
        let mut raw = std::ptr::null_mut();
        if AccessibleObjectFromWindow(hwnd, OBJID_CLIENT as u32, &IAccessible::IID, &mut raw).is_err() || raw.is_null() {
            return false;
        }
        let acc = IAccessible::from_raw(raw);
        let Ok(sp) = acc.cast::<IServiceProvider>() else { return false };
        let mut out = std::ptr::null_mut();
        let hr = (Interface::vtable(&sp).QueryService)(sp.as_raw(), &IID_IACCESSIBLE2, &IID_IACCESSIBLE2, &mut out);
        if hr.is_ok() && !out.is_null() {
            drop(windows::core::IUnknown::from_raw(out));
        }
        true
    }
}

/// The WebView2 runtime's process name.
const WEBVIEW_PROCESS: &str = "msedgewebview2";

/// Chromium's page windows (`Chrome_RenderWidgetHostHWND`) in the WebView2
/// browser processes started by the app that owns `fg`. They are hidden
/// when the app hosts WebView2 in composition mode, as WinUI 3 apps do.
fn find_webview_windows(fg: HWND) -> Vec<HWND> {
    use windows::Win32::Foundation::{CloseHandle, LPARAM};
    use windows::Win32::System::Diagnostics::ToolHelp::{CreateToolhelp32Snapshot, PROCESSENTRY32W, Process32FirstW, Process32NextW, TH32CS_SNAPPROCESS};
    use windows::Win32::UI::WindowsAndMessaging::{EnumChildWindows, EnumWindows, GetClassNameW};
    use windows::core::BOOL;

    let mut app = 0u32;
    unsafe { GetWindowThreadProcessId(fg, Some(&mut app)) };
    if app == 0 {
        return Vec::new();
    }
    // WebView2 browser processes whose parent is the app.
    let mut browsers = Vec::new();
    unsafe {
        let Ok(snap) = CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0) else { return Vec::new() };
        let mut e = PROCESSENTRY32W { dwSize: std::mem::size_of::<PROCESSENTRY32W>() as u32, ..Default::default() };
        let mut more = Process32FirstW(snap, &mut e).is_ok();
        while more {
            if e.th32ParentProcessID == app {
                let len = e.szExeFile.iter().position(|&c| c == 0).unwrap_or(e.szExeFile.len());
                if String::from_utf16_lossy(&e.szExeFile[..len]).eq_ignore_ascii_case("msedgewebview2.exe") {
                    browsers.push(e.th32ProcessID);
                }
            }
            more = Process32NextW(snap, &mut e).is_ok();
        }
        let _ = CloseHandle(snap);
    }
    if browsers.is_empty() {
        return Vec::new();
    }

    struct Search {
        browsers: Vec<u32>,
        found: Vec<HWND>,
    }
    unsafe extern "system" fn child(hwnd: HWND, lparam: LPARAM) -> BOOL {
        let s = unsafe { &mut *(lparam.0 as *mut Search) };
        let mut class = [0u16; 64];
        let n = unsafe { GetClassNameW(hwnd, &mut class) }.max(0) as usize;
        if String::from_utf16_lossy(&class[..n]) == "Chrome_RenderWidgetHostHWND" {
            s.found.push(hwnd);
        }
        true.into()
    }
    unsafe extern "system" fn top(hwnd: HWND, lparam: LPARAM) -> BOOL {
        let s = unsafe { &mut *(lparam.0 as *mut Search) };
        let mut pid = 0u32;
        unsafe { GetWindowThreadProcessId(hwnd, Some(&mut pid)) };
        if s.browsers.contains(&pid) {
            let _ = unsafe { EnumChildWindows(Some(hwnd), Some(child), lparam) };
        }
        true.into()
    }
    let mut search = Search { browsers, found: Vec::new() };
    unsafe {
        let _ = EnumWindows(Some(top), LPARAM(&mut search as *mut Search as isize));
    }
    search.found
}

/// Screen rectangle of the text caret in `hwnd`'s thread, if the app reports one.
pub fn caret_rect(hwnd: HWND) -> Option<RECT> {
    use windows::Win32::Graphics::Gdi::ClientToScreen;
    use windows::Win32::UI::WindowsAndMessaging::{GUITHREADINFO, GetGUIThreadInfo};
    unsafe {
        let thread = GetWindowThreadProcessId(hwnd, None);
        let mut info = GUITHREADINFO { cbSize: std::mem::size_of::<GUITHREADINFO>() as u32, ..Default::default() };
        GetGUIThreadInfo(thread, &mut info).ok()?;
        if info.hwndCaret.0.is_null() || info.rcCaret.bottom <= info.rcCaret.top {
            return None;
        }
        let mut tl = windows::Win32::Foundation::POINT { x: info.rcCaret.left, y: info.rcCaret.top };
        let mut br = windows::Win32::Foundation::POINT { x: info.rcCaret.right, y: info.rcCaret.bottom };
        let _ = ClientToScreen(info.hwndCaret, &mut tl);
        let _ = ClientToScreen(info.hwndCaret, &mut br);
        Some(RECT { left: tl.x, top: tl.y, right: br.x, bottom: br.y })
    }
}

pub fn window_title(hwnd: HWND) -> String {
    let mut buf = [0u16; 512];
    let n = unsafe { GetWindowTextW(hwnd, &mut buf) };
    String::from_utf16_lossy(&buf[..n.max(0) as usize])
}

pub fn foreground_process() -> (HWND, String) {
    unsafe {
        let hwnd = GetForegroundWindow();
        let mut pid = 0u32;
        GetWindowThreadProcessId(hwnd, Some(&mut pid));
        (hwnd, process_name(pid).unwrap_or_default())
    }
}

/// Executable name without ".exe", lower case.
pub fn process_name(pid: u32) -> Option<String> {
    use windows::Win32::Foundation::CloseHandle;
    use windows::Win32::System::Threading::{OpenProcess, PROCESS_NAME_WIN32, PROCESS_QUERY_LIMITED_INFORMATION, QueryFullProcessImageNameW};
    unsafe {
        let h = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid).ok()?;
        let mut buf = [0u16; 520];
        let mut len = buf.len() as u32;
        let ok = QueryFullProcessImageNameW(h, PROCESS_NAME_WIN32, windows::core::PWSTR(buf.as_mut_ptr()), &mut len).is_ok();
        let _ = CloseHandle(h);
        if !ok {
            return None;
        }
        let path = String::from_utf16_lossy(&buf[..len as usize]);
        let file = path.rsplit('\\').next()?.to_lowercase();
        Some(file.trim_end_matches(".exe").to_string())
    }
}

/// Process name (lower case, no ".exe") of the app that owns `hwnd`.
pub fn process_of(hwnd: HWND) -> String {
    let mut pid = 0u32;
    unsafe {
        GetWindowThreadProcessId(hwnd, Some(&mut pid));
    }
    process_name(pid).unwrap_or_default()
}
