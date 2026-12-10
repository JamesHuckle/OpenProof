//! Reads and replaces text in the focused text box through the macOS
//! Accessibility API (the counterpart of `win/uia.rs`).
//!
//! Chrome and Electron apps (Slack, T3 Code, WhatsApp, Teams) only build
//! their accessibility tree once a screen reader asks, so OpenProof asks
//! the same way: `AXEnhancedUserInterface` (Chrome) and
//! `AXManualAccessibility` (Electron) on the app. Password fields
//! (`AXSecureTextField`) are never read.
//!
//! Text ranges here are in UTF-16 code units, as the Accessibility API
//! counts them.

use std::ffi::c_void;
use std::time::Duration;

use core_foundation::base::{CFRelease, CFRetain, CFType, CFTypeRef, TCFType};
use core_foundation::array::CFArray;
use core_foundation::boolean::CFBoolean;
use core_foundation::number::CFNumber;
use core_foundation::dictionary::CFDictionary;
use core_foundation::string::{CFString, CFStringRef};

type AXUIElementRef = *const c_void;
type AXValueRef = *const c_void;
type AXError = i32;

const AX_SUCCESS: AXError = 0;
const AX_VALUE_CGPOINT: u32 = 1;
const AX_VALUE_CGSIZE: u32 = 2;
const AX_VALUE_CGRECT: u32 = 3;
const AX_VALUE_CFRANGE: u32 = 4;

#[repr(C)]
#[derive(Default, Clone, Copy, Debug)]
struct CGPoint {
    x: f64,
    y: f64,
}

#[repr(C)]
#[derive(Default, Clone, Copy, Debug)]
struct CGSize {
    width: f64,
    height: f64,
}

#[repr(C)]
#[derive(Default, Clone, Copy, Debug)]
struct CGRect {
    origin: CGPoint,
    size: CGSize,
}

#[repr(C)]
#[derive(Default, Clone, Copy, Debug)]
struct CFRange {
    location: isize,
    length: isize,
}

#[link(name = "ApplicationServices", kind = "framework")]
unsafe extern "C" {
    fn AXUIElementCreateApplication(pid: i32) -> AXUIElementRef;
    fn AXUIElementCopyAttributeValue(element: AXUIElementRef, attribute: CFStringRef, value: *mut CFTypeRef) -> AXError;
    fn AXUIElementCopyParameterizedAttributeValue(element: AXUIElementRef, attribute: CFStringRef, parameter: CFTypeRef, value: *mut CFTypeRef) -> AXError;
    fn AXUIElementCopyParameterizedAttributeNames(element: AXUIElementRef, names: *mut CFTypeRef) -> AXError;
    fn AXUIElementSetAttributeValue(element: AXUIElementRef, attribute: CFStringRef, value: CFTypeRef) -> AXError;
    fn AXUIElementSetMessagingTimeout(element: AXUIElementRef, seconds: f32) -> AXError;
    fn AXValueCreate(kind: u32, value: *const c_void) -> AXValueRef;
    fn AXValueGetValue(value: AXValueRef, kind: u32, out: *mut c_void) -> bool;
    fn AXIsProcessTrustedWithOptions(options: *const c_void) -> bool;
    static kAXTrustedCheckOptionPrompt: CFStringRef;
}

/// An Accessibility element, released when dropped.
pub struct Element(AXUIElementRef);

// AXUIElementRefs are CFTypes: safe to move between threads.
unsafe impl Send for Element {}

impl Drop for Element {
    fn drop(&mut self) {
        unsafe { CFRelease(self.0) };
    }
}

impl PartialEq for Element {
    fn eq(&self, other: &Self) -> bool {
        unsafe { core_foundation::base::CFEqual(self.0, other.0) != 0 }
    }
}

impl Clone for Element {
    fn clone(&self) -> Self {
        unsafe { CFRetain(self.0) };
        Element(self.0)
    }
}

impl Element {
    fn application(pid: i32) -> Element {
        let e = Element(unsafe { AXUIElementCreateApplication(pid) });
        // An app that stops answering must not hang OpenProof.
        unsafe { AXUIElementSetMessagingTimeout(e.0, 1.0) };
        e
    }

