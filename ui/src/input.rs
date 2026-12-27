//! A one-line text field on the platform's text input system, so every keyboard layout, accents,
//! input methods and paste work the same as anywhere else on the Mac.
use crate::terminal::Paste;
use gpui::prelude::*;
use gpui::*;

pub struct TextInput {
    pub value: String,
    placeholder: SharedString,
    pub focus: FocusHandle,
    marked: String,
}

impl TextInput {
    pub fn new(placeholder: &str, cx: &mut Context<Self>) -> Self {
        TextInput { value: String::new(), placeholder: placeholder.to_string().into(), focus: cx.focus_handle(), marked: String::new() }
    }

    pub fn clear(&mut self, cx: &mut Context<Self>) {
        self.value.clear();
        self.marked.clear();
        cx.notify();
    }

    fn key_down(&mut self, e: &KeyDownEvent, _: &mut Window, cx: &mut Context<Self>) {
        let ks = &e.keystroke;
        match ks.key.as_str() {
            "backspace" => {
                if ks.modifiers.platform {
                    self.value.clear();
                } else {
                    self.value.pop();
                }
            }
            // Leaves an empty field's Escape for whatever contains it, such as a dialog.
            "escape" if !self.value.is_empty() => self.value.clear(),
            _ => return,
        }
        cx.stop_propagation();
        cx.notify();
    }

    fn paste(&mut self, _: &Paste, _: &mut Window, cx: &mut Context<Self>) {
        if let Some(text) = cx.read_from_clipboard().and_then(|c| c.text()) {
            self.value.extend(text.chars().filter(|c| !c.is_control()));
            cx.notify();
        }
    }
}

impl EntityInputHandler for TextInput {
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
        self.value.extend(text.chars().filter(|c| !c.is_control()));
        cx.notify();
    }
    fn replace_and_mark_text_in_range(&mut self, _: Option<std::ops::Range<usize>>, text: &str, _: Option<std::ops::Range<usize>>, _: &mut Window, cx: &mut Context<Self>) {
        self.marked = text.to_string();
        cx.notify();
    }
    fn bounds_for_range(&mut self, _: std::ops::Range<usize>, bounds: Bounds<Pixels>, _: &mut Window, _: &mut Context<Self>) -> Option<Bounds<Pixels>> {
        Some(bounds)
    }
    fn character_index_for_point(&mut self, _: Point<Pixels>, _: &mut Window, _: &mut Context<Self>) -> Option<usize> {
        None
    }
}

impl Render for TextInput {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let focused = self.focus.is_focused(window);
        let empty = self.value.is_empty() && self.marked.is_empty();
        let this = cx.entity();
        let focus = self.focus.clone();
        div()
            .id("input")
            .key_context("TextInput")
            .track_focus(&self.focus)
            .relative()
            .flex()
            .flex_1()
            .min_w_0()
            .h_full()
            .items_center()
            .overflow_hidden()
            .cursor(CursorStyle::IBeam)
            .on_key_down(cx.listener(Self::key_down))
            .on_action(cx.listener(Self::paste))
            .when(!empty, |d| d.child(div().flex_none().whitespace_nowrap().text_color(rgb(0xe6e6ea)).child(format!("{}{}", self.value, self.marked))))
            .when(focused, |d| d.child(div().flex_none().w(px(1.5)).h(px(13.)).bg(rgb(0xd97757))))
            .when(empty && !focused, |d| d.child(div().truncate().text_color(rgb(0x55555f)).child(self.placeholder.clone())))
            .when(empty && focused, |d| d.child(div().ml_px().truncate().text_color(rgb(0x55555f)).child(self.placeholder.clone())))
            .child(
                canvas(|_, _, _| (), move |bounds, _, window, cx| window.handle_input(&focus, ElementInputHandler::new(bounds, this), cx))
                    .absolute()
                    .size_full(),
            )
    }
}
