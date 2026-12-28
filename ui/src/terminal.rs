//! A terminal pane: a local PTY running the CLI, parsed by alacritty_terminal and painted cell by
//! cell. The painting follows Firkit's.
use crate::commands::{Copy, DeleteToStart, Interrupt, Nothing, Paste};
use crate::keys;
use alacritty_terminal::event::{Event, EventListener};
use alacritty_terminal::grid::{Dimensions, Scroll};
use alacritty_terminal::index::{Column, Line, Point as GridPoint, Side};
use alacritty_terminal::selection::{Selection, SelectionType};
use alacritty_terminal::term::cell::Flags;
use alacritty_terminal::term::color::Colors;
use alacritty_terminal::term::test::TermSize;
use alacritty_terminal::term::{Config, Term, TermMode};
use alacritty_terminal::vte::ansi::{Color, CursorShape, NamedColor, Processor};
use futures::channel::mpsc::{unbounded, UnboundedReceiver};
use futures::{FutureExt, StreamExt};
use gpui::prelude::*;
use gpui::*;
use portable_pty::{ChildKiller, CommandBuilder, MasterPty, PtySize, native_pty_system};
use std::cell::Cell;
use std::io::{Read, Write};
use std::rc::Rc;
use std::sync::{Arc, Mutex};

// A small history keeps each open session's memory low.
const HISTORY_LINES: usize = 2000;
const FONT_SIZE: f32 = 12.;
const LINE_HEIGHT: f32 = 1.3;
const PAD: f32 = 10.;
const BG: u32 = 0x16161a;
const FG: u32 = 0xe6e6ea;
const CURSOR: u32 = 0xd97757;
const SELECTION: u32 = 0x3a4a6b;
const ANSI: [u32; 16] = [
    0x1e1e24, 0xf2777a, 0x8fd18a, 0xf5c66d, 0x7aa2f7, 0xc58af9, 0x6fd0d6, 0xc8c8d0, 0x5c5c6a, 0xff8f8f, 0xa6e3a1, 0xf9d98b, 0x9cbcff, 0xd6a8ff, 0x8de4ea, 0xffffff,
];

type Writer = Arc<Mutex<Box<dyn Write + Send>>>;

fn write_all(w: &Writer, data: &[u8]) {
    if let Ok(mut w) = w.lock() {
        let _ = w.write_all(data).and_then(|_| w.flush());
    }
}

// Programs ask the terminal questions, such as the cursor position, and wait for the answer.
#[derive(Clone)]
struct Replies(Writer);

impl EventListener for Replies {
    fn send_event(&self, e: Event) {
        if let Event::PtyWrite(text) = e {
            write_all(&self.0, text.as_bytes());
        }
    }
}

fn term_font() -> Font {
    let mut f = font("Menlo");
    f.features = FontFeatures::disable_ligatures();
    f
}

fn rgb_of(c: u32) -> Hsla {
    Hsla::from(rgb(c))
}

/// One of the 256 colours of a terminal.
pub fn indexed(i: u8) -> u32 {
    match i {
        0..=15 => ANSI[i as usize],
        16..=231 => {
            let i = i - 16;
            let c = |v: u8| if v == 0 { 0 } else { 55 + v as u32 * 40 };
            (c(i / 36) << 16) | (c((i / 6) % 6) << 8) | c(i % 6)
        }
        _ => {
            let v = 8 + (i as u32 - 232) * 10;
            (v << 16) | (v << 8) | v
        }
    }
}

