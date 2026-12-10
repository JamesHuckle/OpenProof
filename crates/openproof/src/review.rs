//! The review panel: a short-lived window with two tabs. It runs as its
//! own process so the always-on app never loads a GUI toolkit.
//!
//! - Proofread: the whole text in passages of about 100 words, each shown
//!   as a diff of how the proofreader would have it read. Click a change to
//!   keep your original wording there, keep a passage as it was, or tell
//!   OpenProof how to change it ("friendlier", "keep my sign-off") and,
//!   optionally, remember that for next time.
//! - Suggestions: every single mistake, accepted or ignored one by one.
//!
//! Enter applies, Delete ignores everything left, Esc closes without
//! changing your text.

use std::collections::HashSet;
use std::sync::{Arc, Mutex};

use eframe::egui::{self, Align, Color32, CornerRadius, Frame, Key, Layout, Margin, RichText, Stroke, Vec2};
use openproof_core::{CheckResult, Chunk, ProofreadResult, Suggestion, diff};
use serde::{Deserialize, Serialize};
use serde_json::json;

#[derive(Serialize, Deserialize, Clone)]
pub struct ReviewInput {
    pub result: CheckResult,
    pub app: String,
    pub title: String,
    pub style: String,
    /// Window position (logical points).
    pub pos: Option<[f32; 2]>,
    pub target_hwnd: isize,
    pub port: u16,
    /// Open on the Proofread tab by default, regardless of highlighting mode.
    #[serde(default = "default_proofread_first")]
    pub proofread_first: bool,
    /// Words per passage on the Proofread tab.
    #[serde(default = "default_chunk_words")]
    pub chunk_words: usize,
    /// The passages already proofread as a whole in the background.
    #[serde(default)]
    pub passages: Option<ProofreadResult>,
    /// Proofread every passage following this at once (a right-click on
    /// the badge: rephrase); it shows in the instruction box for Redo.
    #[serde(default)]
    pub instruction: Option<String>,
}

fn default_proofread_first() -> bool {
    true
}

fn default_chunk_words() -> usize {
    100
}

/// Window size (logical points) for the panel: the suggestion list, or
/// room for the passages when it opens on the Proofread tab.
pub fn panel_size(input: &ReviewInput) -> [f32; 2] {
    let text = &input.result.text;
    let lines = text.lines().map(|l| (l.chars().count() as f32 / 64.0).ceil().max(1.0)).sum::<f32>();
    // Nothing found (or still checking): a short "No suggestions" panel.
    let nothing = input.result.suggestions.is_empty()
        && input.instruction.as_deref().is_none_or(|i| i.trim().is_empty())
        && input.passages.as_ref().filter(|p| p.text == *text).is_none_or(|p| p.chunks.iter().all(|c| c.original == c.proposed));
    if nothing {
        return [580.0, (150.0 + lines * 20.0).clamp(VERDICT_MIN_H, 460.0)];
    }
    if !input.proofread_first {
        return [440.0, panel_height(input.result.suggestions.len()) + TABS_H];
    }
    let passages = openproof_core::text::chunks(text, input.chunk_words).len() as f32;
    [580.0, (230.0 + TABS_H + passages * 64.0 + lines * 22.0).clamp(360.0, 700.0)]
}

/// Smallest window for the "No suggestions" panel.
const VERDICT_MIN_H: f32 = 180.0;

/// What the panel leads with when there is nothing to change: it says so
/// plainly instead of showing an empty review.
#[derive(Debug, PartialEq)]
enum Verdict {
    /// Nothing found yet, but the check is still running.
    Checking,
    /// Nothing found because the model could not run.
    Failed(String),
    /// Checked, and nothing to change.
    Clean,
}

/// `None` when there is something to review: a suggestion, a proposed
/// change in a passage, or an instruction to follow.
fn verdict(suggestions: usize, changes: usize, running: bool, error: Option<&str>, instruction: &str) -> Option<Verdict> {
    if suggestions > 0 || changes > 0 || !instruction.trim().is_empty() {
        return None;
    }
    if running {
        return Some(Verdict::Checking);
    }
    Some(error.map_or(Verdict::Clean, |e| Verdict::Failed(e.to_string())))
}

/// Height of the tab bar.
const TABS_H: f32 = 34.0;

#[derive(Clone, Copy, PartialEq)]
enum Tab {
    Proofread,
    Suggestions,
}

/// One passage on the Proofread tab and the user's choices in it.
struct Passage {
    chunk: Chunk,
    edits: Vec<diff::Edit>,
    /// Per change: use the new wording (true) or keep the original.
    keep: Vec<bool>,
    /// Keep the whole passage as it was.
    skip: bool,
    /// The user changed something here, so a later proofread result
    /// doesn't replace it under their cursor.
    touched: bool,
    /// Turned-down changes that OpenProof was asked to remember.
    remembered: HashSet<usize>,
}

impl Passage {
    fn new(chunk: Chunk) -> Self {
        let edits = diff::word_edits(&chunk.original, &chunk.proposed);
        Self { keep: vec![true; edits.len()], edits, chunk, skip: false, touched: false, remembered: HashSet::new() }
    }

    /// The passage as it will be written back.
    fn result(&self) -> String {
        if self.skip {
            return self.chunk.original.clone();
        }
        let chosen: Vec<diff::Edit> = self.edits.iter().zip(&self.keep).filter(|(_, k)| **k).map(|(e, _)| e.clone()).collect();
        diff::apply_edits(&self.chunk.original, &chosen)
    }

