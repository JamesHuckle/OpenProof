//! The suggestion card that appears when you hover an underlined mistake,
//! like Grammarly's: the change, then Accept, Ignore or Add to dictionary.
//!
//! It runs as a long-lived helper process (`openproof card`) so the
//! always-on app never loads a GUI toolkit. The app sends JSON lines on
//! stdin ("show" with a screen position, "hide") and reads the user's
//! choice from stdout. The window never takes focus, so the caret stays in
//! the app you are typing in.

use std::collections::VecDeque;
use std::io::{BufRead, Write};
use std::sync::atomic::{AtomicIsize, Ordering};
use std::sync::{Arc, Mutex};

use eframe::egui::{self, Color32, CornerRadius, Frame, Margin, RichText, Stroke, Vec2};
use openproof_core::Category;
use serde::{Deserialize, Serialize};

/// What a card shows. Built by the app from a suggestion.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct CardData {
    pub id: String,
    pub category: Category,
    /// The flagged text and its replacement.
    pub original: String,
    pub replacement: String,
    /// The sentence around the change, split at the change.
    pub before: String,
    pub after: String,
    /// A whole passage (chunk-level highlighting): `original` and
    /// `replacement` are the passage before and after, shown as a diff.
    #[serde(default)]
    pub chunk: bool,
}

impl CardData {
    /// A card for `s`, a suggestion in `text`.
    pub fn from_suggestion(text: &str, s: &openproof_core::Suggestion) -> Self {
        let sentence = openproof_core::text::split_sentences(text)
            .into_iter()
            .find(|x| x.range.start <= s.start && s.end <= x.range.end)
            .map_or(s.start..s.end, |x| x.range);
        Self {
            id: s.id.clone(),
            category: s.category,
            original: s.original.clone(),
            replacement: s.replacements.first().cloned().unwrap_or_default(),
            before: text[sentence.start..s.start].to_string(),
            after: text[s.end..sentence.end].to_string(),
            chunk: false,
        }
    }

    /// A card for a whole passage of changes (chunk-level highlighting).
    pub fn from_chunk(c: &openproof_core::Chunk) -> Self {
        let mut h = std::hash::DefaultHasher::new();
        std::hash::Hash::hash(&(&c.original, &c.proposed), &mut h);
        Self {
            id: format!("chunk-{:016x}", std::hash::Hasher::finish(&h)),
            category: Category::Style,
            original: c.original.clone(),
            replacement: c.proposed.clone(),
            before: String::new(),
            after: String::new(),
            chunk: true,
        }
    }

    /// Phrase-level changes show the whole sentence; single words don't need to.
    fn is_phrase(&self) -> bool {
        self.original.split_whitespace().count() > 1 || self.replacement.split_whitespace().count() > 1
    }
}

#[derive(Debug, Serialize, Deserialize)]
#[serde(tag = "cmd", rename_all = "lowercase")]
pub enum Command {
    /// Show the card with its top-left corner at physical pixel `x`, `y`.
    Show { x: i32, y: i32, card: CardData },
    Hide,
    Quit,
}

#[derive(Debug, Serialize, Deserialize)]
#[serde(tag = "event", rename_all = "lowercase")]
pub enum Event {
    Accept { id: String },
    Ignore { id: String },
    Word { id: String, word: String },
    /// "Review…" in a passage card: open the proofreader.
    Review { id: String },
    /// "Ignore all": every suggestion in this text box, for good.
    #[serde(rename = "ignore_all")]
    IgnoreAll { id: String },
    /// The card's outer size in physical pixels (for hover tracking).
    Size { w: i32, h: i32 },
}

pub const TITLE: &str = "OpenProof suggestion";
/// Room around the card for its shadow, in points.
pub const MARGIN: f32 = 10.0;
const WIDTH: f32 = 330.0;
/// Passage cards are wider: they show whole sentences.
const CHUNK_WIDTH: f32 = 440.0;