fn resolve(color: Color, colors: &Colors) -> u32 {
    let from = |o: Option<alacritty_terminal::vte::ansi::Rgb>, fallback: u32| o.map_or(fallback, |c| (c.r as u32) << 16 | (c.g as u32) << 8 | c.b as u32);
    match color {
        Color::Spec(c) => (c.r as u32) << 16 | (c.g as u32) << 8 | c.b as u32,
        Color::Indexed(i) => from(colors[i as usize], indexed(i)),
        Color::Named(n) => {
            let i = n as usize;
            match n {
                _ if i < 16 => from(colors[i], ANSI[i]),
                NamedColor::Foreground | NamedColor::BrightForeground | NamedColor::DimForeground => from(colors[256], FG),
                NamedColor::Background => from(colors[257], BG),
                NamedColor::Cursor => CURSOR,
                _ => {
                    let base = i.saturating_sub(NamedColor::DimBlack as usize) % 8;
                    from(colors[base], ANSI[base])
                }
            }
        }
    }
}

#[derive(Clone, Copy, Default)]
struct Geometry {
    origin: Point<Pixels>,
    cell: Size<Pixels>,
}

/// A started process, ready to attach to a view.
pub struct Pty {
    rx: UnboundedReceiver<Vec<u8>>,
    /// How the process ended, once `rx` has.
    code: Arc<Mutex<Option<u32>>>,
    writer: Writer,
    master: Box<dyn MasterPty + Send>,
    killer: Box<dyn ChildKiller + Send + Sync>,
    cols: u16,
    rows: u16,
}

pub struct TermView {
    term: Term<Replies>,
    parser: Processor,
    writer: Writer,
    master: Box<dyn MasterPty + Send>,
    killer: Box<dyn ChildKiller + Send + Sync>,
    pub focus: FocusHandle,
    size: (u16, u16),
    pub alive: bool,
    code: Option<u32>,
    /// Something came out of it, and something was typed.
    spoke: bool,
    typed: bool,
    geometry: Rc<Cell<Geometry>>,
    selecting: bool,
    scroll_px: f32,
    marked: String,
}

impl Drop for TermView {
    fn drop(&mut self) {
        let _ = self.killer.kill();
    }
}

impl TermView {
    pub fn spawn(argv: Vec<String>) -> anyhow::Result<Pty> {
        let (cols, rows) = (80u16, 24u16);
        let pair = native_pty_system().openpty(PtySize { rows, cols, pixel_width: 0, pixel_height: 0 })?;
        let mut cmd = CommandBuilder::new(&argv[0]);
        cmd.args(&argv[1..]);
        cmd.env("TERM", "xterm-256color");
        cmd.env("COLORTERM", "truecolor");
        if let Ok(home) = std::env::var("HOME") {
            cmd.cwd(home);
        }
        let mut child = pair.slave.spawn_command(cmd)?;
        drop(pair.slave);
        let killer = child.clone_killer();
        let mut reader = pair.master.try_clone_reader()?;
        let writer: Writer = Arc::new(Mutex::new(pair.master.take_writer()?));

        let (tx, rx) = unbounded::<Vec<u8>>();
        let code = Arc::new(Mutex::new(None));
        let ended = code.clone();
        std::thread::spawn(move || {
            let mut buf = vec![0u8; 16384];
            while let Ok(n) = reader.read(&mut buf) {
                if n == 0 || tx.unbounded_send(buf[..n].to_vec()).is_err() {
                    break;
                }
            }
            if let (Ok(status), Ok(mut code)) = (child.wait(), ended.lock()) {
                *code = Some(status.exit_code());
            }
        });
        Ok(Pty { rx, code, writer, master: pair.master, killer, cols, rows })
    }