    fn changes(&self) -> usize {
        if self.skip { 0 } else { self.keep.iter().filter(|k| **k).count() }
    }
}

/// The background proofread request on the Proofread tab.
#[derive(Default)]
enum Proofing {
    #[default]
    Idle,
    Running,
    Done(Result<ProofreadResult, String>),
}

#[derive(Serialize, Deserialize, Default, Debug)]
pub struct ReviewOutput {
    /// Measures panel shutdown / queue delay separately from editing.
    #[serde(default)]
    pub accepted_at_ms: u64,
    /// New text for the field, if anything changed.
    pub final_text: Option<String>,
    pub ignored: Vec<String>,
    pub words: Vec<String>,
    /// "Ignore all": the app also ignores whatever the rest of the text
    /// turns up once checked (sentences still at the model when the panel
    /// opened), so nothing comes back.
    #[serde(default)]
    pub ignore_all: bool,
}

#[derive(Clone, Copy, PartialEq)]
enum State {
    Pending,
    Accepted(usize), // index of the chosen replacement
    Ignored,
    AddedWord,
}

struct App {
    input: ReviewInput,
    states: Vec<State>,
    output: Arc<Mutex<ReviewOutput>>,
    style: String,
    show_rewrite: bool,
    rewrite: Arc<Mutex<RewriteState>>,
    finished: bool,
    /// Test hook: render, save a PNG of the panel to this path, then close.
    snapshot: Option<std::path::PathBuf>,
    frames: u32,
    /// Set once the panel has had keyboard focus; losing it then closes the
    /// panel, like a menu, so it never lingers behind the app.
    had_focus: bool,
    tab: Tab,
    passages: Vec<Passage>,
    proofing: Arc<Mutex<Proofing>>,
    /// Free text guiding the proofreader ("more casual", "keep my sign-off").
    instruction: String,
    /// Save the instruction to the style memory when it is used.
    remember: bool,
    /// What happened to the last whole-passage proofread, for the footer.
    proof_note: Option<String>,
    /// Why the model could not check the text, if it couldn't.
    error: Option<String>,
    /// How much taller the passages are than their scroll area (negative:
    /// shorter), so the window can fit them.
    overflow: f32,
}

const INSTRUCTION_ID: &str = "openproof-instruction";

/// Window height (logical points) that shows every suggestion card in full,
/// up to four before the list scrolls.
pub fn panel_height(suggestions: usize) -> f32 {
    if suggestions == 0 { 170.0 } else { 130.0 + 132.0 * suggestions.min(4) as f32 }
}

#[derive(Default)]
enum RewriteState {
    #[default]
    Idle,
    Running,
    Done(String),
    Failed(String),
}

const ACCENT: Color32 = Color32::from_rgb(10, 132, 255);



impl App {
    fn new(cc: &eframe::CreationContext<'_>, input: ReviewInput, output: Arc<Mutex<ReviewOutput>>) -> Self {
        install_style(&cc.egui_ctx);
        let n = input.result.suggestions.len();
        let ready = input.passages.clone().filter(|p| p.text == input.result.text);
        let chunks = ready.as_ref().map_or_else(|| openproof_core::chunks(&input.result, input.chunk_words, false), |p| p.chunks.clone());
        let passages = chunks.into_iter().map(Passage::new).collect();
        let instruction = input.instruction.clone().unwrap_or_default();
        let error = ready.as_ref().map_or(input.result.model_error.clone(), |p| p.model_error.clone()).map(|e| format!("The model could not run: {e}"));
        let mut app = Self {
            style: input.style.clone(),
            tab: if input.proofread_first { Tab::Proofread } else { Tab::Suggestions },
            input,
            states: vec![State::Pending; n],
            output,
            show_rewrite: false,
            rewrite: Arc::new(Mutex::new(RewriteState::Idle)),
            finished: false,
            snapshot: std::env::var_os("OPENPROOF_REVIEW_SNAPSHOT").map(Into::into),
            frames: 0,
            had_focus: false,
            passages,
            proofing: Default::default(),
            instruction,
            remember: false,
            proof_note: None,
            error,
            overflow: 0.0,
        };
        // The sentence-by-sentence draft shows at once; the full check
        // (every sentence, the unfinished one too) replaces it when it's back.
        if app.snapshot.is_none() && ready.is_none() {
            app.start_proofread(&cc.egui_ctx);
        }
        app
    }

    /// Asks the app's engine to proofread every passage, with the
    /// instruction if there is one.
    fn start_proofread(&mut self, ctx: &egui::Context) {
        let instruction = self.instruction.trim().to_string();
        if self.remember && !instruction.is_empty() {
            let _ = crate::server::post(self.input.port, "/v1/notes", &json!({"note": instruction}));
            self.proof_note = Some("Remembered for next time".into());
        }
        if !instruction.is_empty() {
            for p in &mut self.passages {
                p.touched = false; // the instruction is for every passage
            }
        }
        *self.proofing.lock().unwrap() = Proofing::Running;
        let (proofing, ctx, port) = (self.proofing.clone(), ctx.clone(), self.input.port);
        let body = json!({"text": self.input.result.text, "app": self.input.app, "title": self.input.title, "instruction": instruction});
        std::thread::spawn(move || {
            let r = crate::server::post(port, "/v1/proofread", &body).and_then(|v| serde_json::from_value::<ProofreadResult>(v).map_err(|e| e.to_string()));
            *proofing.lock().unwrap() = Proofing::Done(r);
            ctx.request_repaint();
        });
    }

