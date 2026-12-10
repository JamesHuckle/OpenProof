//! Check-as-you-type logic shared by the Windows and macOS apps: the
//! badge's states and looks, when a field's text is checked, which
//! finished sentences go ahead to the model while the user types, and how
//! a suggestion is found again after the text has changed.

use std::collections::HashSet;

use openproof_core::{Category, CheckResult, Suggestion, text};

use crate::card::CardData;

/// What the badge at the field's corner shows.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BadgeState {
    Hidden,
    Checking,
    Clean,
    Issues(usize),
    Error,
}

impl BadgeState {
    /// The disc's colour and its white label; `None` when hidden. Checking
    /// shows animated dots instead of a label.
    pub fn look(self) -> Option<((u8, u8, u8), String)> {
        Some(match self {
            BadgeState::Checking => ((10, 132, 255), String::new()),
            BadgeState::Clean => ((52, 199, 89), "\u{2713}".into()),
            BadgeState::Issues(n) => ((255, 59, 48), if n > 9 { "9+".into() } else { n.to_string() }),
            BadgeState::Error => ((255, 149, 0), "!".into()),
            BadgeState::Hidden => return None,
        })
    }
}

/// A mistake to underline, by its place in the field's text. The tracker
/// thread finds it on screen and keeps it there as the field scrolls.
#[derive(Clone, PartialEq)]
pub struct Spot {
    pub start_utf16: usize,
    pub end_utf16: usize,
    pub original: String,
    pub card: CardData,
}

impl Spot {
    /// The underline for suggestion `s` in the checked `text`.
    pub fn of(text: &str, s: &Suggestion) -> Spot {
        Spot { start_utf16: s.start_utf16, end_utf16: s.end_utf16, original: s.original.clone(), card: CardData::from_suggestion(text, s) }
    }
}

/// What a right-click on the badge asks the proofreader to do with the
/// whole text.
pub const REPHRASE: &str = "Rephrase it so it reads clearly and naturally. Keep my meaning, facts and voice.";

/// Pause after typing before an automatic check (ms).
pub const TYPING_PAUSE_MS: u64 = 900;
/// After this long without changes the unfinished last sentence is
/// checked too: the user has stopped typing it (ms).
pub const SETTLED_MS: u64 = 2500;

/// What to do with a focused field's text at a poll.
#[derive(Debug, PartialEq, Eq)]
pub enum NextStep {
    /// Already checked as far as it needs to be.
    Nothing,
    /// Still being typed: show what the cache already knows.
    DrawCached,
    /// Check it: finished sentences only, or the whole text once it has settled.
    Check { only_complete: bool },
}

/// `stable_ms`: how long the text (and the keyboard) has been still.
/// `checked`: the text last checked to the end, and whether that included
/// the unfinished last sentence.
pub fn next_step(text: &str, stable_ms: u64, checked: Option<&(String, bool)>) -> NextStep {
    let settled = stable_ms >= SETTLED_MS;
    if checked.is_some_and(|(t, whole)| t == text && (*whole || !settled)) {
        NextStep::Nothing
    } else if stable_ms < TYPING_PAUSE_MS {
        NextStep::DrawCached
    } else {
        NextStep::Check { only_complete: !settled }
    }
}

/// Finished sentences sent ahead to the model while the user is still
/// typing, so their underlines are ready the moment typing stops.
#[derive(Default)]
pub struct SentencesAhead {
    /// The field's text at the previous poll.
    polled: String,
    /// Finished sentences already sent ahead.
    asked: HashSet<String>,
}

impl SentencesAhead {
    /// The finished sentences that have stayed the same since the last poll
    /// and were not sent yet. A sentence being edited changes between polls
    /// and waits until it settles.
    pub fn steady(&self, now: &str) -> Vec<String> {
        if self.polled == now {
            return Vec::new();
        }
        let was: HashSet<String> = finished_sentences(&self.polled).into_iter().collect();
        finished_sentences(now).into_iter().filter(|s| was.contains(s) && !self.asked.contains(s)).collect()
    }

    /// Remembers `now` as the text at this poll.
    pub fn polled(&mut self, now: &str) -> bool {
        if self.polled == now {
            return false;
        }
        self.polled = now.to_string();
        true
    }