    fn attribute(&self, name: &str) -> Option<CFType> {
        let mut value: CFTypeRef = std::ptr::null();
        let err = unsafe { AXUIElementCopyAttributeValue(self.0, CFString::new(name).as_concrete_TypeRef(), &mut value) };
        (err == AX_SUCCESS && !value.is_null()).then(|| unsafe { CFType::wrap_under_create_rule(value) })
    }

    fn set(&self, name: &str, value: CFTypeRef) -> bool {
        unsafe { AXUIElementSetAttributeValue(self.0, CFString::new(name).as_concrete_TypeRef(), value) == AX_SUCCESS }
    }

    fn string(&self, name: &str) -> Option<String> {
        self.attribute(name)?.downcast::<CFString>().map(|s| s.to_string())
    }

    fn element(&self, name: &str) -> Option<Element> {
        let v = self.attribute(name)?;
        let r = v.as_CFTypeRef();
        unsafe { CFRetain(r) };
        Some(Element(r))
    }

    fn ax_value<T: Default>(&self, name: &str, kind: u32) -> Option<T> {
        let v = self.attribute(name)?;
        let mut out = T::default();
        unsafe { AXValueGetValue(v.as_CFTypeRef(), kind, &mut out as *mut T as *mut c_void) }.then_some(out)
    }

    /// The text box's whole text.
    pub fn value(&self) -> Option<String> {
        self.string("AXValue")
    }

    /// The selection (or caret, when `len` is 0) as (start, len) in UTF-16 units.
    pub fn selection(&self) -> Option<(usize, usize)> {
        let r: CFRange = self.ax_value("AXSelectedTextRange", AX_VALUE_CFRANGE)?;
        Some((r.location.max(0) as usize, r.length.max(0) as usize))
    }

    pub fn select(&self, start: usize, len: usize) -> bool {
        let range = CFRange { location: start as isize, length: len as isize };
        let v = unsafe { AXValueCreate(AX_VALUE_CFRANGE, &range as *const CFRange as *const c_void) };
        if v.is_null() {
            return false;
        }
        let ok = self.set("AXSelectedTextRange", v);
        unsafe { CFRelease(v) };
        ok
    }

    /// Replaces the selected text, as typing would (keeps formatting elsewhere).
    pub fn replace_selection(&self, text: &str) -> bool {
        self.set("AXSelectedText", CFString::new(text).as_CFTypeRef())
    }

    fn parameterized(&self, name: &str, parameter: CFTypeRef) -> Option<CFType> {
        let mut value: CFTypeRef = std::ptr::null();
        let err = unsafe { AXUIElementCopyParameterizedAttributeValue(self.0, CFString::new(name).as_concrete_TypeRef(), parameter, &mut value) };
        (err == AX_SUCCESS && !value.is_null()).then(|| unsafe { CFType::wrap_under_create_rule(value) })
    }

    fn rect_of(value: &CFType) -> Option<[f64; 4]> {
        let mut r = CGRect::default();
        unsafe { AXValueGetValue(value.as_CFTypeRef(), AX_VALUE_CGRECT, &mut r as *mut CGRect as *mut c_void) }
            .then_some([r.origin.x, r.origin.y, r.size.width, r.size.height])
            .filter(|r| r[2] > 0.0 && r[3] > 0.0)
    }