    /// Takes in a finished proofread: passages the user hasn't touched get
    /// the new wording.
    fn receive_proofread(&mut self) {
        let done = {
            let mut p = self.proofing.lock().unwrap();
            if !matches!(*p, Proofing::Done(_)) {
                return;
            }
            std::mem::take(&mut *p)
        };
        let Proofing::Done(result) = done else { return };
        match result {
            Ok(r) if r.text == self.input.result.text => {
                for c in r.chunks {
                    if let Some(p) = self.passages.iter_mut().find(|p| p.chunk.start == c.start && p.chunk.end == c.end && !p.touched) {
                        *p = Passage::new(c);
                    }
                }
                if let Some(e) = &r.model_error {
                    self.proof_note = Some(format!("The model could not run: {e}"));
                }
                self.error = r.model_error.map(|e| format!("The model could not run: {e}"));
            }
            Ok(_) => {}
            Err(e) => {
                self.proof_note = Some(format!("Couldn't proofread the passages: {e}"));
                self.error = self.proof_note.clone();
            }
        }
    }

    /// The text with the Proofread tab's choices applied.
    fn proofread_text(&self) -> String {
        let text = &self.input.result.text;
        let mut out = String::with_capacity(text.len());
        let mut pos = 0;
        for p in &self.passages {
            if p.chunk.start < pos || p.chunk.end > text.len() {
                continue;
            }
            out.push_str(&text[pos..p.chunk.start]);
            out.push_str(&p.result());
            pos = p.chunk.end;
        }
        out.push_str(&text[pos..]);
        out
    }

    fn proofread_changes(&self) -> usize {
        self.passages.iter().map(Passage::changes).sum()
    }

    fn verdict(&self) -> Option<Verdict> {
        let changes = self.passages.iter().map(|p| p.edits.len()).sum();
        let running = matches!(*self.proofing.lock().unwrap(), Proofing::Running);
        verdict(self.input.result.suggestions.len(), changes, running, self.error.as_deref(), &self.instruction)
    }