    /// Each sentence is sent once: a second one doesn't wait for the first's answer.
    pub fn asked(&mut self, sentences: Vec<String>) {
        if self.asked.len() > 2000 {
            self.asked.clear();
        }
        self.asked.extend(sentences);
    }
}

fn finished_sentences(t: &str) -> Vec<String> {
    text::split_sentences(t).into_iter().filter(|s| s.complete).map(|s| t[s.range].to_string()).collect()
}

pub fn state_for(r: &CheckResult) -> BadgeState {
    let n = r.suggestions.len();
    if r.model_error.is_some() && n == 0 {
        BadgeState::Error
    } else if n == 0 {
        BadgeState::Clean
    } else {
        BadgeState::Issues(n)
    }
}

/// The suggestion a card shows, found again in `text` by its sentence
/// (the card keeps the words either side of the change).
pub fn suggestion_from_card(card: &CardData, text: &str) -> Option<Suggestion> {
    if card.chunk {
        return None;
    }
    let sentence = format!("{}{}{}", card.before, card.original, card.after);
    let at = text.find(&sentence)?;
    let start = at + card.before.len();
    Some(Suggestion::new(text, start..start + card.original.len(), vec![card.replacement.clone()], String::new(), card.category, openproof_core::Source::Model))
}

/// Where `range` of `old` (a sentence) is in `now`, the field's text since:
/// the same place if it is still there, else its nearest copy. `None` once
/// the sentence itself has changed.
pub fn locate(old: &str, now: &str, range: std::ops::Range<usize>) -> Option<usize> {
    let needle = &old[range.clone()];
    if now.get(range.clone()) == Some(needle) {
        return Some(range.start);
    }
    now.match_indices(needle).map(|(i, _)| i).min_by_key(|i| i.abs_diff(range.start))
}

/// A short or empty mistake ("a", a missing comma) grown to whole words,
/// and then by a word either side (within `bounds`) until it holds a few
/// letters, so it can be found in the field by its text. Longer ones stay
/// as they are (pasting over neighbours could lose their formatting).
pub fn widen(text: &str, range: std::ops::Range<usize>, bounds: std::ops::Range<usize>) -> std::ops::Range<usize> {
    if text[range.clone()].trim().chars().count() >= 3 {
        return range;
    }
    let (mut s, mut e) = (range.start, range.end);
    let back = |mut i: usize, ws: bool| {
        while i > bounds.start && text[..i].chars().next_back().is_some_and(|c| c.is_whitespace() == ws) {
            i -= text[..i].chars().next_back().unwrap().len_utf8();
        }
        i
    };
    let fwd = |mut i: usize, ws: bool| {
        while i < bounds.end && text[i..].chars().next().is_some_and(|c| c.is_whitespace() == ws) {
            i += text[i..].chars().next().unwrap().len_utf8();
        }
        i
    };
    // Whole words first.
    s = back(s, false);
    e = fwd(e, false);
    while text[s..e].trim().chars().count() < 8 && (s > bounds.start || e < bounds.end) {
        s = back(back(s, true), false);
        e = fwd(fwd(e, true), false);
    }
    s..e
}

/// One underline on screen: the underlined text's rectangle (left, top,
/// right, bottom), its colour, and whether the line is straight (clarity
/// and passage marks) rather than wavy (mistakes).
pub struct Line {
    pub rect: [i32; 4],
    pub rgb: (u8, u8, u8),
    pub straight: bool,
}