    pub fn new(pty: Pty, cx: &mut Context<Self>) -> Self {
        let Pty { mut rx, code, writer, master, killer, cols, rows } = pty;
        cx.spawn(async move |this, cx| {
            while let Some(mut data) = rx.next().await {
                // Paint once for everything already waiting, not once per chunk.
                while let Some(Some(more)) = rx.next().now_or_never() {
                    data.extend(more);
                }
                if this.update(cx, |v, cx| v.feed(&data, cx)).is_err() {
                    return;
                }
            }
            let _ = this.update(cx, |v, cx| {
                v.alive = false;
                v.code = code.lock().ok().and_then(|c| *c);
                cx.notify();
            });
        })
        .detach();

        let config = Config { scrolling_history: HISTORY_LINES, ..Default::default() };
        let term = Term::new(config, &TermSize::new(cols as usize, rows as usize), Replies(writer.clone()));
        TermView {
            term,
            parser: Processor::new(),
            writer,
            master,
            killer,
            focus: cx.focus_handle().tab_stop(true),
            size: (cols, rows),
            alive: true,
            code: None,
            spoke: false,
            typed: false,
            geometry: Default::default(),
            selecting: false,
            scroll_px: 0.,
            marked: String::new(),
        }
    }

    /// Nothing has come out of it yet.
    pub fn is_silent(&self) -> bool {
        !self.spoke
    }

    /// What it said, if it ended by itself before anything was typed: then there was never a session.
    pub fn failure(&self) -> Option<String> {
        if self.alive || self.typed || self.code == Some(0) {
            return None;
        }
        let grid = self.term.grid();
        let all = Selection::new(SelectionType::Lines, GridPoint::new(grid.topmost_line(), Column(0)), Side::Left);
        let mut all = all;
        all.update(GridPoint::new(grid.bottommost_line(), grid.last_column()), Side::Right);
        let range = all.to_range(&self.term)?;
        let said = self.term.bounds_to_string(range.start, range.end).lines().map(str::trim_end).filter(|l| !l.is_empty()).collect::<Vec<_>>().join("\n");
        Some(if said.is_empty() { format!("It ended with exit code {}", self.code.unwrap_or(1)) } else { said })
    }

    fn feed(&mut self, data: &[u8], cx: &mut Context<Self>) {
        self.spoke = true;
        self.parser.advance(&mut self.term, data);
        cx.notify();
    }

    fn set_size(&mut self, cols: u16, rows: u16) {
        self.size = (cols, rows);
        self.term.resize(TermSize::new(cols as usize, rows as usize));
        let _ = self.master.resize(PtySize { rows, cols, pixel_width: 0, pixel_height: 0 });
    }

    fn send(&mut self, data: &[u8]) {
        self.typed = true;
        self.term.selection = None;
        self.term.scroll_display(Scroll::Bottom);
        write_all(&self.writer, data);
    }

    fn key_down(&mut self, e: &KeyDownEvent, _: &mut Window, cx: &mut Context<Self>) {
        let ks = &e.keystroke;
        if !self.alive || ks.modifiers.platform {
            return;
        }
        // Plain text comes through the input handler, which handles accents and input methods.
        if !ks.modifiers.control && ks.key_char.as_ref().is_some_and(|c| !c.chars().any(char::is_control)) {
            return;
        }
        let app_cursor = self.term.mode().contains(TermMode::APP_CURSOR);
        if let Some(bytes) = keys::to_bytes(ks, app_cursor) {
            self.send(&bytes);
            cx.stop_propagation();
            cx.notify();
        }
    }

    /// What Ctrl and a letter send, for the shortcuts that mean the same as in the Mac's own Terminal.
    fn control(&mut self, letter: u8, cx: &mut Context<Self>) {
        if self.alive {
            self.send(&[letter & 0x1f]);
            cx.notify();
        }
    }

    fn copy(&mut self, _: &Copy, _: &mut Window, cx: &mut Context<Self>) {
        if let Some(text) = self.term.selection_to_string().filter(|t| !t.is_empty()) {
            cx.write_to_clipboard(ClipboardItem::new_string(text));
        }
    }

    fn paste(&mut self, _: &Paste, _: &mut Window, cx: &mut Context<Self>) {
        let Some(text) = cx.read_from_clipboard().and_then(|c| c.text()) else { return };
        let bytes = if self.term.mode().contains(TermMode::BRACKETED_PASTE) {
            format!("\x1b[200~{}\x1b[201~", text.replace('\x1b', ""))
        } else {
            text.replace("\r\n", "\r").replace('\n', "\r")
        };
        self.send(bytes.as_bytes());
        cx.notify();
    }

