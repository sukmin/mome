//! Rust 검사 (F9): `cargo check` for the package the document belongs to, and what
//! the compiler said in a panel under the text, each line a jump to its place.

use std::path::{Path, PathBuf};

use egui::{Align, Button, Frame, Layout, Margin, RichText, ScrollArea, TextWrapMode, Ui};

use super::findbar::close_button;
use super::{After, Cmd, MomeApp};
use crate::cargo::{self, Diagnostic, Outcome};
use crate::syntax::Language;

#[derive(Default)]
pub struct CheckState {
    /// The panel is showing.
    pub open: bool,
    running: Option<cargo::Check>,
    /// The folder of the package checked.
    dir: PathBuf,
    outcome: Option<Outcome>,
}

enum Action {
    Again,
    Stop,
    Close,
    Jump(usize),
}

/// "오류 2개 · 경고 1개 · 3.4초".
fn summary(outcome: &Outcome) -> String {
    let Outcome::Checked { diagnostics, took, .. } = outcome else {
        return "검사하지 못했습니다".to_owned();
    };
    let errors = diagnostics.iter().filter(|diagnostic| diagnostic.error).count();
    let warnings = diagnostics.len() - errors;
    let mut parts = Vec::new();
    if errors > 0 {
        parts.push(format!("오류 {errors}개"));
    }
    if warnings > 0 {
        parts.push(format!("경고 {warnings}개"));
    }
    if parts.is_empty() {
        parts.push("문제 없음".to_owned());
    }
    parts.push(format!("{:.1}초", took.as_secs_f32()));
    parts.join(" · ")
}

/// `src\main.rs:3:18  mismatched types [E0308]`, the file as seen from `dir`.
fn row_text(diagnostic: &Diagnostic, dir: &Path) -> String {
    let code = diagnostic.code.as_ref().map(|code| format!(" [{code}]")).unwrap_or_default();
    // Only the first line: the rest is in what the pointer brings up.
    let message = diagnostic.message.lines().next().unwrap_or_default();
    match &diagnostic.file {
        Some(file) => {
            let shown = file.strip_prefix(dir).unwrap_or(file).display();
            format!("{shown}:{}:{}  {message}{code}", diagnostic.line, diagnostic.column)
        }
        None => format!("{message}{code}"),
    }
}

impl MomeApp {
    /// Starts the check for the document's package, saving the document first: cargo
    /// reads the files, not what is in this window.
    pub(super) fn start_check(&mut self, ctx: &egui::Context, frame: &eframe::Frame) {
        let cargo_file = matches!(self.language(), Some(Language::Rust | Language::Toml));
        let Some(path) = self.doc.path.clone().filter(|_| cargo_file) else {
            self.notify("Rust 검사는 저장된 Rust(.rs) 파일이나 Cargo.toml에서 쓸 수 있습니다.".to_owned());
            return;
        };
        let Some(dir) = cargo::package_dir(&path) else {
            self.notify_warning(
                "이 파일이 든 폴더와 그 위 폴더에 Cargo.toml이 없습니다. Rust 검사는 Cargo 패키지 안의 파일에서 쓸 수 있습니다."
                    .to_owned(),
            );
            return;
        };
        if self.doc.is_modified() && !self.save(ctx, frame, None) {
            return;
        }
        let wake = ctx.clone();
        // The one before, if still running, ends as it is dropped.
        self.check.running = Some(cargo::start(&dir, move || wake.request_repaint()));
        self.check.dir = dir;
        self.check.outcome = None;
        self.check.open = true;
    }

    /// Takes the result of the check once cargo has ended.
    pub(super) fn poll_check(&mut self) {
        if let Some(outcome) = self.check.running.as_ref().and_then(cargo::Check::poll) {
            self.check.running = None;
            self.check.outcome = Some(outcome);
            self.check.open = true;
        }
    }

