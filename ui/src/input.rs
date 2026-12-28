//! A one-line text field on the platform's text input system, so every keyboard layout, accents, input
//! methods and paste work the same as anywhere else on the Mac. `ui/parts.rs` has the box to put it in.
use crate::commands::{Copy, Cut, DeleteToStart, Interrupt, Nothing, Paste, Redo, SelectAll, Undo};
use crate::menu::{self, At, Item};
use crate::theme;
use gpui::prelude::*;
use gpui::*;
use std::ops::{Deref, Range};
use unicode_segmentation::UnicodeSegmentation;

pub mod code;

const CARET: f32 = 1.5;
const UNDO_STEPS: usize = 200;

#[derive(Clone, Copy, PartialEq)]
enum Step {
    Character,
    Word,
    End,
}

/// Edits of the same kind in a row are undone together.
#[derive(Clone, Copy, PartialEq, Default)]
enum Edit {
    #[default]
    Other,
    Typing,
    Deleting,
}

/// The text, the cursor, what's selected and what can be undone, with nothing of the window in it.
/// Places are bytes, always between two characters as people see them ("é" is one, however it's written).
#[derive(Default)]
pub struct Editor {
    pub value: String,
    /// Where the selection began, and where the cursor is.
    anchor: usize,
    head: usize,
    /// What an input method is still composing.
    marked: Option<Range<usize>>,
    last: Edit,
    undo: Vec<(String, usize, usize)>,
    redo: Vec<(String, usize, usize)>,
}

fn is_word(character: &str) -> bool {
    character.chars().next().is_some_and(|c| c.is_alphanumeric() || c == '_')
}

/// Text from elsewhere, made to fit on one line.
fn one_line(text: &str) -> String {
    text.trim_matches(|c: char| c.is_control()).split(char::is_control).filter(|p| !p.is_empty()).collect::<Vec<_>>().join(" ")
}

impl Editor {
    fn selection(&self) -> Range<usize> {
        self.anchor.min(self.head)..self.anchor.max(self.head)
    }

    fn selected(&self) -> &str {
        &self.value[self.selection()]
    }

    fn select(&mut self, anchor: usize, head: usize) {
        (self.anchor, self.head) = (anchor, head);
        (self.marked, self.last) = (None, Edit::Other);
    }

    /// One step from a place.
    fn place(&self, from: usize, step: Step, back: bool) -> usize {
        let (before, after) = self.value.split_at(from);
        let mut inside = false;
        // Past what's between the words, then to the end of the next one.
        let mut in_reach = |c: &str| {
            inside |= is_word(c);
            !inside || is_word(c)
        };
        match (step, back) {
            (Step::End, true) => 0,
            (Step::End, false) => self.value.len(),
            (Step::Character, true) => before.grapheme_indices(true).next_back().map_or(0, |(i, _)| i),
            (Step::Character, false) => from + after.graphemes(true).next().map_or(0, str::len),
            (Step::Word, true) => before.grapheme_indices(true).rev().take_while(|(_, c)| in_reach(c)).last().map_or(from, |(i, _)| i),
            (Step::Word, false) => from + after.graphemes(true).take_while(|c| in_reach(c)).map(str::len).sum::<usize>(),
        }
    }

    fn go(&mut self, step: Step, back: bool, select: bool) {
        let old = self.selection();
        if select {
            return self.select(self.anchor, self.place(self.head, step, back));
        }
        let edge = if back { old.start } else { old.end };
        let to = if step == Step::Character && !old.is_empty() { edge } else { self.place(edge, step, back) };
        self.select(to, to);
    }

    /// The word around the character at a place, or the space, or the single sign.
    fn word_at(&self, at: usize) -> Range<usize> {
        let at = if at < self.value.len() { at } else { self.place(at, Step::Character, true) };
        let kind = |c: &str| if is_word(c) { 'w' } else if c.trim().is_empty() { ' ' } else { '.' };
        let Some(here) = self.value[at..].graphemes(true).next() else { return 0..0 };
        if kind(here) == '.' {
            return at..at + here.len();
        }
        let start = self.value[..at].grapheme_indices(true).rev().take_while(|(_, c)| kind(c) == kind(here)).last().map_or(at, |(i, _)| i);
        start..at + self.value[at..].graphemes(true).take_while(|c| kind(c) == kind(here)).map(str::len).sum::<usize>()
    }