    /// What's in view, row by row, and where in that the cursor is, in UTF-16.
    fn in_view(&self) -> (Vec<String>, usize) {
        let (grid, last) = (self.term.grid(), Column(self.term.columns().saturating_sub(1)));
        let top = -(grid.display_offset() as i32);
        let mut rows: Vec<String> = (0..self.term.screen_lines() as i32)
            .map(|i| self.term.bounds_to_string(GridPoint::new(Line(top + i), Column(0)), GridPoint::new(Line(top + i), last)).trim_end().to_string())
            .collect();
        let cursor = grid.cursor.point;
        let at = ((cursor.line.0 - top).max(0) as usize).min(rows.len() - 1);
        rows.truncate(rows.iter().rposition(|r| !r.is_empty()).map_or(0, |i| i + 1).max(at + 1));
        let before: usize = rows[..at].iter().map(|r| r.encode_utf16().count() + 1).sum();
        let inside: usize = rows[at].chars().take(cursor.column.0).map(char::len_utf16).sum();
        (rows, before + inside)
    }

    fn grid_point(&self, pos: Point<Pixels>) -> (GridPoint, Side) {
        let g = self.geometry.get();
        let x = f32::from(pos.x - g.origin.x).max(0.) / f32::from(g.cell.width).max(1.);
        let y = f32::from(pos.y - g.origin.y) / f32::from(g.cell.height).max(1.);
        let col = (x as usize).min(self.term.columns().saturating_sub(1));
        let line = (y.floor() as i32).clamp(0, self.term.screen_lines() as i32 - 1);
        let side = if x.fract() < 0.5 { Side::Left } else { Side::Right };
        let offset = self.term.grid().display_offset() as i32;
        (GridPoint::new(Line(line - offset), Column(col)), side)
    }

    fn mouse_down(&mut self, e: &MouseDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        window.focus(&self.focus);
        let (point, side) = self.grid_point(e.position);
        let ty = match e.click_count {
            2 => SelectionType::Semantic,
            3.. => SelectionType::Lines,
            _ => SelectionType::Simple,
        };
        self.term.selection = Some(Selection::new(ty, point, side));
        self.selecting = true;
        cx.notify();
    }

    fn mouse_move(&mut self, e: &MouseMoveEvent, _: &mut Window, cx: &mut Context<Self>) {
        if !self.selecting || e.pressed_button != Some(MouseButton::Left) {
            return;
        }
        let (point, side) = self.grid_point(e.position);
        if let Some(sel) = self.term.selection.as_mut() {
            sel.update(point, side);
        }
        cx.notify();
    }

    fn mouse_up(&mut self, _: &MouseUpEvent, _: &mut Window, cx: &mut Context<Self>) {
        self.selecting = false;
        if self.term.selection.as_ref().is_some_and(|s| s.is_empty()) {
            self.term.selection = None;
        }
        cx.notify();
    }

    fn scroll(&mut self, e: &ScrollWheelEvent, _: &mut Window, cx: &mut Context<Self>) {
        let cell_h = f32::from(self.geometry.get().cell.height).max(1.);
        self.scroll_px += match e.delta {
            ScrollDelta::Pixels(p) => f32::from(p.y),
            ScrollDelta::Lines(l) => l.y * cell_h,
        };
        let lines = (self.scroll_px / cell_h).trunc() as i32;
        if lines == 0 {
            return;
        }
        self.scroll_px -= lines as f32 * cell_h;
        let mode = *self.term.mode();
        // Full-screen programs like vim and less scroll with arrow keys.
        if mode.contains(TermMode::ALT_SCREEN | TermMode::ALTERNATE_SCROLL) {
            let key = if lines > 0 { "A" } else { "B" };
            let seq = if mode.contains(TermMode::APP_CURSOR) { format!("\x1bO{key}") } else { format!("\x1b[{key}") };
            write_all(&self.writer, seq.repeat(lines.unsigned_abs() as usize).as_bytes());
        } else {
            self.term.scroll_display(Scroll::Delta(lines));
            cx.notify();
        }
    }
}

