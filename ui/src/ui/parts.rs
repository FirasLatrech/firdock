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
    div()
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
        .children(wrong.filter(|w| !w.is_empty()).map(|w| div().mt_1().text_xs().text_color(red()).child(w.to_string())))
}

pub(super) fn icon(name: &str, size: f32) -> Svg {
    svg().path(format!("icons/{name}.svg")).size(px(size)).flex_none()
}

/// A small label that follows the pointer after a short hover.
pub(super) struct Tip(SharedString);

impl Render for Tip {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        div()
            .font_family(FONT)
            .px_2()
            .py(px(4.))
            .rounded_md()
            .bg(rgb(0x26262e))
            .border_1()
            .border_color(white(0.1))
            .shadow_md()
            .text_xs()
            .text_color(text())
            .child(self.0.clone())
    }
}

pub(super) fn tip(label: impl Into<SharedString>) -> impl Fn(&mut Window, &mut App) -> AnyView + 'static {
    let label: SharedString = label.into();
    move |_, cx| cx.new(|_| Tip(label.clone())).into()
}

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
        Some((slug, _, true)) => div()
            .size_full()
            .flex()
            .items_center()
            .justify_center()
            .children(logo_image(slug).map(|i| img(i).size_full().object_fit(ObjectFit::Contain))),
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
    icon_button(id, name, 13., label).opacity(0.55).group_hover(group.clone(), |s| s.opacity(1.))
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
        .child(div().flex().flex_col().flex_1().min_w_0().child(div().truncate().text_color(text()).child(title)).child(div().truncate().text_xs().text_color(muted()).child(subtitle)))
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
    div().flex_1().min_w_0().truncate().text_sm().text_color(text()).child(title)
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
        .child(div().min_w_0().truncate().text_color(text()).child(value))
}

pub(super) fn info_card() -> Div {
    div().flex().flex_col().rounded_lg().bg(white(0.03)).border_1().border_color(border())
}

pub(super) fn section_label(s: &str) -> Div {
    div().mt_4().mb_1().px_1().text_xs().text_color(faint()).child(s.to_string())
}

pub(super) fn no_matches() -> Div {
    div().flex().flex_1().items_center().justify_center().text_xs().text_color(faint()).child("No matches")
}

pub(super) fn overlay() -> Stateful<Div> {
    // Occluding keeps clicks from reaching the rows underneath, and Tab stays within what comes next.
    let trap = canvas(|_, _, _| {}, |_, _, window, _| window.begin_modal()).absolute();
    div().id("overlay").absolute().inset_0().flex().items_center().justify_center().bg(hsla(0., 0., 0., 0.45)).occlude().child(trap)
}

pub(super) fn modal_card(width: f32) -> Stateful<Div> {
    div()
        .id("modal")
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
