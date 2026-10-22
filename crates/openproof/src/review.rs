//! The review panel: a short-lived window listing suggestions. It runs as
//! its own process so the always-on app never loads a GUI toolkit.
//!
//! Enter accepts everything, Esc closes without changing your text.

use std::sync::{Arc, Mutex};

use eframe::egui::{self, Align, Color32, CornerRadius, Frame, Key, Layout, Margin, RichText, Stroke, Vec2};
use openproof_core::{Category, CheckResult, Suggestion, diff};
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
}

#[derive(Serialize, Deserialize, Default, Debug)]
pub struct ReviewOutput {
    /// New text for the field, if anything changed.
    pub final_text: Option<String>,
    pub ignored: Vec<String>,
    pub words: Vec<String>,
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

fn category_colour(c: Category) -> Color32 {
    match c {
        Category::Spelling => Color32::from_rgb(255, 69, 58),
        Category::Grammar => Color32::from_rgb(10, 132, 255),
        Category::Punctuation => Color32::from_rgb(175, 82, 222),
        Category::Capitalisation => Color32::from_rgb(255, 159, 10),
        Category::Style => Color32::from_rgb(48, 176, 99),
    }
}

fn category_label(c: Category) -> &'static str {
    match c {
        Category::Spelling => "Spelling",
        Category::Grammar => "Grammar",
        Category::Punctuation => "Punctuation",
        Category::Capitalisation => "Capitalisation",
        Category::Style => "Style",
    }
}

impl App {
    fn new(cc: &eframe::CreationContext<'_>, input: ReviewInput, output: Arc<Mutex<ReviewOutput>>) -> Self {
        install_fonts(&cc.egui_ctx);
        let mut style = (*cc.egui_ctx.global_style()).clone();
        style.spacing.item_spacing = Vec2::new(8.0, 8.0);
        style.spacing.button_padding = Vec2::new(12.0, 5.0);
        style.visuals.widgets.inactive.corner_radius = CornerRadius::same(7);
        style.visuals.widgets.hovered.corner_radius = CornerRadius::same(7);
        style.visuals.widgets.active.corner_radius = CornerRadius::same(7);
        style.visuals.selection.bg_fill = ACCENT;
        cc.egui_ctx.set_global_style(style);
        let n = input.result.suggestions.len();
        Self {
            style: input.style.clone(),
            input,
            states: vec![State::Pending; n],
            output,
            show_rewrite: false,
            rewrite: Arc::new(Mutex::new(RewriteState::Idle)),
            finished: false,
            snapshot: std::env::var_os("OPENPROOF_REVIEW_SNAPSHOT").map(Into::into),
            frames: 0,
        }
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
        (!edits.is_empty()).then(|| diff::apply_edits(&self.input.result.text, &edits))
    }

    fn finish(&mut self, ctx: &egui::Context, final_text: Option<String>) {
        if self.finished {
            return;
        }
        self.finished = true;
        let mut out = self.output.lock().unwrap();
        out.final_text = final_text.filter(|t| *t != self.input.result.text);
        ctx.send_viewport_cmd(egui::ViewportCommand::Close);
    }

