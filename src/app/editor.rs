//! The text area: an egui `TextEdit` plus what Notepad users expect from it
//! (overwrite mode, programmatic selection, undoable edits, search highlights).

use std::ops::Range;
use std::sync::Arc;

use egui::text::{CCursor, CCursorRange, LayoutJob, TextFormat};
use egui::text_edit::TextEditState;
use egui::{
    Align, Color32, Context, Event, EventFilter, FontId, Frame, Galley, Id, ImeEvent, Margin, Pos2,
    Rangef, Rect, Response, ScrollArea, Sense, Stroke, StrokeKind, TextBuffer, TextEdit, Ui,
    UiBuilder, Vec2,
};

use crate::find::Match;
use crate::syntax::Language;
use crate::theme::SyntaxColors;

pub const ZOOM_MIN: u32 = 10;
pub const ZOOM_MAX: u32 = 500;
pub const ZOOM_STEP: u32 = 10;
/// Natural logarithm of the zoom factor egui makes of one notch of Ctrl+wheel
/// (40 points for a line of scrolling × 1/200 per point).
const WHEEL_NOTCH: f32 = 0.2;
const TEXT_MARGIN: Margin = Margin {
    left: 10,
    right: 10,
    top: 6,
    bottom: 6,
};

pub struct Editor {
    pub id: Id,
    /// Overwrite ("겹쳐쓰기") instead of insert mode, toggled with the Insert key.
    pub overwrite: bool,
    /// An IME composition (e.g. a Hangul syllable being assembled) is in progress.
    composing: bool,
    pub zoom: u32,
    /// Zoom from the wheel that has not added up to a step yet (natural logarithm).
    zoom_carry: f32,
    pending_events: Vec<Event>,
    pending_focus: bool,
    pending_select: Option<(usize, usize)>,
    scroll_to_cursor: bool,
    /// Like `scroll_to_cursor`, but scrolls only as far as it takes to see the cursor.
    reveal_cursor: bool,
    /// Selection (anchor, cursor) as of the last frame the text area had focus.
    /// egui collapses the selection of an unfocused `TextEdit`, but menus, the
    /// right-click menu and the find bar still need it.
    last_selection: (usize, usize),
}

/// Undo steps kept by egui (each is a full copy of the text): fewer for big documents.
fn undo_depth(text_len: usize) -> usize {
    match text_len {
        n if n > 8 * 1024 * 1024 => 5,
        n if n > 1024 * 1024 => 20,
        _ => 100,
    }
}

pub struct ShowOptions<'a> {
    pub font: FontId,
    pub wrap: bool,
    pub text_color: Color32,
    pub highlights: &'a [Match],
    pub current: Option<usize>,
    pub match_bg: Color32,
    pub current_bg: Color32,
    /// For each of `highlights`: left out of replacing (struck through).
    pub excluded: &'a [bool],
    /// What the highlighted match will be replaced with, shown under it, and the
    /// character index where the match starts.
    pub hint: Option<(usize, &'a str)>,
    pub hint_bg: Color32,
    pub hint_border: Color32,
    /// Character indices of invisible characters to mark, ascending.
    pub marks: &'a [usize],
    pub mark_color: Color32,
    /// The language the document is written in and the colors for its syntax, if
    /// it is one that is colored.
    pub syntax: Option<(Language, SyntaxColors)>,
    /// Set to number the lines in a column left of the text.
    pub line_numbers: Option<LineNumbers>,
}

/// The column of line numbers left of the text. It stays where it is while long
/// lines are scrolled sideways.
#[derive(Clone, Copy)]
pub struct LineNumbers {
    /// How many lines the document has, which decides how wide the column is.
    pub line_count: usize,
    /// The one-based line the cursor is on, whose number stands out.
    pub current_line: usize,
    pub color: Color32,
    pub current_color: Color32,
    pub background: Color32,
    /// The line between the numbers and the text.
    pub border: Color32,
}

/// Room for at least this many digits, so that the text does not shift when a short
/// file gets its tenth line.
const MIN_LINE_NUMBER_DIGITS: usize = 3;
/// Space left of the line numbers and between them and the line that closes the column.
const LINE_NUMBER_PAD: f32 = 8.0;

impl LineNumbers {
    /// How wide the column is in the editor's font.
    fn width(&self, ui: &Ui, font: &FontId) -> f32 {
        let digits = self.line_count.max(1).to_string().len().max(MIN_LINE_NUMBER_DIGITS);
        let widest = ui.fonts_mut(|f| ('0'..='9').map(|c| f.glyph_width(font, c)).fold(0.0, f32::max));
        (LINE_NUMBER_PAD * 2.0 + digits as f32 * widest).ceil()
    }
}

pub struct ShowOutput {
    pub changed: bool,
    pub response: Response,
}

impl Editor {
    pub fn new() -> Self {
        Self {
            id: Id::new("mome-editor"),
            overwrite: false,
            composing: false,
            zoom: 100,
            zoom_carry: 0.0,
            pending_events: Vec::new(),
            pending_focus: true,
            pending_select: None,
            scroll_to_cursor: false,
            reveal_cursor: false,
            last_selection: (0, 0),
        }
    }

    /// Gives the text area keyboard focus on the next frame, with its last selection.
    pub fn request_focus(&mut self) {
        self.pending_focus = true;
    }

    /// Feeds an input event (undo, cut, paste, …) to the text area on the next frame.
    /// The selection it had before losing focus (e.g. to a menu) is restored first.
    pub fn inject(&mut self, event: Event) {
        self.pending_events.push(event);
        self.pending_focus = true;
    }

    /// Selects a character range on the next frame and scrolls it into view.
    pub fn select(&mut self, from: usize, to: usize) {
        self.pending_select = Some((from, to));
        self.pending_focus = true;
    }

    /// Like [`Self::select`] but leaves keyboard focus where it is (e.g. in the find bar).
    pub fn select_quiet(&mut self, from: usize, to: usize) {
        self.pending_select = Some((from, to));
    }

    fn stored_selection(&self, ctx: &Context) -> Option<(usize, usize)> {
        TextEditState::load(ctx, self.id)
            .and_then(|s| s.cursor.char_range())
            .map(|r| (r.secondary.index.0, r.primary.index.0))
    }

    fn store_selection(&self, ctx: &Context, (a, b): (usize, usize)) {
        let mut state = TextEditState::load(ctx, self.id).unwrap_or_default();
        state
            .cursor
            .set_char_range(Some(CCursorRange::two(CCursor::new(a), CCursor::new(b))));
        state.store(ctx, self.id);
    }

    /// Current selection as (anchor, cursor) character indices, also while another
    /// widget (menu, find bar) has the focus.
    pub fn selection(&self, ctx: &Context) -> (usize, usize) {
        if let Some(selection) = self.pending_select {
            return selection;
        }
        if ctx.memory(|m| m.has_focus(self.id)) {
            if let Some(selection) = self.stored_selection(ctx) {
                return selection;
            }
        }
        self.last_selection
    }