pub fn category_colour(c: Category) -> Color32 {
    match c {
        Category::Spelling => Color32::from_rgb(235, 64, 52),
        Category::Grammar => Color32::from_rgb(10, 132, 255),
        Category::Punctuation => Color32::from_rgb(175, 82, 222),
        Category::Capitalisation => Color32::from_rgb(255, 149, 0),
        Category::Style => Color32::from_rgb(88, 86, 214),
        Category::Clarity => Color32::from_rgb(0, 166, 153),
    }
}

pub fn headline(c: Category, phrase: bool) -> &'static str {
    match c {
        Category::Spelling => "Correct the spelling",
        Category::Grammar if phrase => "Rephrase for correct grammar",
        Category::Grammar => "Fix the grammar",
        Category::Punctuation => "Fix the punctuation",
        Category::Capitalisation => "Fix the capitalisation",
        Category::Style => "Proofread this passage",
        Category::Clarity => "Rewrite for clarity",
    }
}

/// What the user clicked in a card.
pub enum Choice {
    Accept,
    Ignore,
    AddWord,
    Review,
    IgnoreAll,
}

/// Colours for a diff: (removed text, its tint, added text, its tint).
fn diff_colours(dark: bool) -> (Color32, Color32, Color32, Color32) {
    if dark {
        (Color32::from_rgb(255, 120, 110), Color32::from_rgba_unmultiplied(255, 69, 58, 40), Color32::from_rgb(110, 220, 140), Color32::from_rgba_unmultiplied(52, 199, 89, 40))
    } else {
        (Color32::from_rgb(200, 40, 30), Color32::from_rgb(253, 232, 230), Color32::from_rgb(20, 130, 60), Color32::from_rgb(222, 245, 228))
    }
}

/// Shows `original` with `edits` inline, word by word: removed text struck
/// through in red, added text in green, the rest as it is. With `keep`
/// (one flag per edit), each change can be clicked to switch between the
/// new wording and the original; returns the one clicked.
pub fn diff_view(ui: &mut egui::Ui, original: &str, edits: &[openproof_core::diff::Edit], keep: Option<&[bool]>, size: f32, dark: bool) -> Option<usize> {
    let (red, red_bg, green, green_bg) = diff_colours(dark);
    let plain = if dark { Color32::from_gray(225) } else { Color32::from_gray(30) };
    let mut clicked = None;
    ui.horizontal_wrapped(|ui| {
        ui.spacing_mut().item_spacing.x = 0.0;
        let mut pos = 0;
        for (i, e) in edits.iter().enumerate() {
            if e.range.start < pos {
                continue;
            }
            if e.range.start > pos {
                ui.label(RichText::new(&original[pos..e.range.start]).color(plain).size(size));
            }
            let was = &original[e.range.clone()];
            let on = keep.is_none_or(|k| k.get(i).copied().unwrap_or(true));
            let sense = if keep.is_some() { egui::Sense::click() } else { egui::Sense::hover() };
            let mut responses = Vec::new();
            if on {
                if !was.trim().is_empty() {
                    responses.push(ui.add(egui::Label::new(RichText::new(was).strikethrough().color(red).background_color(red_bg).size(size)).sense(sense)));
                }
                if !e.replacement.is_empty() {
                    if !was.trim().is_empty() && !was.ends_with(' ') && !e.replacement.starts_with(' ') {
                        ui.label(RichText::new(" ").size(size));
                    }
                    responses.push(ui.add(egui::Label::new(RichText::new(&e.replacement).color(green).background_color(green_bg).size(size)).sense(sense)));
                }
            } else {
                // Turned down: the original, dotted underneath.
                let r = ui.add(egui::Label::new(RichText::new(was).color(plain).size(size)).sense(sense));
                let y = r.rect.bottom() - 1.0;
                let mut x = r.rect.left();
                while x < r.rect.right() {
                    ui.painter().line_segment([egui::pos2(x, y), egui::pos2((x + 2.0).min(r.rect.right()), y)], Stroke::new(1.0, red));
                    x += 4.0;
                }
                responses.push(r);
            }
            for r in responses {
                let r = if keep.is_some() {
                    let tip = if on {
                        format!("Click to keep \u{201c}{}\u{201d}", was.trim())
                    } else {
                        format!("Click to use \u{201c}{}\u{201d}", e.replacement.trim())
                    };
                    r.on_hover_text(tip).on_hover_cursor(egui::CursorIcon::PointingHand)
                } else {
                    r
                };
                if r.clicked() {
                    clicked = Some(i);
                }
            }
            pos = e.range.end;
        }
        if pos < original.len() {
            ui.label(RichText::new(&original[pos..]).color(plain).size(size));
        }
    });
    clicked
}