    fn remember(&mut self) {
        if self.undo.len() == UNDO_STEPS {
            self.undo.remove(0);
        }
        self.undo.push((self.value.clone(), self.anchor, self.head));
        self.redo.clear();
    }

    fn replace(&mut self, range: Range<usize>, text: &str, kind: Edit) {
        if range.is_empty() && text.is_empty() {
            return;
        }
        if kind == Edit::Other || kind != self.last {
            self.remember();
        }
        self.value.replace_range(range.clone(), text);
        let end = range.start + text.len();
        self.select(end, end);
        self.last = kind;
    }

    fn delete(&mut self, step: Step, back: bool) {
        let mut range = self.selection();
        let kind = if range.is_empty() { Edit::Deleting } else { Edit::Other };
        if range.is_empty() {
            let to = self.place(self.head, step, back);
            range = self.head.min(to)..self.head.max(to);
        }
        self.replace(range, "", kind);
    }

    /// Typed text, or what an input method has finished composing, which was remembered when it began.
    fn insert(&mut self, range: Option<Range<usize>>, text: &str) {
        let text: String = text.chars().filter(|c| !c.is_control()).collect();
        match self.marked.clone() {
            Some(marked) => {
                let range = range.unwrap_or(marked);
                self.value.replace_range(range.clone(), &text);
                self.select(range.start + text.len(), range.start + text.len());
            }
            None => {
                let kind = if range.is_some() || !self.selection().is_empty() { Edit::Other } else { Edit::Typing };
                self.replace(range.unwrap_or(self.selection()), &text, kind);
                self.last = Edit::Typing;
            }
        }
    }

    fn compose(&mut self, range: Option<Range<usize>>, text: &str, selected: Option<Range<usize>>) {
        if self.marked.is_none() {
            self.remember();
        }
        let range = range.or(self.marked.clone()).unwrap_or(self.selection());
        self.value.replace_range(range.clone(), text);
        let at = selected.unwrap_or(text.len()..text.len());
        self.select(range.start + at.start.min(text.len()), range.start + at.end.min(text.len()));
        self.marked = (!text.is_empty()).then(|| range.start..range.start + text.len());
    }

    fn go_back(&mut self, redo: bool) {
        // A composition that was called off leaves a step that changes nothing.
        while let Some((value, anchor, head)) = if redo { self.redo.pop() } else { self.undo.pop() } {
            if value != self.value {
                let now = (std::mem::replace(&mut self.value, value), self.anchor, self.head);
                if redo { self.undo.push(now) } else { self.redo.push(now) }
                return self.select(anchor, head);
            }
        }
    }

    // macOS counts in UTF-16.
    fn to_utf16(&self, at: usize) -> usize {
        self.value[..at].encode_utf16().count()
    }

    fn from_utf16(&self, at: usize) -> usize {
        let mut n = 0;
        for (i, c) in self.value.char_indices() {
            if n >= at {
                return i;
            }
            n += c.len_utf16();
        }
        self.value.len()
    }

    fn range_to_utf16(&self, r: &Range<usize>) -> Range<usize> {
        self.to_utf16(r.start)..self.to_utf16(r.end)
    }

    fn range_from_utf16(&self, r: &Range<usize>) -> Range<usize> {
        let start = self.from_utf16(r.start);
        start..self.from_utf16(r.end).max(start)
    }
}