    /// Character index of the text cursor (the moving end of the selection).
    pub fn cursor(&self, ctx: &Context) -> usize {
        self.selection(ctx).1
    }

    /// Selection as an ordered range.
    pub fn selected_range(&self, ctx: &Context) -> std::ops::Range<usize> {
        let (a, b) = self.selection(ctx);
        a.min(b)..a.max(b)
    }

    /// Forgets undo history and puts the cursor at `cursor` (used when a document is loaded).
    pub fn reset(&mut self, ctx: &Context, cursor: usize, text_len: usize) {
        let mut state = TextEditState::load(ctx, self.id).unwrap_or_default();
        state.set_undoer(egui::util::undoer::Undoer::with_settings(egui::util::undoer::Settings {
            max_undos: undo_depth(text_len),
            ..Default::default()
        }));
        state.cursor.set_char_range(Some(CCursorRange::one(CCursor::new(cursor))));
        state.store(ctx, self.id);
        self.composing = false;
        self.pending_events.clear();
        self.pending_select = None;
        self.last_selection = (cursor, cursor);
        self.scroll_to_cursor = true;
        self.pending_focus = true;
    }

    pub fn zoom_by(&mut self, steps: i32) {
        let z = self.zoom as i32 + steps * ZOOM_STEP as i32;
        self.zoom = z.clamp(ZOOM_MIN as i32, ZOOM_MAX as i32) as u32;
    }

    /// Zooms by what Ctrl+wheel (or a pinch) did this frame: one step per notch of
    /// the wheel. egui hands a notch out over about ten frames, each with a part of
    /// its factor, so the parts are added up rather than each taken for a step.
    pub fn zoom_by_factor(&mut self, factor: f32) {
        if factor == 1.0 || !factor.is_finite() || factor <= 0.0 {
            return;
        }
        self.zoom_carry += factor.ln();
        // Rounded, so the step comes as soon as most of a notch has arrived.
        let steps = (self.zoom_carry / WHEEL_NOTCH).round();
        if steps != 0.0 {
            self.zoom_carry -= steps * WHEEL_NOTCH;
            self.zoom_by(steps as i32);
        }
    }

    /// Replaces the whole text as one undoable step and selects `selection` afterwards.
    pub fn apply_edit(&mut self, ctx: &Context, text: &mut String, new_text: String, selection: (usize, usize)) {
        let mut state = TextEditState::load(ctx, self.id).unwrap_or_default();
        let before = state.cursor.char_range().unwrap_or_default();
        let after = CCursorRange::two(CCursor::new(selection.0), CCursor::new(selection.1));
        let mut undoer = state.undoer();
        undoer.add_undo(&(before, text.clone()));
        if new_text != *text {
            // A new edit makes what was undone before it unreachable, as in any editor;
            // otherwise Ctrl+Y would bring it back over this edit. `redo` with a state
            // other than the last undo point clears the redo list.
            let _ = undoer.redo(&(after, new_text.clone()));
        }
        *text = new_text;
        undoer.add_undo(&(after, text.clone()));
        state.set_undoer(undoer);
        state.cursor.set_char_range(Some(after));
        state.store(ctx, self.id);
        self.pending_select = None;
        self.last_selection = selection;
        self.scroll_to_cursor = true;
    }

    /// Runs before the ui pass: overwrite mode, injected events and pending selection.
    /// Returns true if `text` was modified.
    pub fn before_frame(&mut self, ctx: &Context, text: &mut String) -> bool {
        let mut changed = false;
        // Ctrl+V: winit turns only "\r\n" into "\n"; a lone CR must become a line
        // break too, or it would be saved as a bare CR (menu paste does the same).
        ctx.input_mut(|i| {
            for event in &mut i.events {
                if let Event::Paste(pasted) = event {
                    if pasted.contains('\r') {
                        *pasted = crate::encoding::normalize_newlines(pasted);
                    }
                }
            }
        });
        let has_focus = ctx.memory(|m| m.has_focus(self.id));
        let range = TextEditState::load(ctx, self.id).and_then(|s| s.cursor.char_range());
        if range.is_some_and(|r| r.is_empty()) {
            // A composition always has a non-empty preedit range.
            self.composing = false;
        }

        // Count how many characters the typed input will add, tracking IME state.
        let was_composing = self.composing;
        let mut composing = self.composing;
        let mut typed = 0usize;
        ctx.input(|i| {
            for event in &i.events {
                match event {
                    Event::Text(t) if !composing && t != "\n" && t != "\r" => typed += t.chars().count(),
                    Event::Ime(ImeEvent::Preedit { text, .. }) => {
                        if !text.is_empty() && !composing {
                            typed += 1; // A new syllable starts and takes one cell.
                        }
                        composing = !text.is_empty();
                    }
                    Event::Ime(ImeEvent::Commit(_)) => composing = false,
                    _ => {}
                }
            }
        });
        self.composing = composing;

        if self.overwrite && has_focus && typed > 0 {
            if let Some(range) = range {
                let [lo, hi] = range.sorted_cursors();
                // While composing, the preedit text is "selected"; overwrite after it.
                let at = if was_composing {
                    Some(hi.index.0)
                } else if range.is_empty() {
                    Some(lo.index.0)
                } else {
                    None // A real selection is simply replaced by the typed text.
                };
                if let Some(at) = at {
                    changed |= delete_forward_in_line(text, at, typed);
                }
            }
        }

        if let Some(selection) = self.pending_select.take() {
            self.store_selection(ctx, selection);
            self.last_selection = selection;
            self.scroll_to_cursor = true;
        } else if self.pending_focus && !has_focus {
            // Coming back from a menu, dialog or the find bar: bring the selection back.
            self.store_selection(ctx, self.last_selection);
        }
        if self.pending_focus {
            ctx.memory_mut(|m| m.request_focus(self.id));
            self.pending_focus = false;
        }
        if !self.pending_events.is_empty() {
            let events = std::mem::take(&mut self.pending_events);
            ctx.input_mut(|i| i.events.extend(events));
        }
        changed
    }