    /// The title row: drag it to move the panel, close on the right.
    fn header(&mut self, ui: &mut egui::Ui, ctx: &egui::Context, title: RichText) {
        let header = ui.horizontal(|ui| {
            ui.label(title);
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                if ui.add(egui::Button::new(RichText::new("\u{2715}").size(14.0)).frame(false)).on_hover_text("Close (Esc)").clicked() {
                    self.finish(ctx, None);
                }
            });
        });
        if header.response.interact(egui::Sense::drag()).drag_started() {
            ctx.send_viewport_cmd(egui::ViewportCommand::StartDrag);
        }
    }

    /// Nothing to change: say so at the top, in large type, then show the
    /// text that was checked (so a misread is easy to spot) and Done.
    fn verdict_view(&mut self, ui: &mut egui::Ui, ctx: &egui::Context, dark: bool, verdict: &Verdict) {
        let weak = if dark { Color32::from_gray(150) } else { Color32::from_gray(110) };
        let (title, colour) = match verdict {
            Verdict::Clean => ("\u{2713}  No suggestions", Color32::from_rgb(52, 199, 89)),
            Verdict::Checking => ("Checking\u{2026}", if dark { Color32::from_gray(235) } else { Color32::from_gray(25) }),
            Verdict::Failed(_) => ("Couldn't check your text", Color32::from_rgb(255, 69, 58)),
        };
        self.header(ui, ctx, RichText::new(title).strong().size(24.0).color(colour));
        ui.add_space(2.0);
        match verdict {
            Verdict::Clean => {
                ui.label(RichText::new("Text checked:").color(weak).size(13.0));
            }
            Verdict::Checking => {
                ui.horizontal(|ui| {
                    ui.spinner();
                    ui.label(RichText::new("Text being checked:").color(weak).size(13.0));
                });
            }
            Verdict::Failed(e) => {
                ui.label(RichText::new(e).color(weak).size(13.0));
                ui.label(RichText::new("Text it was given:").color(weak).size(13.0));
            }
        }
        ui.add_space(8.0);
        let text = if self.input.result.text.trim().is_empty() { "(no text)" } else { self.input.result.text.as_str() };
        let scroll = egui::ScrollArea::vertical().max_height((ui.available_height() - 44.0).max(40.0)).auto_shrink([false, true]).show(ui, |ui| {
            ui.label(RichText::new(text).color(weak).size(14.0));
        });
        self.overflow = scroll.content_size.y - scroll.inner_rect.height();
        ui.add_space(6.0);
        ui.separator();
        ui.horizontal(|ui| {
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                if ui.add(egui::Button::new(RichText::new("Done").color(Color32::WHITE).strong()).fill(ACCENT)).on_hover_text("Enter").clicked() {
                    self.finish(ctx, None);
                }
            });
        });
    }

    /// The Proofread tab: every passage as a diff.
    fn proofread_tab(&mut self, ui: &mut egui::Ui, ctx: &egui::Context, dark: bool) {
        let weak = if dark { Color32::from_gray(150) } else { Color32::from_gray(110) };
        let bg = if dark { Color32::from_gray(44) } else { Color32::from_gray(246) };
        let running = matches!(*self.proofing.lock().unwrap(), Proofing::Running);
        let footer_h = 118.0;
        let scroll = egui::ScrollArea::vertical().max_height((ui.available_height() - footer_h).max(80.0)).auto_shrink([false, true]).show(ui, |ui| {
            if self.passages.is_empty() {
                ui.add_space(8.0);
                ui.label(RichText::new("Nothing to proofread.").weak());
            }
            let port = self.input.port;
            for p in &mut self.passages {
                Frame::new().fill(bg).corner_radius(CornerRadius::same(10)).inner_margin(Margin::symmetric(12, 10)).show(ui, |ui| {
                    ui.set_width(ui.available_width());
                    if p.skip || p.edits.is_empty() {
                        let colour = if p.skip { weak } else if dark { Color32::from_gray(225) } else { Color32::from_gray(30) };
                        ui.label(RichText::new(&p.chunk.original).color(colour).size(15.0));
                    } else if let Some(i) = crate::card::diff_view(ui, &p.chunk.original, &p.edits, Some(&p.keep), 15.0, dark) {
                        p.keep[i] = !p.keep[i];
                        p.touched = true;
                    }
                    ui.horizontal(|ui| {
                        let status = if p.skip {
                            "Kept as you wrote it".to_string()
                        } else if p.edits.is_empty() {
                            if running && !p.chunk.holistic { "Checking\u{2026}".into() } else { "No changes".into() }
                        } else {
                            let n = p.changes();
                            format!("{n} change{}", if n == 1 { "" } else { "s" })
                        };
                        ui.label(RichText::new(status).color(weak).size(12.0));
                        // Passages of two or more sentences are also read as a whole.
                        if running && !p.chunk.holistic && !p.touched && openproof_core::text::split_sentences(&p.chunk.original).len() >= 2 {
                            ui.spinner();
                        }
                        if !p.edits.is_empty() {
                            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                                let label = if p.skip { "Use changes" } else { "Keep original" };
                                if ui.small_button(label).clicked() {
                                    p.skip = !p.skip;
                                    p.touched = true;
                                }
                            });
                        }
                    });
                    // Changes turned down here can be remembered for good.
                    if !p.skip {
                        for (i, e) in p.edits.iter().enumerate() {
                            if p.keep[i] {
                                continue;
                            }
                            let was = p.chunk.original[e.range.clone()].trim().to_string();
                            let to = e.replacement.trim().to_string();
                            ui.horizontal(|ui| {
                                ui.label(RichText::new(format!("Kept \u{201c}{was}\u{201d}")).color(weak).size(12.0));
                                if p.remembered.contains(&i) {
                                    ui.label(RichText::new("\u{2713} remembered").color(weak).size(12.0));
                                } else if ui.small_button("Remember").on_hover_text(format!("Never suggest \u{201c}{to}\u{201d} for this again")).clicked() {
                                    let _ = crate::server::post(port, "/v1/reject", &json!({"original": was, "replacement": to}));
                                    p.remembered.insert(i);
                                }
                            });
                        }
                    }
                });
            }
        });
        self.overflow = scroll.content_size.y - scroll.inner_rect.height();
        ui.separator();
        // Guide the proofreader in your own words.
        let mut redo = false;
        ui.horizontal(|ui| {
            let edit = egui::TextEdit::singleline(&mut self.instruction)
                .id(egui::Id::unique(INSTRUCTION_ID))
                .hint_text("Tell OpenProof how to change it, e.g. friendlier, keep my sign-off")
                .desired_width(ui.available_width() - 70.0);
            let r = ui.add(edit);
            if r.lost_focus() && ui.input(|i| i.key_pressed(Key::Enter)) && !self.instruction.trim().is_empty() {
                redo = true;
            }
            let can = !running && !self.instruction.trim().is_empty();
            if ui.add_enabled(can, egui::Button::new("Redo")).on_hover_text("Proofread again following your instruction").clicked() {
                redo = true;
            }
        });
        ui.horizontal(|ui| {
            ui.checkbox(&mut self.remember, RichText::new("Remember this for next time").size(12.0));
            if running {
                ui.spinner();
                ui.label(RichText::new("Proofreading\u{2026}").color(weak).size(12.0));
            } else if let Some(note) = &self.proof_note {
                ui.label(RichText::new(note).color(weak).size(12.0));
            }
        });
        if redo && !running {
            self.start_proofread(ctx);
        }
        ui.horizontal(|ui| {
            // Hides everything: every mistake in the text, for good, and the
            // proposed wording; the text stays as it is.
            if ui.button("Ignore all").on_hover_text("Keep the text as it is and hide every suggestion in it, for good (Delete)").clicked() {
                self.ignore_all();
                self.finish(ctx, None);
            }
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                let n = self.proofread_changes();
                let primary = if n == 0 { "Done".to_string() } else { format!("Apply {n} change{}", if n == 1 { "" } else { "s" }) };
                if ui.add(egui::Button::new(RichText::new(primary).color(Color32::WHITE).strong()).fill(ACCENT)).on_hover_text("Enter").clicked() {
                    let t = self.proofread_text();
                    self.finish(ctx, Some(t));
                }
            });
        });
    }

    fn final_text(&self) -> Option<String> {
        let edits: Vec<diff::Edit> = self
            .input
            .result
            .suggestions
            .iter()
            .zip(&self.states)
            .filter_map(|(s, st)| match st {
                State::Accepted(i) => Some(diff::Edit { range: s.range(), replacement: s.replacements[*i].clone() }),
                _ => None,
            })
            .collect();
        // An accepted sentence rewrite replaces any word fixes inside it.
        let rewrites: Vec<std::ops::Range<usize>> = self
            .input
            .result
            .suggestions
            .iter()
            .zip(&self.states)
            .filter(|(s, st)| s.category == openproof_core::Category::Clarity && matches!(st, State::Accepted(_)))
            .map(|(s, _)| s.range())
            .collect();
        let edits: Vec<diff::Edit> = edits
            .into_iter()
            .filter(|e| rewrites.contains(&e.range) || !rewrites.iter().any(|r| r.start <= e.range.start && e.range.end <= r.end))
            .collect();
        (!edits.is_empty()).then(|| diff::apply_edits(&self.input.result.text, &edits))
    }

    fn finish(&mut self, ctx: &egui::Context, final_text: Option<String>) {
        if self.finished {
            return;
        }
        self.finished = true;
        let mut out = self.output.lock().unwrap();
        out.accepted_at_ms = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap_or_default().as_millis() as u64;
        out.final_text = final_text.filter(|t| *t != self.input.result.text);
        ctx.send_viewport_cmd(egui::ViewportCommand::Close);
    }

    /// Accepts every word-level fix. Sentence rewrites are only applied
    /// when accepted one by one.
    fn accept_all(&mut self) {
        for (s, st) in self.input.result.suggestions.iter().zip(self.states.iter_mut()) {
            if *st == State::Pending && s.category != openproof_core::Category::Clarity {
                *st = State::Accepted(0);
            }
        }
    }

    /// Ignores every suggestion not yet accepted, for good ("Ignore all").
    fn ignore_all(&mut self) {
        self.output.lock().unwrap().ignore_all = true;
        for (s, st) in self.input.result.suggestions.iter().zip(self.states.iter_mut()) {
            if *st == State::Pending {
                *st = State::Ignored;
                self.output.lock().unwrap().ignored.push(s.id.clone());
                let _ = crate::server::post(self.input.port, "/v1/ignore", &json!({"id": s.id}));
            }
        }
    }

    fn pending(&self) -> usize {
        self.states.iter().filter(|s| **s == State::Pending).count()
    }

    fn accepted(&self) -> usize {
        self.states.iter().filter(|s| matches!(s, State::Accepted(_))).count()
    }

    fn card(&mut self, ui: &mut egui::Ui, i: usize, dark: bool) {
        let s: Suggestion = self.input.result.suggestions[i].clone();
        let state = self.states[i];
        let bg = if dark { Color32::from_gray(44) } else { Color32::from_gray(246) };
        Frame::new().fill(bg).corner_radius(CornerRadius::same(10)).inner_margin(Margin::symmetric(12, 10)).show(ui, |ui| {
            ui.set_width(ui.available_width());
            match state {
                State::Pending => {
                    let data = crate::card::CardData::from_suggestion(&self.input.result.text, &s);
                    match crate::card::card_body(ui, &data, dark, false) {
                        Some(crate::card::Choice::Accept) => self.states[i] = State::Accepted(0),
                        Some(crate::card::Choice::Ignore) => {
                            self.states[i] = State::Ignored;
                            self.output.lock().unwrap().ignored.push(s.id.clone());
                            let _ = crate::server::post(self.input.port, "/v1/ignore", &json!({"id": s.id}));
                        }
                        Some(crate::card::Choice::AddWord) => {
                            let word = s.original.trim().to_string();
                            self.states[i] = State::AddedWord;
                            self.output.lock().unwrap().words.push(word.clone());
                            let _ = crate::server::post(self.input.port, "/v1/words", &json!({"word": word}));
                        }
                        Some(crate::card::Choice::Review | crate::card::Choice::IgnoreAll) | None => {}
                    }
                }
                State::Accepted(k) => {
                    ui.horizontal(|ui| {
                        ui.label(RichText::new("\u{2713}").color(Color32::from_rgb(52, 199, 89)).strong());
                        ui.label(RichText::new(format!("{} \u{2192} {}", s.original, s.replacements[k])).weak());
                        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                            if ui.small_button("Undo").clicked() {
                                self.states[i] = State::Pending;
                            }
                        });
                    });
                }
                State::Ignored | State::AddedWord => {
                    ui.horizontal(|ui| {
                        let what = if state == State::Ignored { "Ignored" } else { "Added to dictionary" };
                        ui.label(RichText::new(format!("{what}: {}", s.original)).weak());
                    });
                }
            }
        });
    }
}



