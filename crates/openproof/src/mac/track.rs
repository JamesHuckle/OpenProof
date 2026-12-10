//! Keeps the underlines on their words on macOS (the counterpart of
//! `win/track.rs`). About 10 times a second it reads the field's text,
//! finds each mistake again by its words (typing earlier in the field moves
//! them), asks the app where those words are on screen (`AXBoundsForRange`,
//! one word at a time so a mistake over a line break gets a line each) and
//! keeps the ones inside the field's visible part. A mistake whose words
//! were edited loses its underline at once.
//!
//! Apps that cannot say where their words are (Chrome and Electron answer
//! with empty rectangles) get no underlines; the badge still counts.

use std::sync::Mutex;
use std::time::Duration;

use super::ax::{self, Element};
use super::underline::{self, Mark};
use crate::live::Spot;

static TRACKED: Mutex<Option<(Element, Vec<Spot>)>> = Mutex::new(None);

/// Underlines `spots` in `field` from now on.
pub fn track(field: Element, spots: Vec<Spot>) {
    if spots.is_empty() {
        return clear();
    }
    *TRACKED.lock().unwrap() = Some((field, spots));
}

pub fn clear() {
    *TRACKED.lock().unwrap() = None;
    underline::hide();
}

pub fn run() {
    let mut last: Vec<Mark> = Vec::new();
    loop {
        std::thread::sleep(Duration::from_millis(100));
        let tracked = TRACKED.lock().unwrap().clone();
        let marks = match std::panic::catch_unwind(|| tracked.map(|(field, spots)| measure(&field, &spots)).unwrap_or_default()) {
            Ok(marks) => marks,
            Err(_) => Vec::new(), // the panic hook has logged it
        };
        if marks != last {
            crate::server::set_underlines(serde_json::json!(marks
                .iter()
                .map(|m| serde_json::json!({"original": m.card.original, "rects": m.rects, "at_ms": crate::desktop::now_ms()}))
                .collect::<Vec<_>>()));
            underline::set(marks.clone());
            last = marks;
        }
    }
}

/// Where each spot's words are now, inside the field's visible part.
fn measure(field: &Element, spots: &[Spot]) -> Vec<Mark> {
    let (Some(text), Some(visible)) = (field.value(), field.visible_frame()) else { return Vec::new() };
    let units: Vec<u16> = text.encode_utf16().collect();
    let inside = |r: &[f64; 4]| r[0] >= visible[0] - 2.0 && r[1] >= visible[1] - 2.0 && r[0] + r[2] <= visible[0] + visible[2] + 2.0 && r[1] + r[3] <= visible[1] + visible[3] + 2.0;
    spots
        .iter()
        .filter_map(|spot| {
            let start = find_again(&units, spot)?;
            let words = words_in(&spot.original);
            let mut rects: Vec<[i32; 4]> = Vec::new();
            for (at, len) in words {
                let r = field.bounds_for_range(start + at, len).filter(|r| inside(r))?;
                let r = [r[0].floor() as i32, r[1].floor() as i32, (r[0] + r[2]).ceil() as i32, (r[1] + r[3]).ceil() as i32];
                match rects.last_mut() {
                    // The same line: one rectangle from the first word to the last.
                    Some(line) if (line[1] - r[1]).abs() <= 2 && r[0] >= line[0] => line[2] = line[2].max(r[2]),
                    _ => rects.push(r),
                }
            }
            (!rects.is_empty()).then(|| Mark { rects, card: spot.card.clone() })
        })
        .collect()
}

/// Where the spot's words start now (UTF-16 units): where they were, else
/// the nearest copy of them. `None` once they have been edited away.
fn find_again(units: &[u16], spot: &Spot) -> Option<usize> {
    let words: Vec<u16> = spot.original.encode_utf16().collect();
    if words.is_empty() {
        return None;
    }
    if units.get(spot.start_utf16..spot.start_utf16 + words.len()) == Some(&words[..]) {
        return Some(spot.start_utf16);
    }
    (0..units.len().saturating_sub(words.len() - 1)).filter(|&i| units[i..i + words.len()] == words[..]).min_by_key(|i| i.abs_diff(spot.start_utf16))
}

/// The words of `s`: (UTF-16 offset, UTF-16 length) of each run of
/// non-space characters.
fn words_in(s: &str) -> Vec<(usize, usize)> {
    let mut words = Vec::new();
    let mut at = 0;
    for part in s.split_inclusive(char::is_whitespace) {
        let word = part.trim_end();
        if !word.is_empty() {
            words.push((at, ax::utf16_len(word)));
        }
        at += ax::utf16_len(part);
    }
    words
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::card::CardData;

    fn spot(start: usize, original: &str) -> Spot {
        let card = CardData { id: original.into(), category: openproof_core::Category::Grammar, original: original.into(), replacement: String::new(), before: String::new(), after: String::new(), chunk: false };
        Spot { start_utf16: start, end_utf16: start + original.len(), original: original.into(), card }
    }

    #[test]
    fn finds_mistakes_again_after_typing_earlier_in_the_field() {
        let units = |s: &str| s.encode_utf16().collect::<Vec<u16>>();
        assert_eq!(find_again(&units("I has a apple."), &spot(2, "has")), Some(2));
        assert_eq!(find_again(&units("Yes, I has a apple."), &spot(2, "has")), Some(7));
        assert_eq!(find_again(&units("I have a apple."), &spot(2, "has")), None);
        assert_eq!(words_in("was  going to"), vec![(0, 3), (5, 5), (11, 2)]);
    }
}