impl EntityInputHandler for TermView {
    fn text_for_range(&mut self, _: std::ops::Range<usize>, _: &mut Option<std::ops::Range<usize>>, _: &mut Window, _: &mut Context<Self>) -> Option<String> {
        None
    }
    fn selected_text_range(&mut self, _: bool, _: &mut Window, _: &mut Context<Self>) -> Option<UTF16Selection> {
        let n = self.marked.encode_utf16().count();
        Some(UTF16Selection { range: n..n, reversed: false })
    }
    fn marked_text_range(&self, _: &mut Window, _: &mut Context<Self>) -> Option<std::ops::Range<usize>> {
        (!self.marked.is_empty()).then(|| 0..self.marked.encode_utf16().count())
    }
    fn unmark_text(&mut self, _: &mut Window, cx: &mut Context<Self>) {
        self.marked.clear();
        cx.notify();
    }
    fn replace_text_in_range(&mut self, _: Option<std::ops::Range<usize>>, text: &str, _: &mut Window, cx: &mut Context<Self>) {
        self.marked.clear();
        if !text.is_empty() && self.alive {
            self.send(text.as_bytes());
        }
        cx.notify();
    }
    fn replace_and_mark_text_in_range(&mut self, _: Option<std::ops::Range<usize>>, text: &str, _: Option<std::ops::Range<usize>>, _: &mut Window, cx: &mut Context<Self>) {
        self.marked = text.to_string();
        cx.notify();
    }
    fn bounds_for_range(&mut self, _: std::ops::Range<usize>, _: Bounds<Pixels>, _: &mut Window, _: &mut Context<Self>) -> Option<Bounds<Pixels>> {
        let g = self.geometry.get();
        let c = self.term.grid().cursor.point;
        Some(Bounds::new(point(g.origin.x + g.cell.width * c.column.0 as f32, g.origin.y + g.cell.height * c.line.0.max(0) as f32), g.cell))
    }
    fn character_index_for_point(&mut self, _: Point<Pixels>, _: &mut Window, _: &mut Context<Self>) -> Option<usize> {
        None
    }
}

