//! What sheets, menus and pages of actions are made of.
use super::*;
use crate::work::Stage;

/// Amber, for what deserves a second look.
pub(super) fn amber() -> Rgba { rgb(0xf5c66d) }

pub(super) fn text_of(input: &Entity<TextInput>, cx: &App) -> String {
    input.read(cx).value.trim().to_string()
}

pub(super) fn set_text(input: &Entity<TextInput>, value: &str, cx: &mut App) {
    input.update(cx, |i, cx| {
        i.value = value.to_string();
        cx.notify();
    });
}

/// Moves the focus on, or back, among a sheet's fields.
pub(super) fn cycle(fields: &[FocusHandle], back: bool, window: &mut Window) {
    let now = fields.iter().position(|f| f.is_focused(window));
    let next = match (now, back) {
        (Some(i), false) => (i + 1) % fields.len(),
        (Some(i), true) => (i + fields.len() - 1) % fields.len(),
        (None, _) => 0,
    };
    if let Some(f) = fields.get(next) {
        window.focus(f);
    }
}

/// A sheet over the window. It's never taller than the window: `body` scrolls, and what's above and below
/// it stays in sight.
pub(super) fn sheet(width: f32, title: &str, body: impl IntoElement, foot: impl IntoElement, window: &Window) -> Stateful<Div> {
    let size = window.viewport_size();
    overlay().child(
        modal_card(width)
            .max_w(size.width - px(24.))
            .max_h(size.height - px(24.))
            .p_0()
            .child(div().flex_none().px_4().pt_4().pb_1().text_color(text()).child(title.to_string()))
            .child(div().id("sheet-body").flex().flex_col().flex_1().min_h_0().overflow_y_scroll().px_4().pb_1().child(body))
            .child(div().flex_none().px_4().pt_3().pb_4().child(foot)),
    )
}

/// The buttons at the bottom of a sheet, with room for a word on the left.
pub(super) fn sheet_foot(left: Option<AnyElement>) -> Div {
    div().flex().items_center().justify_end().gap_2().child(div().flex_1().min_w_0().children(left))
}

/// A button that can't be pressed right now.
pub(super) fn unless(blocked: bool, b: Stateful<Div>) -> Stateful<Div> {
    if blocked { b.opacity(0.4).cursor_default() } else { b.cursor_pointer() }
}

/// The frame around a text field.
pub(super) fn field(id: impl Into<SharedString>, input: &Entity<TextInput>, wrong: bool, window: &Window, cx: &App) -> Stateful<Div> {
    let focus = input.read(cx).focus.clone();
    let focused = focus.is_focused(window);
    div()
        .id(id.into())
        .flex()
        .items_center()
        .min_w_0()
        .h(px(30.))
        .px_2()
        .rounded_md()
        .bg(white(0.04))
        .border_1()
        .border_color(if wrong { Hsla::from(red()).opacity(0.7) } else if focused { Hsla::from(accent()).opacity(0.7) } else { white(0.08) })
        .text_sm()
        .child(input.clone())
        .on_click(move |_, window, _| window.focus(&focus))
}

