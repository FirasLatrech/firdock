//! What settings are changed with: switches, choices and sliders, and the rows they stand in.
use super::*;

/// The state of something in a setting's row.
pub(super) enum Line {
    Says(String),
    Problem(String),
    Error(String),
}

pub(super) fn line(l: Line) -> Div {
    let row = |color: Rgba, name: Option<&str>, t: String| {
        div().flex().gap(px(6.)).text_xs().text_color(color).children(name.map(|n| div().pt(px(3.)).child(icon(n, 11.).text_color(color)))).child(div().flex_1().min_w_0().child(t))
    };
    match l {
        Line::Says(t) => row(muted(), None, t),
        Line::Problem(t) => row(amber(), Some("alert"), t),
        Line::Error(t) => row(red(), Some("alert"), t).access(|a| a.role(AccessRole::Status).said(true)),
    }
}

/// One thing that can be set: what it is, how it is now, and what changes it.
pub(super) fn setting_row(title: &str, lines: Vec<Line>, control: impl IntoElement) -> Div {
    let says = lines.iter().map(|(Line::Says(t) | Line::Problem(t) | Line::Error(t))| t.as_str()).collect::<Vec<_>>().join(" ");
    div()
        .access(|a| a.role(AccessRole::Naming).label(title.to_string()).help(says))
        .flex()
        .items_center()
        .gap_4()
        .px_3()
        .py(px(10.))
        .child(div().flex().flex_col().flex_1().min_w_0().gap(px(2.)).child(div().text_sm().text_color(text()).child(title.to_string())).children(lines.into_iter().map(line)))
        .child(div().flex_none().child(control))
}

/// A card of rows with a hairline between them.
pub(super) fn rows(all: Vec<AnyElement>) -> Div {
    let mut card = info_card();
    for (i, row) in all.into_iter().enumerate() {
        card = card.when(i > 0, |c| c.child(div().h(px(1.)).mx_3().bg(border()))).child(row);
    }
    card
}

/// On or off. While `busy` the Mac is being changed, and the switch waits for what comes of it.
pub(super) fn switch(id: impl Into<SharedString>, on: bool, busy: bool) -> Stateful<Div> {
    const KNOB: f32 = 14.;
    let id: SharedString = id.into();
    ringed(div().id(id))
        .access(|a| a.role(AccessRole::Switch).checked(on).disabled(busy))
        .focusable()
        .tab_stop(true)
        .flex()
        .items_center()
        .w(px(36.))
        .h(px(20.))
        .p(px(2.))
        .rounded_full()
        .bg(if on { accent().into() } else { white(0.13) })
        .when(on, |d| d.justify_end())
        .when(busy, |d| d.opacity(0.45))
        .when(!busy, |d| d.hover(|s| s.opacity(0.88)))
        .child(div().size(px(KNOB)).rounded_full().bg(if on { on_accent() } else { rgb(0xc4c4cc) }))
}

/// Something is being done. It turns, unless macOS has been asked for less motion.
pub(super) fn spinner(size: f32) -> AnyElement {
    let still = icon("loading", size).text_color(accent());
    if crate::mac::calm() {
        return still.into_any_element();
    }
    still.with_animation("spinner", Animation::new(Duration::from_millis(900)).repeat(), |s, part| s.with_transformation(Transformation::rotate(percentage(part)))).into_any_element()
}

/// One of a few answers, side by side.
pub(super) fn choice(id: impl Into<SharedString>, label: &str, on: bool) -> Stateful<Div> {
    let id: SharedString = id.into();
    ringed(div().id(id))
        .access(|a| a.role(AccessRole::Radio).selected(on))
        .focusable()
        .tab_stop(true)
        .flex()
        .flex_none()
        .items_center()
        .h(px(26.))
        .px(px(10.))
        .rounded_md()
        .text_xs()
        .text_color(if on { text() } else { muted() })
        .when(on, |d| d.bg(white(0.12)))
        .when(!on, |d| d.hover(|s| s.bg(white(0.05))))
        .child(label.to_string())
}

/// How much of something is used: a bar that fills up.
pub(super) fn meter(part: f32) -> Div {
    let part = part.clamp(0., 1.);
    div().access(|a| kit::progress(a, Some(part))).h(px(4.)).w_full().rounded_full().bg(white(0.08)).child(div().h_full().w(relative(part.max(if part > 0. { 0.01 } else { 0. }))).rounded_full().bg(accent()))
}

/// What a slider is about: the least and the most it allows, where it stands, and how much is used now.
#[derive(Clone, Copy)]
pub(super) struct Reach {
    pub least: u64,
    pub most: u64,
    pub value: u64,
    pub used: f32,
}