pub struct TextInput {
    editor: Editor,
    pub focus: FocusHandle,
    placeholder: SharedString,
    /// Escape empties it.
    search: bool,
    /// The up and down arrows are for the list below it.
    arrows_pass: bool,
    /// As last drawn, for the mouse and for input methods.
    line: Option<WrappedLine>,
    line_height: Pixels,
    bounds: Bounds<Pixels>,
    scroll: Pixels,
    was_focused: bool,
    /// What the mouse selected as it went down, while it is, and with how many clicks.
    selecting: Option<(Range<usize>, usize)>,
}

/// `input.value` reads the text.
impl Deref for TextInput {
    type Target = Editor;
    fn deref(&self) -> &Editor {
        &self.editor
    }
}

/// What a field shows, ready to paint.
struct Drawn {
    line: WrappedLine,
    origin: Point<Pixels>,
    selected: Vec<Bounds<Pixels>>,
    caret: Option<Bounds<Pixels>>,
}

impl TextInput {
    /// Return and Escape are left to what's around it.
    pub fn new(placeholder: &str, cx: &mut Context<Self>) -> Self {
        TextInput {
            editor: Editor::default(),
            placeholder: placeholder.to_string().into(),
            focus: cx.focus_handle().tab_stop(true),
            search: false,
            arrows_pass: false,
            line: None,
            line_height: px(0.),
            bounds: Bounds::default(),
            scroll: px(0.),
            was_focused: false,
            selecting: None,
        }
    }

    /// A field that filters a list. Escape empties it first, and is left to what's around it after that.
    pub fn search(placeholder: &str, cx: &mut Context<Self>) -> Self {
        TextInput { search: true, ..Self::new(placeholder, cx).leave_arrows() }
    }

    /// Leaves the up and down arrows to what's around it.
    pub fn leave_arrows(mut self) -> Self {
        self.arrows_pass = true;
        self
    }

    /// Replaces the text from code, as if the field had always held it.
    pub fn set(&mut self, text: &str, cx: &mut Context<Self>) {
        let value = one_line(text);
        self.editor = Editor { anchor: value.len(), head: value.len(), value, ..Default::default() };
        cx.notify();
    }

    /// Replaces the text for an assistive tool, which can be undone like typing.
    fn write(&mut self, text: &str, cx: &mut Context<Self>) {
        self.editor.replace(0..self.editor.value.len(), &one_line(text), Edit::Other);
        cx.notify();
    }

    pub fn clear(&mut self, cx: &mut Context<Self>) {
        self.set("", cx);
    }

    /// Gives the field the keyboard, with its text selected so that typing replaces it.
    pub fn enter(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        window.focus(&self.focus);
        self.editor.select(0, self.editor.value.len());
        cx.notify();
    }

    fn key_down(&mut self, e: &KeyDownEvent, _: &mut Window, cx: &mut Context<Self>) {
        let m = e.keystroke.modifiers;
        let step = if m.platform { Step::End } else if m.alt { Step::Word } else { Step::Character };
        let ed = &mut self.editor;
        match e.keystroke.key.as_str() {
            "left" if !m.control => ed.go(step, true, m.shift),
            "right" if !m.control => ed.go(step, false, m.shift),
            "home" | "pageup" => ed.go(Step::End, true, m.shift),
            "end" | "pagedown" => ed.go(Step::End, false, m.shift),
            "up" if !self.arrows_pass => ed.go(Step::End, true, m.shift),
            "down" if !self.arrows_pass => ed.go(Step::End, false, m.shift),
            "backspace" => ed.delete(step, true),
            "delete" => ed.delete(step, false),
            // The keys every text field on the Mac has from Emacs.
            "a" if m.control => ed.go(Step::End, true, m.shift),
            "e" if m.control => ed.go(Step::End, false, m.shift),
            "b" if m.control => ed.go(Step::Character, true, m.shift),
            "f" if m.control => ed.go(Step::Character, false, m.shift),
            "h" if m.control => ed.delete(Step::Character, true),
            "d" if m.control => ed.delete(Step::Character, false),
            "k" if m.control => ed.delete(Step::End, false),
            "escape" if self.search && !ed.value.is_empty() => ed.replace(0..ed.value.len(), "", Edit::Other),
            _ => return,
        }
        cx.stop_propagation();
        cx.notify();
    }