impl eframe::App for App {
    fn clear_color(&self, _visuals: &egui::Visuals) -> [f32; 4] {
        [0.0, 0.0, 0.0, 0.0]
    }

    fn ui(&mut self, ui: &mut egui::Ui, _frame: &mut eframe::Frame) {
        let ctx = ui.ctx().clone();
        if let Some(path) = self.snapshot.clone() {
            self.frames += 1;
            if self.frames == 8 {
                let ctx2 = ctx.clone();
                ctx.request_screenshot(move |image| {
                    let _ = std::fs::write(&path, crate::png::encode(image.width(), image.height(), image.as_raw()));
                    ctx2.send_viewport_cmd(egui::ViewportCommand::Close);
                    ctx2.request_repaint();
                });
            }
            ctx.request_repaint();
        }
        let dark = ctx.global_style().visuals.dark_mode;
        match ctx.input(|i| i.viewport().focused) {
            Some(true) => self.had_focus = true,
            Some(false) if self.had_focus && self.snapshot.is_none() => {
                self.finish(&ctx, None); // clicked away
                return;
            }
            _ => {}
        }
        if ctx.input(|i| i.key_pressed(Key::Escape)) {
            self.finish(&ctx, None);
            return;
        }
        // Delete: ignore everything left (keeping any fixes already accepted
        // on the Suggestions tab; the Proofread tab leaves the text as it is).
        let typing_here = ctx.memory(|m| m.focused().is_some());
        if ctx.input(|i| i.key_pressed(Key::Delete)) && !self.show_rewrite && !typing_here && (self.tab == Tab::Proofread || self.pending() > 0) {
            let t = if self.tab == Tab::Proofread { None } else { self.final_text() };
            self.ignore_all();
            self.finish(&ctx, t);
            return;
        }
        self.receive_proofread();
        let verdict = self.verdict();
        // Enter in the instruction box proofreads again; anywhere else it applies.
        let typing = ctx.memory(|m| m.has_focus(egui::Id::unique(INSTRUCTION_ID)));
        if ctx.input(|i| i.key_pressed(Key::Enter)) && !self.show_rewrite && !typing {
            let t = match self.tab {
                Tab::Proofread => Some(self.proofread_text()),
                Tab::Suggestions => {
                    if self.accepted() == 0 {
                        self.accept_all();
                    }
                    self.final_text()
                }
            };
            self.finish(&ctx, t);
            return;
        }
        let panel_bg = if dark { Color32::from_gray(30) } else { Color32::WHITE };
        let outline = if dark { Color32::from_gray(60) } else { Color32::from_gray(222) };
        let panel = Frame::new()
            .fill(panel_bg)
            .stroke(Stroke::new(1.0, outline))
            .corner_radius(CornerRadius::same(14))
            .inner_margin(Margin::same(14))
            .outer_margin(Margin::same(10))
            .shadow(egui::epaint::Shadow { offset: [0, 4], blur: 16, spread: 0, color: Color32::from_black_alpha(60) })
            .show(ui, |ui| {
                if let Some(v) = &verdict {
                    self.verdict_view(ui, &ctx, dark, v);
                    return;
                }
                let title = match (self.tab, self.input.result.suggestions.len(), self.pending()) {
                    (Tab::Proofread, _, _) => "Proofread".to_string(),
                    (_, 0, _) => "No suggestions".to_string(),
                    (_, _, 0) => "All done".to_string(),
                    (_, _, 1) => "1 suggestion".to_string(),
                    (_, _, p) => format!("{p} suggestions"),
                };
                self.header(ui, &ctx, RichText::new(title).strong().size(17.0));
                if let Some(err) = &self.input.result.model_error {
                    ui.label(RichText::new(format!("The model could not run: {err}")).weak().size(12.0));
                }
                // Tabs: the whole text as a diff, or the single suggestions.
                ui.horizontal(|ui| {
                    let n = self.input.result.suggestions.len();
                    ui.selectable_value(&mut self.tab, Tab::Proofread, "Proofread");
                    ui.selectable_value(&mut self.tab, Tab::Suggestions, format!("Suggestions ({n})"));
                });
                if self.tab == Tab::Proofread {
                    self.proofread_tab(ui, &ctx, dark);
                    return;
                }

                let footer_h = if self.show_rewrite { 190.0 } else { 44.0 };
                egui::ScrollArea::vertical().max_height((ui.available_height() - footer_h).max(60.0)).auto_shrink([false, true]).show(ui, |ui| {
                    if self.input.result.suggestions.is_empty() {
                        ui.add_space(8.0);
                        ui.label(RichText::new("No single-word fixes. The Proofread tab shows the proposed changes.").weak());
                    }
                    for i in 0..self.input.result.suggestions.len() {
                        self.card(ui, i, dark);
                    }
                });

                ui.separator();
                if self.show_rewrite {
                    self.rewrite_panel(ui, &ctx, dark);
                } else {
                    ui.horizontal(|ui| {
                        if ui.button("Rewrite\u{2026}").on_hover_text("Rewrite the text in this app's style").clicked() {
                            self.show_rewrite = true;
                        }
                        if self.pending() > 0 && ui.button("Ignore all").on_hover_text("Hide every suggestion left, for good (Delete)").clicked() {
                            self.ignore_all();
                            let t = self.final_text();
                            self.finish(&ctx, t);
                        }
                        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                            let accepted = self.accepted();
                            let pending = self.pending();
                            let primary = if accepted == 0 && pending > 0 {
                                "Accept all".to_string()
                            } else if accepted > 0 {
                                format!("Apply {accepted} change{}", if accepted == 1 { "" } else { "s" })
                            } else {
                                "Done".to_string()
                            };
                            if ui.add(egui::Button::new(RichText::new(primary).color(Color32::WHITE).strong()).fill(ACCENT)).on_hover_text("Enter").clicked() {
                                if accepted == 0 {
                                    self.accept_all();
                                }
                                let t = self.final_text();
                                self.finish(&ctx, t);
                            }
                        });
                    });
                }
            });
        // Fit the window to the passages: no empty space under a short
        // text, more room (up to a limit) before a long one scrolls.
        if (self.tab == Tab::Proofread || verdict.is_some())
            && let Some(window) = ctx.input(|i| i.viewport().inner_rect)
        {
            let min = if verdict.is_some() { VERDICT_MIN_H } else { 300.0 };
            let want = (panel.response.rect.bottom() + 12.0 + self.overflow.max(0.0)).clamp(min, 700.0);
            if (window.height() - want).abs() > 3.0 {
                ctx.send_viewport_cmd(egui::ViewportCommand::InnerSize(Vec2::new(window.width(), want)));
            }
        }
    }
}