impl Render for TermView {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let this = cx.entity();
        let geometry = self.geometry.clone();
        div()
            .id("term")
            .access(|a| {
                let (rows, cursor) = self.in_view();
                a.role(AccessRole::TextArea).label("Terminal").value(rows.join("\n")).selection(cursor..cursor)
            })
            .key_context("Terminal")
            .track_focus(&self.focus)
            .size_full()
            .p(px(PAD))
            .bg(rgb(BG))
            .cursor(CursorStyle::IBeam)
            .on_key_down(cx.listener(Self::key_down))
            .on_action(cx.listener(|t, _: &DeleteToStart, _, cx| t.control(b'U', cx)))
            .on_action(cx.listener(|t, _: &Interrupt, _, cx| t.control(b'C', cx)))
            .on_action(|_: &Nothing, _, _| {})
            .on_action(cx.listener(Self::copy))
            .on_action(cx.listener(Self::paste))
            .on_mouse_down(MouseButton::Left, cx.listener(Self::mouse_down))
            .on_mouse_move(cx.listener(Self::mouse_move))
            .on_mouse_up(MouseButton::Left, cx.listener(Self::mouse_up))
            .on_mouse_up_out(MouseButton::Left, cx.listener(Self::mouse_up))
            .on_scroll_wheel(cx.listener(Self::scroll))
            .child(
                canvas(
                    move |bounds, window, cx| {
                        let font_size = px(FONT_SIZE);
                        let ts = window.text_system();
                        let id = ts.resolve_font(&term_font());
                        let width = ts.advance(id, font_size, 'm').map(|s| s.width).unwrap_or(font_size * 0.6);
                        let cell = size(width, (font_size * LINE_HEIGHT).round());
                        geometry.set(Geometry { origin: bounds.origin, cell });
                        let cols = (bounds.size.width / cell.width).floor().max(2.) as u16;
                        let rows = (bounds.size.height / cell.height).floor().max(1.) as u16;
                        if this.read(cx).size != (cols, rows) {
                            this.update(cx, |v, _| v.set_size(cols, rows));
                        }
                        (this, cell, font_size)
                    },
                    move |bounds, (this, cell, font_size), window, cx| {
                        let view = this.read(cx);
                        let focused = view.focus.is_focused(window);
                        let focus = view.focus.clone();
                        let mask = ContentMask { bounds };
                        let lines = window.with_content_mask(Some(mask.clone()), |window| paint_term(&view.term, bounds.origin, cell, font_size, focused, window));
                        if accessibility_wanted() {
                            for (i, row) in view.in_view().0.iter().enumerate() {
                                let top = bounds.top() + cell.height * i as f32;
                                window.note_access_text(Some(i as u64), row, Bounds::new(point(bounds.left(), top), size(bounds.size.width, cell.height)));
                            }
                        }
                        window.with_content_mask(Some(mask), |window| {
                            for (origin, line) in lines {
                                let _ = line.paint(origin, cell.height, window, cx);
                            }
                        });
                        window.handle_input(&focus, ElementInputHandler::new(bounds, this), cx);
                    },
                )
                .size_full(),
            )
    }
}

struct Batch {
    line: usize,
    col: usize,
    cells: usize,
    text: String,
    runs: Vec<TextRun>,
    key: Option<(Flags, u32)>,
}

