//! Helpers shared by the Windows and macOS desktop apps: which sentences a
//! review changed, where the caret goes after a change, app names in
//! messages, and the log file.

use std::time::{SystemTime, UNIX_EPOCH};

use openproof_core::config::Paths;
use openproof_core::{CheckRequest, diff, text};

pub fn now_ms() -> u64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_millis() as u64).unwrap_or(0)
}

/// Opening a review never waits for the model. The panel requests the
/// complete proofread asynchronously and displays cached fixes meanwhile.
pub fn review_request(text: String, app: &str, title: &str) -> CheckRequest {
    CheckRequest { text, app: app.into(), title: title.into(), model_budget: Some(0), ..Default::default() }
}

/// Appends a line to logs/openproof.log (kept under 1 MB).
pub fn log(line: &str) {
    use std::io::Write;
    let path = Paths::discover().logs().join("openproof.log");
    let _ = std::fs::create_dir_all(Paths::discover().logs());
    if std::fs::metadata(&path).map(|m| m.len() > 1_000_000).unwrap_or(false) {
        let _ = std::fs::remove_file(&path);
    }
    if let Ok(mut f) = std::fs::OpenOptions::new().create(true).append(true).open(&path) {
        let _ = writeln!(f, "{} {line}", now_ms());
    }
}

/// An app's name as people know it, from its process name.
pub fn app_name(process: &str) -> String {
    let known = [
        ("whatsapp.root", "WhatsApp"),
        ("whatsapp", "WhatsApp"),
        ("chrome", "Chrome"),
        ("msedge", "Edge"),
        ("firefox", "Firefox"),
        ("slack", "Slack"),
        ("winword", "Word"),
        ("outlook", "Outlook"),
        ("olk", "Outlook"),
        ("onenote", "OneNote"),
        ("ms-teams", "Teams"),
        ("notepad", "Notepad"),
        ("t3 code (nightly)", "T3 Code"),
        ("t3 code", "T3 Code"),
    ];
    if let Some((_, name)) = known.iter().find(|(p, _)| *p == process) {
        return name.to_string();
    }
    let mut chars = process.chars();
    match chars.next() {
        Some(c) => c.to_uppercase().chain(chars).collect(),
        None => "the app".into(),
    }
}

/// Groups the differences between `original` and `final_text` into whole
/// sentences: (where the old sentence starts in `original`, old sentence
/// text, new sentence text).
pub fn changed_blocks(original: &str, final_text: &str) -> Vec<(usize, String, String)> {
    let edits = diff::word_edits(original, final_text);
    let sentences = text::split_sentences(original);
    let mut blocks: Vec<std::ops::Range<usize>> = Vec::new();
    for e in &edits {
        let start = sentences.iter().find(|s| s.range.end >= e.range.start).map_or(e.range.start, |s| s.range.start.min(e.range.start));
        let end = sentences.iter().rev().find(|s| s.range.start <= e.range.end).map_or(e.range.end, |s| s.range.end.max(e.range.end));
        match blocks.last_mut() {
            Some(b) if start <= b.end => b.end = b.end.max(end),
            _ => blocks.push(start..end),
        }
    }
    blocks
        .into_iter()
        .map(|b| {
            let inside: Vec<diff::Edit> = edits
                .iter()
                .filter(|e| e.range.start >= b.start && e.range.end <= b.end)
                .map(|e| diff::Edit { range: e.range.start - b.start..e.range.end - b.start, replacement: e.replacement.clone() })
                .collect();
            let old = original[b.clone()].to_string();
            let new = diff::apply_edits(&old, &inside);
            (b.start, old, new)
        })
        .collect()
}

/// The byte offset of the copy of `needle` in `text` nearest byte `near`:
/// finds a sentence where it is expected even when the same sentence is
/// also elsewhere.
pub fn nearest(text: &str, needle: &str, near: usize) -> Option<usize> {
    if needle.is_empty() {
        return None;
    }
    text.match_indices(needle).map(|(i, _)| i).min_by_key(|&i| i.abs_diff(near))
}