/// Choices side by side, one of them picked.
pub(super) fn segments<T: Copy + PartialEq + 'static>(id: &'static str, options: &[(T, &'static str)], picked: T, pick: impl Fn(T, &mut Window, &mut App) + 'static) -> Div {
    let pick = std::rc::Rc::new(pick);
    div().flex().flex_none().p(px(2.)).gap(px(2.)).rounded_lg().bg(white(0.04)).children(options.iter().enumerate().map(|(i, &(value, label))| {
        let on = value == picked;
        let pick = pick.clone();
        div()
            .id((id, i))
            .flex()
            .items_center()
            .px_2()
            .h(px(24.))
            .rounded_md()
            .text_xs()
            .cursor_pointer()
            .when(on, |d| d.bg(white(0.1)).text_color(text()))
            .when(!on, |d| d.text_color(muted()).hover(|s| s.bg(white(0.05)).text_color(text())))
            .child(label)
            .on_click(move |_, window, cx| pick(value, window, cx))
    }))
}

/// The box of a checkbox. `on` is None when only some of what it stands for is picked.
pub(super) fn check_box(on: Option<bool>) -> Div {
    let filled = on != Some(false);
    div()
        .flex()
        .flex_none()
        .items_center()
        .justify_center()
        .size(px(14.))
        .rounded_sm()
        .border_1()
        .border_color(if filled { accent().into() } else { white(0.28) })
        .when(filled, |d| d.bg(accent()))
        .when(on == Some(true), |d| d.child(icon("check", 11.).text_color(rgb(0x16161a))))
        .when(on.is_none(), |d| d.child(div().w(px(7.)).h(px(1.5)).bg(rgb(0x16161a))))
}

/// How far something is. Without a number it's only a track, and the words beside it say what happens.
pub(super) fn bar(fraction: Option<f32>, color: Rgba, height: f32) -> Div {
    div().w_full().h(px(height)).rounded_full().overflow_hidden().bg(white(0.07)).children(fraction.map(|f| div().h_full().w(relative(f.clamp(0., 1.))).rounded_full().bg(color)))
}

pub(super) fn stage_icon(stage: Stage) -> Svg {
    match stage {
        Stage::Done => icon("check", 13.).text_color(green()),
        Stage::Failed => icon("alert", 13.).text_color(red()),
        Stage::Working => icon("loading", 13.).text_color(accent()),
        Stage::Waiting => icon("loading", 13.).text_color(faint()),
    }
}

/// A line of small text under a field: a hint, or what's wrong with it.
pub(super) fn hint(words: impl Into<SharedString>, wrong: bool) -> Div {
    div().mt_1().px_1().text_xs().text_color(if wrong { red() } else { muted() }).child(words.into())
}

/// Something to know before going on, or what went wrong.
pub(super) fn notice(name: &str, color: Rgba, title: impl Into<SharedString>, body: impl Into<SharedString>) -> Div {
    let body: SharedString = body.into();
    div()
        .flex()
        .items_start()
        .gap_3()
        .p_3()
        .rounded_lg()
        .bg(Hsla::from(color).opacity(0.07))
        .border_1()
        .border_color(Hsla::from(color).opacity(0.25))
        .child(div().pt(px(2.)).child(icon(name, 15.).text_color(color)))
        .child(
            div()
                .flex()
                .flex_col()
                .flex_1()
                .min_w_0()
                .gap(px(2.))
                .child(div().text_sm().text_color(text()).child(title.into()))
                .when(!body.is_empty(), |d| d.child(div().text_xs().text_color(muted()).child(body))),
        )
}

/// One thing a menu offers. None in a list of them draws a line.
pub(super) struct Choice {
    pub icon: &'static str,
    pub label: SharedString,
    /// Deletes something.
    pub red: bool,
    /// Why it can't be picked now.
    pub off: Option<SharedString>,
    pub act: std::rc::Rc<dyn Fn(&mut Root, &mut Window, &mut Context<Root>)>,
}

impl Choice {
    pub fn new(icon: &'static str, label: impl Into<SharedString>, act: impl Fn(&mut Root, &mut Window, &mut Context<Root>) + 'static) -> Option<Choice> {
        Some(Choice { icon, label: label.into(), red: false, off: None, act: std::rc::Rc::new(act) })
    }
}

pub(super) fn red_choice(choice: Option<Choice>) -> Option<Choice> {
    choice.map(|c| Choice { red: true, ..c })
}

pub(super) fn off_choice(choice: Option<Choice>, why: Option<&str>) -> Option<Choice> {
    choice.map(|c| Choice { off: why.map(|w| w.to_string().into()), ..c })
}

/// An open menu: what's in it, and the corner it hangs from.
pub(super) struct OpenMenu {
    pub at: Point<Pixels>,
    pub choices: Vec<Option<Choice>>,
}

impl Root {
    pub(super) fn open_menu(&mut self, at: Point<Pixels>, choices: Vec<Option<Choice>>, cx: &mut Context<Self>) {
        self.actions.menu = Some(OpenMenu { at, choices });
        cx.notify();
    }

    pub(super) fn render_menu(&mut self, cx: &mut Context<Self>) -> Option<AnyElement> {
        let menu = self.actions.menu.as_ref()?;
        let close = |t: &mut Root, cx: &mut Context<Root>| {
            t.actions.menu = None;
            cx.notify();
        };
        let mut list = div().id("menu").flex().flex_col().min_w(px(190.)).max_w(px(300.)).p_1().rounded_lg().bg(card()).border_1().border_color(white(0.12)).shadow_lg().occlude();
        for (i, choice) in menu.choices.iter().enumerate() {
            let Some(c) = choice else {
                list = list.child(div().h(px(1.)).my_1().mx_2().bg(white(0.08)));
                continue;
            };
            let color = if c.red { red() } else { text() };
            let (act, off) = (c.act.clone(), c.off.clone());
            list = list.child(
                div()
                    .id(("choice", i))
                    .flex()
                    .items_center()
                    .gap(px(10.))
                    .h(px(28.))
                    .px_2()
                    .rounded_md()
                    .text_sm()
                    .when(off.is_some(), |d| d.opacity(0.45))
                    .when(off.is_none(), |d| d.cursor_pointer().hover(|s| s.bg(white(0.08))))
                    .child(icon(c.icon, 14.).text_color(if c.red { red() } else { muted() }))
                    .child(div().flex_1().min_w_0().truncate().text_color(color).child(c.label.clone()))
                    .when_some(off.clone(), |d, why| d.tooltip(tip(why)))
                    .on_click(cx.listener(move |t, _, window, cx| {
                        if off.is_none() {
                            t.actions.menu = None;
                            act(t, window, cx);
                            cx.notify();
                        }
                    })),
            );
        }
        Some(
            div()
                .id("menu-backdrop")
                .absolute()
                .inset_0()
                .occlude()
                .on_mouse_down(MouseButton::Left, cx.listener(move |t, _, _, cx| close(t, cx)))
                .on_mouse_down(MouseButton::Right, cx.listener(move |t, _, _, cx| close(t, cx)))
                .child(anchored().position(menu.at).snap_to_window_with_margin(px(8.)).child(list.on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())))
                .into_any_element(),
        )
    }
}
