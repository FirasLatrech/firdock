//! A field of many lines for JSON, with line numbers and colours, on the same editor as the one-line field.
use super::*;

const FONT_SIZE: f32 = 12.;
const LINE: f32 = 18.;
const GUTTER: f32 = 40.;
const TOP: f32 = 10.;
const TAB: &str = "  ";

pub struct CodeField {
    editor: Editor,
    pub focus: FocusHandle,
    /// The line with a mistake in it, from 1.
    mark: Option<usize>,
    scroll: ScrollHandle,
    /// Where the text began when it was last drawn.
    origin: Point<Pixels>,
    drawn: Vec<ShapedLine>,
    /// The column that going up and down keeps to, past shorter lines.
    column: Option<Pixels>,
    selecting: bool,
    follow: bool,
}

/// What a line of JSON is made of, each piece with its length.
fn pieces(line: &str) -> Vec<(usize, Rgba)> {
    let mut out: Vec<(usize, Rgba)> = Vec::new();
    let b = line.as_bytes();
    let mut i = 0;
    while i < b.len() {
        let start = i;
        let color = match b[i] {
            b'"' => {
                i += 1;
                while i < b.len() && b[i] != b'"' {
                    i += if b[i] == b'\\' { 2 } else { 1 };
                }
                i = (i + 1).min(b.len());
                if line[i..].trim_start().starts_with(':') { theme::text() } else { theme::green() }
            }
            c if c.is_ascii_alphanumeric() || c == b'-' => {
                while i < b.len() && (b[i].is_ascii_alphanumeric() || b"+-.".contains(&b[i])) {
                    i += 1;
                }
                theme::blue()
            }
            _ => {
                i += 1;
                while i < b.len() && !line.is_char_boundary(i) {
                    i += 1;
                }
                theme::muted()
            }
        };
        match out.last_mut() {
            Some((n, c)) if *c == color => *n += i - start,
            _ => out.push((i - start, color)),
        }
    }
    out
}

impl CodeField {
    pub fn new(cx: &mut Context<Self>) -> CodeField {
        CodeField { editor: Editor::default(), focus: cx.focus_handle().tab_stop(true), mark: None, scroll: ScrollHandle::new(), origin: Point::default(), drawn: Vec::new(), column: None, selecting: false, follow: false }
    }

    pub fn text(&self) -> &str {
        &self.editor.value
    }

    /// Replaces the text from code, with nothing to undo.
    pub fn set(&mut self, text: &str, cx: &mut Context<Self>) {
        self.editor = Editor { value: text.replace("\r\n", "\n"), ..Default::default() };
        self.column = None;
        cx.notify();
    }

    pub fn mark(&mut self, line: Option<usize>) {
        self.mark = line;
    }

    /// The line a place is on, from 0, and where it begins.
    fn line_of(&self, at: usize) -> (usize, usize) {
        let before = &self.editor.value[..at];
        (before.matches('\n').count(), before.rfind('\n').map_or(0, |i| i + 1))
    }

    fn line_range(&self, n: usize) -> Range<usize> {
        let mut start = 0;
        for (i, l) in self.editor.value.split('\n').enumerate() {
            if i == n {
                return start..start + l.len();
            }
            start += l.len() + 1;
        }
        self.editor.value.len()..self.editor.value.len()
    }

    fn count(&self) -> usize {
        self.editor.value.matches('\n').count() + 1
    }

    fn x_of(&self, at: usize) -> Pixels {
        let (n, start) = self.line_of(at);
        self.drawn.get(n).map_or(px(0.), |l| l.x_for_index(at - start))
    }

    /// The place on a line that's nearest to a distance from its beginning.
    fn at_x(&self, n: usize, x: Pixels) -> usize {
        let range = self.line_range(n);
        let i = self.drawn.get(n).map_or(0, |l| l.closest_index_for_x(x)).min(range.len());
        self.editor.value[range.clone()].grapheme_indices(true).map(|(at, _)| at).chain([range.len()]).take_while(|at| *at <= i).last().unwrap_or(0) + range.start
    }

    fn go_to(&mut self, to: usize, select: bool) {
        let anchor = if select { self.editor.anchor } else { to };
        self.editor.select(anchor, to);
    }