impl App {
    fn rewrite_panel(&mut self, ui: &mut egui::Ui, ctx: &egui::Context, dark: bool) {
        ui.label(RichText::new(format!("Style for {}", if self.input.app.is_empty() { "this app" } else { &self.input.app })).weak().size(12.0));
        ui.add(egui::TextEdit::singleline(&mut self.style).desired_width(f32::INFINITY));
        let state = std::mem::take(&mut *self.rewrite.lock().unwrap());
        match &state {
            RewriteState::Idle | RewriteState::Failed(_) => {
                if let RewriteState::Failed(e) = &state {
                    ui.label(RichText::new(e).color(Color32::from_rgb(255, 69, 58)).size(12.0));
                }
                ui.horizontal(|ui| {
                    if ui.button("Back").clicked() {
                        self.show_rewrite = false;
                    }
                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        if ui.add(egui::Button::new(RichText::new("Rewrite").color(Color32::WHITE).strong()).fill(ACCENT)).clicked() {
                            *self.rewrite.lock().unwrap() = RewriteState::Running;
                            let (rw, ctx2, port) = (self.rewrite.clone(), ctx.clone(), self.input.port);
                            let body = json!({"text": self.input.result.text, "app": self.input.app, "title": self.input.title, "style": self.style});
                            std::thread::spawn(move || {
                                let r = crate::server::post(port, "/v1/rewrite", &body);
                                *rw.lock().unwrap() = match r {
                                    Ok(v) => RewriteState::Done(v["rewritten"].as_str().unwrap_or_default().to_string()),
                                    Err(e) => RewriteState::Failed(e),
                                };
                                ctx2.request_repaint();
                            });
                        }
                    });
                });
            }
            RewriteState::Running => {
                ui.horizontal(|ui| {
                    ui.spinner();
                    ui.label(RichText::new("Rewriting\u{2026}").weak());
                });
            }
            RewriteState::Done(text) => {
                let bg = if dark { Color32::from_gray(44) } else { Color32::from_gray(246) };
                Frame::new().fill(bg).corner_radius(CornerRadius::same(10)).inner_margin(Margin::same(10)).show(ui, |ui| {
                    ui.set_width(ui.available_width());
                    egui::ScrollArea::vertical().max_height(70.0).show(ui, |ui| ui.label(text));
                });
                let text = text.clone();
                ui.horizontal(|ui| {
                    if ui.button("Back").clicked() {
                        self.show_rewrite = false;
                    }
                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        if ui.add(egui::Button::new(RichText::new("Use this").color(Color32::WHITE).strong()).fill(ACCENT)).clicked() {
                            self.finish(ctx, Some(text.clone()));
                        }
                    });
                });
            }
        }
        // Put the state back unless a button changed it.
        let mut cur = self.rewrite.lock().unwrap();
        if matches!(*cur, RewriteState::Idle) {
            *cur = state;
        }
    }
}