    fn accept_all(&mut self) {
        for (s, st) in self.input.result.suggestions.iter().zip(self.states.iter_mut()) {
            if *st == State::Pending && !s.tentative {
                *st = State::Accepted(0);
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
                    ui.with_layout(Layout::left_to_right(Align::Center), |ui| {
                        let label = ui.label(RichText::new(category_label(s.category)).color(category_colour(s.category)).strong().size(12.0));
                        if !s.message.is_empty() {
                            label.on_hover_text(strip_markdown(&s.message));
                        }
                        if s.tentative {
                            ui.label(RichText::new("maybe a name").weak().size(12.0));
                        }
                        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                            if ui.add(egui::Button::new(RichText::new("Accept").color(Color32::WHITE).size(13.0)).fill(ACCENT)).clicked() {
                                self.states[i] = State::Accepted(0);
                            }
                            if ui.add(egui::Button::new(RichText::new("Ignore").size(13.0)).frame(false)).clicked() {
                                self.states[i] = State::Ignored;
                                self.output.lock().unwrap().ignored.push(s.id.clone());
                                let _ = crate::server::post(self.input.port, "/v1/ignore", &json!({"id": s.id}));
                            }
                            let word = s.original.trim();
                            if s.category == Category::Spelling
                                && !word.is_empty()
                                && !word.contains(' ')
                                && ui.add(egui::Button::new(RichText::new("Add word").size(13.0)).frame(false)).on_hover_text("Add to your dictionary").clicked()
                            {
                                self.states[i] = State::AddedWord;
                                self.output.lock().unwrap().words.push(word.to_string());
                                let _ = crate::server::post(self.input.port, "/v1/words", &json!({"word": word}));
                            }
                        });
                    });
                    // The change in context: "...words [old -> new] words..."
                    let (before, after) = context(&self.input.result.text, s.start, s.end);
                    ui.horizontal_wrapped(|ui| {
                        ui.spacing_mut().item_spacing.x = 4.0;
                        if !before.is_empty() {
                            ui.label(RichText::new(before).weak().size(14.0));
                        }
                        if !s.original.trim().is_empty() {
                            ui.label(RichText::new(s.original.trim()).strikethrough().color(Color32::from_rgb(255, 69, 58)).size(14.0));
                        }
                        let first = if s.replacements[0].trim().is_empty() { "(remove)".to_string() } else { s.replacements[0].trim().to_string() };
                        if ui.add(egui::Button::new(RichText::new(first).color(ACCENT).strong().size(14.0)).frame(false)).on_hover_text("Accept").clicked() {
                            self.states[i] = State::Accepted(0);
                        }
                        for (k, alt) in s.replacements.iter().enumerate().skip(1) {
                            if ui.add(egui::Button::new(RichText::new(format!("or {}", alt.trim())).size(13.0)).frame(false)).on_hover_text("Use this instead").clicked() {
                                self.states[i] = State::Accepted(k);
                            }
                        }
                        if !after.is_empty() {
                            ui.label(RichText::new(after).weak().size(14.0));
                        }
                    });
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

/// A few words either side of a change, for orientation.
fn context(text: &str, start: usize, end: usize) -> (String, String) {
    let before_words: Vec<&str> = text[..start].split_whitespace().collect();
    let after_words: Vec<&str> = text[end..].split_whitespace().collect();
    let mut before = before_words[before_words.len().saturating_sub(3)..].join(" ");
    if before_words.len() > 3 {
        before.insert(0, '\u{2026}');
    }
    let mut after = after_words[..after_words.len().min(3)].join(" ");
    if after_words.len() > 3 {
        after.push('\u{2026}');
    }
    (before, after)
}

fn strip_markdown(s: &str) -> String {
    s.replace('`', "").replace("**", "")
}

impl eframe::App for App {
    fn clear_color(&self, _visuals: &egui::Visuals) -> [f32; 4] {
        [0.0, 0.0, 0.0, 0.0]
    }

    fn ui(&mut self, ui: &mut egui::Ui, _frame: &mut eframe::Frame) {
        let ctx = ui.ctx().clone();
        if let Some(path) = self.snapshot.clone() {
            self.frames += 1;
            if self.frames == 4 {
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
        if ctx.input(|i| i.key_pressed(Key::Escape)) {
            self.finish(&ctx, None);
            return;
        }
        if ctx.input(|i| i.key_pressed(Key::Enter)) && !self.show_rewrite {
            if self.accepted() == 0 {
                self.accept_all();
            }
            let t = self.final_text();
            self.finish(&ctx, t);
            return;
        }
        let panel_bg = if dark { Color32::from_gray(30) } else { Color32::WHITE };
        let outline = if dark { Color32::from_gray(60) } else { Color32::from_gray(222) };
        Frame::new()
            .fill(panel_bg)
            .stroke(Stroke::new(1.0, outline))
            .corner_radius(CornerRadius::same(14))
            .inner_margin(Margin::same(14))
            .outer_margin(Margin::same(10))
            .shadow(egui::epaint::Shadow { offset: [0, 4], blur: 16, spread: 0, color: Color32::from_black_alpha(60) })
            .show(ui, |ui| {
                // Header: drag to move, close on the right.
                let header = ui.horizontal(|ui| {
                    let total = self.input.result.suggestions.len();
                    let title = match (total, self.pending()) {
                        (0, _) => "Looks good".to_string(),
                        (_, 0) => "All done".to_string(),
                        (_, 1) => "1 suggestion".to_string(),
                        (_, p) => format!("{p} suggestions"),
                    };
                    ui.label(RichText::new(title).strong().size(17.0));
                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        if ui.add(egui::Button::new(RichText::new("\u{2715}").size(14.0)).frame(false)).on_hover_text("Close (Esc)").clicked() {
                            self.finish(&ctx, None);
                        }
                    });
                });
                if header.response.interact(egui::Sense::drag()).drag_started() {
                    ctx.send_viewport_cmd(egui::ViewportCommand::StartDrag);
                }
                if let Some(err) = &self.input.result.model_error {
                    ui.label(RichText::new(format!("Rules only: {err}")).weak().size(12.0));
                }

                let footer_h = if self.show_rewrite { 190.0 } else { 44.0 };
                egui::ScrollArea::vertical().max_height((ui.available_height() - footer_h).max(60.0)).auto_shrink([false, true]).show(ui, |ui| {
                    if self.input.result.suggestions.is_empty() {
                        ui.add_space(8.0);
                        ui.label(RichText::new("No spelling or grammar issues found.").weak());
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

/// Uses Segoe UI when available so the panel matches Windows.
fn install_fonts(ctx: &egui::Context) {
    let candidates = [r"C:\Windows\Fonts\segoeui.ttf", "/usr/share/fonts/truetype/ubuntu/Ubuntu-R.ttf"];
    if let Some(bytes) = candidates.iter().find_map(|p| std::fs::read(p).ok()) {
        let mut fonts = egui::FontDefinitions::default();
        fonts.font_data.insert("ui".into(), Arc::new(egui::FontData::from_owned(bytes)));
        if let Some(family) = fonts.families.get_mut(&egui::FontFamily::Proportional) {
            family.insert(0, "ui".into());
        }
        if let Ok(sym) = std::fs::read(r"C:\Windows\Fonts\seguisym.ttf") {
            fonts.font_data.insert("sym".into(), Arc::new(egui::FontData::from_owned(sym)));
            if let Some(family) = fonts.families.get_mut(&egui::FontFamily::Proportional) {
                family.push("sym".into());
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
    let n = input.result.suggestions.len().max(1);
    let height = (130.0 + 78.0 * n.min(5) as f32).min(560.0);
    let mut viewport = egui::ViewportBuilder::default()
        .with_title("OpenProof")
        .with_inner_size([440.0, height])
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