    fn vertical(&mut self, by: isize, select: bool) {
        let (n, _) = self.line_of(self.editor.head);
        let x = self.column.unwrap_or_else(|| self.x_of(self.editor.head));
        let to = match n.checked_add_signed(by) {
            None => 0,
            Some(n) if n >= self.count() => self.editor.value.len(),
            Some(n) => self.at_x(n, x),
        };
        self.go_to(to, select);
        self.column = Some(x);
    }

    fn new_line(&mut self) {
        let e = &self.editor;
        let (_, start) = self.line_of(e.selection().start);
        let before = &e.value[start..e.selection().start];
        let mut indent: String = before.chars().take_while(|c| *c == ' ' || *c == '\t').collect();
        let closing = e.value[e.selection().end..].starts_with(['}', ']']);
        let opened = before.trim_end().ends_with(['{', '[']);
        let outer = indent.clone();
        if opened {
            indent += TAB;
        }
        let mut text = format!("\n{indent}");
        let end = e.selection().start + text.len();
        if opened && closing {
            text += &format!("\n{outer}");
        }
        self.editor.replace(self.editor.selection(), &text, Edit::Other);
        self.editor.select(end, end);
    }

    fn key_down(&mut self, e: &KeyDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        let m = e.keystroke.modifiers;
        let page = ((self.scroll.bounds().size.height / px(LINE)) as isize - 2).max(1);
        let line = self.line_range(self.line_of(self.editor.head).0);
        let step = if m.alt { Step::Word } else { Step::Character };
        let mut column = None;
        match e.keystroke.key.as_str() {
            "left" if m.platform => {
                // First to where the text begins, then to where the line does.
                let text = line.start + self.editor.value[line.clone()].len() - self.editor.value[line.clone()].trim_start().len();
                self.go_to(if self.editor.head == text { line.start } else { text }, m.shift)
            }
            "right" if m.platform => self.go_to(line.end, m.shift),
            "left" => self.editor.go(step, true, m.shift),
            "right" => self.editor.go(step, false, m.shift),
            "up" if m.platform => self.go_to(0, m.shift),
            "down" if m.platform => self.go_to(self.editor.value.len(), m.shift),
            key @ ("up" | "down" | "pageup" | "pagedown") => {
                self.vertical(match key { "up" => -1, "down" => 1, "pageup" => -page, _ => page }, m.shift);
                column = self.column;
            }
            "home" => self.go_to(line.start, m.shift),
            "end" => self.go_to(line.end, m.shift),
            "a" if m.control => self.go_to(line.start, m.shift),
            "e" if m.control => self.go_to(line.end, m.shift),
            "enter" if !m.platform => self.new_line(),
            // Leaves the field as everywhere else. Two spaces are what JSON is indented with.
            "tab" if m.modified() => return,
            "tab" => self.editor.replace(self.editor.selection(), TAB, Edit::Typing),
            "backspace" if m.platform => {
                if self.editor.selection().is_empty() {
                    self.editor.select(line.start, self.editor.head);
                }
                self.editor.replace(self.editor.selection(), "", Edit::Other)
            }
            "backspace" => self.editor.delete(step, true),
            "delete" => self.editor.delete(step, false),
            "k" if m.control => {
                let end = if line.end == self.editor.head { (line.end + 1).min(self.editor.value.len()) } else { line.end };
                self.editor.replace(self.editor.head..end, "", Edit::Other)
            }
            _ => return,
        }
        self.column = column;
        self.changed(window, cx);
        cx.stop_propagation();
    }

    /// Keeps the cursor in sight.
    fn changed(&mut self, _: &mut Window, cx: &mut Context<Self>) {
        self.follow = true;
        cx.notify();
    }

    fn index_at(&self, p: Point<Pixels>) -> usize {
        let n = ((p.y - self.origin.y) / px(LINE)).floor().max(0.) as usize;
        if n >= self.count() { self.editor.value.len() } else { self.at_x(n, (p.x - self.origin.x).max(px(0.))) }
    }

