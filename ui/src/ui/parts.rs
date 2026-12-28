//! Small pieces every screen is made of: icons, buttons, fields, cards. The colours are in `theme.rs`.
use super::*;
pub(super) use crate::theme::*;

/// Shows where the keyboard is, once Tab has been used. The element needs a border of its own, see `ringed`.
pub(super) fn ring(s: StyleRefinement) -> StyleRefinement {
    s.border_color(accent())
}

/// Room for the ring, and a click that leaves the keyboard where it is, as buttons on the Mac do.
pub(super) fn ringed(d: Stateful<Div>) -> Stateful<Div> {
    d.border_1().border_color(white(0.)).focus_visible(ring).on_mouse_down(MouseButton::Left, |_, window, _| window.prevent_default())
}

/// Whether Tab also stops at icon buttons, as set in macOS under Keyboard > Keyboard navigation. Without it,
/// Tab goes from one area to the next, and every button has a key or a menu item.
fn tab_everywhere() -> bool {
    use objc::{class, msg_send, sel, sel_impl};
    if cfg!(any(test, feature = "drive")) {
        return false;
    }
    unsafe {
        let app: *mut objc::runtime::Object = msg_send![class!(NSApplication), sharedApplication];
        let on: objc::runtime::BOOL = msg_send![app, isFullKeyboardAccessEnabled];
        on != objc::runtime::NO
    }
}

/// A text field in its box. `wrong` says under it why what's in it can't be taken, and turns the box red.
pub(super) fn field(input: &Entity<TextInput>, wrong: Option<&str>, window: &Window, cx: &App) -> Div {
    let focus = input.read(cx).focus.clone();
    let edge = if wrong.is_some() { red().into() } else if focus.is_focused(window) { accent().into() } else { white(0.1) };
    let trouble = wrong.map(str::to_string).unwrap_or_default();
    div()
        .access(|a| a.role(AccessRole::Naming).help(trouble))
        .flex()
        .flex_col()
        .child(
            div()
                .id(("field", input.entity_id()))
                .flex()
                .items_center()
                .h(px(30.))
                .px_2()
                .rounded_md()
                .bg(white(0.04))
                .border_1()
                .border_color(edge)
                .text_sm()
                .cursor(CursorStyle::IBeam)
                .child(input.clone())
                .on_click(move |_, window, _| window.focus(&focus)),
        )
        .children(wrong.filter(|w| !w.is_empty()).map(|w| div().access(|a| a.role(AccessRole::Status).said(false)).mt_1().text_xs().text_color(red()).child(w.to_string())))
}

pub(super) fn icon(name: &str, size: f32) -> Svg {
    svg().path(format!("icons/{name}.svg")).size(px(size)).flex_none()
}

/// A small label that follows the pointer after a short hover. The part after a tab is a shortcut.
pub(super) struct Tip(SharedString);

impl Render for Tip {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        if self.0.is_empty() {
            return div();
        }
        let (label, keys) = self.0.split_once('\t').unwrap_or((&self.0, ""));
        div()
            .font_family(FONT)
            .flex()
            .gap_2()
            .max_w(px(420.))
            .px_2()
            .py(px(4.))
            .rounded_md()
            .bg(rgb(0x26262e))
            .border_1()
            .border_color(white(0.1))
            .shadow_md()
            .text_xs()
            .text_color(text())
            .child(div().min_w_0().child(label.to_string()))
            .when(!keys.is_empty(), |d| d.child(div().flex_none().text_color(muted()).child(keys.to_string())))
    }
}

pub(super) fn tip(label: impl Into<SharedString>) -> impl Fn(&mut Window, &mut App) -> AnyView + 'static {
    let label: SharedString = label.into();
    move |_, cx| cx.new(|_| Tip(label.clone())).into()
}

/// A tooltip that also teaches the shortcut.
pub(super) fn tip_keys(label: &str, keys: &str) -> SharedString {
    format!("{label}\t{keys}").into()
}

/// A name on one line. If it's cut, resting the pointer on it shows all of it.
pub(super) fn name(id: impl Into<SharedString>, full: &str) -> Stateful<Div> {
    let id: SharedString = id.into();
    let full: SharedString = full.to_string().into();
    let shown = StyledText::new(full.clone());
    let layout = shown.layout().clone();
    div().id(id).min_w_0().truncate().child(shown).tooltip(move |_, cx| {
        let cut = layout.text() != full.as_ref();
        cx.new(|_| Tip(if cut { full.clone() } else { "".into() })).into()
    })
}