/// A punctuation or capitalisation change as (a few words of context,
/// the edit within it), changing only the characters that differ: "Yes" to
/// "Yes," shows as an added comma, not the word swapped for itself.
fn small_change(card: &CardData) -> (String, openproof_core::diff::Edit) {
    let (a, b) = (card.original.as_str(), card.replacement.as_str());
    let pre: usize = a.chars().zip(b.chars()).take_while(|(x, y)| x == y).map(|(x, _)| x.len_utf8()).sum();
    let suf: usize = a[pre..].chars().rev().zip(b[pre..].chars().rev()).take_while(|(x, y)| x == y).map(|(x, _)| x.len_utf8()).sum();
    let before = last_words(&card.before, 3);
    let after = first_words(&card.after, 3);
    let lead = if before.len() < card.before.len() { "\u{2026}" } else { "" };
    let tail = if after.len() < card.after.len() { "\u{2026}" } else { "" };
    let context = format!("{lead}{before}{a}{after}{tail}");
    let start = lead.len() + before.len() + pre;
    let edit = openproof_core::diff::Edit { range: start..start + a.len() - pre - suf, replacement: b[pre..b.len() - suf].to_string() };
    (context, edit)
}

/// The last `n` words of `s` (with the space after them).
fn last_words(s: &str, n: usize) -> &str {
    let mut seen = 0;
    let mut in_word = false;
    for (i, c) in s.char_indices().rev() {
        if c.is_whitespace() {
            if in_word {
                seen += 1;
                if seen == n {
                    return &s[i + c.len_utf8()..];
                }
            }
            in_word = false;
        } else {
            in_word = true;
        }
    }
    s
}

/// The first `n` words of `s` (with the space before them).
fn first_words(s: &str, n: usize) -> &str {
    let mut seen = 0;
    let mut in_word = false;
    for (i, c) in s.char_indices() {
        if c.is_whitespace() {
            if in_word {
                seen += 1;
                if seen == n {
                    return &s[..i];
                }
            }
            in_word = false;
        } else {
            in_word = true;
        }
    }
    s
}