/// Draws every line into one bitmap covering them all, `s` pixels per
/// logical unit: its rectangle (left, top, right, bottom) and its pixels
/// as premultiplied 0xAARRGGBB, row by row from the top. `None` when there
/// is nothing to draw or the area is absurdly large.
pub fn underline_pixels(lines: &[Line], s: f32) -> Option<([i32; 4], Vec<u32>)> {
    if lines.is_empty() {
        return None;
    }
    let (amp, period, thick) = (1.1 * s, 4.0 * s, 1.3 * s);
    let pad = (3.0 * s).ceil() as i32;
    let mut b = [i32::MAX, i32::MAX, i32::MIN, i32::MIN];
    for Line { rect: r, .. } in lines {
        b[0] = b[0].min(r[0] - pad);
        b[2] = b[2].max(r[2] + pad);
        b[1] = b[1].min(r[3] - pad);
        b[3] = b[3].max(r[3] + 2 * pad);
    }
    let (w, h) = (b[2] - b[0], b[3] - b[1]);
    if w <= 0 || h <= 0 || w > 16_000 || h > 16_000 {
        return None;
    }
    let mut px = vec![0u32; (w * h) as usize];
    for Line { rect: r, rgb: (cr, cg, cb), straight } in lines {
        let base = (r[3] - b[1]) as f32 + 0.5 * s;
        for x in (r[0] - b[0]).max(0)..(r[2] - b[0]).min(w) {
            let phase = (x + b[0] - r[0]) as f32 / period * std::f32::consts::TAU;
            let yc = if *straight { base + 1.6 * s } else { base + amp * phase.sin() };
            let y0 = (yc - thick - 1.0).floor().max(0.0) as i32;
            let y1 = (yc + thick + 1.0).ceil().min((h - 1) as f32) as i32;
            for y in y0..=y1 {
                let cov = (thick / 2.0 + 0.5 - (y as f32 + 0.5 - yc).abs()).clamp(0.0, 1.0);
                if cov <= 0.0 {
                    continue;
                }
                let i = (y * w + x) as usize;
                let a_old = (px[i] >> 24) as f32 / 255.0;
                let a = a_old.max(cov);
                let pm = |c: u8| ((c as f32) * a) as u32;
                px[i] = ((a * 255.0) as u32) << 24 | pm(*cr) << 16 | pm(*cg) << 8 | pm(*cb);
            }
        }
    }
    Some((b, px))
}

/// The last problem told to the user, shown again when the mouse is on
/// the "!" badge: (title, body).
static LAST_PROBLEM: std::sync::Mutex<Option<(String, String)>> = std::sync::Mutex::new(None);

pub fn remember_problem(title: &str, body: &str) {
    *LAST_PROBLEM.lock().unwrap() = Some((title.to_string(), body.to_string()));
}

pub fn last_problem() -> Option<(String, String)> {
    LAST_PROBLEM.lock().unwrap().clone()
}

/// How long a notice stays: long enough to read at about 4 words a
/// second, at least 6 s, at most 20 s (ms).
pub fn notice_ms(title: &str, body: &str) -> u32 {
    let words = (title.split_whitespace().count() + body.split_whitespace().count()) as u32;
    (words * 250).clamp(6000, 20000)
}

/// Where a notice of `size` goes: under `anchor` (the badge or field),
/// right-aligned with it, or above it near the bottom of the screen; with
/// no anchor, the bottom-right corner of `work` (the screen's free area).
/// All [left, top, right, bottom]; returns the notice's top-left corner.
pub fn notice_place(anchor: Option<[i32; 4]>, size: [i32; 2], work: [i32; 4], gap: i32) -> [i32; 2] {
    let ([width, height], [left, top, right, bottom]) = (size, work);
    let Some(a) = anchor else { return [right - width - 2 * gap, bottom - height - 2 * gap] };
    let x = (a[2] - width).clamp(left, (right - width).max(left));
    let below = a[3] + gap;
    let y = if below + height <= bottom { below } else { (a[1] - gap - height).max(top) };
    [x, y]
}