    fn delete_to_start(&mut self, _: &DeleteToStart, _: &mut Window, cx: &mut Context<Self>) {
        self.editor.delete(Step::End, true);
        cx.notify();
    }

    fn undo(&mut self, _: &Undo, _: &mut Window, cx: &mut Context<Self>) {
        self.editor.go_back(false);
        cx.notify();
    }

    fn redo(&mut self, _: &Redo, _: &mut Window, cx: &mut Context<Self>) {
        self.editor.go_back(true);
        cx.notify();
    }

    fn copy(&mut self, _: &Copy, _: &mut Window, cx: &mut Context<Self>) {
        if !self.selected().is_empty() {
            cx.write_to_clipboard(ClipboardItem::new_string(self.selected().to_string()));
        }
    }

    fn cut(&mut self, _: &Cut, window: &mut Window, cx: &mut Context<Self>) {
        self.copy(&Copy, window, cx);
        self.editor.replace(self.selection(), "", Edit::Other);
        cx.notify();
    }

    fn paste(&mut self, _: &Paste, _: &mut Window, cx: &mut Context<Self>) {
        if let Some(text) = cx.read_from_clipboard().and_then(|c| c.text()) {
            self.editor.replace(self.selection(), &one_line(&text), Edit::Other);
            cx.notify();
        }
    }

    fn select_all(&mut self, _: &SelectAll, _: &mut Window, cx: &mut Context<Self>) {
        self.editor.select(0, self.editor.value.len());
        cx.notify();
    }

    /// The place nearest to a point, or with `inside` the character it's on.
    fn index_at(&self, p: Point<Pixels>, inside: bool) -> usize {
        let Some(line) = self.line.as_ref().filter(|_| !self.value.is_empty()) else { return 0 };
        let p = point((p.x - self.bounds.left() + self.scroll).max(px(0.)), px(0.));
        let (Ok(i) | Err(i)) = if inside { line.index_for_position(p, self.line_height) } else { line.closest_index_for_position(p, self.line_height) };
        // Never into the middle of a character that's made of several.
        self.value.grapheme_indices(true).map(|(at, _)| at).chain([self.value.len()]).take_while(|at| *at <= i).last().unwrap_or(0)
    }

    fn unit_at(&self, p: Point<Pixels>, clicks: usize) -> Range<usize> {
        match clicks {
            1 => self.index_at(p, false)..self.index_at(p, false),
            2 => self.word_at(self.index_at(p, true)),
            _ => 0..self.value.len(),
        }
    }

    fn mouse_down(&mut self, e: &MouseDownEvent, _: &mut Window, cx: &mut Context<Self>) {
        let unit = self.unit_at(e.position, e.click_count);
        if e.modifiers.shift {
            self.selecting = Some((self.anchor..self.anchor, e.click_count));
            self.select_to(e.position);
        } else {
            self.editor.select(unit.start, unit.end);
            self.selecting = Some((unit, e.click_count));
        }
        cx.notify();
    }

    fn mouse_up(&mut self, _: &MouseUpEvent, _: &mut Window, _: &mut Context<Self>) {
        self.selecting = None;
    }

    fn select_to(&mut self, p: Point<Pixels>) {
        let Some((first, clicks)) = self.selecting.clone() else { return };
        let unit = self.unit_at(p, clicks);
        if unit.start < first.start {
            self.editor.select(first.end, unit.start);
        } else {
            self.editor.select(first.start, unit.end.max(first.end));
        }
    }

    fn open_menu(&mut self, e: &MouseDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        window.focus(&self.focus);
        // Like the Mac's own fields: a right click outside of what's selected selects the word it's on.
        let at = self.index_at(e.position, true);
        if self.selected().is_empty() || !self.selection().contains(&at) {
            let word = self.word_at(at);
            self.editor.select(word.start, word.end);
        }
        let some = !self.selected().is_empty();
        let items = vec![Item::action("Cut", Cut).enabled(some), Item::action("Copy", Copy).enabled(some), Item::action("Paste", Paste), Item::separator(), Item::action("Select all", SelectAll).enabled(!self.value.is_empty())];
        menu::open(At::Point(e.position), items, window, cx);
        cx.notify();
    }