/// "Add a comma", "Remove the full stop"... for a one-mark change.
fn punctuation_headline(removed: &str, added: &str) -> Option<String> {
    let name = |s: &str| {
        let mut chars = s.chars();
        let c = chars.next()?;
        if chars.next().is_some() {
            return None;
        }
        Some(match c {
            ',' => "comma",
            '.' => "full stop",
            '\'' | '\u{2019}' => "apostrophe",
            '?' => "question mark",
            '!' => "exclamation mark",
            ':' => "colon",
            ';' => "semicolon",
            '-' => "hyphen",
            '\u{2013}' | '\u{2014}' => "dash",
            _ => return None,
        })
    };
    match (removed.trim(), added.trim()) {
        ("", a) => name(a).map(|n| format!("Add {} {n}", if n.starts_with(['a', 'e', 'i', 'o', 'u']) { "an" } else { "a" })),
        (r, "") => name(r).map(|n| format!("Remove the {n}")),
        (r, a) => Some(format!("Change the {} to a {}", name(r)?, name(a)?)),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn card(before: &str, original: &str, replacement: &str, after: &str) -> CardData {
        CardData { id: String::new(), category: Category::Punctuation, original: original.into(), replacement: replacement.into(), before: before.into(), after: after.into(), chunk: false }
    }

    #[test]
    fn a_punctuation_card_marks_only_the_mark() {
        let (context, e) = small_change(&card("", "Yes", "Yes,", " of course, I'll send it over tomorrow."));
        assert_eq!(context, "Yes of course, I'll\u{2026}");
        assert_eq!((&context[e.range.clone()], e.replacement.as_str()), ("", ","));
        assert_eq!(punctuation_headline("", ","), Some("Add a comma".into()));
        let (context, e) = small_change(&card("Well I think that we ", "can", "can.", ""));
        assert_eq!(context, "\u{2026}think that we can");
        assert_eq!(e.range, context.len()..context.len());
        assert_eq!(punctuation_headline(&context[e.range.clone()], &e.replacement), Some("Add a full stop".into()));
        assert_eq!(punctuation_headline(",", ""), Some("Remove the comma".into()));
        assert_eq!(punctuation_headline("", "'"), Some("Add an apostrophe".into()));
        let mut caps = card("so ", "monday", "Monday", " works");
        caps.category = Category::Capitalisation;
        let (context, e) = small_change(&caps);
        assert_eq!((&context[e.range.clone()], e.replacement.as_str()), ("m", "M"));
    }
}

/// The body of a passage card: the passage as a diff, then Accept,
/// Review… (the proofreader, where single changes can be turned down) and
/// Ignore.
fn chunk_body(ui: &mut egui::Ui, card: &CardData, dark: bool, ignore_all: bool) -> Option<Choice> {
    let weak = if dark { Color32::from_gray(150) } else { Color32::from_gray(110) };
    let strong = if dark { Color32::from_gray(235) } else { Color32::from_gray(25) };
    let edits = openproof_core::diff::word_edits(&card.original, &card.replacement);
    let mut choice = None;
    ui.horizontal(|ui| {
        let (dot, _) = ui.allocate_exact_size(Vec2::splat(8.0), egui::Sense::hover());
        ui.painter().circle_filled(dot.center(), 4.0, category_colour(card.category));
        let n = edits.len();
        ui.label(RichText::new(format!("{} \u{b7} {n} change{}", headline(card.category, true), if n == 1 { "" } else { "s" })).color(weak).size(13.0));
    });
    ui.add_space(2.0);
    egui::ScrollArea::vertical().max_height(260.0).show(ui, |ui| {
        diff_view(ui, &card.original, &edits, None, 15.0, dark);
    });
    ui.add_space(4.0);
    ui.horizontal(|ui| {
        let accept = egui::Button::new(RichText::new("Accept").color(Color32::WHITE).strong().size(13.0))
            .fill(Color32::from_rgb(10, 132, 255))
            .corner_radius(CornerRadius::same(6));
        let accept = ui.add(accept);
        ui.ctx().data_mut(|d| d.insert_temp(egui::Id::unique("openproof-accept"), accept.rect));
        if accept.clicked() {
            choice = Some(Choice::Accept);
        }
        let review = egui::Button::new(RichText::new("Review\u{2026}").color(strong).size(13.0)).frame(false);
        if ui.add(review).on_hover_text("Choose which changes to keep, or tell OpenProof how to change it").clicked() {
            choice = Some(Choice::Review);
        }
        if ui.add(egui::Button::new(RichText::new("Ignore").color(strong).size(13.0)).frame(false)).clicked() {
            choice = Some(Choice::Ignore);
        }
        if ignore_all && ignore_all_button(ui, dark) {
            choice = Some(Choice::IgnoreAll);
        }
    });
    choice
}

/// An "Ignore all" link at the end of the card's button row (hover card only).
fn ignore_all_button(ui: &mut egui::Ui, dark: bool) -> bool {
    let weak = if dark { Color32::from_gray(150) } else { Color32::from_gray(110) };
    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
        let b = ui.add(egui::Button::new(RichText::new("Ignore all").color(weak).size(12.0)).frame(false)).on_hover_text("Hide every suggestion in this text box");
        ui.ctx().data_mut(|d| d.insert_temp(egui::Id::unique("openproof-ignore-all"), b.rect));
        b.clicked()
    })
    .inner
}