    fn mouse_down(&mut self, e: &MouseDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        window.focus(&self.focus);
        let at = self.index_at(e.position);
        match e.click_count {
            1 => self.go_to(at, e.modifiers.shift),
            2 => {
                let word = self.editor.word_at(at);
                self.editor.select(word.start, word.end)
            }
            _ => {
                let line = self.line_range(self.line_of(at).0);
                self.editor.select(line.start, (line.end + 1).min(self.editor.value.len()))
            }
        }
        self.selecting = e.click_count == 1;
        self.column = None;
        cx.notify();
    }

    fn mouse_move(&mut self, e: &MouseMoveEvent, window: &mut Window, cx: &mut Context<Self>) {
        if self.selecting && e.pressed_button == Some(MouseButton::Left) {
            self.go_to(self.index_at(e.position), true);
            self.changed(window, cx);
        }
    }

    fn layout(&mut self, bounds: Bounds<Pixels>, window: &mut Window) {
        self.origin = bounds.origin + point(px(GUTTER), px(TOP));
        let font = font("Menlo");
        let marked = self.editor.marked.clone();
        let mut at = 0;
        let lines: Vec<ShapedLine> = self
            .editor
            .value
            .split('\n')
            .map(|l| {
                let mut runs: Vec<TextRun> = pieces(l).into_iter().map(|(len, color)| TextRun { len, font: font.clone(), color: color.into(), background_color: None, underline: None, strikethrough: None }).collect();
                if marked.as_ref().is_some_and(|m| m.start >= at && m.end <= at + l.len()) {
                    runs.iter_mut().for_each(|r| r.underline = Some(UnderlineStyle { thickness: px(1.), color: None, wavy: false }));
                }
                at += l.len() + 1;
                window.text_system().shape_line(SharedString::from(l.to_string()), px(FONT_SIZE), &runs, None)
            })
            .collect();
        self.drawn = lines;
        if std::mem::take(&mut self.follow) {
            let (view, mut offset) = (self.scroll.bounds(), self.scroll.offset());
            let top = px(TOP + LINE * self.line_of(self.editor.head).0 as f32);
            offset.y = offset.y.min(view.size.height - top - px(LINE + TOP)).max(px(TOP) - top).min(px(0.));
            let x = self.x_of(self.editor.head) + px(GUTTER);
            offset.x = offset.x.min(view.size.width - x - px(24.)).max(px(GUTTER) - x).min(px(0.));
            if offset != self.scroll.offset() {
                self.scroll.set_offset(offset);
                window.request_animation_frame();
            }
        }
    }
}

fn paint(this: &Entity<CodeField>, bounds: Bounds<Pixels>, window: &mut Window, cx: &mut App) {
    let t = this.read(cx);
    let (origin, focus, focused) = (t.origin, t.focus.clone(), t.focus.is_focused(window));
    let selection = t.editor.selection();
    let (mark, lines) = (t.mark, t.drawn.clone());
    let head = t.line_of(t.editor.head).0;
    let caret = (focused && selection.is_empty()).then(|| Bounds::new(origin + point(t.x_of(t.editor.head), px(LINE * head as f32 + 1.)), size(px(CARET), px(LINE - 2.))));
    let selected: Vec<Bounds<Pixels>> = if selection.is_empty() {
        Vec::new()
    } else {
        (t.line_of(selection.start).0..=t.line_of(selection.end).0)
            .map(|n| {
                let line = t.line_range(n);
                let from = t.x_of(selection.start.max(line.start));
                // The end of a line that's selected as well shows as a little more.
                let to = if selection.end > line.end { t.x_of(line.end) + px(6.) } else { t.x_of(selection.end) };
                Bounds::new(origin + point(from, px(LINE * n as f32)), size(to - from, px(LINE)))
            })
            .collect()
    };
    let wide = Bounds::new(point(bounds.left(), origin.y), size(bounds.size.width, px(LINE)));
    if let Some(m) = mark {
        window.paint_quad(fill(Bounds { origin: wide.origin + point(px(0.), px(LINE * (m - 1) as f32)), ..wide }, Hsla::from(theme::red()).opacity(0.12)));
    }
    for s in selected {
        window.paint_quad(fill(s, theme::selection()));
    }
    let mut style = window.text_style();
    style.font_family = "Menlo".into();
    for (n, l) in lines.iter().enumerate() {
        let y = origin.y + px(LINE * n as f32);
        let color = if mark == Some(n + 1) { theme::red() } else if n == head && focused { theme::muted() } else { theme::faint() };
        let label = SharedString::from((n + 1).to_string());
        let run = TextRun { len: label.len(), font: style.font(), color: color.into(), background_color: None, underline: None, strikethrough: None };
        let number = window.text_system().shape_line(label, px(FONT_SIZE - 1.), &[run], None);
        let _ = number.paint(point(origin.x - px(14.) - number.width, y), px(LINE), window, cx);
        let _ = l.paint(point(origin.x, y), px(LINE), window, cx);
        #[cfg(feature = "drive")]
        window.note_text(&l.text, Bounds::new(point(origin.x, y), size(l.width, px(LINE))));
        window.note_access_text(Some(n as u64), &l.text, Bounds::new(point(origin.x, y), size(l.width, px(LINE))));
    }
    if let Some(c) = caret {
        window.paint_quad(fill(c, theme::accent()));
    }
    window.handle_input(&focus, ElementInputHandler::new(bounds, this.clone()), cx);
}