/// "1 container", "3 containers".
pub(super) fn plural(n: usize, what: &str) -> String {
    format!("{} {what}{}", data::fmt_count(n), if n == 1 { "" } else { "s" })
}

/// A small switch in a bar.
pub(super) fn chip(id: impl Into<ElementId>, label: impl Into<SharedString>, on: bool) -> Stateful<Div> {
    div()
        .id(id)
        .access(|a| a.role(AccessRole::Switch).checked(on))
        .flex()
        .flex_none()
        .items_center()
        .px_2()
        .h(px(22.))
        .rounded_md()
        .text_xs()
        .when(on, |d| d.bg(white(0.1)).text_color(text()))
        .when(!on, |d| d.text_color(muted()).hover(|s| s.bg(white(0.05)).text_color(text())).active(|s| s.bg(white(0.1))))
        .child(label.into())
}

/// The box of a choice that can be on or off.
pub(super) fn check_box(on: bool) -> Div {
    div()
        .access(|a| a.role(AccessRole::Tick).checked(on))
        .flex()
        .flex_none()
        .items_center()
        .justify_center()
        .size(px(14.))
        .rounded_sm()
        .border_1()
        .border_color(if on { accent().into() } else { white(0.3) })
        .when(on, |d| d.bg(accent()).child(icon("check", 11.).text_color(on_accent())))
}

/// A thin bar at the right edge that says where one is in something longer than its place, and can be pulled.
pub(super) fn scroll_bar(id: &'static str, handle: ScrollHandle) -> impl IntoElement {
    const WIDE: f32 = 6.;
    let (seen, held) = (handle.clone(), Rc::new(std::cell::Cell::new(None::<Pixels>)));
    let thumb = move |b: Bounds<Pixels>, h: &ScrollHandle| {
        let (view, more) = (b.size.height, h.max_offset().height);
        (more > px(1.) && view > px(40.)).then(|| {
            let tall = (view * (view / (view + more))).max(px(28.));
            let top = (view - tall) * (-h.offset().y / more).clamp(0., 1.);
            Bounds::new(point(b.right() - px(WIDE + 2.), b.top() + top), size(px(WIDE), tall))
        })
    };
    canvas(
        move |bounds, window, cx| window.use_keyed_state(id, cx, |_, _| held).read(cx).clone().pipe(|held| (bounds, held)),
        move |_, (bounds, held), window, cx| {
            let Some(t) = thumb(bounds, &seen) else { return };
            let color = white(if held.get().is_some() { 0.34 } else { 0.17 });
            window.paint_quad(fill(Bounds::new(t.origin + point(px(0.), px(2.)), size(t.size.width, t.size.height - px(4.))), color).corner_radii(px(WIDE / 2.)));
            let _ = cx;
            let zone = Bounds::new(point(t.left() - px(3.), t.top()), size(px(WIDE + 5.), t.size.height));
            let grab = held.clone();
            window.on_mouse_event(move |e: &MouseDownEvent, phase, _, cx| {
                if phase.capture() && e.button == MouseButton::Left && zone.contains(&e.position) {
                    grab.set(Some(e.position.y - zone.top()));
                    cx.stop_propagation();
                }
            });
            let (drag, view) = (held.clone(), window.current_view());
            window.on_mouse_event(move |e: &MouseMoveEvent, phase, _, cx| {
                let Some(at) = drag.get().filter(|_| phase.capture()) else { return };
                if e.pressed_button != Some(MouseButton::Left) {
                    return drag.set(None);
                }
                let part = (e.position.y - at - bounds.top()) / (bounds.size.height - zone.size.height).max(px(1.));
                handle.set_offset(point(handle.offset().x, -handle.max_offset().height * part.clamp(0., 1.)));
                cx.stop_propagation();
                cx.notify(view);
            });
            window.on_mouse_event(move |_: &MouseUpEvent, phase, window, _| {
                if phase.capture() && held.take().is_some() {
                    window.refresh();
                }
            });
        },
    )
    .absolute()
    .inset_0()
}

trait Pipe: Sized {
    fn pipe<R>(self, f: impl FnOnce(Self) -> R) -> R {
        f(self)
    }
}
impl<T> Pipe for T {}