/// Draws one suggestion card body. Shared by the hover card and the review
/// panel; `ignore_all` adds the "Ignore all" link (the hover card).
pub fn card_body(ui: &mut egui::Ui, card: &CardData, dark: bool, ignore_all: bool) -> Option<Choice> {
    if card.chunk {
        return chunk_body(ui, card, dark, ignore_all);
    }
    let mut choice = None;
    let weak = if dark { Color32::from_gray(150) } else { Color32::from_gray(110) };
    let strong = if dark { Color32::from_gray(235) } else { Color32::from_gray(25) };
    let green = Color32::from_rgb(30, 160, 90);
    let phrase = card.is_phrase();
    ui.horizontal(|ui| {
        let (dot, _) = ui.allocate_exact_size(Vec2::splat(8.0), egui::Sense::hover());
        ui.painter().circle_filled(dot.center(), 4.0, category_colour(card.category));
        let title = match card.category {
            Category::Punctuation => {
                let (context, e) = small_change(card);
                punctuation_headline(&context[e.range.clone()], &e.replacement).unwrap_or_else(|| headline(card.category, phrase).into())
            }
            Category::Clarity => "Hard to follow".into(),
            c => headline(c, phrase).into(),
        };
        ui.label(RichText::new(title).color(weak).size(13.0));
    });
    ui.add_space(2.0);
    ui.horizontal_wrapped(|ui| {
        ui.spacing_mut().item_spacing.x = 0.0;
        let size = 16.0;
        if card.category == Category::Clarity {
            // The sentence with its rewording marked, so a small change
            // doesn't look like the same sentence offered back.
            let edits = openproof_core::diff::word_edits(&card.original, &card.replacement);
            diff_view(ui, &card.original, &edits, None, size - 1.0, dark);
        } else if matches!(card.category, Category::Punctuation | Category::Capitalisation) {
            // Only the characters that change, with a few words around them.
            let (context, edit) = small_change(card);
            diff_view(ui, &context, std::slice::from_ref(&edit), None, size, dark);
        } else if phrase {
            // The sentence with the change marked in place.
            if !card.before.trim().is_empty() {
                ui.label(RichText::new(&card.before).color(weak).size(size));
            }
            ui.label(RichText::new(&card.original).strikethrough().color(Color32::from_rgb(235, 64, 52)).size(size));
            ui.label(RichText::new(" ").size(size));
            ui.label(RichText::new(&card.replacement).color(green).strong().size(size));
            if !card.after.trim().is_empty() {
                ui.label(RichText::new(&card.after).color(weak).size(size));
            }
        } else {
            ui.spacing_mut().item_spacing.x = 8.0;
            if !card.original.trim().is_empty() {
                ui.label(RichText::new(card.original.trim()).strikethrough().color(weak).size(size));
                ui.label(RichText::new("\u{2192}").color(weak).size(size));
            }
            let shown = if card.replacement.trim().is_empty() { "(remove)" } else { card.replacement.trim() };
            ui.label(RichText::new(shown).color(strong).strong().size(size + 1.0));
        }
    });
    ui.add_space(4.0);
    ui.horizontal(|ui| {
        let accept = egui::Button::new(RichText::new("Accept").color(Color32::WHITE).strong().size(13.0))
            .fill(Color32::from_rgb(10, 132, 255))
            .corner_radius(CornerRadius::same(6));
        let accept = ui.add(accept);
        ui.ctx().data_mut(|d| d.insert_temp(egui::Id::unique("openproof-accept"), accept.rect));
        if accept.clicked() {
            choice = Some(Choice::Accept);
        }
        if ui.add(egui::Button::new(RichText::new("Ignore").color(strong).size(13.0)).frame(false)).clicked() {
            choice = Some(Choice::Ignore);
        }
        let word = card.original.trim();
        if card.category == Category::Spelling
            && !word.is_empty()
            && !word.contains(char::is_whitespace)
            && ui.add(egui::Button::new(RichText::new("Add to dictionary").color(strong).size(13.0)).frame(false)).clicked()
        {
            choice = Some(Choice::AddWord);
        }
        if ignore_all && ignore_all_button(ui, dark) {
            choice = Some(Choice::IgnoreAll);
        }
    });
    choice
}