/// Fonts and spacing shared by the review panel and the hover card.
pub fn install_style(ctx: &egui::Context) {
    install_fonts(ctx);
    let mut style = (*ctx.global_style()).clone();
    style.spacing.item_spacing = Vec2::new(8.0, 8.0);
    style.spacing.button_padding = Vec2::new(12.0, 5.0);
    style.visuals.widgets.inactive.corner_radius = CornerRadius::same(7);
    style.visuals.widgets.hovered.corner_radius = CornerRadius::same(7);
    style.visuals.widgets.active.corner_radius = CornerRadius::same(7);
    style.visuals.selection.bg_fill = ACCENT;
    // The windows are transparent; only the drawn frames show.
    style.visuals.panel_fill = Color32::TRANSPARENT;
    ctx.set_global_style(style);
}

/// Uses the system's own font (Segoe UI on Windows, SF on macOS) so the
/// panel matches the system, and its symbol fonts for arrows and icons.
fn install_fonts(ctx: &egui::Context) {
    let candidates = [r"C:\Windows\Fonts\segoeui.ttf", "/System/Library/Fonts/SFNS.ttf", "/usr/share/fonts/truetype/ubuntu/Ubuntu-R.ttf"];
    let symbols = [r"C:\Windows\Fonts\seguisym.ttf", "/System/Library/Fonts/Apple Symbols.ttf", "/System/Library/Fonts/Supplemental/Arial Unicode.ttf"];
    if let Some(bytes) = candidates.iter().find_map(|p| std::fs::read(p).ok()) {
        let mut fonts = egui::FontDefinitions::default();
        fonts.font_data.insert("ui".into(), Arc::new(egui::FontData::from_owned(bytes)));
        if let Some(family) = fonts.families.get_mut(&egui::FontFamily::Proportional) {
            family.insert(0, "ui".into());
        }
        for (i, sym) in symbols.iter().filter_map(|p| std::fs::read(p).ok()).enumerate() {
            let name = format!("sym{i}");
            fonts.font_data.insert(name.clone(), Arc::new(egui::FontData::from_owned(sym)));
            if let Some(family) = fonts.families.get_mut(&egui::FontFamily::Proportional) {
                family.push(name);
            }
        }
        ctx.set_fonts(fonts);
    }
}

