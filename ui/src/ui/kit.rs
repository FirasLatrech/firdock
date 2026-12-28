//! What sheets, menus and pages of actions are made of.
use super::*;
use crate::work::Stage;

pub(super) const MONO: &str = "Menlo";

/// What's in a field, without spaces around it.
pub(super) fn text_of(input: &Entity<TextInput>, cx: &App) -> String {
    input.read(cx).value.trim().to_string()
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
            .access(|a| a.label(title.to_string()))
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
    if blocked { b.opacity(0.4).cursor_default().access(|a| a.disabled(true)) } else { b.cursor_pointer() }
}

/// Choices side by side, one of them picked.
pub(super) fn segments<T: Copy + PartialEq + 'static>(id: &'static str, options: &[(T, &'static str)], picked: T, pick: impl Fn(T, &mut Window, &mut App) + 'static) -> Div {
    let pick = std::rc::Rc::new(pick);
    div().access(|a| a.role(AccessRole::RadioGroup)).flex().flex_none().p(px(2.)).gap(px(2.)).rounded_lg().bg(white(0.04)).children(options.iter().enumerate().map(|(i, &(value, label))| {
        let on = value == picked;
        let pick = pick.clone();
        div()
            .id((id, i))
            .access(|a| a.role(AccessRole::Radio).selected(on))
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
pub(super) fn tick_box(on: Option<bool>) -> Div {
    let filled = on != Some(false);
    div()
        .access(|a| a.role(AccessRole::Tick).checked(on))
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
    div().access(|a| progress(a, fraction).label("Progress")).w_full().h(px(height)).rounded_full().overflow_hidden().bg(white(0.07)).children(fraction.map(|f| div().h_full().w(relative(f.clamp(0., 1.))).rounded_full().bg(color)))
}

/// Tells an assistive tool how much of something is done or used, if that's known.
pub(super) fn progress(a: Access, part: Option<f32>) -> Access {
    let a = a.role(AccessRole::Progress);
    match part {
        Some(p) => a.number((p.clamp(0., 1.) * 100.).round() as f64, 0., 100.),
        None => a,
    }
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
    let line = div().mt_1().px_1().text_xs().text_color(if wrong { red() } else { muted() }).child(words.into());
    if wrong { line.access(|a| a.role(AccessRole::Status).said(false)) } else { line }
}

/// Something to know before going on, or what went wrong.
pub(super) fn notice(name: &str, color: Rgba, title: impl Into<SharedString>, body: impl Into<SharedString>) -> Div {
    let body: SharedString = body.into();
    div()
        .access(|a| a.role(AccessRole::Status).said(color == red()))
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

/// More that can be deleted along with something. It's never chosen beforehand.
pub(super) struct Extra {
    pub label: String,
    pub items: Vec<String>,
    pub warning: String,
    pub on: bool,
}

/// A question before something that can't be undone.
pub(super) struct Ask {
    pub title: String,
    /// What will happen, naming what's deleted.
    pub words: String,
    /// What goes, under a heading for each kind. Red ones hold data.
    pub lists: Vec<(String, Vec<String>, bool)>,
    pub extra: Option<Extra>,
    /// The button that does it, and what it says when the extra is chosen.
    pub go: String,
    pub go_extra: Option<String>,
    /// Told whether the extra was chosen.
    pub act: std::rc::Rc<dyn Fn(&mut Root, bool, &mut Window, &mut Context<Root>)>,
}

/// Like `button`, for what deletes something.
pub(super) fn red_button(id: &'static str, label: &str) -> Stateful<Div> {
    button(id, label, true).bg(red())
}

impl Root {
    pub(super) fn ask(&mut self, ask: Ask, cx: &mut Context<Self>) {
        self.actions.ask = Some(ask);
        cx.notify();
    }

    pub(super) fn render_ask(&mut self, window: &Window, cx: &mut Context<Self>) -> Option<AnyElement> {
        let ask = self.actions.ask.as_ref()?;
        let on = ask.extra.as_ref().is_some_and(|e| e.on);
        let words = (!ask.words.is_empty()).then(|| div().mt_1().child(ask.words.clone()));
        let lists = ask.lists.iter().map(|(head, names, data)| {
            div()
                .flex()
                .flex_col()
                .mt_2()
                .child(div().text_color(if *data { red() } else { text() }).child(head.clone()))
                .children(names.iter().map(|n| div().pl_3().truncate().text_xs().child(n.clone())))
        });
        let body = div().flex().flex_col().text_sm().text_color(muted()).children(words).children(lists).children(ask.extra.as_ref().map(|e| {
            div()
                .flex()
                .flex_col()
                .mt_3()
                .p_3()
                .gap_1()
                .rounded_lg()
                .bg(if on { Hsla::from(red()).opacity(0.07) } else { white(0.03) })
                .border_1()
                .border_color(if on { Hsla::from(red()).opacity(0.25) } else { border().into() })
                .child(div().id("ask-extra").flex().items_center().gap_2().text_color(text()).cursor_pointer().child(tick_box(Some(on))).child(e.label.clone()).on_click(cx.listener(|t, _, _, cx| {
                    if let Some(e) = t.actions.ask.as_mut().and_then(|a| a.extra.as_mut()) {
                        e.on = !e.on;
                    }
                    cx.notify();
                })))
                .children(e.items.iter().map(|i| div().pl(px(22.)).text_xs().truncate().child(i.clone())))
                .when(on, |d| d.child(div().pl(px(22.)).pt_1().text_xs().text_color(red()).child(e.warning.clone())))
        }));
        let go = if on { ask.go_extra.as_ref().unwrap_or(&ask.go) } else { &ask.go }.clone();
        let act = ask.act.clone();
        let yes = std::rc::Rc::new(move |t: &mut Root, window: &mut Window, cx: &mut Context<Root>| {
            t.actions.ask = None;
            act(t, on, window, cx);
            cx.notify();
        });
        let foot = sheet_foot(None)
            .child(button("ask-cancel", "Cancel", false).track_focus(&self.dialog_focus).cursor_pointer().on_click(cx.listener(|t, _, _, cx| {
                t.actions.ask = None;
                cx.notify();
            })))
            .child(red_button("ask-go", &go).on_click({
                let yes = yes.clone();
                cx.listener(move |t, _, window, cx| yes(t, window, cx))
            }));
        let card = sheet(420., &ask.title, body, foot, window);
        Some(Self::question(card, move |t, window, cx| yes(t, window, cx), cx).into_any_element())
    }
}