struct App {
    commands: Arc<Mutex<VecDeque<Command>>>,
    card: Option<CardData>,
    hwnd: Arc<AtomicIsize>,
    reported: (i32, i32),
}

fn emit(event: &Event) {
    if !matches!(event, Event::Size { .. }) {
        crate::desktop::log(&format!("card: {event:?}"));
    }
    let mut out = std::io::stdout().lock();
    let _ = writeln!(out, "{}", serde_json::to_string(event).unwrap());
    let _ = out.flush();
}

#[cfg(windows)]
mod native {
    use windows::Win32::Foundation::HWND;
    use windows::Win32::UI::WindowsAndMessaging::*;
    use windows::core::HSTRING;

    /// Finds our window and makes it a non-activating tool window.
    pub fn setup() -> isize {
        unsafe {
            let Ok(hwnd) = FindWindowW(None, &HSTRING::from(super::TITLE)) else { return 0 };
            let ex = GetWindowLongPtrW(hwnd, GWL_EXSTYLE);
            SetWindowLongPtrW(hwnd, GWL_EXSTYLE, ex | (WS_EX_NOACTIVATE.0 | WS_EX_TOOLWINDOW.0 | WS_EX_TOPMOST.0) as isize);
            hwnd.0 as isize
        }
    }

    /// Top-left corner of the window on screen, in physical pixels.
    pub fn origin(hwnd: isize) -> (i32, i32) {
        let mut r = windows::Win32::Foundation::RECT::default();
        unsafe {
            let _ = GetWindowRect(HWND(hwnd as *mut _), &mut r);
        }
        (r.left, r.top)
    }

    pub fn place(hwnd: isize, x: i32, y: i32) {
        unsafe {
            let _ = SetWindowPos(HWND(hwnd as *mut _), Some(HWND_TOPMOST), x, y, 0, 0, SWP_NOSIZE | SWP_NOACTIVATE | SWP_SHOWWINDOW);
        }
    }
}

/// The card's own window on macOS. AppKit windows may only be moved on the
/// main thread, so moves are queued here and a main-thread timer applies
/// them. Positions are points from the main display's top-left corner.
#[cfg(target_os = "macos")]
mod native {
    use std::sync::Mutex;

    use objc2::rc::Retained;
    use objc2::runtime::AnyObject;
    use objc2::{class, msg_send};
    use objc2_foundation::NSPoint;

    static PENDING: Mutex<Option<(i32, i32)>> = Mutex::new(None);
    static AT: Mutex<(i32, i32)> = Mutex::new((0, 0));

    pub fn setup() -> isize {
        1
    }

    pub fn place(_: isize, x: i32, y: i32) {
        *PENDING.lock().unwrap() = Some((x, y));
    }

    pub fn origin(_: isize) -> (i32, i32) {
        *AT.lock().unwrap()
    }

    /// Starts applying moves. Call on the main thread.
    pub fn start() {
        crate::mac::every_frame(apply);
    }