    pub fn show(&mut self, ui: &mut Ui, text: &mut String, opts: &ShowOptions) -> ShowOutput {
        let wrap = opts.wrap;
        let mut layouter = |ui: &Ui, buf: &dyn TextBuffer, wrap_width: f32| -> Arc<Galley> {
            let job = layout_job(buf.as_str(), opts, if wrap { wrap_width } else { f32::INFINITY });
            ui.fonts_mut(|f| f.layout_job(job))
        };

        let scroll = if wrap {
            ScrollArea::vertical()
        } else {
            ScrollArea::both()
        };
        let id = self.id;
        let scroll_to_cursor = std::mem::take(&mut self.scroll_to_cursor);
        let reveal_cursor = std::mem::take(&mut self.reveal_cursor);
        let ctx = ui.ctx().clone();
        let selection_before = if ctx.memory(|m| m.has_focus(id)) {
            self.stored_selection(&ctx).unwrap_or(self.last_selection)
        } else {
            self.last_selection
        };
        // The line numbers have a column of their own beside what scrolls, not over it:
        // egui then keeps the text cursor in view right of the column by itself.
        let full = ui.available_rect_before_wrap();
        let column = opts.line_numbers.map(|numbers| {
            let width = numbers.width(ui, &opts.font).min(full.width());
            let rect = Rect::from_min_max(full.min, Pos2::new(full.left() + width, full.bottom()));
            // Not `click_and_drag()`, which would also make it a stop for the Tab key.
            (numbers, ui.interact(rect, id.with("line-numbers"), Sense::CLICK | Sense::DRAG))
        });
        let text_rect = match &column {
            Some((_, column)) => Rect::from_min_max(column.rect.right_top(), full.max),
            None => full,
        };
        let scrolled = ui.scope_builder(UiBuilder::new().max_rect(text_rect), |ui| {
            scroll
                .id_salt("mome-editor-scroll")
                .auto_shrink([false, false])
                .show(ui, |ui| {
                    let available = ui.available_size();
                    let margins = TEXT_MARGIN.sum();
                    let width = if wrap {
                        available.x
                    } else {
                        // Without wrapping the text can be wider than the window; size the
                        // widget to the text so the horizontal scroll bar works.
                        let galley = layouter(ui, &*text as &dyn TextBuffer, f32::INFINITY);
                        (galley.size().x + margins.x + 20.0).max(available.x)
                    };
                    let edit = TextEdit::multiline(text)
                        .id(id)
                        .font(opts.font.clone())
                        .text_color(opts.text_color)
                        .frame(Frame::NONE.inner_margin(TEXT_MARGIN))
                        .event_filter(EventFilter {
                            tab: true,
                            horizontal_arrows: true,
                            vertical_arrows: true,
                            escape: true,
                        })
                        .desired_width(width)
                        .min_size(Vec2::new(width, available.y))
                        .layouter(&mut layouter);
                    let out = edit.show(ui);
                    paint_marks(ui, &out.galley, out.galley_pos, opts.marks, opts.mark_color);
                    if let Some((at, replacement)) = opts.hint {
                        paint_hint(ui, &out.galley, out.galley_pos, at, replacement, opts);
                    }
                    if scroll_to_cursor || reveal_cursor {
                        if let Some(range) = TextEditState::load(ui.ctx(), id).and_then(|s| s.cursor.char_range()) {
                            let rect = out
                                .galley
                                .pos_from_cursor(range.primary)
                                .translate(out.galley_pos.to_vec2());
                            if scroll_to_cursor {
                                ui.scroll_to_rect(rect.expand(4.0), Some(Align::Center));
                            } else {
                                // Only as far as it takes, and at a line's start all the way back.
                                let margin = Vec2::new(f32::from(TEXT_MARGIN.left), 0.0);
                                ui.scroll_to_rect(rect.expand2(margin), None);
                            }
                        }
                    }
                    out
                })
        });
        let mut area = scrolled.inner;
        let on_column = column
            .as_ref()
            .is_some_and(|(_, column)| column.contains_pointer() || column.dragged());
        if ctx.dragged_id() == Some(id) || on_column {
            // egui's scroll areas ignore the wheel while anything is dragged, but a
            // selection being dragged must be able to go on past what is in view. The
            // text under the pointer then changes, and the selection follows next frame.
            // The line numbers are outside the scroll area and turn the wheel for it.
            let mut delta = ctx.input_mut(|i| std::mem::take(&mut i.smooth_scroll_delta));
            if wrap {
                delta.x = 0.0;
            }
            let furthest = (area.content_size - area.inner_rect.size()).max(Vec2::ZERO);
            let offset = (area.state.offset - delta).clamp(Vec2::ZERO, furthest);
            if offset != area.state.offset {
                area.state.offset = offset;
                area.state.store(&ctx, area.id);
                ctx.request_repaint();
            }
        }
        let output = area.inner;
        if let Some((numbers, column)) = &column {
            let rows = area.inner_rect.y_range();
            paint_line_numbers(ui, &output.galley, output.galley_pos, column.rect, rows, numbers, &opts.font);
        }

        let response = output.response.response;
        let right_click = response.hovered()
            && ctx.input(|i| i.pointer.button_pressed(egui::PointerButton::Secondary));
        if right_click {
            // egui moves the cursor on any mouse button; a right-click must keep the
            // selection so the context menu can cut or copy it.
            self.store_selection(&ctx, selection_before);
            self.last_selection = selection_before;
        } else if response.has_focus() {
            if let Some(selection) = self.stored_selection(&ctx) {
                self.last_selection = selection;
            }
        }
        if let Some((_, column)) = &column {
            self.point_at_line_numbers(&ctx, column, &output.galley, output.galley_pos, selection_before);
        }
        ShowOutput {
            changed: response.changed(),
            response,
        }
    }

    /// The mouse on the line numbers: a press puts the cursor at the start of that
    /// line and a drag selects from there, as in the margin of the text before there
    /// were numbers. The keyboard stays with the text.
    fn point_at_line_numbers(
        &mut self,
        ctx: &Context,
        column: &Response,
        galley: &Galley,
        origin: Pos2,
        before: (usize, usize),
    ) {
        let (pos, pressed, down, shift, clicked) = ctx.input(|i| {
            let p = &i.pointer;
            (p.interact_pos(), p.primary_pressed(), p.primary_down(), i.modifiers.shift, p.any_click())
        });
        let held = column.is_pointer_button_down_on();
        if !held && !column.drag_stopped() && !(clicked && column.contains_pointer()) {
            return;
        }
        let mut selection = before;
        if let (true, true, false, Some(pos)) = (held, down, self.composing, pos) {
            // Over the numbers it is the start of the row; dragged out over the text,
            // the character there.
            let x = if pos.x < column.rect.right() { 0.0 } else { pos.x - origin.x };
            let cursor = galley.cursor_from_pos(Vec2::new(x, pos.y - origin.y)).index.0;
            // While held, the anchor is the one this put there on the press.
            let anchor = if pressed && !shift { cursor } else { before.0 };
            selection = (anchor, cursor);
        }
        // egui takes a click outside the text for leaving it, and an unfocused
        // `TextEdit` forgets its selection.
        self.store_selection(ctx, selection);
        self.last_selection = selection;
        ctx.memory_mut(|m| m.request_focus(self.id));
        if selection != before {
            self.reveal_cursor = true;
            ctx.request_repaint();
        }
    }
}