    /// Where text range (start, len) in UTF-16 units is on screen (top-left
    /// origin, points): `AXBoundsForRange`, else (Chrome's contenteditable,
    /// which answers that with an empty rectangle) through text markers.
    pub fn bounds_for_range(&self, start: usize, len: usize) -> Option<[f64; 4]> {
        let range = CFRange { location: start as isize, length: len as isize };
        let param = unsafe { CFType::wrap_under_create_rule(AXValueCreate(AX_VALUE_CFRANGE, &range as *const CFRange as *const c_void)) };
        if let Some(r) = self.parameterized("AXBoundsForRange", param.as_CFTypeRef()).as_ref().and_then(Self::rect_of) {
            return Some(r);
        }
        let marker = |i: usize| self.parameterized("AXTextMarkerForIndex", CFNumber::from(i as i64).as_CFTypeRef());
        let (a, b) = (marker(start)?, marker(start + len)?);
        let pair = CFArray::from_CFTypes(&[a, b]);
        let markers = self.parameterized("AXTextMarkerRangeForUnorderedTextMarkers", pair.as_CFTypeRef())?;
        Self::rect_of(&self.parameterized("AXBoundsForTextMarkerRange", markers.as_CFTypeRef())?)
    }

    /// Probe: the parameterized attributes the element answers, and the raw AXBoundsForRange.
    pub fn probe_names(&self) -> String {
        let mut names: CFTypeRef = std::ptr::null();
        unsafe { AXUIElementCopyParameterizedAttributeNames(self.0, &mut names) };
        let names = if names.is_null() { String::new() } else { format!("{:?}", unsafe { CFType::wrap_under_create_rule(names) }) };
        let range = CFRange { location: 2, length: 3 };
        let param = unsafe { CFType::wrap_under_create_rule(AXValueCreate(AX_VALUE_CFRANGE, &range as *const CFRange as *const c_void)) };
        let raw = self.parameterized("AXBoundsForRange", param.as_CFTypeRef()).map(|v| {
            let mut r = CGRect::default();
            unsafe { AXValueGetValue(v.as_CFTypeRef(), AX_VALUE_CGRECT, &mut r as *mut CGRect as *mut c_void) };
            r
        });
        let whole = self.parameterized("AXTextMarkerRangeForUIElement", self.0).and_then(|r| self.parameterized("AXBoundsForTextMarkerRange", r.as_CFTypeRef())).as_ref().and_then(Self::rect_of);
        format!("names={}\nraw AXBoundsForRange(2,3)={raw:?}\nmarker bounds of element={whole:?}\n", names.len())
    }

    /// Probe: the element's children, with their role, text and frame.
    pub fn probe_children(&self, depth: usize, out: &mut String) {
        let Some(v) = self.attribute("AXChildren") else { return };
        let Some(children) = v.downcast::<CFArray>() else { return };
        for c in children.iter() {
            let r = *c as CFTypeRef;
            unsafe { CFRetain(r) };
            let e = Element(r);
            let text = e.value().or_else(|| e.string("AXTitle")).unwrap_or_default();
            out.push_str(&format!("{}{:?} {:?} frame={:?} b(0,3)={:?}\n", "  ".repeat(depth), e.role(), text.chars().take(40).collect::<String>(), e.frame(), e.bounds_for_range(0, 3)));
            if depth < 3 {
                e.probe_children(depth + 1, out);
            }
        }
    }

    /// The element's role (`AXTextArea`, `AXTextField`, `AXWebArea`...).
    pub fn role(&self) -> Option<String> {
        self.string("AXRole")
    }

    /// The part of the element's frame inside its window: a long document
    /// reports its whole height, most of it scrolled out of view.
    pub fn visible_frame(&self) -> Option<[f64; 4]> {
        let f = self.frame()?;
        let Some(w) = self.element("AXWindow").and_then(|w| w.frame()) else { return Some(f) };
        let (left, top) = (f[0].max(w[0]), f[1].max(w[1]));
        let (right, bottom) = ((f[0] + f[2]).min(w[0] + w[2]), (f[1] + f[3]).min(w[1] + w[3]));
        Some(if right - left >= 8.0 && bottom - top >= 8.0 { [left, top, right - left, bottom - top] } else { f })
    }

    /// The element's frame on screen (top-left origin, points).
    pub fn frame(&self) -> Option<[f64; 4]> {
        let p: CGPoint = self.ax_value("AXPosition", AX_VALUE_CGPOINT)?;
        let s: CGSize = self.ax_value("AXSize", AX_VALUE_CGSIZE)?;
        Some([p.x, p.y, s.width, s.height])
    }
}

