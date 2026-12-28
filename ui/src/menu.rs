//! Menus inside the window: for a right click on a row, or under a button that has more to offer. They
//! aren't the Mac's own, so they look like the rest of the app and a script can use them too.
//!
//! ```ignore
//! let items = vec![
//!     Item::new("Restart").icon("refresh").on_click(cx.listener(|t, _, window, cx| …)),
//!     Item::separator(),
//!     Item::new("Delete…").icon("delete").danger().on_click(cx.listener(…)),
//! ];
//! menu::open(At::Point(event.position), items, window, cx);
//! // Or under a button. The items are made when it's opened.
//! menu::button(icon_button("more", "more", 14., "More"), move |window, cx| root.update(cx, |t, cx| t.more_items(cx)))
//! ```
use crate::commands;
use crate::theme;
use gpui::prelude::*;
use gpui::*;
use std::cell::Cell;
use std::rc::Rc;

pub enum At {
    Point(Point<Pixels>),
    /// Below something, such as the button that opens it.
    Under(Bounds<Pixels>),
}

type Run = Rc<dyn Fn(&ClickEvent, &mut Window, &mut App)>;

pub struct Item {
    label: SharedString,
    icon: Option<SharedString>,
    keys: Option<SharedString>,
    action: Option<Box<dyn Action>>,
    run: Option<Run>,
    danger: bool,
    checked: bool,
    separator: bool,
}

impl Item {
    pub fn new(label: impl Into<SharedString>) -> Self {
        Item { label: label.into(), icon: None, keys: None, action: None, run: None, danger: false, checked: false, separator: false }
    }

    /// Does what the action's key does, in whatever had the keyboard before the menu, and shows that key.
    pub fn action(label: impl Into<SharedString>, action: impl Action) -> Self {
        let run = action.boxed_clone();
        Item { action: Some(action.boxed_clone()), ..Item::new(label) }.on_click(move |_, window, cx| window.dispatch_action(run.boxed_clone(), cx))
    }

    pub fn separator() -> Self {
        Item { separator: true, ..Item::new("") }
    }

    pub fn icon(mut self, name: &str) -> Self {
        self.icon = Some(format!("icons/{name}.svg").into());
        self
    }

    /// Shows the key that does the same.
    pub fn keys_of(mut self, action: impl Action) -> Self {
        self.action = Some(action.boxed_clone());
        self
    }

    /// It deletes something.
    pub fn danger(mut self) -> Self {
        self.danger = true;
        self
    }

    pub fn checked(mut self, on: bool) -> Self {
        self.checked = on;
        self
    }

    pub fn enabled(mut self, on: bool) -> Self {
        if !on {
            self.run = None;
        }
        self
    }

    pub fn on_click(mut self, f: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static) -> Self {
        self.run = Some(Rc::new(f));
        self
    }
}

struct Open {
    at: At,
    items: Vec<Item>,
    picked: Option<usize>,
    focus: FocusHandle,
    /// What had the keyboard before, to give it back.
    before: Option<FocusHandle>,
}

#[derive(Default)]
struct Current(Option<Open>);
impl Global for Current {}

pub fn open(at: At, mut items: Vec<Item>, window: &mut Window, cx: &mut App) {
    close(window, cx);
    for i in items.iter_mut() {
        i.keys = i.action.as_ref().and_then(|a| commands::keys_for(a.as_ref(), window)).map(Into::into);
    }
    let (focus, before) = (cx.focus_handle(), window.focused(cx));
    window.focus(&focus);
    // The click that opens it would otherwise give the keyboard to what it's on.
    window.prevent_default();
    cx.set_global(Current(Some(Open { at, items, picked: None, focus, before })));
    window.refresh();
}

fn take(window: &mut Window, cx: &mut App) -> Option<Open> {
    let open = cx.default_global::<Current>().0.take()?;
    match &open.before {
        Some(f) => window.focus(f),
        None => window.blur(),
    }
    window.refresh();
    Some(open)
}

pub fn close(window: &mut Window, cx: &mut App) {
    take(window, cx);
}

/// Makes a button open a menu under itself.
pub fn button(button: Stateful<Div>, items: impl Fn(&mut Window, &mut App) -> Vec<Item> + 'static) -> Stateful<Div> {
    let place = Rc::new(Cell::new(Bounds::default()));
    let seen = place.clone();
    button
        .relative()
        .child(canvas(move |bounds, _, _| seen.set(bounds), |_, _, _, _| {}).absolute().inset_0())
        .on_click(move |_, window, cx| {
            cx.stop_propagation();
            let items = items(window, cx);
            open(At::Under(place.get()), items, window, cx);
        })
}

fn pick(i: usize, event: &ClickEvent, window: &mut Window, cx: &mut App) {
    // An item that can't be used now leaves the menu open.
    let Some(run) = cx.default_global::<Current>().0.as_ref().and_then(|o| o.items.get(i)?.run.clone()) else { return };
    take(window, cx);
    run(event, window, cx);
}

/// The next item that can be used, in either direction, round and round.
fn step(items: &[Item], from: Option<usize>, back: bool) -> Option<usize> {
    let n = items.len();
    let first = from.map_or(if back { n } else { n.wrapping_sub(1) }, |i| i);
    (1..=n).map(|d| if back { (first + n * 2 - d) % n } else { (first.wrapping_add(d)) % n }).find(|i| items[*i].run.is_some())
}