fn layout_job(text: &str, opts: &ShowOptions, wrap_width: f32) -> LayoutJob {
    let mut job = LayoutJob::default();
    job.wrap.max_width = wrap_width;
    job.keep_trailing_whitespace = true;
    let base = TextFormat {
        font_id: opts.font.clone(),
        color: opts.text_color,
        line_height: Some(opts.font.size * crate::fonts::EDITOR_LINE_HEIGHT),
        ..Default::default()
    };
    // Worked out from this very text, so unlike the matches never out of step with it.
    let colored: Vec<(Range<usize>, Color32)> = match opts.syntax {
        Some((language, colors)) => language
            .spans(text)
            .into_iter()
            .map(|span| (span.range, colors.of(span.kind)))
            .collect(),
        None => Vec::new(),
    };
    let mut colored = colored.as_slice();
    // Matches may be one frame behind the text while typing; never slice with them then.
    let valid = !opts.highlights.is_empty()
        && opts.highlights.iter().all(|m| {
            m.bytes.end <= text.len()
                && text.is_char_boundary(m.bytes.start)
                && text.is_char_boundary(m.bytes.end)
        });
    if !valid {
        append_colored(&mut job, text, 0..text.len(), &base, &mut colored);
        return job;
    }
    let mut last = 0;
    for (i, m) in opts.highlights.iter().enumerate() {
        if m.bytes.start < last || m.bytes.is_empty() {
            continue;
        }
        if m.bytes.start > last {
            append_colored(&mut job, text, last..m.bytes.start, &base, &mut colored);
        }
        // A match keeps the plain text color, which is readable on its background.
        let mut format = base.clone();
        let excluded = opts.excluded.get(i).copied().unwrap_or(false);
        format.background = if Some(i) == opts.current {
            opts.current_bg
        } else if excluded {
            Color32::TRANSPARENT
        } else {
            opts.match_bg
        };
        if excluded {
            format.strikethrough = Stroke::new(1.5, opts.text_color);
        }
        job.append(&text[m.bytes.clone()], 0.0, format);
        last = m.bytes.end;
    }
    if last < text.len() || text.is_empty() {
        append_colored(&mut job, text, last..text.len(), &base, &mut colored);
    }
    job
}

/// Appends `text[range]` in the colors of `colored` (ascending, not overlapping),
/// dropping the ones used up so that the next call goes on from there.
fn append_colored(
    job: &mut LayoutJob,
    text: &str,
    range: Range<usize>,
    base: &TextFormat,
    colored: &mut &[(Range<usize>, Color32)],
) {
    let mut at = range.start;
    while let Some(((span, color), rest)) = colored.split_first() {
        if span.start >= range.end {
            break;
        }
        let (from, to) = (span.start.max(at), span.end.min(range.end));
        if from < to {
            if from > at {
                job.append(&text[at..from], 0.0, base.clone());
            }
            let format = TextFormat {
                color: *color,
                ..base.clone()
            };
            job.append(&text[from..to], 0.0, format);
            at = to;
        }
        if span.end > range.end {
            break; // The rest of it comes after a search match.
        }
        *colored = rest;
    }
    if at < range.end || range.is_empty() {
        job.append(&text[at..range.end], 0.0, base.clone());
    }
}

/// Longest replacement preview shown, in characters.
const HINT_CHARS: usize = 120;

/// Shows what the highlighted match becomes in a small box under it (above it at
/// the bottom of the view), like IntelliJ's replacement hint.
fn paint_hint(ui: &Ui, galley: &Galley, origin: Pos2, at: usize, replacement: &str, opts: &ShowOptions) {
    let row = galley
        .pos_from_cursor(egui::text::CCursor::new(at))
        .translate(origin.to_vec2());
    let clip = ui.clip_rect();
    if row.bottom() < clip.top() || row.top() > clip.bottom() {
        return;
    }
    let mut shown: String = replacement
        .chars()
        .take(HINT_CHARS)
        .map(|c| match c {
            '\n' => '↵',
            '\t' => '→',
            c => c,
        })
        .collect();
    if replacement.chars().nth(HINT_CHARS).is_some() {
        shown.push('…');
    }
    let (shown, color) = if shown.is_empty() {
        // A replacement was written but comes out empty here (e.g. `$2` of a group
        // that took no part).
        ("(빈 문자열로 바뀜)".to_owned(), opts.text_color.gamma_multiply(0.6))
    } else {
        (shown, opts.text_color)
    };
    let font = egui::FontId::new(opts.font.size * 0.9, opts.font.family.clone());
    let painter = ui.painter();
    let text = painter.layout_no_wrap(shown, font, color);
    let pad = Vec2::new(6.0, 3.0);
    let size = text.size() + pad * 2.0;
    let mut min = Pos2::new(row.left(), row.bottom() + 2.0);
    if min.y + size.y > clip.bottom() {
        min.y = row.top() - 2.0 - size.y;
    }
    let rect = egui::Rect::from_min_size(min, size);
    painter.rect(rect, 4.0, opts.hint_bg, Stroke::new(1.0, opts.hint_border), StrokeKind::Inside);
    painter.galley(rect.min + pad, text, color);
}

/// The lines of `galley` that are on screen and the number each has: (one-based
/// line, top of its first row). A line wrapped over several rows has one number.
fn visible_line_numbers(galley: &Galley, origin: Pos2, top: f32, bottom: f32) -> Vec<(usize, f32)> {
    let mut visible = Vec::new();
    let mut line = 1;
    let mut starts_line = true;
    for row in &galley.rows {
        let rect = row.rect().translate(origin.to_vec2());
        if rect.top() > bottom {
            break;
        }
        if starts_line && rect.bottom() >= top {
            visible.push((line, rect.top()));
        }
        starts_line = row.ends_with_newline;
        line += usize::from(starts_line);
    }
    visible
}

/// Paints the `column` of line numbers: the numbers of the lines whose rows are in
/// view, which is `rows` high (the scroll area without its horizontal scroll bar).
fn paint_line_numbers(
    ui: &Ui,
    galley: &Galley,
    origin: Pos2,
    column: Rect,
    rows: Rangef,
    numbers: &LineNumbers,
    font: &FontId,
) {
    let painter = ui.painter();
    painter.rect_filled(column, 0.0, numbers.background);
    painter.vline(column.right() - 0.5, column.y_range(), Stroke::new(1.0, numbers.border));
    let painter = ui.painter_at(Rect::from_x_y_ranges(column.x_range(), rows));
    for (line, top) in visible_line_numbers(galley, origin, rows.min, rows.max) {
        let color = if line == numbers.current_line { numbers.current_color } else { numbers.color };
        // Laid out like the text, so that the digits sit on the line's baseline.
        let format = TextFormat {
            font_id: font.clone(),
            color,
            line_height: Some(font.size * crate::fonts::EDITOR_LINE_HEIGHT),
            ..Default::default()
        };
        let number = ui.fonts_mut(|f| f.layout_job(LayoutJob::single_section(line.to_string(), format)));
        let x = column.right() - LINE_NUMBER_PAD - number.size().x;
        painter.galley(Pos2::new(x, top), number, color);
    }
}

