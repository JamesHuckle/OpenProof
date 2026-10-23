//! The review panel: a short-lived window listing suggestions. It runs as
//! its own process so the always-on app never loads a GUI toolkit.
//!
//! Enter accepts everything, Esc closes without changing your text.

use std::sync::{Arc, Mutex};

use eframe::egui::{self, Align, Color32, CornerRadius, Frame, Key, Layout, Margin, RichText, Stroke, Vec2};
use openproof_core::{CheckResult, Suggestion, diff};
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
    /// Set once the panel has had keyboard focus; losing it then closes the
    /// panel, like a menu, so it never lingers behind the app.
    had_focus: bool,
}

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
            had_focus: false,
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
                    match crate::card::card_body(ui, &data, dark) {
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
                        None => {}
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
                    ui.label(RichText::new(format!("The model could not run: {err}")).weak().size(12.0));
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
    let height = panel_height(input.result.suggestions.len());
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