fn key_down(e: &KeyDownEvent, window: &mut Window, cx: &mut App) {
    let Some(open) = cx.default_global::<Current>().0.as_mut() else { return };
    match e.keystroke.key.as_str() {
        "down" => open.picked = step(&open.items, open.picked, false),
        "up" => open.picked = step(&open.items, open.picked, true),
        "home" | "pageup" => open.picked = step(&open.items, None, false),
        "end" | "pagedown" => open.picked = step(&open.items, None, true),
        "enter" | "space" => {
            if let Some(i) = open.picked {
                pick(i, &ClickEvent::default(), window, cx);
            }
        }
        "escape" => close(window, cx),
        // The first letter of an item goes there, and once more to the next one with it.
        c if c.chars().count() == 1 && !e.keystroke.modifiers.modified() => {
            let starts = |i: &usize| open.items[*i].run.is_some() && open.items[*i].label.to_lowercase().starts_with(c);
            let n = open.items.len();
            let from = open.picked.map_or(0, |i| i + 1);
            if let Some(i) = (from..from + n).map(|i| i % n).find(starts) {
                open.picked = Some(i);
            }
        }
        _ => {}
    }
    cx.stop_propagation();
    window.refresh();
}

/// The open menu, if any. The window puts this on top of everything else.
pub fn layer(window: &Window, cx: &App) -> Option<impl IntoElement> {
    let open = cx.try_global::<Current>()?.0.as_ref()?;
    let any_icon = open.items.iter().any(|i| i.icon.is_some() || i.checked);
    let rows = open.items.iter().enumerate().map(|(i, item)| {
        if item.separator {
            return div().h(px(1.)).my(px(4.)).mx(px(6.)).bg(theme::white(0.08)).into_any_element();
        }
        let on = open.picked == Some(i) && item.run.is_some();
        let color = match item.run {
            None => theme::faint(),
            Some(_) if item.danger => theme::red(),
            Some(_) => theme::text(),
        };
        let mark = if item.checked { Some("icons/check.svg".into()) } else { item.icon.clone() };
        div()
            .id(("item", i))
            .access(|a| {
                let words = if item.checked { format!("{}, on", item.label) } else { item.label.to_string() };
                a.role(AccessRole::MenuItem).label(words).selected(on).disabled(item.run.is_none())
            })
            .flex()
            .items_center()
            .gap_2()
            .h(px(28.))
            .px_2()
            .rounded_md()
            .text_sm()
            .text_color(color)
            .when(on, |d| d.bg(if item.danger { Hsla::from(theme::red()).opacity(0.14) } else { theme::white(0.09) }))
            .when(any_icon, |d| d.child(div().flex_none().size(px(14.)).children(mark.map(|m| svg().path(m).size(px(14.)).text_color(if item.danger { color } else { theme::muted() })))))
            .child(div().flex_1().whitespace_nowrap().child(item.label.clone()))
            .children(item.keys.clone().map(|k| div().flex_none().pl_4().text_xs().text_color(theme::muted()).child(k)))
            .on_hover(move |over, window, cx| {
                if let Some(o) = cx.default_global::<Current>().0.as_mut() {
                    if *over {
                        o.picked = Some(i);
                    } else if o.picked == Some(i) {
                        o.picked = None;
                    }
                    window.refresh();
                }
            })
            .on_click(move |e, window, cx| {
                cx.stop_propagation();
                pick(i, e, window, cx)
            })
            .into_any_element()
    });
    let list = div()
        .id("menu")
        .access(|a| a.role(AccessRole::Menu).label("Menu"))
        .occlude()
        .track_focus(&open.focus)
        .on_key_down(key_down)
        .flex()
        .flex_col()
        .min_w(px(180.))
        .max_w(px(360.))
        .p(px(4.))
        .rounded_lg()
        .bg(theme::card())
        .border_1()
        .border_color(theme::white(0.12))
        .shadow_lg()
        .children(rows);
    let (place, corner) = match &open.at {
        At::Point(p) => (*p, Corner::TopLeft),
        // Under a button in the right half its right edges line up, so the menu stays by it.
        At::Under(b) if b.center().x > window.viewport_size().width / 2. => (b.bottom_right() + point(px(0.), px(4.)), Corner::TopRight),
        At::Under(b) => (b.bottom_left() + point(px(0.), px(4.)), Corner::TopLeft),
    };
    let away = |_: &MouseDownEvent, window: &mut Window, cx: &mut App| {
        cx.stop_propagation();
        close(window, cx);
    };
    Some(
        div()
            .absolute()
            .inset_0()
            .occlude()
            .on_mouse_down(MouseButton::Left, away)
            .on_mouse_down(MouseButton::Right, away)
            .child(anchored().position(place).anchor(corner).snap_to_window_with_margin(px(8.)).child(list)),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    // `use gpui::*` brings gpui's own `test` macro into scope, so name the standard one.
    #[::core::prelude::v1::test]
    fn arrows_skip_what_cannot_be_used() {
        let on = |l: &'static str| Item::new(l).on_click(|_, _, _| {});
        let items = [Item::new("off"), on("a"), Item::separator(), on("b"), Item::new("off")];
        assert_eq!((step(&items, None, false), step(&items, None, true)), (Some(1), Some(3)));
        assert_eq!((step(&items, Some(1), false), step(&items, Some(3), false)), (Some(3), Some(1)));
        assert_eq!((step(&items, Some(1), true), step(&items, Some(3), true)), (Some(3), Some(1)));
        assert_eq!(step(&[], None, false), None);
        assert_eq!(step(&[Item::new("off")], None, true), None);
    }
}