    fn layout(&mut self, bounds: Bounds<Pixels>, window: &mut Window) -> Option<Drawn> {
        let focused = self.focus.is_focused(window);
        // Coming in with Tab selects what's there, as everywhere on the Mac.
        if focused && !std::mem::replace(&mut self.was_focused, focused) && window.is_focus_visible() {
            self.editor.select(0, self.editor.value.len());
        }
        self.was_focused = focused;
        if self.selecting.is_some() {
            self.select_to(window.mouse_position());
        }
        let style = window.text_style();
        let empty = self.value.is_empty();
        let shown: SharedString = if empty { self.placeholder.clone() } else { self.value.clone().into() };
        let color: Hsla = if empty { theme::faint() } else { theme::text() }.into();
        let run = |len: usize, underlined: bool| TextRun {
            len,
            font: style.font(),
            color,
            background_color: None,
            underline: underlined.then(|| UnderlineStyle { thickness: px(1.), color: Some(color), wavy: false }),
            strikethrough: None,
        };
        let runs = match &self.marked {
            Some(m) => vec![run(m.start, false), run(m.len(), true), run(shown.len() - m.end, false)],
            None => vec![run(shown.len(), false)],
        };
        self.line_height = window.line_height();
        let line = window.text_system().shape_text(shown, style.font_size.to_pixels(window.rem_size()), &runs, None, None).ok()?.pop()?;
        let x = |at: usize| if empty { px(0.) } else { line.position_for_index(at, self.line_height).map_or(px(0.), |p| p.x) };
        let (caret, room) = (x(self.head), (bounds.size.width - px(CARET + 1.)).max(px(0.)));
        let width = if empty { px(0.) } else { line.unwrapped_layout.width };
        // Without the keyboard it shows how the text begins.
        self.scroll = if focused { self.scroll.min(caret).max(caret - room).min(width - room).max(px(0.)) } else { px(0.) };
        let origin = point(bounds.left() - self.scroll, bounds.top() + (bounds.size.height - self.line_height) / 2.);
        let (top, height) = (origin.y + px(1.), self.line_height - px(2.));
        let mut selected: Vec<Bounds<Pixels>> = Vec::new();
        if focused {
            // Letter by letter, because in right-to-left text what's selected isn't always in one piece.
            for (at, c) in self.selected().grapheme_indices(true) {
                let (a, b) = (x(self.selection().start + at), x(self.selection().start + at + c.len()));
                let (left, right) = (a.min(b), a.max(b));
                match selected.last_mut() {
                    Some(s) if (s.right() - origin.x - left).abs() < px(0.5) => s.size.width = origin.x + right - s.left(),
                    _ => selected.push(Bounds::new(point(origin.x + left, top), size(right - left, height))),
                }
            }
        }
        let caret = (focused && window.is_window_active() && self.selection().is_empty()).then(|| Bounds::new(point(origin.x + caret, top), size(px(CARET), height)));
        self.bounds = bounds;
        self.line = Some(line.clone());
        Some(Drawn { line, origin: origin + point(px(1.), px(0.)), selected, caret })
    }
}