impl Reach {
    fn part(&self, v: f32) -> f32 {
        let (least, most) = (self.least as f32, self.most.max(self.least + 1) as f32);
        ((v - least) / (most - least)).clamp(0., 1.)
    }

    /// The value at a part of the way.
    pub fn at(&self, part: f32) -> u64 {
        self.least + (part.clamp(0., 1.) * (self.most - self.least) as f32).round() as u64
    }

    fn step(&self, by: i64) -> u64 {
        self.value.saturating_add_signed(by).clamp(self.least, self.most)
    }
}

/// A slider with what's used now under the limit it sets. `change` hears of each new value, and whether it's the
/// last one for now.
pub(super) fn slider(id: &'static str, range: Reach, dragging: bool, change: impl Fn(u64, bool, &mut Window, &mut App) + Clone + 'static) -> Stateful<Div> {
    const KNOB: f32 = 14.;
    let place = std::rc::Rc::new(std::cell::Cell::new(Bounds::<Pixels>::default()));
    let (seen, here) = (place.clone(), place.clone());
    let part_at = move |x: Pixels| {
        let b = place.get();
        ((x - b.left() - px(KNOB / 2.)) / (b.size.width - px(KNOB)).max(px(1.))).clamp(0., 1.)
    };
    let (down, key, told) = (change.clone(), change.clone(), change.clone());
    let at = part_at.clone();
    let knob = range.part(range.value as f32);
    ringed(div().id(id))
        .access(|a| {
            a.role(AccessRole::Slider)
                .number(range.value as f64, range.least as f64, range.most as f64)
                .on_adjust(move |more, window, cx| told(range.step(if more { 1 } else { -1 }), true, window, cx))
        })
        .focusable()
        .tab_stop(true)
        .relative()
        .w(px(180.))
        .h(px(22.))
        .rounded_md()
        .cursor(CursorStyle::PointingHand)
        .on_mouse_down(MouseButton::Left, move |e, window, cx| {
            cx.stop_propagation();
            down(range.at(at(e.position.x)), false, window, cx)
        })
        .on_key_down(move |e: &KeyDownEvent, window, cx| {
            let by = match e.keystroke.key.as_str() {
                "left" | "down" => -1,
                "right" | "up" => 1,
                "home" => i64::MIN / 2,
                "end" => i64::MAX / 2,
                _ => return,
            };
            cx.stop_propagation();
            key(range.step(by), true, window, cx)
        })
        .child(
            canvas(
                move |b, _, _| seen.set(b),
                // While it's dragged the pointer may be anywhere.
                move |_, _, window, _| {
                    if !dragging {
                        return;
                    }
                    let (moved, done, at) = (change.clone(), change.clone(), part_at.clone());
                    let to = part_at.clone();
                    let _ = &here;
                    window.on_mouse_event(move |e: &MouseMoveEvent, phase, window, cx| {
                        if phase.bubble() {
                            moved(range.at(at(e.position.x)), false, window, cx);
                        }
                    });
                    window.on_mouse_event(move |e: &MouseUpEvent, phase, window, cx| {
                        if phase.bubble() {
                            done(range.at(to(e.position.x)), true, window, cx);
                        }
                    });
                },
            )
            .absolute()
            .inset_0(),
        )
        .child(
            div().absolute().left(px(KNOB / 2.)).right(px(KNOB / 2.)).top(px(9.)).h(px(4.)).rounded_full().bg(white(0.08)).child(
                div().absolute().left_0().top_0().h_full().rounded_full().bg(white(0.2)).w(relative(knob)),
            ).child(
                div().absolute().left_0().top_0().h_full().rounded_full().bg(accent()).w(relative((range.used / range.most.max(1) as f32).clamp(0., 1.))),
            ),
        )
        .child(
            div().absolute().left_0().right(px(KNOB)).top(px(4.)).h(px(KNOB)).child(
                div().absolute().left(relative(knob)).size(px(KNOB)).rounded_full().bg(rgb(0xdcdce2)).shadow_md(),
            ),
        )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[::core::prelude::v1::test]
    fn a_slider_reaches_both_ends() {
        let r = Reach { least: 1, most: 16, value: 8, used: 0. };
        assert_eq!((r.at(0.), r.at(1.), r.at(2.), r.at(0.5)), (1, 16, 16, 9));
        assert_eq!((r.step(1), r.step(-1), r.step(i64::MAX / 2), r.step(i64::MIN / 2)), (9, 7, 16, 1));
        assert_eq!((r.part(1.), r.part(16.), r.part(0.)), (0., 1., 0.));
        // A Mac where there's nothing to choose.
        let one = Reach { least: 1, most: 1, value: 1, used: 0. };
        assert_eq!((one.at(0.7), one.part(1.)), (1, 0.));
    }
}