/// Where to ask for a selection next, so that it lands on UTF-16 offset
/// `want` of `text`, when asking at `asked` selected `got` instead.
/// Chrome's rich editors (Gmail) count line breaks differently in a
/// selection than in their text, so a selection can land a few characters
/// away (2026-12-16: "Thanks a lot," became "TThanks so much,ames"), and
/// its text can leave a line break out. The copy of `got` (line breaks
/// aside) nearest where it was asked for says how far off it landed. None
/// when `got` is not near there, or is where it was asked for.
pub fn selection_retry(text: &str, want: usize, asked: usize, got: &str) -> Option<usize> {
    // The text without line breaks, each unit with its offset in `text`.
    let mut at = 0;
    let flat: Vec<(u16, usize)> = text
        .encode_utf16()
        .map(|u| {
            at += 1;
            (u, at - 1)
        })
        .filter(|&(u, _)| u != u16::from(b'\n'))
        .collect();
    let needle: Vec<u16> = got.encode_utf16().filter(|&u| u != u16::from(b'\n')).collect();
    if needle.is_empty() || needle.len() > flat.len() {
        return None;
    }
    let landed = (0..=flat.len() - needle.len())
        .filter(|&i| flat[i..i + needle.len()].iter().map(|p| p.0).eq(needle.iter().copied()))
        .map(|i| flat[i].1)
        .min_by_key(|u| u.abs_diff(asked))?;
    (landed != asked && landed.abs_diff(asked) <= 50).then(|| (asked + want).checked_sub(landed)).flatten()
}

/// The parts of two texts that differ, with a little of what is around them
/// (for the log).
pub fn difference(a: &str, b: &str) -> (String, String) {
    let (a, b): (Vec<char>, Vec<char>) = (a.chars().collect(), b.chars().collect());
    let prefix = a.iter().zip(&b).take_while(|(x, y)| x == y).count();
    let suffix = a[prefix..].iter().rev().zip(b[prefix..].iter().rev()).take_while(|(x, y)| x == y).count();
    let part = |t: &[char]| t[prefix.saturating_sub(20)..(t.len() - suffix + 20).min(t.len())].iter().take(300).collect();
    (part(&a), part(&b))
}

/// Where a caret at UTF-16 offset `caret` in `original` belongs in
/// `final_text`: the same place before the changes, shifted after them,
/// and at the end of the changed stretch when it was inside it.
pub fn moved_caret(original: &str, final_text: &str, caret: usize) -> usize {
    let (a, b): (Vec<u16>, Vec<u16>) = (original.encode_utf16().collect(), final_text.encode_utf16().collect());
    let prefix = a.iter().zip(&b).take_while(|(x, y)| x == y).count();
    let suffix = a[prefix..].iter().rev().zip(b[prefix..].iter().rev()).take_while(|(x, y)| x == y).count();
    if caret <= prefix {
        caret
    } else if caret >= a.len() - suffix {
        (caret + b.len()).saturating_sub(a.len()).min(b.len())
    } else {
        b.len() - suffix
    }
}

/// The tray icon: a white tick on a blue rounded square, as RGBA pixels
/// (32 by 32).
pub fn tray_icon_rgba() -> (Vec<u8>, u32) {
    const S: usize = 32;
    let mut rgba = vec![0u8; S * S * 4];
    let tick = |x: f32, y: f32| -> f32 {
        // Distance to the two strokes of a tick.
        let seg = |ax: f32, ay: f32, bx: f32, by: f32| {
            let (vx, vy, wx, wy) = (bx - ax, by - ay, x - ax, y - ay);
            let t = ((wx * vx + wy * vy) / (vx * vx + vy * vy)).clamp(0.0, 1.0);
            ((wx - t * vx).powi(2) + (wy - t * vy).powi(2)).sqrt()
        };
        seg(9.0, 16.5, 14.0, 21.5).min(seg(14.0, 21.5, 23.5, 10.5))
    };
    for y in 0..S {
        for x in 0..S {
            let (fx, fy) = (x as f32 + 0.5, y as f32 + 0.5);
            // Rounded square, radius 8.
            let (cx, cy) = (fx.clamp(8.0, 24.0), fy.clamp(8.0, 24.0));
            let d = ((fx - cx).powi(2) + (fy - cy).powi(2)).sqrt();
            let a = (8.5 - d).clamp(0.0, 1.0);
            let t = (2.4 - tick(fx, fy)).clamp(0.0, 1.0);
            let mix = |bg: f32| (bg * (1.0 - t) + 255.0 * t) as u8;
            let i = (y * S + x) * 4;
            rgba[i] = mix(10.0);
            rgba[i + 1] = mix(132.0);
            rgba[i + 2] = mix(255.0);
            rgba[i + 3] = (a * 255.0) as u8;
        }
    }
    (rgba, S as u32)
}