fn paint(this: &Entity<TextInput>, bounds: Bounds<Pixels>, drawn: Option<Drawn>, window: &mut Window, cx: &mut App) {
    let (focus, selecting, line_height) = {
        let input = this.read(cx);
        (input.focus.clone(), input.selecting.is_some(), input.line_height)
    };
    if let Some(d) = drawn {
        for s in d.selected {
            window.paint_quad(fill(s, theme::selection()).corner_radii(px(2.)));
        }
        let _ = d.line.paint(d.origin, line_height, TextAlign::Left, None, window, cx);
        #[cfg(feature = "drive")]
        window.note_text(&d.line.text, Bounds::new(d.origin, size(d.line.unwrapped_layout.width, line_height)));
        if let Some(c) = d.caret {
            window.paint_quad(fill(c, theme::accent()));
        }
    }
    window.handle_input(&focus, ElementInputHandler::new(bounds, this.clone()), cx);
    if selecting {
        // The mouse may go anywhere while it selects. Held outside of a long text, it scrolls that.
        let p = window.mouse_position();
        if p.x < bounds.left() || p.x > bounds.right() {
            window.request_animation_frame();
        }
        let input = this.clone();
        window.on_mouse_event(move |e: &MouseMoveEvent, phase, _, cx| {
            if phase.bubble() {
                input.update(cx, |t, cx| {
                    if e.pressed_button != Some(MouseButton::Left) {
                        t.selecting = None;
                    }
                    cx.notify();
                });
            }
        });
    }
}

impl EntityInputHandler for TextInput {
    fn text_for_range(&mut self, range: Range<usize>, actual: &mut Option<Range<usize>>, _: &mut Window, _: &mut Context<Self>) -> Option<String> {
        let range = self.range_from_utf16(&range);
        *actual = Some(self.range_to_utf16(&range));
        Some(self.value[range].to_string())
    }
    fn selected_text_range(&mut self, _: bool, _: &mut Window, _: &mut Context<Self>) -> Option<UTF16Selection> {
        Some(UTF16Selection { range: self.range_to_utf16(&self.selection()), reversed: self.head < self.anchor })
    }
    fn marked_text_range(&self, _: &mut Window, _: &mut Context<Self>) -> Option<Range<usize>> {
        self.marked.as_ref().map(|m| self.range_to_utf16(m))
    }
    fn unmark_text(&mut self, _: &mut Window, cx: &mut Context<Self>) {
        self.editor.marked = None;
        cx.notify();
    }
    fn replace_text_in_range(&mut self, range: Option<Range<usize>>, text: &str, _: &mut Window, cx: &mut Context<Self>) {
        let range = range.map(|r| self.range_from_utf16(&r));
        self.editor.insert(range, text);
        cx.notify();
    }
    fn replace_and_mark_text_in_range(&mut self, range: Option<Range<usize>>, text: &str, selected: Option<Range<usize>>, _: &mut Window, cx: &mut Context<Self>) {
        let range = range.map(|r| self.range_from_utf16(&r));
        // What's selected is counted within the new text.
        let inside = Editor { value: text.to_string(), ..Default::default() };
        self.editor.compose(range, text, selected.map(|s| inside.range_from_utf16(&s)));
        cx.notify();
    }
    fn bounds_for_range(&mut self, range: Range<usize>, _: Bounds<Pixels>, _: &mut Window, _: &mut Context<Self>) -> Option<Bounds<Pixels>> {
        let range = self.range_from_utf16(&range);
        let line = self.line.as_ref()?;
        let x = |at: usize| if self.value.is_empty() { px(0.) } else { line.position_for_index(at, self.line_height).map_or(px(0.), |p| p.x) };
        let (a, b) = (x(range.start), x(range.end));
        Some(Bounds::new(point(self.bounds.left() - self.scroll + a.min(b), self.bounds.top()), size((a - b).abs(), self.bounds.size.height)))
    }
    fn character_index_for_point(&mut self, p: Point<Pixels>, _: &mut Window, _: &mut Context<Self>) -> Option<usize> {
        self.bounds.contains(&p).then(|| self.to_utf16(self.index_at(p, true)))
    }
}

