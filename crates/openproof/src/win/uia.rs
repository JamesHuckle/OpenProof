//! Reads and replaces text in the focused control through UI Automation,
//! without touching the clipboard.

use windows::Win32::Foundation::{HWND, RECT};
use windows::Win32::System::Com::{CLSCTX_INPROC_SERVER, COINIT_MULTITHREADED, CoCreateInstance, CoInitializeEx};
use windows::Win32::UI::Accessibility::*;
use windows::Win32::UI::WindowsAndMessaging::{GetForegroundWindow, GetWindowTextW, GetWindowThreadProcessId};
use windows::core::BSTR;

/// Longest text read from a field. Longer documents are checked from their
/// selection only.
const MAX_CHARS: i32 = 20_000;

pub struct Uia {
    automation: IUIAutomation,
}

/// What the user is typing in, captured at check time.
pub struct Focused {
    pub element: IUIAutomationElement,
    pub text: String,
    /// Selected text, if any.
    pub selection: Option<String>,
    /// Bounding box of the control, in physical pixels.
    pub rect: RECT,
    pub hwnd: HWND,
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
            Ok(Self { automation })
        }
    }

    pub fn focused_element(&self) -> Option<IUIAutomationElement> {
        unsafe { self.automation.GetFocusedElement().ok() }
    }

    pub fn same_element(&self, a: &IUIAutomationElement, b: &IUIAutomationElement) -> bool {
        unsafe { self.automation.CompareElements(a, b).map(|r| r.as_bool()).unwrap_or(false) }
    }

    /// Reads the focused editable control. Returns `None` for password
    /// fields, read-only controls, OpenProof's own windows and anything
    /// that is not a text field.
    pub fn read_focused(&self) -> Option<Focused> {
        unsafe {
            let element = self.automation.GetFocusedElement().ok()?;
            if element.CurrentIsPassword().map(|b| b.as_bool()).unwrap_or(true) {
                return None;
            }
            let pid = element.CurrentProcessId().ok()? as u32;
            if pid == std::process::id() {
                return None;
            }
            let rect = element.CurrentBoundingRectangle().unwrap_or_default();
            let hwnd = GetForegroundWindow();
            let process = process_name(pid).unwrap_or_default();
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
                    return Some(Focused { element, text, selection, rect, hwnd, process, title, text_pattern: true });
                }
            }
            if let Ok(vp) = element.GetCurrentPatternAs::<IUIAutomationValuePattern>(UIA_ValuePatternId) {
                if vp.CurrentIsReadOnly().map(|b| b.as_bool()).unwrap_or(true) {
                    return None;
                }
                let control = element.CurrentControlType().unwrap_or_default();
                if control != UIA_EditControlTypeId && control != UIA_DocumentControlTypeId && control != UIA_ComboBoxControlTypeId {
                    return None;
                }
                let text = vp.CurrentValue().map(|b| b.to_string()).unwrap_or_default();
                return Some(Focused { element, text, selection: None, rect, hwnd, process, title, text_pattern: false });
            }
            None
        }
    }

    /// Selects the first occurrence of `needle` inside `element` and checks
    /// the selection really landed. The caller then pastes over it.
    pub fn select_text(&self, element: &IUIAutomationElement, needle: &str, full_text: &str) -> Result<(), String> {
        unsafe {
            let tp = element.GetCurrentPatternAs::<IUIAutomationTextPattern>(UIA_TextPatternId).map_err(|e| format!("no TextPattern: {e}"))?;
            let doc = tp.DocumentRange().map_err(|e| format!("DocumentRange: {e}"))?;
            let _ = element.SetFocus();
            let mut why = String::new();
            // 1. Let the provider search for the text.
            match doc.FindText(&BSTR::from(needle), false, false) {
                Ok(range) => match range.Select() {
                    Ok(()) if self.selection_is(&tp, needle) => return Ok(()),
                    Ok(()) => why.push_str("FindText selection did not stick; "),
                    Err(e) => why.push_str(&format!("Select: {e}; ")),
                },
                Err(e) => why.push_str(&format!("FindText: {e}; ")),
            }
            // 2. Walk character offsets from the start of the document.
            let Some(byte) = full_text.find(needle) else { return Err(format!("{why}text not found")) };
            let start = full_text[..byte].encode_utf16().count() as i32;
            let len = needle.encode_utf16().count() as i32;
            let range = doc.Clone().map_err(|e| format!("{why}Clone: {e}"))?;
            range.MoveEndpointByRange(TextPatternRangeEndpoint_End, &range, TextPatternRangeEndpoint_Start).map_err(|e| format!("{why}collapse: {e}"))?;
            range.MoveEndpointByUnit(TextPatternRangeEndpoint_End, TextUnit_Character, start + len).map_err(|e| format!("{why}move end: {e}"))?;
            range.MoveEndpointByUnit(TextPatternRangeEndpoint_Start, TextUnit_Character, start).map_err(|e| format!("{why}move start: {e}"))?;
            range.Select().map_err(|e| format!("{why}offset Select: {e}"))?;
            if self.selection_is(&tp, needle) { Ok(()) } else { Err(format!("{why}offset selection did not stick")) }
        }
    }

    fn selection_is(&self, tp: &IUIAutomationTextPattern, needle: &str) -> bool {
        unsafe {
            tp.GetSelection()
                .ok()
                .filter(|a| a.Length().unwrap_or(0) > 0)
                .and_then(|a| a.GetElement(0).ok())
                .and_then(|r| r.GetText(MAX_CHARS).ok())
                .is_some_and(|t| t.to_string().replace("\r\n", "\n").trim() == needle.replace("\r\n", "\n").trim())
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