/// The focused text box of the app in front.
pub struct Focused {
    pub element: Element,
    /// The app's name, lower case (`chrome`, `slack`, `textedit`), as app
    /// styles in config.toml name them.
    pub process: String,
    /// The window title (for styles such as Gmail in Chrome).
    pub title: String,
    pub text: String,
    /// Selection (or caret) in UTF-16 units.
    pub selection: (usize, usize),
    pub frame: Option<[f64; 4]>,
}

#[derive(Debug, PartialEq)]
pub enum Unreadable {
    NoFocus,
    Password,
    NoText,
}

/// Whether macOS lets OpenProof use the Accessibility API; with `prompt`,
/// macOS shows its "allow in System Settings" prompt once if not.
pub fn trusted(prompt: bool) -> bool {
    let key = unsafe { CFString::wrap_under_get_rule(kAXTrustedCheckOptionPrompt) };
    let options = CFDictionary::from_CFType_pairs(&[(key, CFBoolean::from(prompt))]);
    unsafe { AXIsProcessTrustedWithOptions(options.as_concrete_TypeRef() as *const c_void) }
}

/// Asks a Chrome or Electron app to build its accessibility tree, as a
/// screen reader does. Harmless for other apps.
pub fn wake_web_accessibility(pid: i32) -> bool {
    let app = Element::application(pid);
    let yes = CFBoolean::true_value();
    let chrome = app.set("AXEnhancedUserInterface", yes.as_CFTypeRef());
    let electron = app.set("AXManualAccessibility", yes.as_CFTypeRef());
    chrome || electron
}

/// Reads the focused text box of app `pid`, first asking a Chrome or
/// Electron app to build its accessibility tree if it has not yet.
pub fn focused(pid: i32, process: &str) -> Result<Focused, Unreadable> {
    let first = read_focused(pid, process);
    if !matches!(first, Err(Unreadable::NoFocus | Unreadable::NoText)) || !wake_web_accessibility(pid) {
        return first;
    }
    // Chrome and Electron build the tree on request; give them a moment.
    for _ in 0..10 {
        std::thread::sleep(Duration::from_millis(60));
        if let Ok(f) = read_focused(pid, process) {
            return Ok(f);
        }
    }
    read_focused(pid, process)
}

/// Reads the focused text box of app `pid` as it is now (no waiting).
pub fn read_focused(pid: i32, process: &str) -> Result<Focused, Unreadable> {
    let app = Element::application(pid);
    let element = app.element("AXFocusedUIElement").ok_or(Unreadable::NoFocus)?;
    if element.string("AXSubrole").as_deref() == Some("AXSecureTextField") || element.string("AXRole").as_deref() == Some("AXSecureTextField") {
        return Err(Unreadable::Password);
    }
    let text = element.value().ok_or(Unreadable::NoText)?;
    let selection = element.selection().unwrap_or((utf16_len(&text), 0));
    let title = app.element("AXFocusedWindow").and_then(|w| w.string("AXTitle")).unwrap_or_default();
    let frame = element.visible_frame();
    Ok(Focused { element, process: process.to_string(), title, text, selection, frame })
}

pub fn utf16_len(s: &str) -> usize {
    s.encode_utf16().count()
}

/// Byte offset in `s` of UTF-16 offset `u` (clamped to the end).
pub fn byte_at(s: &str, u: usize) -> usize {
    let mut n = 0;
    for (i, c) in s.char_indices() {
        if n >= u {
            return i;
        }
        n += c.len_utf16();
    }
    s.len()
}

/// UTF-16 offset of byte offset `b` in `s`.
pub fn utf16_at(s: &str, b: usize) -> usize {
    utf16_len(&s[..b])
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn offsets_round_trip_through_utf16() {
        let s = "caf\u{e9} \u{1f600} ok";
        for (b, _) in s.char_indices() {
            assert_eq!(byte_at(s, utf16_at(s, b)), b);
        }
        assert_eq!(utf16_at(s, s.find("ok").unwrap()), 8);
        assert_eq!(byte_at(s, 99), s.len());
    }
}