impl Render for TextInput {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let (this, that) = (cx.entity(), cx.entity());
        div()
            .id("input")
            .access(|a| {
                let (field, all) = (cx.entity(), self.range_to_utf16(&self.selection()));
                let a = a.role(if self.search { AccessRole::SearchField } else { AccessRole::TextField }).value(self.value.clone()).placeholder(self.placeholder.clone()).selection(all).menu();
                let a = a.on_write(move |text, _, cx| field.update(cx, |t, cx| t.write(text, cx)));
                if self.search { a.label(self.placeholder.clone()) } else { a }
            })
            .key_context("TextInput")
            .track_focus(&self.focus)
            .flex_1()
            .min_w_0()
            .h_full()
            .min_h(window.line_height())
            .overflow_hidden()
            .cursor(CursorStyle::IBeam)
            .on_key_down(cx.listener(Self::key_down))
            .on_action(cx.listener(Self::delete_to_start))
            .on_action(|_: &Interrupt, _, _| {})
            .on_action(|_: &Nothing, _, _| {})
            .on_action(cx.listener(Self::undo))
            .on_action(cx.listener(Self::redo))
            .on_action(cx.listener(Self::cut))
            .on_action(cx.listener(Self::copy))
            .on_action(cx.listener(Self::paste))
            .on_action(cx.listener(Self::select_all))
            .on_mouse_down(MouseButton::Left, cx.listener(Self::mouse_down))
            // Always there: a quick click is over before the next frame.
            .on_mouse_up(MouseButton::Left, cx.listener(Self::mouse_up))
            .on_mouse_up_out(MouseButton::Left, cx.listener(Self::mouse_up))
            .on_mouse_down(MouseButton::Right, cx.listener(Self::open_menu))
            .child(canvas(move |bounds, window, cx| this.update(cx, |t, _| t.layout(bounds, window)), move |bounds, drawn, window, cx| paint(&that, bounds, drawn, window, cx)).size_full())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// "|" is the cursor, "[" and "]" what's selected, with the cursor at its end.
    fn editor(s: &str) -> Editor {
        let value = s.replace(['|', '[', ']'], "");
        let (anchor, head) = match (s.find('|'), s.find('['), s.find(']')) {
            (Some(at), _, _) => (at, at),
            (_, Some(a), Some(b)) => (a, b - 1),
            _ => (value.len(), value.len()),
        };
        Editor { value, anchor, head, ..Default::default() }
    }

    fn shown(e: &Editor) -> String {
        let mut s = e.value.clone();
        if e.selection().is_empty() {
            s.insert(e.head, '|');
        } else {
            s.insert(e.selection().end, ']');
            s.insert(e.selection().start, '[');
        }
        s
    }

    fn after(s: &str, f: impl Fn(&mut Editor)) -> String {
        let mut e = editor(s);
        f(&mut e);
        shown(&e)
    }

    // `use gpui::*` brings gpui's own `test` macro into scope, so name the standard one.
    #[::core::prelude::v1::test]
    fn the_cursor_goes_by_character_word_and_to_the_ends() {
        use Step::*;
        assert_eq!(after("ab|c", |e| e.go(Character, true, false)), "a|bc");
        assert_eq!(after("|abc", |e| e.go(Character, true, false)), "|abc");
        assert_eq!(after("a[bc]d", |e| e.go(Character, true, false)), "a|bcd", "leaves a selection by its near end");
        assert_eq!(after("a[bc]d", |e| e.go(Character, false, false)), "abc|d");
        assert_eq!(after("registry.io/team|/my_app:1.2", |e| e.go(Word, true, false)), "registry.io/|team/my_app:1.2");
        assert_eq!(after("registry.io/team|/my_app:1.2", |e| e.go(Word, false, false)), "registry.io/team/my_app|:1.2");
        assert_eq!(after("ab  |cd", |e| e.go(Word, true, false)), "|ab  cd");
        assert_eq!(after("ab|c", |e| e.go(End, false, true)), "ab[c]");
        // One character for the eye, however many it's made of.
        assert_eq!(after("e\u{301}|x", |e| e.go(Character, true, false)), "|e\u{301}x");
        assert_eq!(after("|👩‍👩‍👧x", |e| e.go(Character, false, false)), "👩‍👩‍👧|x");
        assert_eq!(after("cafe\u{301} noir|", |e| { e.go(Word, true, false); e.go(Word, true, false) }), "|cafe\u{301} noir");
    }