/// Square icon button with a tooltip. SVGs don't inherit colour, so hover is wired through a group.
pub(super) fn icon_button(id: impl Into<SharedString>, name: &str, size: f32, label: impl Into<SharedString>) -> Stateful<Div> {
    let (id, label): (SharedString, SharedString) = (id.into(), label.into());
    let group = SharedString::from(format!("ib-{id}"));
    ringed(div().id(id))
        .focusable()
        .tab_stop(tab_everywhere())
        .group(group.clone())
        .relative()
        .flex()
        .flex_none()
        .items_center()
        .justify_center()
        .size(px(size + 12.))
        .rounded_md()
        .hover(|s| s.bg(white(0.08)))
        .active(|s| s.bg(white(0.14)))
        .children(named(label.clone()))
        .access(|a| a.label(label.clone()))
        .tooltip(tip(label))
        .child(icon(name, size).text_color(muted()).group_hover(group, |s| s.text_color(text())))
}

/// Tells a script what an icon is called, as `[Delete]`, because there's no text to find it by.
#[cfg(feature = "drive")]
fn named(label: SharedString) -> Option<impl IntoElement> {
    Some(canvas(|_, _, _| {}, move |bounds, _, window, _| window.note_text(&format!("[{label}]"), bounds)).absolute().size_full())
}

#[cfg(not(feature = "drive"))]
fn named(_: SharedString) -> Option<Div> {
    None
}

pub(super) fn button(id: impl Into<SharedString>, label: &str, primary: bool) -> Stateful<Div> {
    let id: SharedString = id.into();
    ringed(div().id(id))
        .focusable()
        .tab_stop(true)
        .flex()
        .flex_none()
        .items_center()
        .justify_center()
        .h(px(30.))
        .px_3()
        .rounded_lg()
        .text_sm()
        .when(primary, |d| d.bg(accent()).text_color(on_accent()).hover(|s| s.opacity(0.88)).active(|s| s.opacity(0.75)).focus_visible(|s| s.border_color(text())))
        .when(!primary, |d| d.bg(white(0.06)).text_color(text()).hover(|s| s.bg(white(0.1))).active(|s| s.bg(white(0.15))))
        .child(label.to_string())
}

/// A round badge for a container: an icon for what the image is, tinted by its name so the same image
/// always looks the same, and its state as a dot on the corner.
pub(super) fn image_base(image: &str) -> String {
    image.rsplit('/').next().unwrap_or(image).split([':', '@']).next().unwrap_or(image).to_lowercase()
}

/// "drive" for databases and stores, "globe" for web servers, "box" for anything else.
pub(super) fn image_kind(image: &str) -> &'static str {
    match image_base(image).as_str() {
        b if ["postgres", "mysql", "mariadb", "mongo", "redis", "valkey", "memcached", "clickhouse", "cassandra", "couchdb", "elasticsearch", "opensearch", "minio"].iter().any(|k| b.starts_with(k)) => "drive",
        b if ["nginx", "caddy", "traefik", "httpd", "haproxy", "envoy", "mailpit", "mailhog"].iter().any(|k| b.starts_with(k)) => "globe",
        _ => "box",
    }
}

/// Our own stack icon for Compose projects, in Firdock's colours.
pub(super) fn stack_icon() -> Img {
    static STACK: std::sync::OnceLock<std::sync::Arc<gpui::Image>> = std::sync::OnceLock::new();
    let image = STACK.get_or_init(|| std::sync::Arc::new(gpui::Image::from_bytes(ImageFormat::Svg, include_bytes!("../../assets/brand/stack.svg").to_vec()))).clone();
    img(image).size(px(30.)).flex_none()
}

/// Full-colour logos that are black or nearly so, and would be lost on the dark window.
const DARK_LOGOS: [&str; 16] =
    ["apachekafka", "debian", "ghost", "gradle", "haproxy", "influxdb", "mariadb", "mysql", "ollama", "opensearch", "perl", "pocketbase", "rust", "sentry", "typesense", "wordpress"];