impl EntityInputHandler for CodeField {
    fn text_for_range(&mut self, range: Range<usize>, actual: &mut Option<Range<usize>>, _: &mut Window, _: &mut Context<Self>) -> Option<String> {
        let range = self.editor.range_from_utf16(&range);
        *actual = Some(self.editor.range_to_utf16(&range));
        Some(self.editor.value[range].to_string())
    }
    fn selected_text_range(&mut self, _: bool, _: &mut Window, _: &mut Context<Self>) -> Option<UTF16Selection> {
        Some(UTF16Selection { range: self.editor.range_to_utf16(&self.editor.selection()), reversed: self.editor.head < self.editor.anchor })
    }
    fn marked_text_range(&self, _: &mut Window, _: &mut Context<Self>) -> Option<Range<usize>> {
        self.editor.marked.as_ref().map(|m| self.editor.range_to_utf16(m))
    }
    fn unmark_text(&mut self, _: &mut Window, cx: &mut Context<Self>) {
        self.editor.marked = None;
        cx.notify();
    }
    fn replace_text_in_range(&mut self, range: Option<Range<usize>>, text: &str, window: &mut Window, cx: &mut Context<Self>) {
        let range = range.map(|r| self.editor.range_from_utf16(&r));
        self.editor.insert(range, text);
        self.column = None;
        self.changed(window, cx);
    }
    fn replace_and_mark_text_in_range(&mut self, range: Option<Range<usize>>, text: &str, selected: Option<Range<usize>>, window: &mut Window, cx: &mut Context<Self>) {
        let range = range.map(|r| self.editor.range_from_utf16(&r));
        let inside = Editor { value: text.to_string(), ..Default::default() };
        self.editor.compose(range, text, selected.map(|s| inside.range_from_utf16(&s)));
        self.changed(window, cx);
    }
    fn bounds_for_range(&mut self, range: Range<usize>, _: Bounds<Pixels>, _: &mut Window, _: &mut Context<Self>) -> Option<Bounds<Pixels>> {
        let range = self.editor.range_from_utf16(&range);
        let n = self.line_of(range.start).0;
        Some(Bounds::new(self.origin + point(self.x_of(range.start), px(LINE * n as f32)), size(px(1.), px(LINE))))
    }
    fn character_index_for_point(&mut self, p: Point<Pixels>, _: &mut Window, _: &mut Context<Self>) -> Option<usize> {
        Some(self.editor.to_utf16(self.index_at(p)))
    }
}