/// Entry point for `openproof review <input.json> <output.json>`.
pub fn run(args: &[String]) -> Result<(), String> {
    let input_path = args.first().ok_or("review needs an input file")?;
    let output_path = args.get(1).ok_or("review needs an output file")?;
    let input: ReviewInput =
        serde_json::from_str(&std::fs::read_to_string(input_path).map_err(|e| e.to_string())?).map_err(|e| e.to_string())?;
    let output = Arc::new(Mutex::new(ReviewOutput::default()));
    let mut viewport = egui::ViewportBuilder::default()
        .with_title("OpenProof")
        .with_inner_size(panel_size(&input))
        .with_decorations(false)
        .with_transparent(true)
        .with_always_on_top()
        .with_resizable(false)
        .with_active(true)
        .with_taskbar(false);
    if let Some([x, y]) = input.pos {
        viewport = viewport.with_position([x, y]);
    }
    if std::env::var_os("OPENPROOF_REVIEW_SNAPSHOT").is_some() {
        // Render off-screen without taking focus.
        viewport = viewport.with_position([-4000.0, -4000.0]).with_active(false);
    }
    let options = eframe::NativeOptions { viewport, centered: input.pos.is_none(), ..Default::default() };
    #[cfg(windows)]
    if std::env::var_os("OPENPROOF_REVIEW_SNAPSHOT").is_none() {
        std::thread::spawn(bring_to_front);
    }
    let target = input.target_hwnd;
    let out2 = output.clone();
    eframe::run_native("OpenProof", options, Box::new(move |cc| Ok(Box::new(App::new(cc, input, out2)))))
        .map_err(|e| e.to_string())?;
    let out = output.lock().unwrap();
    std::fs::write(output_path, serde_json::to_string(&*out).unwrap()).map_err(|e| e.to_string())?;
    // Hand focus straight back to the app the text came from.
    #[cfg(windows)]
    unsafe {
        use windows::Win32::Foundation::HWND;
        use windows::Win32::UI::WindowsAndMessaging::SetForegroundWindow;
        if target != 0 {
            let _ = SetForegroundWindow(HWND(target as *mut _));
        }
    }
    let _ = target;
    Ok(())
}

/// Puts the panel in front with keyboard focus as soon as it appears.
/// Windows only lets the foreground app hand over focus, so the panel
/// briefly joins the input queue of the window in front, then takes it.
#[cfg(windows)]
fn bring_to_front() {
    use windows::Win32::Foundation::{HWND, LPARAM};
    use windows::Win32::System::Threading::{AttachThreadInput, GetCurrentProcessId};
    use windows::Win32::UI::WindowsAndMessaging::*;
    unsafe extern "system" fn find(hwnd: HWND, out: LPARAM) -> windows::core::BOOL {
        unsafe {
            let mut pid = 0u32;
            GetWindowThreadProcessId(hwnd, Some(&mut pid));
            let mut buf = [0u16; 32];
            let n = GetWindowTextW(hwnd, &mut buf);
            if pid == GetCurrentProcessId() && IsWindowVisible(hwnd).as_bool() && String::from_utf16_lossy(&buf[..n.max(0) as usize]) == "OpenProof" {
                *(out.0 as *mut isize) = hwnd.0 as isize;
                return false.into();
            }
            true.into()
        }
    }
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
    while std::time::Instant::now() < deadline {
        std::thread::sleep(std::time::Duration::from_millis(30));
        let mut found: isize = 0;
        unsafe {
            let _ = EnumWindows(Some(find), LPARAM(&mut found as *mut isize as isize));
        }
        if found == 0 {
            continue;
        }
        let me = HWND(found as *mut _);
        unsafe {
            let front = GetForegroundWindow();
            if front == me {
                return;
            }
            let (theirs, mine) = (GetWindowThreadProcessId(front, None), GetWindowThreadProcessId(me, None));
            let attached = theirs != 0 && theirs != mine && AttachThreadInput(mine, theirs, true).as_bool();
            let _ = BringWindowToTop(me);
            let _ = SetForegroundWindow(me);
            if attached {
                let _ = AttachThreadInput(mine, theirs, false);
            }
            if GetForegroundWindow() == me {
                return;
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn verdict_leads_with_no_suggestions_only_when_checked_and_clean() {
        assert_eq!(verdict(0, 0, false, None, ""), Some(Verdict::Clean));
        assert_eq!(verdict(0, 0, true, None, ""), Some(Verdict::Checking));
        assert_eq!(verdict(0, 0, false, Some("no key"), ""), Some(Verdict::Failed("no key".into())));
        // Still checking wins over an earlier error: the new check may work.
        assert_eq!(verdict(0, 0, true, Some("no key"), ""), Some(Verdict::Checking));
        // Anything to review shows the normal panel.
        assert_eq!(verdict(1, 0, false, None, ""), None);
        assert_eq!(verdict(0, 2, false, None, ""), None);
        assert_eq!(verdict(0, 0, false, None, "friendlier"), None);
    }
}