/// The underline under point `p`: its index in `marks` (each a mark's line
/// rectangles [left, top, right, bottom] and its category) and the line
/// hit. A word's own mistake wins over the sentence-wide clarity mark.
/// `scale` gives pixels per point where a line is.
pub fn mark_at(marks: &[(Vec<[i32; 4]>, Category)], p: [i32; 2], scale: impl Fn(&[i32; 4]) -> f32) -> Option<(usize, [i32; 4])> {
    let clarity_last = (0..marks.len()).filter(|&i| marks[i].1 != Category::Clarity).chain((0..marks.len()).filter(|&i| marks[i].1 == Category::Clarity));
    clarity_last.into_iter().find_map(|i| {
        marks[i].0.iter().find_map(|r| {
            let s = scale(r);
            let grown = [r[0] - 1, r[1] - (2.0 * s) as i32, r[2] + 1, r[3] + (5.0 * s) as i32];
            (p[0] >= grown[0] && p[0] < grown[2] && p[1] >= grown[1] && p[1] < grown[3]).then_some((i, *r))
        })
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn checks_finished_sentences_after_a_pause_and_everything_once_settled() {
        let t = "I has a apple. And then";
        assert_eq!(next_step(t, 100, None), NextStep::DrawCached);
        assert_eq!(next_step(t, 1000, None), NextStep::Check { only_complete: true });
        assert_eq!(next_step(t, 1000, Some(&(t.into(), false))), NextStep::Nothing);
        assert_eq!(next_step(t, 3000, Some(&(t.into(), false))), NextStep::Check { only_complete: false });
        assert_eq!(next_step(t, 3000, Some(&(t.into(), true))), NextStep::Nothing);
    }

    #[test]
    fn underlines_cover_their_words() {
        let line = |straight| Line { rect: [10, 10, 50, 22], rgb: (255, 59, 48), straight };
        for straight in [false, true] {
            let ([left, top, right, bottom], px) = underline_pixels(&[line(straight)], 2.0).unwrap();
            assert_eq!((left, right), (4, 56));
            assert!(top <= 22 && bottom > 22);
            assert_eq!(px.len() as i32, (right - left) * (bottom - top));
            let w = (right - left) as usize;
            // Every column under the word has ink; the padding columns have none.
            for x in 6..46 {
                assert!((0..px.len() / w).any(|y| px[y * w + x] >> 24 > 0), "column {x}");
            }
            assert!((0..px.len() / w).all(|y| px[y * w] == 0));
        }
        assert!(underline_pixels(&[], 1.0).is_none());
    }

    #[test]
    fn a_words_mistake_wins_over_the_sentence_mark() {
        let marks = vec![(vec![[0, 0, 200, 14]], Category::Clarity), (vec![[40, 0, 60, 14]], Category::Spelling)];
        assert_eq!(mark_at(&marks, [50, 10], |_| 1.0), Some((1, [40, 0, 60, 14])));
        assert_eq!(mark_at(&marks, [100, 17], |_| 1.0), Some((0, [0, 0, 200, 14]))); // just under the line
        assert_eq!(mark_at(&marks, [100, 30], |_| 1.0), None);
    }

    #[test]
    fn notices_sit_under_the_badge_or_above_it_near_the_bottom() {
        let work = [0, 25, 1000, 800];
        assert_eq!(notice_place(Some([500, 100, 516, 116]), [300, 60], work, 6), [216, 122]);
        assert_eq!(notice_place(Some([500, 760, 516, 776]), [300, 60], work, 6), [216, 694]);
        assert_eq!(notice_place(None, [300, 60], work, 6), [688, 728]);
        assert_eq!(notice_ms("Short", "One two"), 6000);
    }

    #[test]
    fn sends_each_steady_finished_sentence_ahead_once() {
        let mut ahead = SentencesAhead::default();
        assert!(ahead.steady("I has a apple. Then").is_empty());
        ahead.polled("I has a apple. Then");
        let steady = ahead.steady("I has a apple. Then we");
        assert_eq!(steady, vec!["I has a apple.".to_string()]);
        ahead.asked(steady);
        ahead.polled("I has a apple. Then we");
        assert!(ahead.steady("I has a apple. Then we go").is_empty());
    }

    #[test]
    fn short_fixes_are_found_by_their_neighbours() {
        use super::widen;
        let t = "Hi Sam. Of course we can meet a day later.";
        let all = 8..t.len();
        // A missing comma after "course": grown to whole words around it.
        let at = t.find(" we").unwrap();
        assert_eq!(&t[widen(t, at..at, all.clone())], "Of course we");
        // "a" is short too; a real word stays as it is.
        let a = t.find(" a ").unwrap() + 1;
        assert_eq!(&t[widen(t, a..a + 1, all.clone())], "meet a day");
        let m = t.find("meet").unwrap();
        assert_eq!(widen(t, m..m + 4, all.clone()), m..m + 4);
        // Never past the sentence.
        assert_eq!(&t[widen(t, 8..8, 8..10)], "Of");
    }

    #[test]
    fn finds_a_sentence_again_after_edits_elsewhere() {
        use super::locate;
        let old = "Hi there. I has a apple. Bye.";
        let r = 10..24; // "I has a apple."
        assert_eq!(locate(old, old, r.clone()), Some(10));
        assert_eq!(locate(old, "Hi there, Sam. I has a apple. Bye.", r.clone()), Some(15));
        assert_eq!(locate(old, "Hi there. I have a apple. Bye.", r.clone()), None);
        // Two copies: the one nearest where it was.
        assert_eq!(locate("I has a apple. I has a apple.", "Yo. I has a apple. I has a apple.", 15..29), Some(19));
    }

}