#[cfg(test)]
mod tests {
    use super::{changed_blocks, moved_caret, nearest, selection_retry};

    #[test]
    fn messages_name_apps_as_people_know_them() {
        assert_eq!(super::app_name("whatsapp.root"), "WhatsApp");
        assert_eq!(super::app_name("t3 code (nightly)"), "T3 Code");
        assert_eq!(super::app_name("signal"), "Signal");
        assert_eq!(super::app_name(""), "the app");
    }

    #[test]
    fn opening_review_never_calls_model_for_uncached_text() {
        use openproof_core::{Engine, config::{Config, Paths}, llm::Llm};
        use std::sync::Arc;
        struct NoCalls;
        impl Llm for NoCalls {
            fn complete(&self, _: &str, _: &str, _: u32) -> Result<String, String> {
                panic!("opening the review must not wait for a model call");
            }
            fn describe(&self) -> String { "no calls".into() }
        }
        let dir = std::env::temp_dir().join(format!("openproof-review-cache-{}", std::process::id()));
        let engine = Engine::with_llm(Config::default(), Paths { root: dir.clone() }, Some(Arc::new(NoCalls)));
        let req = super::review_request("I saw teh cat today. And teh dog.".into(), "whatsapp.root", "WhatsApp");
        let result = engine.check(&req);
        assert_eq!(result.text, req.text);
        assert!(result.suggestions.is_empty());
        assert!(engine.needs_model(&req), "the panel still needs to finish checking");
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn caret_follows_the_text_around_changes() {
        let (o, f) = ("Hi teh cat. Bye", "Hi the big cat. Bye");
        assert_eq!(moved_caret(o, f, 2), 2); // before the change
        assert_eq!(moved_caret(o, f, 15), 19); // at the end, after it
        assert_eq!(moved_caret(o, f, 5), 10); // inside: the end of the change
    }

    #[test]
    fn groups_changes_by_sentence() {
        let o = "Hello there. I has a apple. This is fine.\nTheir going home.";
        let f = "Hello there. I have an apple. This is fine.\nThey're going home.";
        assert_eq!(
            changed_blocks(o, f),
            vec![(13, "I has a apple.".to_string(), "I have an apple.".to_string()), (42, "Their going home.".to_string(), "They're going home.".to_string())]
        );
    }

    #[test]
    fn finds_the_copy_of_a_sentence_where_it_is_expected() {
        let t = "I has one. Then. I has one.";
        assert_eq!(nearest(t, "I has one.", 17), Some(17));
        assert_eq!(nearest(t, "I has one.", 3), Some(0));
        assert_eq!(nearest(t, "missing", 0), None);
        assert_eq!(nearest(t, "", 5), None);
    }

    #[test]
    fn a_selection_that_lands_off_is_asked_for_again_where_it_belongs() {
        // Chrome on a Gmail-shaped draft (macOS VM, 2026-12-16): asking for
        // "Thanks" at 152 selected "hanks " and "James" at 166 "mes\n-".
        let t = "Hi Sam,\nI wanted to check if you are free next week. Let me know if Tuesday works.\nWe could meet at the office, or if you prefer we can talk on a call.\nThanks a lot,\nJames\n\n-- \nJames Huckle | Zoon";
        assert_eq!(selection_retry(t, 152, 152, "hanks "), Some(151));
        // In the selected text Chrome leaves a line break out, or keeps one
        // of two.
        assert_eq!(selection_retry(t, 152, 153, "hanks a lot,J"), Some(151));
        assert_eq!(selection_retry(t, 166, 166, "mes\n-"), Some(164));
        assert_eq!(selection_retry(t, 152, 152, "Thanks"), None); // where it belongs
        assert_eq!(selection_retry(t, 152, 152, ""), None); // nothing selected yet
        assert_eq!(selection_retry(t, 152, 152, "nowhere"), None);
    }
}