    fn apply() {
        let Some((x, y)) = PENDING.lock().unwrap().take() else { return };
        unsafe {
            let app: Retained<AnyObject> = msg_send![class!(NSApplication), sharedApplication];
            let windows: Retained<AnyObject> = msg_send![&*app, windows];
            let Some(window): Option<Retained<AnyObject>> = msg_send![&*windows, firstObject] else {
                *PENDING.lock().unwrap() = Some((x, y)); // not created yet
                return;
            };
            // Over every app (and the badge, one level below), on every Space.
            let _: () = msg_send![&*window, setLevel: 26isize];
            let _: () = msg_send![&*window, setCollectionBehavior: 1usize | 16 | 64 | 256];
            // No fade: a hidden card is gone at once, not taking clicks while it fades.
            let _: () = msg_send![&*window, setAnimationBehavior: 2isize]; // NSWindowAnimationBehaviorNone
            let _: () = msg_send![&*window, setFrameTopLeftPoint: NSPoint::new(x as f64, crate::mac::main_display_height() - y as f64)];
            if (x, y) == (super::OFFSCREEN, super::OFFSCREEN) {
                // Hidden: take it off screen for real. A window only moved
                // away is put back where it was last shown by the next
                // display change (wake, a screen plugged in), invisible but
                // still taking the mouse there over every app.
                let _: () = msg_send![&*window, orderOut: std::ptr::null::<AnyObject>()];
            } else {
                let _: () = msg_send![&*window, orderFrontRegardless];
            }
        }
        *AT.lock().unwrap() = (x, y);
    }
}

#[cfg(not(any(windows, target_os = "macos")))]
mod native {
    pub fn setup() -> isize {
        0
    }
    pub fn place(_: isize, _: i32, _: i32) {}
    pub fn origin(_: isize) -> (i32, i32) {
        (0, 0)
    }
}

const OFFSCREEN: i32 = -32000;

impl eframe::App for App {
    fn clear_color(&self, _visuals: &egui::Visuals) -> [f32; 4] {
        [0.0, 0.0, 0.0, 0.0]
    }

    fn ui(&mut self, ui: &mut egui::Ui, _frame: &mut eframe::Frame) {
        let ctx = ui.ctx().clone();
        let commands: Vec<Command> = self.commands.lock().unwrap().drain(..).collect();
        for c in commands {
            // The stdin thread has already moved the window.
            match c {
                Command::Show { card, .. } => self.card = Some(card),
                Command::Hide => self.card = None,
                Command::Quit => {
                    ctx.send_viewport_cmd(egui::ViewportCommand::Close);
                    return;
                }
            }
        }
        let Some(card) = self.card.clone() else { return };
        let dark = ctx.global_style().visuals.dark_mode;
        let bg = if dark { Color32::from_gray(38) } else { Color32::WHITE };
        let outline = if dark { Color32::from_gray(64) } else { Color32::from_gray(222) };
        let shown = Frame::new()
            .fill(bg)
            .stroke(Stroke::new(1.0, outline))
            .corner_radius(CornerRadius::same(10))
            .inner_margin(Margin::symmetric(14, 12))
            .outer_margin(Margin::same(MARGIN as i8))
            .shadow(egui::epaint::Shadow { offset: [0, 3], blur: 10, spread: 0, color: Color32::from_black_alpha(if dark { 90 } else { 40 }) })
            .show(ui, |ui| {
                ui.set_width(if card.chunk { CHUNK_WIDTH } else { WIDTH });
                card_body(ui, &card, dark, true)
            });
        if let Some(choice) = shown.inner {
            emit(&match choice {
                Choice::Accept => Event::Accept { id: card.id.clone() },
                Choice::Ignore => Event::Ignore { id: card.id.clone() },
                Choice::AddWord => Event::Word { id: card.id.clone(), word: card.original.trim().to_string() },
                Choice::Review => Event::Review { id: card.id.clone() },
                Choice::IgnoreAll => Event::IgnoreAll { id: card.id.clone() },
            });
            self.card = None;
            native::place(self.hwnd.load(Ordering::Relaxed), OFFSCREEN, OFFSCREEN);
        }
        // Tests: where the Accept and Ignore all buttons are on screen, so they can click them.
        if let Some(path) = std::env::var_os("OPENPROOF_CARD_DEBUG_FILE")
            && let Some(r) = ctx.data(|d| d.get_temp::<egui::Rect>(egui::Id::unique("openproof-accept")))
        {
            let (ox, oy) = native::origin(self.hwnd.load(Ordering::Relaxed));
            let ppp = ctx.pixels_per_point();
            let at = |r: egui::Rect| [ox + (r.center().x * ppp) as i32, oy + (r.center().y * ppp) as i32];
            let all = ctx.data(|d| d.get_temp::<egui::Rect>(egui::Id::unique("openproof-ignore-all"))).map(at);
            let info = serde_json::json!({"id": card.id, "category": format!("{:?}", card.category), "accept": at(r), "ignore_all": all});
            let _ = std::fs::write(path, info.to_string());
        }
        // Fit the window to the card and tell the app how big it is.
        let size = shown.response.rect.size();
        // The app places the card in physical pixels on Windows, points on macOS.
        let ppp = if cfg!(target_os = "macos") { 1.0 } else { ctx.pixels_per_point() };
        let px = ((size.x * ppp).round() as i32, (size.y * ppp).round() as i32);
        if px != self.reported {
            self.reported = px;
            ctx.send_viewport_cmd(egui::ViewportCommand::InnerSize(size));
            emit(&Event::Size { w: px.0, h: px.1 });
        }
    }
}