    #[::core::prelude::v1::test]
    fn deleting() {
        use Step::*;
        assert_eq!(after("ab|c", |e| e.delete(Character, true)), "a|c");
        assert_eq!(after("ab|c", |e| e.delete(Character, false)), "ab|");
        assert_eq!(after("a[bc]d", |e| e.delete(Word, true)), "a|d");
        assert_eq!(after("one two|", |e| e.delete(Word, true)), "one |");
        assert_eq!(after("one two| three", |e| e.delete(End, true)), "| three");
        assert_eq!(after("|", |e| e.delete(Character, true)), "|");
        assert_eq!(after("a👍🏽|", |e| e.delete(Character, true)), "a|");
    }

    #[::core::prelude::v1::test]
    fn a_double_click_takes_the_word() {
        let word = |s: &str, at| editor(s).word_at(at);
        assert_eq!(word("one two", 5), 4..7);
        assert_eq!(word("one two", 3), 3..4, "the space");
        assert_eq!(word("one two", 7), 4..7, "behind the end");
        assert_eq!(word("a--b", 1), 1..2);
        assert_eq!(word("", 0), 0..0);
    }

    #[::core::prelude::v1::test]
    fn undo_takes_back_a_run_of_typing_at_once() {
        let mut e = editor("");
        for c in ["n", "g", "i"] {
            e.insert(None, c);
        }
        e.go(Step::End, true, false);
        e.insert(None, "x");
        e.delete(Step::Character, true);
        assert_eq!(e.value, "ngi");
        e.go_back(false);
        assert_eq!(shown(&e), "x|ngi");
        e.go_back(false);
        e.go_back(false);
        assert_eq!(shown(&e), "|");
        e.go_back(false);
        e.go_back(true);
        assert_eq!(shown(&e), "|ngi", "redo, with the cursor where it was before the undo");
        e.insert(None, "!");
        e.go_back(true);
        assert_eq!(e.value, "!ngi", "typing leaves nothing to redo");
        // Typing over a selection brings it back.
        let mut e = editor("a[bc]d");
        e.insert(None, "x");
        e.insert(None, "y");
        assert_eq!(shown(&e), "axy|d");
        e.go_back(false);
        assert_eq!(shown(&e), "a[bc]d");
    }

    #[::core::prelude::v1::test]
    fn input_methods() {
        // A dead key, then the letter: "´" stands underlined until "é" takes its place.
        let mut e = editor("caf|");
        e.compose(None, "´", None);
        assert_eq!((e.value.as_str(), e.marked.clone()), ("caf´", Some(3..5)));
        e.insert(None, "é");
        assert_eq!((shown(&e), e.marked.clone()), ("café|".into(), None));
        e.go_back(false);
        assert_eq!(e.value, "caf", "as one step");
        // Holding a key: the accent picked replaces the letter that was typed.
        let mut e = editor("cafe|");
        let range = e.range_from_utf16(&(3..4));
        e.insert(Some(range), "é");
        assert_eq!(shown(&e), "café|");
        // Called off with Escape.
        let mut e = editor("ab|");
        e.compose(None, "に", Some(3..3));
        e.compose(None, "", None);
        e.insert(None, "c");
        e.go_back(false);
        assert_eq!(e.value, "ab");
        e.go_back(false);
        assert_eq!(e.value, "ab");
    }

    #[::core::prelude::v1::test]
    fn macos_counts_in_utf16() {
        let e = editor("a👍b");
        assert_eq!((e.to_utf16(5), e.from_utf16(3), e.from_utf16(99)), (3, 5, 6));
        assert_eq!(e.range_from_utf16(&(1..3)), 1..5);
    }

    #[::core::prelude::v1::test]
    fn what_is_pasted_fits_on_one_line() {
        assert_eq!(one_line("nginx:alpine\n"), "nginx:alpine");
        assert_eq!(one_line("a\r\nb\tc"), "a b c");
        assert_eq!(one_line("\n"), "");
    }
}