/// Marks the invisible characters at character indices `marks` (ascending) that are
/// on screen: a box around those that take up space, and a bar with a small
/// triangle on top where a zero-width one sits.
fn paint_marks(ui: &Ui, galley: &Galley, origin: Pos2, marks: &[usize], color: Color32) {
    if marks.is_empty() {
        return;
    }
    let clip = ui.clip_rect();
    let painter = ui.painter();
    let stroke = Stroke::new(1.5, color);
    let mut next = 0; // Index into `marks`.
    let mut row_start = 0; // Character index of the row's first character.
    for row in &galley.rows {
        let row_end = row_start + row.char_count_including_newline().0;
        let row_rect = row.rect().translate(origin.to_vec2());
        if row_rect.top() > clip.bottom() || next >= marks.len() {
            break;
        }
        if row_rect.bottom() < clip.top() {
            next += marks[next..].partition_point(|&m| m < row_end);
        } else {
            while next < marks.len() && marks[next] < row_end {
                if let Some(glyph) = row.glyphs.get(marks[next] - row_start) {
                    let r = glyph.logical_rect().translate(row.pos.to_vec2() + origin.to_vec2());
                    if r.width() >= 3.0 {
                        painter.rect(r.shrink(1.0), 2.0, color.gamma_multiply(0.18), stroke, StrokeKind::Inside);
                    } else {
                        let x = r.left();
                        painter.line_segment([Pos2::new(x, r.top() + 2.0), Pos2::new(x, r.bottom() - 2.0)], stroke);
                        let top = r.top() + 1.0;
                        painter.add(egui::Shape::convex_polygon(
                            vec![Pos2::new(x - 4.0, top), Pos2::new(x + 4.0, top), Pos2::new(x, top + 5.0)],
                            color,
                            Stroke::NONE,
                        ));
                    }
                }
                next += 1;
            }
        }
        row_start = row_end;
    }
}

/// Deletes up to `count` characters starting at character index `at`, stopping at a
/// line break (overwrite mode never joins lines). Returns true if anything was removed.
fn delete_forward_in_line(text: &mut String, at: usize, count: usize) -> bool {
    let Some((start, _)) = text.char_indices().nth(at) else {
        return false; // At the very end: nothing to overwrite.
    };
    let mut end = start;
    for (taken, (i, c)) in text[start..].char_indices().enumerate() {
        if taken == count || c == '\n' {
            break;
        }
        end = start + i + c.len_utf8();
    }
    if end > start {
        text.replace_range(start..end, "");
        true
    } else {
        false
    }
}