/// Entry point for `openproof card`.
pub fn run() -> Result<(), String> {
    let commands = Arc::new(Mutex::new(VecDeque::new()));
    let viewport = egui::ViewportBuilder::default()
        .with_title(TITLE)
        .with_inner_size([CHUNK_WIDTH + 2.0 * MARGIN + 28.0, 150.0])
        .with_position([OFFSCREEN as f32, OFFSCREEN as f32])
        .with_decorations(false)
        .with_transparent(true)
        .with_always_on_top()
        .with_resizable(false)
        .with_active(false)
        .with_taskbar(false);
    #[allow(unused_mut)]
    let mut options = eframe::NativeOptions { viewport, ..Default::default() };
    // macOS: start as a background helper, never taking focus (and so the
    // text cursor) from the app you are typing in.
    #[cfg(target_os = "macos")]
    {
        use winit::platform::macos::{ActivationPolicy, EventLoopBuilderExtMacOS};
        options.event_loop_builder = Some(Box::new(|builder| {
            builder.with_activation_policy(ActivationPolicy::Accessory).with_activate_ignoring_other_apps(false);
        }));
    }
    let cmds = commands.clone();
    eframe::run_native(
        TITLE,
        options,
        Box::new(move |cc| {
            crate::review::install_style(&cc.egui_ctx);
            #[cfg(target_os = "macos")]
            native::start();
            let ctx = cc.egui_ctx.clone();
            let queue = cmds.clone();
            let hwnd = Arc::new(AtomicIsize::new(0));
            let hwnd2 = hwnd.clone();
            std::thread::spawn(move || {
                for line in std::io::stdin().lock().lines() {
                    let Ok(line) = line else { break };
                    let Ok(c) = serde_json::from_str::<Command>(&line) else { continue };
                    // Move the window from here: an off-screen window may not
                    // get the repaint that would otherwise process the command.
                    if hwnd2.load(Ordering::Relaxed) == 0 {
                        hwnd2.store(native::setup(), Ordering::Relaxed);
                    }
                    let h = hwnd2.load(Ordering::Relaxed);
                    match &c {
                        Command::Show { x, y, .. } => native::place(h, *x, *y),
                        Command::Hide => native::place(h, OFFSCREEN, OFFSCREEN),
                        Command::Quit => {}
                    }
                    queue.lock().unwrap().push_back(c);
                    ctx.request_repaint();
                }
                // The app went away.
                queue.lock().unwrap().push_back(Command::Quit);
                ctx.request_repaint();
            });
            Ok(Box::new(App { commands: cmds, card: None, hwnd, reported: (0, 0) }))
        }),
    )
    .map_err(|e| e.to_string())
}