/// Paints backgrounds and the cursor. Returns shaped text for the caller, which needs `&mut App`.
fn paint_term(term: &Term<Replies>, origin: Point<Pixels>, cell: Size<Pixels>, font_size: Pixels, focused: bool, window: &mut Window) -> Vec<(Point<Pixels>, ShapedLine)> {
    let content = term.renderable_content();
    let offset = content.display_offset as i32;
    let colors = content.colors;
    let base_font = term_font();
    let show_cursor = content.mode.contains(TermMode::SHOW_CURSOR) && content.cursor.shape != CursorShape::Hidden && offset == 0;
    let cursor = content.cursor.point;
    let selection = content.selection;
    let mut rects: Vec<(usize, usize, usize, u32)> = Vec::new();
    let mut batches: Vec<Batch> = Vec::new();
    let mut cursor_char: Option<(char, u32)> = None;

    for item in content.display_iter {
        let flags = item.cell.flags;
        if flags.intersects(Flags::WIDE_CHAR_SPACER | Flags::LEADING_WIDE_CHAR_SPACER) {
            continue;
        }
        let line = (item.point.line.0 + offset) as usize;
        let col = item.point.column.0;
        let mut fg = resolve(item.cell.fg, colors);
        let mut bg = resolve(item.cell.bg, colors);
        let mut has_bg = !matches!(item.cell.bg, Color::Named(NamedColor::Background));
        if flags.contains(Flags::INVERSE) {
            std::mem::swap(&mut fg, &mut bg);
            has_bg = true;
        }
        if selection.is_some_and(|s| s.contains(item.point)) {
            bg = SELECTION;
            has_bg = true;
        }
        let width = if flags.contains(Flags::WIDE_CHAR) { 2 } else { 1 };
        if show_cursor && item.point == cursor && focused && content.cursor.shape == CursorShape::Block {
            cursor_char = Some((item.cell.c, if has_bg { bg } else { BG }));
        }
        if has_bg {
            match rects.last_mut() {
                Some(r) if r.0 == line && r.1 + r.2 == col && r.3 == bg => r.2 += width,
                _ => rects.push((line, col, width, bg)),
            }
        }
        let c = item.cell.c;
        let decorated = flags.intersects(Flags::ALL_UNDERLINES | Flags::STRIKEOUT);
        if (c == ' ' || c == '\0' || flags.contains(Flags::HIDDEN)) && !decorated {
            continue;
        }
        // Contiguous single-width runs share a batch, so every glyph lands on its own cell.
        if !matches!(batches.last(), Some(b) if width == 1 && b.line == line && b.col + b.cells == col) {
            batches.push(Batch { line, col, cells: 0, text: String::new(), runs: vec![], key: None });
        }
        let b = batches.last_mut().expect("just pushed");
        let start = b.text.len();
        b.text.push(if c == '\0' { ' ' } else { c });
        if let Some(zw) = item.cell.zerowidth() {
            b.text.extend(zw);
        }
        let len = b.text.len() - start;
        b.cells += width;
        let key = (flags & (Flags::BOLD | Flags::ITALIC | Flags::DIM | Flags::ALL_UNDERLINES | Flags::STRIKEOUT), fg);
        match b.runs.last_mut() {
            Some(r) if b.key == Some(key) => r.len += len,
            _ => {
                let mut color = rgb_of(fg);
                if flags.contains(Flags::DIM) {
                    color.a *= 0.66;
                }
                let mut f = base_font.clone();
                if flags.contains(Flags::BOLD) {
                    f.weight = FontWeight::BOLD;
                }
                if flags.contains(Flags::ITALIC) {
                    f.style = FontStyle::Italic;
                }
                let underline = flags.intersects(Flags::ALL_UNDERLINES).then(|| UnderlineStyle { thickness: px(1.), color: Some(color), wavy: flags.contains(Flags::UNDERCURL) });
                let strikethrough = flags.contains(Flags::STRIKEOUT).then(|| StrikethroughStyle { thickness: px(1.), color: Some(color) });
                b.runs.push(TextRun { len, font: f, color, background_color: None, underline, strikethrough });
                b.key = Some(key);
            }
        }
        if width == 2 {
            batches.push(Batch { line: usize::MAX, col: 0, cells: 0, text: String::new(), runs: vec![], key: None });
        }
    }

    let at = |line: usize, col: usize| point(origin.x + cell.width * col as f32, origin.y + cell.height * line as f32);
    for (line, col, w, c) in rects {
        window.paint_quad(fill(Bounds::new(at(line, col), size(cell.width * w as f32, cell.height)), rgb_of(c)));
    }
    let cursor_line = cursor.line.0 + offset;
    let cursor_origin = (show_cursor && cursor_line >= 0).then(|| at(cursor_line as usize, cursor.column.0));
    if let Some(o) = cursor_origin {
        let accent = rgb_of(CURSOR);
        window.paint_quad(match (focused, content.cursor.shape) {
            (true, CursorShape::Beam) => fill(Bounds::new(o, size(px(2.), cell.height)), accent),
            (true, CursorShape::Underline) => fill(Bounds::new(point(o.x, o.y + cell.height - px(2.)), size(cell.width, px(2.))), accent),
            (true, _) => fill(Bounds::new(o, cell), accent),
            (false, _) => outline(Bounds::new(o, cell), accent, BorderStyle::Solid),
        });
    }
    let ts = window.text_system().clone();
    let mut out: Vec<_> = batches.into_iter().filter(|b| !b.text.is_empty()).map(|b| (at(b.line, b.col), ts.shape_line(b.text.into(), font_size, &b.runs, None))).collect();
    if let (Some(o), Some((c, bg))) = (cursor_origin, cursor_char) {
        if c != ' ' && c != '\0' {
            let run = TextRun { len: c.len_utf8(), font: base_font, color: rgb_of(bg), background_color: None, underline: None, strikethrough: None };
            out.push((o, ts.shape_line(c.to_string().into(), font_size, &[run], None)));
        }
    }
    out
}