    /// The panel. Returns the result (its number in the list) to go to, if one was
    /// clicked.
    pub(super) fn check_panel(&mut self, ui: &mut Ui) -> Option<usize> {
        let p = self.palette();
        let mut action = None;
        egui::Panel::bottom("mome-check")
            .resizable(true)
            .default_size(150.0)
            .size_range(64.0..=420.0)
            .frame(Frame::NONE.fill(p.bar_bg).inner_margin(Margin::symmetric(8, 5)))
            .show(ui, |ui| {
                let state = &self.check;
                ui.horizontal(|ui| {
                    ui.label(RichText::new("Rust 검사").strong());
                    let package = state.dir.file_name().unwrap_or(state.dir.as_os_str()).to_string_lossy();
                    ui.label(RichText::new(package).color(p.weak))
                        .on_hover_text(format!("{} 에서 cargo check를 실행합니다.", state.dir.display()));
                    if let Some(running) = &state.running {
                        ui.spinner();
                        ui.label(format!("검사하는 중… {}초", running.started.elapsed().as_secs()));
                    } else if let Some(outcome) = &state.outcome {
                        ui.label(summary(outcome));
                    }
                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        if close_button(ui, p.weak).on_hover_text("닫기").clicked() {
                            action = Some(Action::Close);
                        }
                        if state.running.is_some() {
                            if ui.button("중지").clicked() {
                                action = Some(Action::Stop);
                            }
                        } else if ui.button("다시 검사").on_hover_text("저장하고 다시 검사합니다 (F9)").clicked() {
                            action = Some(Action::Again);
                        }
                    });
                });
                let area = ScrollArea::vertical().auto_shrink([false, false]);
                match &state.outcome {
                    None => {
                        let waiting = "cargo check를 실행하고 있습니다. 처음에는 의존 크레이트를 받고 컴파일하느라 오래 걸릴 수 있습니다.";
                        area.show(ui, |ui| ui.label(RichText::new(waiting).color(p.weak)));
                    }
                    Some(Outcome::Failed(why)) => {
                        area.show(ui, |ui| ui.label(RichText::new(why).monospace().color(p.warning)));
                    }
                    Some(Outcome::Checked { diagnostics, .. }) if diagnostics.is_empty() => {
                        area.show(ui, |ui| ui.label(RichText::new("오류와 경고가 없습니다.").color(p.weak)));
                    }
                    Some(Outcome::Checked { diagnostics, .. }) => {
                        let row_height = ui.spacing().interact_size.y;
                        area.show_rows(ui, row_height, diagnostics.len(), |ui, rows| {
                            for n in rows {
                                let diagnostic = &diagnostics[n];
                                let (kind, color) = if diagnostic.error { ("오류", p.warning) } else { ("경고", p.weak) };
                                ui.horizontal(|ui| {
                                    ui.label(RichText::new(kind).color(color).strong());
                                    let text = row_text(diagnostic, &state.dir);
                                    let row = ui
                                        .add(Button::new(text).frame_when_inactive(false).truncate())
                                        .on_hover_ui(|ui| {
                                            // As the compiler lays it out.
                                            ui.style_mut().wrap_mode = Some(TextWrapMode::Extend);
                                            ui.label(RichText::new(&diagnostic.rendered).monospace());
                                        });
                                    if row.clicked() {
                                        action = Some(Action::Jump(n));
                                    }
                                });
                            }
                        });
                    }
                }
            });
        match action? {
            Action::Again => self.pending_cmds.push(Cmd::CargoCheck),
            Action::Stop => {
                self.check.running = None;
                self.check.outcome = Some(Outcome::Failed("검사를 중지했습니다.".to_owned()));
            }
            Action::Close => {
                // Ends the check too, if it is running.
                self.check = CheckState::default();
                self.editor.request_focus();
            }
            Action::Jump(n) => return Some(n),
        }
        None
    }

    /// Goes to where result `n` of the check is, opening its file if it is another.
    pub(super) fn go_to_check_result(&mut self, ctx: &egui::Context, frame: &eframe::Frame, n: usize) {
        let Some(Outcome::Checked { diagnostics, .. }) = &self.check.outcome else {
            return;
        };
        let Some(diagnostic) = diagnostics.get(n) else {
            return;
        };
        let (line, column) = (diagnostic.line, diagnostic.column);
        let Some(file) = diagnostic.file.clone() else {
            self.notify("이 항목은 파일의 한 곳을 가리키지 않습니다. 마우스를 올리면 전체 내용이 보입니다.".to_owned());
            return;
        };
        if self.doc.path.as_deref().is_some_and(|path| cargo::same_file(path, &file)) {
            self.go_to_place(line, column);
        } else if !file.is_file() {
            self.notify_warning(format!("파일을 찾을 수 없습니다: {}", file.display()));
        } else {
            // In this window, so that the list stays next to the code.
            self.confirm_then(ctx, frame, After::OpenAt(file, line, column));
        }
    }

    /// Puts the cursor at a one-based line and column (in characters), or as near as
    /// the text now has.
    pub(super) fn go_to_place(&mut self, line: usize, column: usize) {
        let line = line.clamp(1, self.stats.line_count().max(1));
        let Some(start) = self.stats.line_start(line) else {
            return;
        };
        let end = self.stats.line_start(line + 1).map_or(self.stats.total_chars(), |next| next - 1);
        let at = (start + column.saturating_sub(1)).min(end);
        self.editor.select(at, at);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    fn diagnostic(error: bool, file: Option<&str>) -> Diagnostic {
        Diagnostic {
            error,
            message: "mismatched types\nexpected `u8`".to_owned(),
            code: error.then(|| "E0308".to_owned()),
            file: file.map(PathBuf::from),
            line: 3,
            column: 18,
            rendered: String::new(),
        }
    }

    #[test]
    fn the_summary_counts_errors_and_warnings() {
        let checked = |diagnostics: Vec<Diagnostic>| Outcome::Checked {
            success: diagnostics.iter().all(|diagnostic| !diagnostic.error),
            diagnostics,
            took: Duration::from_millis(3440),
        };
        let (error, warning) = (diagnostic(true, None), diagnostic(false, None));
        assert_eq!(summary(&checked(vec![error.clone(), error.clone(), warning.clone()])), "오류 2개 · 경고 1개 · 3.4초");
        assert_eq!(summary(&checked(vec![warning])), "경고 1개 · 3.4초");
        assert_eq!(summary(&checked(vec![])), "문제 없음 · 3.4초");
        assert_eq!(summary(&Outcome::Failed("x".to_owned())), "검사하지 못했습니다");
    }

    #[test]
    fn rows_name_the_file_from_the_package() {
        let dir = Path::new(r"C:\일\mome");
        let inside = diagnostic(true, Some(r"C:\일\mome\src\main.rs"));
        assert_eq!(row_text(&inside, dir), r"src\main.rs:3:18  mismatched types [E0308]");
        let outside = diagnostic(false, Some(r"C:\다른\lib.rs"));
        assert_eq!(row_text(&outside, dir), r"C:\다른\lib.rs:3:18  mismatched types");
        assert_eq!(row_text(&diagnostic(true, None), dir), "mismatched types [E0308]");
    }
}