/// Character index → byte index (clamped to the end).
pub fn byte_index(text: &str, char_index: usize) -> usize {
    text.char_indices().nth(char_index).map_or(text.len(), |(b, _)| b)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn overwrite_stays_in_line() {
        let mut s = "abc\ndef".to_owned();
        assert!(delete_forward_in_line(&mut s, 1, 5));
        assert_eq!(s, "a\ndef");
        let mut s = "가나다".to_owned();
        assert!(delete_forward_in_line(&mut s, 0, 1));
        assert_eq!(s, "나다");
        let mut s = "ab".to_owned();
        assert!(!delete_forward_in_line(&mut s, 2, 1));
        let mut s = "a\nb".to_owned();
        assert!(!delete_forward_in_line(&mut s, 1, 1));
    }

    #[test]
    fn byte_indices() {
        assert_eq!(byte_index("가a", 1), 3);
        assert_eq!(byte_index("가a", 5), 4);
    }

    const FG: Color32 = Color32::from_rgb(1, 2, 3);
    const SYNTAX: SyntaxColors = crate::theme::LIGHT.syntax;

    /// With `dockerfile`: colored as a Dockerfile.
    fn options(dockerfile: Option<SyntaxColors>, highlights: &[Match]) -> ShowOptions<'_> {
        ShowOptions {
            font: FontId::monospace(14.0),
            wrap: true,
            text_color: FG,
            highlights,
            current: None,
            match_bg: Color32::YELLOW,
            current_bg: Color32::RED,
            excluded: &[],
            hint: None,
            hint_bg: Color32::BLACK,
            hint_border: Color32::BLACK,
            marks: &[],
            mark_color: Color32::BLACK,
            syntax: dockerfile.map(|colors| (Language::Dockerfile, colors)),
            line_numbers: None,
        }
    }

    /// The job's pieces as (text, text color).
    fn pieces(job: &LayoutJob) -> Vec<(&str, Color32)> {
        job.sections
            .iter()
            .map(|s| (&job.text[s.byte_range.start.0..s.byte_range.end.0], s.format.color))
            .collect()
    }

    fn match_at(bytes: Range<usize>) -> Match {
        Match {
            chars: bytes.clone(),
            bytes,
            searched_from: 0,
        }
    }

    #[test]
    fn dockerfile_comments_are_faint() {
        let text = "# 주석\nFROM a\n";
        let job = layout_job(text, &options(Some(SYNTAX), &[]), 100.0);
        assert_eq!(job.text, text);
        assert_eq!(
            pieces(&job),
            [("# 주석", SYNTAX.comment), ("\n", FG), ("FROM", SYNTAX.keyword), (" a\n", FG)]
        );
    }

    #[test]
    fn rust_is_colored() {
        let text = "// 주석\nfn 함수() -> u8 { 1 }";
        let opts = ShowOptions {
            syntax: Some((Language::Rust, SYNTAX)),
            ..options(None, &[])
        };
        let job = layout_job(text, &opts, 100.0);
        assert_eq!(job.text, text);
        assert_eq!(
            pieces(&job),
            [
                ("// 주석", SYNTAX.comment),
                ("\n", FG),
                ("fn", SYNTAX.keyword),
                (" ", FG),
                ("함수", SYNTAX.function),
                ("() -> ", FG),
                ("u8", SYNTAX.type_name),
                (" { ", FG),
                ("1", SYNTAX.number),
                (" }", FG),
            ]
        );
    }

    #[test]
    fn other_documents_stay_plain() {
        let text = "# 제목\nFROM a";
        assert_eq!(pieces(&layout_job(text, &options(None, &[]), 100.0)), [(text, FG)]);
        // An empty document still needs a section for its row.
        assert_eq!(pieces(&layout_job("", &options(Some(SYNTAX), &[]), 100.0)), [("", FG)]);
    }

    #[test]
    fn a_match_inside_colored_text_splits_it() {
        // "주석" in the comment, and all of "FROM" plus the space after it.
        let text = "# 주석 끝\nFROM a";
        let found = [match_at(2..8), match_at(13..18)];
        let job = layout_job(text, &options(Some(SYNTAX), &found), 100.0);
        assert_eq!(job.text, text);
        assert_eq!(
            pieces(&job),
            [
                ("# ", SYNTAX.comment),
                ("주석", FG),
                (" 끝", SYNTAX.comment),
                ("\n", FG),
                ("FROM ", FG),
                ("a", FG),
            ]
        );
        assert_eq!(job.sections[1].format.background, Color32::YELLOW);
    }

    /// Colors and search matches cut the text up differently; it must stay whole
    /// wherever they fall, also with matches out of step with the text.
    #[test]
    fn colors_and_matches_never_lose_text() {
        let text = "# 주석 $A\nFROM --x=\"가 $B\" a AS 나\nRUN <<E\n본문\nE\nCMD [\"다\"]\n";
        let bounds: Vec<usize> = text.char_indices().map(|(i, _)| i).chain([text.len()]).collect();
        let mut seed = 0x2545_F491_4F6C_DD1D_u64;
        let mut next = move || {
            seed ^= seed << 13;
            seed ^= seed >> 7;
            seed ^= seed << 17;
            seed as usize
        };
        for _ in 0..5_000 {
            let mut cuts: Vec<usize> = (0..next() % 8).map(|_| bounds[next() % bounds.len()]).collect();
            cuts.sort_unstable();
            let found: Vec<Match> = cuts.as_chunks::<2>().0.iter().map(|&[a, b]| match_at(a..b)).collect();
            let job = layout_job(text, &options(Some(SYNTAX), &found), 100.0);
            assert_eq!(job.text, text, "{found:?}");
        }
    }

    /// Runs one frame of a 400×300 window that shows only the text area, without a
    /// real window or real input. Returns where the text is on screen.
    fn frame(ctx: &Context, editor: &mut Editor, text: &mut String, wrap: bool, events: Vec<Event>) -> egui::Rect {
        let opts = ShowOptions {
            wrap,
            ..options(None, &[])
        };
        frame_with(ctx, editor, text, &opts, events)
    }

    fn frame_with(ctx: &Context, editor: &mut Editor, text: &mut String, opts: &ShowOptions, events: Vec<Event>) -> egui::Rect {
        let input = egui::RawInput {
            screen_rect: Some(egui::Rect::from_min_size(Pos2::ZERO, Vec2::new(400.0, 300.0))),
            time: Some(ctx.input(|i| i.time) + 1.0 / 60.0),
            events,
            ..Default::default()
        };
        let mut rect = egui::Rect::NOTHING;
        ctx.run_ui(input, |ui| rect = editor.show(ui, text, opts).response.rect)
            .drop_without_applying_deltas();
        rect
    }

    fn numbered(line_count: usize) -> Option<LineNumbers> {
        Some(LineNumbers {
            line_count,
            current_line: 1,
            color: Color32::GRAY,
            current_color: Color32::BLACK,
            background: Color32::WHITE,
            border: Color32::GRAY,
        })
    }

    #[test]
    fn line_numbers_take_a_column_left_of_the_text() {
        let long_lines: String = (1..=300).map(|n| format!("{n} {}\n", "word ".repeat(60))).collect();
        for wrap in [true, false] {
            let ctx = Context::default();
            let mut editor = Editor::new();
            let mut text = long_lines.clone();
            let plain = frame(&ctx, &mut editor, &mut text, wrap, vec![]);
            let opts = ShowOptions {
                wrap,
                line_numbers: numbered(301),
                ..options(None, &[])
            };
            let with_numbers = frame_with(&ctx, &mut editor, &mut text, &opts, vec![]);
            let column = with_numbers.left() - plain.left();
            assert!((30.0..80.0).contains(&column), "wrap {wrap}: {column}");
            if wrap {
                // The text gives up the room: it still ends at the window's edge.
                assert_eq!(with_numbers.right(), plain.right());
            } else {
                // Long lines keep their length and scroll.
                assert_eq!(with_numbers.width(), plain.width());
            }
            // More digits, a wider column; fewer than three take the room of three.
            let width = |line_count: usize| {
                let opts = ShowOptions {
                    wrap,
                    line_numbers: numbered(line_count),
                    ..options(None, &[])
                };
                frame_with(&ctx, &mut Editor::new(), &mut text.clone(), &opts, vec![]).left()
            };
            assert_eq!(width(1), width(999));
            assert!(width(1000) > width(999));
            assert!(width(100_000) > width(1000));
        }
    }

    #[test]
    fn a_wrapped_line_has_one_number() {
        let text = format!("{}\nsecond\n\nfourth\n", "word ".repeat(100));
        let ctx = Context::default();
        let mut galley = None;
        ctx.run_ui(egui::RawInput::default(), |ui| {
            let job = layout_job(&text, &options(None, &[]), 200.0);
            galley = Some(ui.fonts_mut(|f| f.layout_job(job)));
        })
        .drop_without_applying_deltas();
        let galley = galley.unwrap();
        assert!(galley.rows.len() > 8, "{}", galley.rows.len());
        let all = visible_line_numbers(&galley, Pos2::ZERO, f32::NEG_INFINITY, f32::INFINITY);
        // The empty line has a number, and so has the empty end after the last break.
        assert_eq!(all.iter().map(|&(line, _)| line).collect::<Vec<_>>(), [1, 2, 3, 4, 5]);
        assert!(all.windows(2).all(|pair| pair[0].1 < pair[1].1));
        assert_eq!(all[0].1, 0.0);
        assert_eq!(all[4].1, galley.rows.last().unwrap().pos.y);
        // Scrolled: only the lines in view, where they are on screen.
        let moved = Pos2::new(0.0, -50.0);
        let (second, third) = (all[1].1 - 50.0, all[2].1 - 50.0);
        let seen = visible_line_numbers(&galley, moved, second + 1.0, third + 1.0);
        assert_eq!(seen, [(2, second), (3, third)]);
        // A line whose first row is above the view keeps its number (cut off).
        let seen = visible_line_numbers(&galley, Pos2::ZERO, 1.0, 2.0);
        assert_eq!(seen, [(1, 0.0)]);
    }

    /// A focused text area with line numbers and the cursor at the start, in a 400×300
    /// window, and where the text is on screen.
    fn numbered_editor(text: &mut String, wrap: bool) -> (Context, Editor, ShowOptions<'static>, egui::Rect) {
        let ctx = Context::default();
        let mut editor = Editor::new();
        let opts = ShowOptions {
            wrap,
            line_numbers: numbered(text.lines().count()),
            ..options(None, &[])
        };
        ctx.memory_mut(|m| m.request_focus(editor.id));
        editor.store_selection(&ctx, (0, 0));
        let rect = settled(&ctx, &mut editor, text, &opts, vec![]);
        assert!(ctx.memory(|m| m.has_focus(editor.id)));
        (ctx, editor, opts, rect)
    }

    /// The frame with `events` and then as many as an animated scroll takes.
    fn settled(ctx: &Context, editor: &mut Editor, text: &mut String, opts: &ShowOptions, events: Vec<Event>) -> egui::Rect {
        frame_with(ctx, editor, text, opts, events);
        for _ in 0..60 {
            frame_with(ctx, editor, text, opts, vec![]);
        }
        frame_with(ctx, editor, text, opts, vec![])
    }

    fn key(key: egui::Key) -> Vec<Event> {
        [true, false]
            .map(|pressed| Event::Key {
                key,
                physical_key: None,
                pressed,
                repeat: false,
                modifiers: egui::Modifiers::NONE,
            })
            .to_vec()
    }

    fn button(pos: Pos2, pressed: bool) -> Event {
        Event::PointerButton {
            pos,
            button: egui::PointerButton::Primary,
            pressed,
            modifiers: egui::Modifiers::NONE,
        }
    }

    /// Where the text cursor is drawn: left of the cursor's character.
    fn cursor_x(ctx: &Context, editor: &Editor, text_rect: egui::Rect, column: usize) -> f32 {
        assert_eq!(editor.cursor(ctx), column);
        let advance = ctx.fonts_mut(|f| f.glyph_width(&FontId::monospace(14.0), 'a'));
        text_rect.left() + f32::from(TEXT_MARGIN.left) + column as f32 * advance
    }

    /// The numbers stand beside what scrolls: on a long line that is not wrapped, the
    /// cursor coming back to the left must not end up behind them. The view follows the
    /// cursor exactly as it does at the window's edge without the numbers.
    #[test]
    fn the_cursor_is_never_behind_the_line_numbers() {
        // How far the view is scrolled sideways after each key.
        let walk = |numbers: bool| -> Vec<f32> {
            let mut text = format!("{}\nshort\n", "abcdefghij".repeat(60));
            let (ctx, mut editor, opts, _) = numbered_editor(&mut text, false);
            let opts = ShowOptions {
                line_numbers: opts.line_numbers.filter(|_| numbers),
                ..opts
            };
            let start = settled(&ctx, &mut editor, &mut text, &opts, vec![]);
            // Where the text area begins: the window's edge, or where the column ends.
            let edge = start.left();
            assert_eq!(edge > 30.0, numbers);
            assert!(cursor_x(&ctx, &editor, start, 0) > edge);
            let mut scrolled = Vec::new();
            let mut press = |pressed: egui::Key, column: usize| {
                let seen = settled(&ctx, &mut editor, &mut text, &opts, key(pressed));
                let x = cursor_x(&ctx, &editor, seen, column);
                assert!(x >= edge && x <= 400.0, "{pressed:?} to {column}: {x} is not in {edge}..400");
                scrolled.push(edge - seen.left());
            };
            press(egui::Key::End, 600);
            for back in 1..=80 {
                press(egui::Key::ArrowLeft, 600 - back);
            }
            press(egui::Key::Home, 0);
            press(egui::Key::End, 600);
            press(egui::Key::Home, 0);
            scrolled
        };
        let (with_numbers, plain) = (walk(true), walk(false));
        assert!(with_numbers[0] > 1000.0 && with_numbers[80] < with_numbers[0], "{with_numbers:?}");
        // (egui stops a point short of the very start, with or without the numbers.)
        assert!(with_numbers[83] < 2.0, "{with_numbers:?}");
        // Once the cursor has reached the left edge, and back at the start of the line.
        assert_eq!(with_numbers[70..=81], plain[70..=81]);
        assert_eq!(with_numbers[83], plain[83]);
    }

    /// A press on a line's number is a press at the start of that line, and what is
    /// typed next goes there.
    #[test]
    fn the_line_numbers_take_the_mouse_for_the_text() {
        let mut text = "fn main() {}\nlet x = 1;\nthird\n".to_owned();
        let (ctx, mut editor, opts, rect) = numbered_editor(&mut text, true);
        let line_height = 14.0 * crate::fonts::EDITOR_LINE_HEIGHT;
        let number = |line: f32| Pos2::new(15.0, rect.top() + f32::from(TEXT_MARGIN.top) + line_height * (line - 0.5));
        assert!(number(1.0).x < rect.left());

        frame_with(&ctx, &mut editor, &mut text, &opts, vec![Event::PointerMoved(number(2.0))]);
        frame_with(&ctx, &mut editor, &mut text, &opts, vec![button(number(2.0), true)]);
        frame_with(&ctx, &mut editor, &mut text, &opts, vec![button(number(2.0), false)]);
        frame_with(&ctx, &mut editor, &mut text, &opts, vec![]);
        assert!(ctx.memory(|m| m.has_focus(editor.id)));
        assert_eq!(editor.selection(&ctx), (13, 13));
        // The numbers never have the keyboard themselves: with the text unfocused, the
        // Tab key goes straight to it.
        ctx.memory_mut(|m| m.surrender_focus(editor.id));
        frame_with(&ctx, &mut editor, &mut text, &opts, key(egui::Key::Tab));
        frame_with(&ctx, &mut editor, &mut text, &opts, vec![]);
        assert!(ctx.memory(|m| m.has_focus(editor.id)), "{:?}", ctx.memory(|m| m.focused()));
        frame_with(&ctx, &mut editor, &mut text, &opts, vec![Event::Text("Z".to_owned())]);
        assert_eq!(text, "fn main() {}\nZlet x = 1;\nthird\n");

        // Dragged down the numbers: whole lines.
        frame_with(&ctx, &mut editor, &mut text, &opts, vec![Event::PointerMoved(number(1.0))]);
        frame_with(&ctx, &mut editor, &mut text, &opts, vec![button(number(1.0), true)]);
        frame_with(&ctx, &mut editor, &mut text, &opts, vec![Event::PointerMoved(number(3.0))]);
        frame_with(&ctx, &mut editor, &mut text, &opts, vec![]);
        assert_eq!(editor.selection(&ctx), (0, 25));
        // And on over the text: up to the character there.
        let in_text = Pos2::new(rect.left() + 200.0, number(2.0).y);
        frame_with(&ctx, &mut editor, &mut text, &opts, vec![Event::PointerMoved(in_text)]);
        frame_with(&ctx, &mut editor, &mut text, &opts, vec![button(in_text, false)]);
        frame_with(&ctx, &mut editor, &mut text, &opts, vec![]);
        assert_eq!(editor.selection(&ctx), (0, 24));
        assert!(ctx.memory(|m| m.has_focus(editor.id)));
        frame_with(&ctx, &mut editor, &mut text, &opts, vec![Event::Text("Q".to_owned())]);
        assert_eq!(text, "Q\nthird\n");
    }

    #[test]
    fn the_wheel_over_the_line_numbers_scrolls_the_text() {
        let mut text: String = (1..=300).map(|n| format!("line {n}\n")).collect();
        let (ctx, mut editor, opts, start) = numbered_editor(&mut text, true);
        let over_numbers = Pos2::new(15.0, 150.0);
        assert!(over_numbers.x < start.left());
        frame_with(&ctx, &mut editor, &mut text, &opts, vec![Event::PointerMoved(over_numbers)]);
        let scrolled = settled(&ctx, &mut editor, &mut text, &opts, vec![wheel(Vec2::new(0.0, -200.0))]);
        assert!((scrolled.top() - (start.top() - 200.0)).abs() < 1.0, "{scrolled:?}");
        assert_eq!(scrolled.left(), start.left());
    }

    /// The same once the wheel has been turned by `delta` and its smoothing has run out.
    fn after_wheel(ctx: &Context, editor: &mut Editor, text: &mut String, wrap: bool, delta: Vec2) -> egui::Rect {
        frame(ctx, editor, text, wrap, vec![wheel(delta)]);
        for _ in 0..60 {
            frame(ctx, editor, text, wrap, vec![]);
        }
        frame(ctx, editor, text, wrap, vec![])
    }

    fn wheel(delta: Vec2) -> Event {
        Event::MouseWheel {
            unit: egui::MouseWheelUnit::Point,
            delta,
            phase: egui::TouchPhase::Move,
            modifiers: egui::Modifiers::NONE,
        }
    }

    /// Presses the mouse button in the text and drags far enough to be selecting.
    fn start_drag(ctx: &Context, editor: &mut Editor, text: &mut String, wrap: bool) {
        let press = Pos2::new(100.0, 50.0);
        frame(ctx, editor, text, wrap, vec![]);
        frame(ctx, editor, text, wrap, vec![Event::PointerMoved(press)]);
        let pressed = Event::PointerButton {
            pos: press,
            button: egui::PointerButton::Primary,
            pressed: true,
            modifiers: egui::Modifiers::NONE,
        };
        frame(ctx, editor, text, wrap, vec![pressed]);
        frame(ctx, editor, text, wrap, vec![Event::PointerMoved(Pos2::new(100.0, 120.0))]);
        frame(ctx, editor, text, wrap, vec![]);
        assert_eq!(ctx.dragged_id(), Some(editor.id));
    }

    /// Turns the wheel by `notches` with Ctrl held and runs the frames egui spreads it over.
    fn ctrl_wheel(ctx: &Context, editor: &mut Editor, notches: f32) {
        for n in 0..40 {
            let events = if n == 0 {
                vec![Event::MouseWheel {
                    unit: egui::MouseWheelUnit::Line,
                    delta: Vec2::new(0.0, notches),
                    phase: egui::TouchPhase::Move,
                    modifiers: egui::Modifiers::CTRL,
                }]
            } else {
                vec![]
            };
            let input = egui::RawInput {
                time: Some(ctx.input(|i| i.time) + 1.0 / 60.0),
                events,
                ..Default::default()
            };
            ctx.run_ui(input, |ui| editor.zoom_by_factor(ui.input(|i| i.zoom_delta())))
                .drop_without_applying_deltas();
        }
    }

    #[test]
    fn a_notch_of_ctrl_wheel_is_one_zoom_step() {
        let ctx = Context::default();
        let mut editor = Editor::new();
        ctrl_wheel(&ctx, &mut editor, 1.0);
        assert_eq!(editor.zoom, 110);
        ctrl_wheel(&ctx, &mut editor, 1.0);
        assert_eq!(editor.zoom, 120);
        ctrl_wheel(&ctx, &mut editor, -3.0);
        assert_eq!(editor.zoom, 90);
        for _ in 0..20 {
            ctrl_wheel(&ctx, &mut editor, -1.0);
        }
        assert_eq!(editor.zoom, ZOOM_MIN);
        ctrl_wheel(&ctx, &mut editor, 1.0);
        assert_eq!(editor.zoom, ZOOM_MIN + ZOOM_STEP);
        // No factor, or nonsense, changes nothing.
        for factor in [1.0, 0.0, -2.0, f32::NAN, f32::INFINITY] {
            editor.zoom_by_factor(factor);
        }
        assert_eq!(editor.zoom, ZOOM_MIN + ZOOM_STEP);
    }

    #[test]
    fn wheel_scrolls_while_dragging_a_selection() {
        let ctx = Context::default();
        let mut editor = Editor::new();
        let mut text: String = (1..=300).map(|n| format!("줄 {n}\n")).collect();
        start_drag(&ctx, &mut editor, &mut text, true);
        let top = frame(&ctx, &mut editor, &mut text, true, vec![]).top();
        let (anchor, end) = editor.stored_selection(&ctx).unwrap();
        assert!(end > anchor);

        // Down: the text moves up, and the selection grows to what is now under the pointer.
        let down = after_wheel(&ctx, &mut editor, &mut text, true, Vec2::new(0.0, -200.0)).top();
        assert!(down < top - 150.0, "{top} -> {down}");
        let (anchor_down, end_down) = editor.stored_selection(&ctx).unwrap();
        assert_eq!(anchor_down, anchor);
        assert!(end_down > end, "{end} -> {end_down}");

        // And back up, but never past the start.
        let up = after_wheel(&ctx, &mut editor, &mut text, true, Vec2::new(0.0, 5000.0)).top();
        assert_eq!(up, top);
        assert_eq!(editor.stored_selection(&ctx).unwrap(), (anchor, end));
    }

    #[test]
    fn wheel_scrolls_sideways_while_dragging_only_without_wrapping() {
        let long_lines: String = (1..=300).map(|n| format!("{n} {}\n", "가나다라 ".repeat(60))).collect();
        for (wrap, moves) in [(false, true), (true, false)] {
            let ctx = Context::default();
            let mut editor = Editor::new();
            let mut text = long_lines.clone();
            start_drag(&ctx, &mut editor, &mut text, wrap);
            let before = frame(&ctx, &mut editor, &mut text, wrap, vec![]).left();
            let after = after_wheel(&ctx, &mut editor, &mut text, wrap, Vec2::new(-200.0, 0.0)).left();
            assert_eq!(after < before - 150.0, moves, "wrap {wrap}: {before} -> {after}");
        }
    }

    #[test]
    fn matches_a_frame_behind_keep_the_colors() {
        let text = "# 주석";
        let stale = [match_at(50..60)];
        let job = layout_job(text, &options(Some(SYNTAX), &stale), 100.0);
        assert_eq!(pieces(&job), [(text, SYNTAX.comment)]);
    }
}