/// A bundled full-colour logo as an image, decoded once per run.
pub(super) fn logo_image(slug: &str) -> Option<std::sync::Arc<gpui::Image>> {
    static CACHE: std::sync::OnceLock<std::sync::Mutex<HashMap<String, std::sync::Arc<gpui::Image>>>> = std::sync::OnceLock::new();
    let mut cache = CACHE.get_or_init(Default::default).lock().ok()?;
    if let Some(i) = cache.get(slug) {
        return Some(i.clone());
    }
    let image = std::sync::Arc::new(gpui::Image::from_bytes(ImageFormat::Svg, crate::logos::svg(slug)?.to_vec()));
    cache.insert(slug.to_string(), image.clone());
    Some(image)
}

pub(super) fn container_avatar(image: &str, logo: Option<&'static str>, state: Rgba) -> Div {
    avatar(&image_base(image), image_kind(image), logo, Some(state), 30.)
}

/// A round badge: the logo when there is one, else an icon on a colour taken from `name`. `state`
/// puts a status dot on the corner.
pub(super) fn avatar(name: &str, kind: &str, logo: Option<&'static str>, state: Option<Rgba>, size: f32) -> Div {
    const TINTS: [u32; 8] = [0x3b8ea5, 0x5a9e6f, 0xc4874a, 0x8a6fc2, 0xc0616b, 0x4f7fc9, 0x9a8a3c, 0x3fa392];
    let hash = name.bytes().fold(2166136261u32, |h, b| (h ^ b as u32).wrapping_mul(16777619));
    let tint = rgb(TINTS[(hash % TINTS.len() as u32) as usize]);
    let face = match logo.and_then(|l| crate::logos::COLORS.iter().find(|(k, _, _)| *k == l)) {
        // A full-colour logo stands on its own, filling the badge's space.
        Some((slug, _, true)) => {
            // Drawn in the background the first time. Until then the plain badge holds its place.
            let (kind, half) = (kind.to_string(), size * 0.5);
            let wait = move || div().size_full().rounded_full().bg(white(0.06)).flex().items_center().justify_center().child(icon(&kind, half).text_color(muted())).into_any_element();
            let face = logo_image(slug).map(|i| img(i).size_full().object_fit(ObjectFit::Contain).with_loading(wait));
            // Black ones, like Rust's, can't be seen on the dark window, so they stand on a light disc.
            let dark = DARK_LOGOS.contains(slug);
            div().size_full().flex().items_center().justify_center().when(dark, |d| d.rounded_full().bg(rgb(0xd8d8de)).p(px(size * 0.1))).children(face)
        }
        // A one-colour logo in its brand colour; near-black brands in light grey for the dark window.
        Some((slug, color, false)) => {
            let (r, g, b) = ((color >> 16) & 255, (color >> 8) & 255, color & 255);
            let tint = if r + g + b < 120 { 0xd8d8de } else { *color };
            div().size_full().flex().items_center().justify_center().child(svg().path(format!("logos/{slug}.svg")).size(px(size - 4.)).flex_none().text_color(rgb(tint)))
        }
        None => div().size_full().rounded_full().bg(tint).flex().items_center().justify_center().child(icon(kind, size * 0.5).text_color(rgb(0xffffff))),
    };
    div()
        .relative()
        .flex_none()
        .size(px(size))
        .child(face)
        .children(state.map(|c| div().absolute().right(px(-2.)).bottom(px(-2.)).size(px(11.)).rounded_full().bg(bg()).p(px(2.)).child(div().size_full().rounded_full().bg(c))))
}

/// A row action that stays quiet until the row is hovered.
pub(super) fn row_action(id: impl Into<SharedString>, name: &str, label: impl Into<SharedString>, group: &SharedString) -> Stateful<Div> {
    icon_button(id, name, 13., label).opacity(0.7).group_hover(group.clone(), |s| s.opacity(1.))
}

/// The card at the top of a detail pane: a badge, the name, what it is, and its state as a pill.
pub(super) fn detail_header(badge: Div, title: String, subtitle: String, pill: Option<(&str, Rgba)>) -> Div {
    div()
        .flex()
        .flex_none()
        .items_center()
        .gap_3()
        .p_3()
        .mb_1()
        .rounded_lg()
        .bg(white(0.03))
        .border_1()
        .border_color(border())
        .child(badge)
        .child(div().flex().flex_col().flex_1().min_w_0().child(name("header-title", &title).text_color(text())).child(name("header-sub", &subtitle).text_xs().text_color(muted())))
        .children(pill.map(|(label, color)| {
            div()
                .flex_none()
                .px_2()
                .py(px(2.))
                .rounded_full()
                .bg(Hsla::from(color).opacity(0.14))
                .text_xs()
                .text_color(color)
                .child(label.to_string())
        }))
}