impl Render for CodeField {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let (this, that) = (cx.entity(), cx.entity());
        let widest = self.drawn.iter().map(|l| l.width).fold(px(0.), Pixels::max);
        div()
            .id("code")
            .access(|a| a.role(AccessRole::TextArea).label("JSON").value(self.editor.value.clone()).selection(self.editor.range_to_utf16(&self.editor.selection())))
            .key_context("TextInput")
            .track_focus(&self.focus)
            .size_full()
            .overflow_scroll()
            .track_scroll(&self.scroll)
            .cursor(CursorStyle::IBeam)
            .on_key_down(cx.listener(Self::key_down))
            .on_action(cx.listener(|t, _: &Undo, window, cx| {
                t.editor.go_back(false);
                t.changed(window, cx);
            }))
            .on_action(cx.listener(|t, _: &Redo, window, cx| {
                t.editor.go_back(true);
                t.changed(window, cx);
            }))
            .on_action(cx.listener(|t, _: &Copy, _, cx| t.copy(cx)))
            .on_action(cx.listener(|t, _: &Cut, window, cx| {
                t.copy(cx);
                t.editor.replace(t.editor.selection(), "", Edit::Other);
                t.changed(window, cx);
            }))
            .on_action(cx.listener(|t, _: &Paste, window, cx| {
                if let Some(text) = cx.read_from_clipboard().and_then(|c| c.text()) {
                    let text: String = text.replace("\r\n", "\n").chars().filter(|c| *c == '\n' || *c == '\t' || !c.is_control()).collect();
                    t.editor.replace(t.editor.selection(), &text, Edit::Other);
                    t.changed(window, cx);
                }
            }))
            .on_action(cx.listener(|t, _: &SelectAll, _, cx| {
                t.editor.select(0, t.editor.value.len());
                cx.notify();
            }))
            .on_mouse_down(MouseButton::Left, cx.listener(Self::mouse_down))
            .on_mouse_move(cx.listener(Self::mouse_move))
            .on_mouse_up(MouseButton::Left, cx.listener(|t, _, _, _| t.selecting = false))
            .on_mouse_up_out(MouseButton::Left, cx.listener(|t, _, _, _| t.selecting = false))
            .child(
                canvas(move |bounds, window, cx| this.update(cx, |t, _| t.layout(bounds, window)), move |bounds, _, window, cx| paint(&that, bounds, window, cx))
                    .min_w_full()
                    .w(widest + px(GUTTER + 24.))
                    .min_h_full()
                    .h(px(LINE * self.count() as f32 + 2. * TOP)),
            )
    }
}

impl CodeField {
    fn copy(&self, cx: &mut Context<Self>) {
        if !self.editor.selected().is_empty() {
            cx.write_to_clipboard(ClipboardItem::new_string(self.editor.selected().to_string()));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    // `use gpui::*` brings gpui's own `test` macro into scope, so name the standard one.
    #[::core::prelude::v1::test]
    fn json_has_its_colours() {
        let of = |s: &str| pieces(s).into_iter().map(|(n, c)| (n, if c == theme::green() { 's' } else if c == theme::blue() { 'n' } else if c == theme::text() { 'k' } else { '.' })).collect::<Vec<_>>();
        assert_eq!(of("  \"a\": \"b\\\"c\", 12"), [(2, '.'), (3, 'k'), (2, '.'), (6, 's'), (2, '.'), (2, 'n')]);
        assert_eq!(of("\"open"), [(5, 's')]);
        assert_eq!(of("\"end\\"), [(5, 's')]);
        assert_eq!(of("é true"), [(3, '.'), (4, 'n')]);
        for s in ["", "\"é\": [1.5e3, null]", "\u{1F600}\"", "{ // no"] {
            assert_eq!(pieces(s).iter().map(|p| p.0).sum::<usize>(), s.len(), "{s}");
        }
    }

    #[::core::prelude::v1::test]
    fn lines_and_new_ones() {
        let app = TestAppContext::single();
        let field = app.update(|cx| cx.new(CodeField::new));
        app.update(|cx| {
            field.update(cx, |f, cx| {
                f.set("{\n  \"a\": {}\n}", cx);
                assert_eq!((f.count(), f.line_of(4), f.line_range(1), f.line_range(2)), (3, (1, 2), 2..11, 12..13));
                // Between two braces it makes room.
                f.go_to(10, false);
                f.new_line();
                assert_eq!((f.text(), f.editor.head), ("{\n  \"a\": {\n    \n  }\n}", 15));
                f.editor.go_back(false);
                assert_eq!(f.text(), "{\n  \"a\": {}\n}");
                f.go_to(11, false);
                f.new_line();
                assert_eq!(f.text(), "{\n  \"a\": {}\n  \n}");
                f.vertical(-9, false);
                assert_eq!(f.editor.head, 0);
                f.vertical(99, true);
                assert_eq!(f.editor.selection(), 0..f.text().len());
            })
        });
    }
}