pub(super) fn dot(color: Rgba) -> Div {
    div().flex_none().size(px(7.)).rounded_full().bg(color)
}

pub(super) fn empty_state(name: &str, title: &str, hint: &str) -> Div {
    div()
        .flex()
        .flex_col()
        .flex_1()
        .items_center()
        .justify_center()
        .gap_2()
        .px_6()
        .text_center()
        .child(icon(name, 26.).text_color(faint()))
        .child(div().mt_1().text_color(text()).child(title.to_string()))
        .child(div().text_xs().text_color(muted()).max_w(px(280.)).child(hint.to_string()))
}

pub(super) fn pane_title(title: String) -> Div {
    // In a narrow window its tabs and buttons may leave it no room at all, so it keeps a little.
    div().flex_1().min_w(px(36.)).flex().child(name("pane-title", &title).text_sm().text_color(text()))
}

pub(super) fn top_bar() -> Div {
    div().flex().flex_none().items_center().gap_1().h(px(44.)).px_3().border_b_1().border_color(border())
}

pub(super) fn info_row(label: &str, value: String) -> Div {
    div()
        .flex()
        .items_center()
        .justify_between()
        .gap_4()
        .h(px(32.))
        .px_3()
        .text_sm()
        .child(div().flex_none().text_color(muted()).child(label.to_string()))
        .child(name(format!("value-{label}"), &value).text_color(text()))
}

pub(super) fn info_card() -> Div {
    div().flex().flex_col().rounded_lg().bg(white(0.03)).border_1().border_color(border())
}

pub(super) fn section_label(s: &str) -> Div {
    div().mt_4().mb_1().px_1().text_xs().text_color(muted()).child(s.to_string())
}

pub(super) fn no_matches() -> Div {
    div().flex().flex_1().items_center().justify_center().text_xs().text_color(muted()).child("No matches")
}

pub(super) fn overlay() -> Stateful<Div> {
    // Occluding keeps clicks from reaching the rows underneath, and Tab stays within what comes next.
    let trap = canvas(|_, _, _| {}, |_, _, window, _| window.begin_modal()).absolute();
    div().id("overlay").absolute().inset_0().flex().items_center().justify_center().bg(hsla(0., 0., 0., 0.45)).occlude().child(trap)
}

pub(super) fn modal_card(width: f32) -> Stateful<Div> {
    div()
        .id("modal")
        .access(|a| a.role(AccessRole::Dialog))
        .flex()
        .flex_col()
        .w(px(width))
        .p_4()
        .rounded_xl()
        .bg(card())
        .border_1()
        .border_color(white(0.1))
        .shadow_lg()
        .on_click(|_, _, cx| cx.stop_propagation())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Logos come and go with `scripts/gen-logos.py`. A black one must not slip through.
    // `use gpui::*` brings gpui's own `test` macro into scope, so name the standard one.
    #[::core::prelude::v1::test]
    fn no_logo_is_lost_on_the_dark_window() {
        let light = |c: u32| {
            let l = |v: u32| ((v & 255) as f32 / 255.).powf(2.2);
            0.2126 * l(c >> 16) + 0.7152 * l(c >> 8) + 0.0722 * l(c)
        };
        for (slug, _, _) in crate::logos::COLORS.iter().filter(|c| c.2) {
            let svg = String::from_utf8_lossy(crate::logos::svg(slug).unwrap()).to_lowercase();
            let colors: Vec<u32> = svg
                .match_indices('#')
                .filter_map(|(i, _)| {
                    let hex: String = svg[i + 1..].chars().take_while(char::is_ascii_hexdigit).collect();
                    let hex = if hex.len() == 3 { hex.chars().flat_map(|c| [c, c]).collect() } else { hex };
                    u32::from_str_radix(&hex, 16).ok().filter(|_| hex.len() == 6)
                })
                .collect();
            let brightest = colors.iter().map(|c| light(*c)).fold(0., f32::max);
            let seen = (brightest + 0.05) / (light(0x16161a) + 0.05) >= 2.1;
            assert!(seen || DARK_LOGOS.contains(slug), "{slug} is too dark: put it in DARK_LOGOS");
        }
        assert!(DARK_LOGOS.iter().all(|d| crate::logos::svg(d).is_some()));
    }
}
