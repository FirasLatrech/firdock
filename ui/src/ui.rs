//! The window, styled after Firkit: dense, dark and monochrome, with a translucent sidebar.
use crate::data::{self, Container, FileEntry, Image, ImportItem, ImportSource, Machine, Volume};
use crate::input::TextInput;
use crate::logs::{self, Level};
use crate::terminal::TermView;
use crate::update::{self, Status as UpdateStatus, Updater};
use futures::channel::mpsc::{unbounded, UnboundedReceiver};
use futures::future::{select, Either};
use futures::StreamExt;
use gpui::prelude::*;
use gpui::*;
use serde_json::json;
use std::collections::{HashMap, HashSet};
use std::time::Duration;

// Firkit's default Glass setting.
const GLASS: f32 = 0.82;
const FONT: &str = "Cal Sans";
const MONO: &str = "Menlo";
const POLL: Duration = Duration::from_secs(3);
const STATUS_REFRESH: Duration = Duration::from_secs(60);
const TOAST_FOR: Duration = Duration::from_secs(5);
// The same margin the CLI insists on, so the button never offers what it would refuse.
const IMPORT_MARGIN: u64 = 5_000_000_000;
const DISTROS: [&str; 12] = ["ubuntu", "debian", "fedora", "alpine", "arch", "rocky", "alma", "opensuse", "kali", "void", "devuan", "gentoo"];

// Firkit's dark palette.
fn bg() -> Rgba { rgb(0x16161a) }
fn surface(a: f32) -> Hsla { Hsla::from(rgb(0x17171c)).opacity(a) }
fn card() -> Rgba { rgb(0x1e1e24) }
fn border() -> Rgba { rgb(0x26262c) }
fn text() -> Rgba { rgb(0xe6e6ea) }
fn muted() -> Rgba { rgb(0x8b8b96) }
fn faint() -> Rgba { rgb(0x55555f) }
fn accent() -> Rgba { rgb(0xd97757) }
fn green() -> Rgba { rgb(0x8fd18a) }
fn red() -> Rgba { rgb(0xf2777a) }
fn white(a: f32) -> Hsla { hsla(0., 0., 1., a) }

fn icon(name: &str, size: f32) -> Svg {
    svg().path(format!("icons/{name}.svg")).size(px(size)).flex_none()
}

/// A small label that follows the pointer after a short hover.
struct Tip(SharedString);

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

fn tip(label: impl Into<SharedString>) -> impl Fn(&mut Window, &mut App) -> AnyView + 'static {
    let label: SharedString = label.into();
    move |_, cx| cx.new(|_| Tip(label.clone())).into()
}

/// Square icon button with a tooltip. SVGs don't inherit colour, so hover is wired through a group.
fn icon_button(id: impl Into<SharedString>, name: &str, size: f32, label: impl Into<SharedString>) -> Stateful<Div> {
    let id: SharedString = id.into();
    let group = SharedString::from(format!("ib-{id}"));
    div()
        .id(id)
        .group(group.clone())
        .flex()
        .flex_none()
        .items_center()
        .justify_center()
        .size(px(size + 12.))
        .rounded_md()
        .hover(|s| s.bg(white(0.08)))
        .tooltip(tip(label))
        .child(icon(name, size).text_color(muted()).group_hover(group, |s| s.text_color(text())))
}

fn button(id: impl Into<SharedString>, label: &str, primary: bool) -> Stateful<Div> {
    let id: SharedString = id.into();
    div()
        .id(id)
        .flex()
        .items_center()
        .justify_center()
        .h(px(30.))
        .px_3()
        .rounded_lg()
        .text_sm()
        .when(primary, |d| d.bg(accent()).text_color(rgb(0x16161a)).hover(|s| s.opacity(0.88)))
        .when(!primary, |d| d.bg(white(0.06)).text_color(text()).hover(|s| s.bg(white(0.1))))
        .child(label.to_string())
}

/// A round badge for a container: an icon for what the image is, tinted by its name so the same image
/// always looks the same, and its state as a dot on the corner.
fn image_base(image: &str) -> String {
    image.rsplit('/').next().unwrap_or(image).split([':', '@']).next().unwrap_or(image).to_lowercase()
}

/// "drive" for databases and stores, "globe" for web servers, "box" for anything else.
fn image_kind(image: &str) -> &'static str {
    match image_base(image).as_str() {
        b if ["postgres", "mysql", "mariadb", "mongo", "redis", "valkey", "memcached", "clickhouse", "cassandra", "couchdb", "elasticsearch", "opensearch", "minio"].iter().any(|k| b.starts_with(k)) => "drive",
        b if ["nginx", "caddy", "traefik", "httpd", "haproxy", "envoy", "mailpit", "mailhog"].iter().any(|k| b.starts_with(k)) => "globe",
        _ => "box",
    }
}

/// Our own stack icon for Compose projects, in Firdock's colours.
fn stack_icon() -> Img {
    static STACK: std::sync::OnceLock<std::sync::Arc<gpui::Image>> = std::sync::OnceLock::new();
    let image = STACK.get_or_init(|| std::sync::Arc::new(gpui::Image::from_bytes(ImageFormat::Svg, include_bytes!("../assets/brand/stack.svg").to_vec()))).clone();
    img(image).size(px(30.)).flex_none()
}

/// A bundled full-colour logo as an image, decoded once per run.
fn logo_image(slug: &str) -> Option<std::sync::Arc<gpui::Image>> {
    static CACHE: std::sync::OnceLock<std::sync::Mutex<HashMap<String, std::sync::Arc<gpui::Image>>>> = std::sync::OnceLock::new();
    let mut cache = CACHE.get_or_init(Default::default).lock().ok()?;
    if let Some(i) = cache.get(slug) {
        return Some(i.clone());
    }
    let image = std::sync::Arc::new(gpui::Image::from_bytes(ImageFormat::Svg, crate::logos::svg(slug)?.to_vec()));
    cache.insert(slug.to_string(), image.clone());
    Some(image)
}

fn container_avatar(image: &str, logo: Option<&'static str>, state: Rgba) -> Div {
    avatar(&image_base(image), image_kind(image), logo, Some(state), 30.)
}

/// A round badge: the logo when there is one, else an icon on a colour taken from `name`. `state`
/// puts a status dot on the corner.
fn avatar(name: &str, kind: &str, logo: Option<&'static str>, state: Option<Rgba>, size: f32) -> Div {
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
fn row_action(id: impl Into<SharedString>, name: &str, label: impl Into<SharedString>, group: &SharedString) -> Stateful<Div> {
    icon_button(id, name, 13., label).opacity(0.55).group_hover(group.clone(), |s| s.opacity(1.))
}

/// The card at the top of a detail pane: a badge, the name, what it is, and its state as a pill.
fn detail_header(badge: Div, title: String, subtitle: String, pill: Option<(&str, Rgba)>) -> Div {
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

fn dot(color: Rgba) -> Div {
    div().flex_none().size(px(7.)).rounded_full().bg(color)
}

fn empty_state(name: &str, title: &str, hint: &str) -> Div {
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

fn pane_title(title: String) -> Div {
    div().flex_1().min_w_0().truncate().text_sm().text_color(text()).child(title)
}

fn top_bar() -> Div {
    div().flex().flex_none().items_center().gap_1().h(px(44.)).px_3().border_b_1().border_color(border())
}

fn info_row(label: &str, value: String) -> Div {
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

fn info_card() -> Div {
    div().flex().flex_col().rounded_lg().bg(white(0.03)).border_1().border_color(border())
}

fn section_label(s: &str) -> Div {
    div().mt_4().mb_1().px_1().text_xs().text_color(faint()).child(s.to_string())
}

#[derive(Clone, Copy, PartialEq)]
enum Section {
    Containers,
    Images,
    Volumes,
    Machines,
}

#[derive(Clone, Copy, PartialEq)]
enum Engine {
    Checking,
    Stopped,
    Starting,
    Running,
    Stopping,
}

#[derive(Clone, Copy, PartialEq)]
enum LevelFilter {
    All,
    Warnings,
    Errors,
}

#[derive(Clone, Copy, PartialEq)]
enum Tab {
    Logs,
    Terminal,
    Files,
    Info,
}

#[derive(Clone, PartialEq)]
struct Target {
    kind: &'static str,
    name: String,
}

struct Preview {
    name: String,
    path: String,
    size: u64,
    lines: Option<Vec<SharedString>>,
    truncated: bool,
}

struct Files {
    target: Target,
    path: String,
    entries: Vec<FileEntry>,
    truncated: bool,
    loading: bool,
    error: Option<String>,
    preview: Option<Preview>,
}

fn join_path(dir: &str, name: &str) -> String {
    if dir == "/" { format!("/{name}") } else { format!("{dir}/{name}") }
}

#[derive(Clone)]
enum Action {
    DeleteContainer(String),
    /// A Compose project's containers.
    DeleteProject(Vec<String>),
    DeleteImage(String),
    DeleteVolume(String),
    DeleteMachine(String),
}

struct Confirm {
    title: String,
    body: String,
    action: Action,
}

struct Import {
    sources: Vec<ImportSource>,
    source: usize,
    items: Vec<ImportItem>,
    checked: HashSet<String>,
    free: u64,
    start: bool,
    loading: bool,
    running: bool,
    step: Option<String>,
    done: bool,
    error: Option<String>,
}

#[derive(Default)]
struct Sheet {
    distro: usize,
    name: String,
    x86: bool,
}

pub struct Root {
    section: Section,
    engine: Engine,
    ip: String,
    containers: Vec<Container>,
    images: Vec<Image>,
    volumes: Vec<Volume>,
    machines: Vec<Machine>,
    selected: Option<String>,
    selected_machine: Option<String>,
    selected_volume: Option<String>,
    selected_image: Option<String>,
    terminals: HashMap<String, Entity<TermView>>,
    files: Option<Files>,
    file_scroll: UniformListScrollHandle,
    tab: Tab,
    /// The selected container's log lines, newest last.
    logs: Vec<logs::Line>,
    /// Indices into `logs` of the lines the filters let through, in the list's order.
    log_shown: Vec<usize>,
    log_list: ListState,
    /// The container being streamed, and the flag that stops its stream.
    log_stream: Option<(String, std::sync::Arc<std::sync::atomic::AtomicBool>)>,
    log_filter: String,
    log_level: LevelFilter,
    log_wrap: bool,
    log_time: bool,
    /// Lines that arrived while scrolled up, for the "Jump to latest" pill.
    log_unseen: usize,
    search: String,
    search_input: Entity<TextInput>,
    filter_input: Entity<TextInput>,
    name_input: Entity<TextInput>,
    collapsed: HashSet<String>,
    confirm: Option<Confirm>,
    sheet: Option<Sheet>,
    import: Option<Import>,
    creating: Option<String>,
    toast: Option<SharedString>,
    /// The toast is news, not a failure: no red alert icon.
    toast_info: bool,
    copied: Option<SharedString>,
    update: Updater,
    /// The VM's process and the memory macOS charges it, shown only in the status tooltip.
    /// The VM is off until something needs it.
    asleep: bool,
    memory: Option<u64>,
    /// The memory popover above the status row, and what each container uses while it's open.
    resources: bool,
    resources_gen: u64,
    container_mem: Vec<(String, u64)>,
    /// Brand logos by image: None while unknown or when there is none.
    logos: HashMap<String, Option<&'static str>>,
}

fn watch_events() -> UnboundedReceiver<()> {
    let (tx, rx) = unbounded();
    std::thread::spawn(move || {
        while !tx.is_closed() {
            data::watch(|| tx.unbounded_send(()).is_ok());
            std::thread::sleep(Duration::from_secs(2));
        }
    });
    rx
}

impl Root {
    pub fn new(_: &mut Window, cx: &mut Context<Self>) -> Self {
        let search_input = cx.new(|cx| TextInput::new("Filter", cx));
        let filter_input = cx.new(|cx| TextInput::new("Filter logs", cx));
        let name_input = cx.new(|cx| TextInput::new("Same as the distribution", cx));
        cx.observe(&search_input, |t, e, cx| {
            t.search = e.read(cx).value.clone();
            cx.notify();
        })
        .detach();
        cx.observe(&filter_input, |t, e, cx| {
            let v = e.read(cx).value.clone();
            if v != t.log_filter {
                t.log_filter = v;
                t.refilter_logs();
            }
            cx.notify();
        })
        .detach();
        cx.observe(&name_input, |t, e, cx| {
            let value = e.read(cx).value.clone();
            if let Some(s) = t.sheet.as_mut() {
                s.name = value;
            }
            cx.notify();
        })
        .detach();
        let this = Root {
            section: Section::Containers,
            engine: Engine::Checking,
            ip: String::new(),
            containers: Vec::new(),
            images: Vec::new(),
            volumes: Vec::new(),
            machines: Vec::new(),
            selected: None,
            selected_machine: None,
            selected_volume: None,
            selected_image: None,
            terminals: HashMap::new(),
            files: None,
            file_scroll: UniformListScrollHandle::new(),
            tab: Tab::Logs,
            logs: Vec::new(),
            log_shown: Vec::new(),
            log_list: ListState::new(0, ListAlignment::Bottom, px(600.)).glide(),
            log_stream: None,
            log_filter: String::new(),
            log_level: LevelFilter::All,
            log_wrap: true,
            log_time: false,
            log_unseen: 0,
            search: String::new(),
            search_input,
            filter_input,
            name_input,
            collapsed: HashSet::new(),
            confirm: None,
            sheet: None,
            import: None,
            creating: None,
            toast: None,
            toast_info: false,
            copied: None,
            update: Updater { whats_new: update::take_whats_new(), ..Default::default() },
            logos: HashMap::new(),
            asleep: false,
            memory: None,
            resources: false,
            resources_gen: 0,
            container_mem: Vec::new(),
        };
        this.watch_status(cx);
        this.watch_updates(cx);
        this.watch_docker(cx);
        this
    }

    fn watch_status(&self, cx: &mut Context<Self>) {
        cx.spawn(async move |this, cx| loop {
            let (now, memory) = cx
                .background_spawn(async move {
                    let now = data::overview();
                    let memory = now.as_ref().and_then(|o| data::footprint(o.vm_pid?));
                    (now, memory)
                })
                .await;
            let alive = this.update(cx, |r, cx| {
                // Only a change on screen is worth a redraw, and memory moves a little all the time.
                let shown = |r: &Root| (r.engine, r.asleep, r.ip.clone(), r.memory.map(data::fmt_bytes));
                let before = shown(r);
                r.memory = memory;
                if !matches!(r.engine, Engine::Starting | Engine::Stopping) {
                    match &now {
                        // On its way up. Waking from sleep takes a moment, and what's listed stays right.
                        Some(o) if o.ip.is_empty() && !o.asleep => {
                            if r.engine != Engine::Running {
                                r.engine = Engine::Checking;
                            }
                        }
                        Some(o) => {
                            r.ip = o.ip.clone();
                            r.asleep = o.asleep;
                            r.engine = Engine::Running;
                        }
                        None => {
                            r.engine = Engine::Stopped;
                            r.asleep = false;
                            r.containers.clear();
                            r.images.clear();
                            r.volumes.clear();
                            r.machines.clear();
                            r.stop_logs();
                            r.terminals.clear();
                            r.files = None;
                        }
                    }
                }
                let mut changed = shown(r) != before;
                if let Some(m) = now.and_then(|o| o.machines) {
                    if m != r.machines {
                        r.terminals.retain(|k, _| k.starts_with("container:") || m.iter().any(|x| x.running() && k.strip_prefix("machine:") == Some(x.name.as_str())));
                        r.machines = m;
                        changed = true;
                    }
                }
                if changed {
                    cx.notify();
                }
            });
            if alive.is_err() {
                return;
            }
            cx.background_executor().timer(POLL).await;
        })
        .detach();
    }

    // Refreshes when the daemon reports a change, with a slow timer so a missed one can't stick.
    fn watch_docker(&self, cx: &mut Context<Self>) {
        let mut events = watch_events();
        cx.spawn(async move |this, cx| loop {
            let sizes = this.read_with(cx, |r, _| r.section == Section::Volumes && !r.asleep).unwrap_or(false);
            let fresh = cx.background_spawn(async move { data::lists(sizes) }).await;
            let alive = this.update(cx, |r, cx| {
                if let Some(data::Lists { containers: c, images: i, volumes: mut v }) = fresh {
                    // A size that was known is better than none.
                    for x in v.iter_mut().filter(|x| x.size.is_none()) {
                        x.size = r.volumes.iter().find(|o| o.name == x.name).and_then(|o| o.size);
                    }
                    if c != r.containers || i != r.images || v != r.volumes {
                        // A session for a stopped or deleted container is dead, so free its memory.
                        r.terminals.retain(|k, _| k.starts_with("machine:") || c.iter().any(|x| x.running() && k.strip_prefix("container:") == Some(x.id.as_str())));
                        r.containers = c;
                        r.images = i;
                        r.volumes = v;
                        r.load_logos(cx);
                        cx.notify();
                    }
                }
            });
            if alive.is_err() {
                return;
            }
            // Docker words a container's status by age ("Up 5 minutes"), so it goes stale without events.
            let wait = cx.background_executor().timer(STATUS_REFRESH);
            match select(wait, events.next()).await {
                Either::Left(_) | Either::Right((Some(_), _)) => {}
                Either::Right((None, _)) => return,
            }
            // Coalesce a burst of events into one refresh.
            cx.background_executor().timer(Duration::from_millis(200)).await;
            while futures::FutureExt::now_or_never(events.next()).is_some() {}
        })
        .detach();
    }

    /// Opens or closes the memory popover. While it's open, each container's memory is refreshed.
    fn toggle_resources(&mut self, cx: &mut Context<Self>) {
        self.resources = !self.resources;
        self.resources_gen += 1;
        cx.notify();
        if !self.resources {
            return;
        }
        let generation = self.resources_gen;
        cx.spawn(async move |this, cx| loop {
            let Ok(ids) = this.read_with(cx, |t, _| {
                (t.resources && t.resources_gen == generation).then(|| t.containers.iter().filter(|c| c.running()).map(|c| (c.id.clone(), c.label().to_string())).collect::<Vec<_>>())
            }) else {
                return;
            };
            let Some(ids) = ids else { return };
            let mem = cx.background_spawn(async move { data::container_memory(&ids) }).await;
            let open = this.update(cx, |t, cx| {
                if t.resources && t.resources_gen == generation {
                    t.container_mem = mem;
                    t.container_mem.sort_by(|a, b| b.1.cmp(&a.1).then(a.0.cmp(&b.0)));
                    cx.notify();
                }
            });
            if open.is_err() {
                return;
            }
            cx.background_executor().timer(Duration::from_secs(3)).await;
        })
        .detach();
    }

    /// The memory popover: the VM's total, split into each container and the engine underneath them.
    fn render_resources(&mut self, cx: &mut Context<Self>) -> Option<AnyElement> {
        if !self.resources || self.engine != Engine::Running {
            return None;
        }
        let total = self.memory;
        let used: u64 = self.container_mem.iter().map(|(_, b)| *b).sum();
        let rest = total.map(|t| t.saturating_sub(used));
        let top = self.container_mem.iter().map(|(_, b)| *b).chain(rest).max().unwrap_or(1).max(1);
        let row = |label: String, bytes: u64, dim: bool| {
            div()
                .flex()
                .flex_col()
                .gap(px(4.))
                .child(
                    div()
                        .flex()
                        .items_center()
                        .gap_2()
                        .text_xs()
                        .child(div().flex_1().min_w_0().truncate().text_color(if dim { muted() } else { text() }).child(label))
                        .child(div().flex_none().text_color(muted()).child(data::fmt_bytes(bytes))),
                )
                .child(
                    div().h(px(3.)).w_full().rounded_full().bg(white(0.06)).child(
                        div().h_full().w(relative((bytes as f32 / top as f32).clamp(0.02, 1.))).rounded_full().bg(if dim { Hsla::from(faint()) } else { Hsla::from(accent()) }),
                    ),
                )
        };
        let mut body = div().flex().flex_col().gap(px(10.));
        if self.container_mem.is_empty() && self.containers.iter().any(|c| c.running()) {
            body = body.child(div().text_xs().text_color(faint()).child("Measuring…"));
        }
        for (name, bytes) in &self.container_mem {
            body = body.child(row(name.clone(), *bytes, false));
        }
        if let Some(rest) = rest {
            body = body.child(row("Docker engine and Linux".into(), rest, true));
        }
        let backdrop = div().id("resources-backdrop").absolute().inset_0().occlude().on_click(cx.listener(|t, _, _, cx| {
            t.resources = false;
            cx.notify();
        }));
        let popover = div()
            .id("resources")
            .absolute()
            .left(px(10.))
            .bottom(px(46.))
            .w(px(288.))
            .flex()
            .flex_col()
            .gap_3()
            .p_3()
            .rounded_xl()
            .bg(card())
            .border_1()
            .border_color(white(0.1))
            .shadow_lg()
            .occlude()
            .child(
                div()
                    .flex()
                    .items_end()
                    .justify_between()
                    .child(div().flex().flex_col().child(div().text_xs().text_color(muted()).child("Memory used")).child(div().text_size(px(22.)).text_color(text()).child(total.map(data::fmt_bytes).unwrap_or("…".into()))))
                    .child(div().pb(px(3.)).text_xs().text_color(faint()).child(format!("{} running", self.containers.iter().filter(|c| c.running()).count()))),
            )
            .child(div().h(px(1.)).w_full().bg(white(0.06)))
            .child(body)
            .child(div().text_size(px(10.5)).text_color(faint()).child("Taken from your Mac while Firdock runs. It goes back after 10 idle minutes."));
        // Absolute children are placed against their direct parent, so the wrapper must cover the window.
        Some(div().absolute().inset_0().child(backdrop).child(popover).into_any_element())
    }

    /// Streams the selected container's logs; a new selection replaces the stream.
    fn sync_logs(&mut self, cx: &mut Context<Self>) {
        let want = self.selected.clone().filter(|_| self.engine == Engine::Running);
        if self.log_stream.as_ref().map(|(id, _)| id) == want.as_ref() {
            return;
        }
        self.stop_logs();
        let Some(id) = want else { return };
        let stop = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
        self.log_stream = Some((id.clone(), stop.clone()));
        let (tx, mut rx) = unbounded();
        let socket = data::docker_socket();
        std::thread::spawn(move || logs::stream(socket, id, stop, tx));
        cx.spawn(async move |this, cx| {
            while let Some(batch) = rx.next().await {
                if this.update(cx, |t, cx| t.push_logs(batch, cx)).is_err() {
                    return;
                }
            }
        })
        .detach();
    }

    fn stop_logs(&mut self) {
        if let Some((_, stop)) = self.log_stream.take() {
            stop.store(true, std::sync::atomic::Ordering::SeqCst);
        }
        self.logs.clear();
        self.log_shown.clear();
        self.log_unseen = 0;
        self.log_list.reset(0);
    }

    fn passes(&self, l: &logs::Line, filter: &str) -> bool {
        let level = match self.log_level {
            LevelFilter::All => true,
            LevelFilter::Warnings => matches!(l.level, Level::Warn | Level::Error),
            LevelFilter::Errors => l.level == Level::Error,
        };
        level && (filter.is_empty() || l.lower.contains(filter))
    }

    fn push_logs(&mut self, batch: Vec<logs::Line>, cx: &mut Context<Self>) {
        let following = self.log_list.is_following();
        let start = self.logs.len();
        self.logs.extend(batch);
        if self.logs.len() > logs::KEEP {
            self.logs.drain(..logs::DROP);
            self.refilter_logs();
            cx.notify();
            return;
        }
        let filter = self.log_filter.to_lowercase();
        let before = self.log_shown.len();
        let new: Vec<usize> = (start..self.logs.len()).filter(|&i| self.passes(&self.logs[i], &filter)).collect();
        self.log_shown.extend(new);
        let added = self.log_shown.len() - before;
        if added > 0 {
            self.log_list.splice(before..before, added);
            if !following {
                self.log_unseen += added;
            }
            cx.notify();
        }
    }

    /// Rebuilds the visible lines after a filter changes, and follows the end again.
    fn refilter_logs(&mut self) {
        let filter = self.log_filter.to_lowercase();
        self.log_shown = (0..self.logs.len()).filter(|&i| self.passes(&self.logs[i], &filter)).collect();
        self.log_list.reset(self.log_shown.len());
        self.log_unseen = 0;
    }

    /// Fetches the logos of images not seen before, in the background.
    fn load_logos(&mut self, cx: &mut Context<Self>) {
        let new: Vec<String> = self.containers.iter().map(|c| c.image.clone()).chain(self.images.iter().filter(|i| !i.untagged()).map(|i| i.name.clone())).filter(|i| !self.logos.contains_key(i)).collect::<HashSet<_>>().into_iter().collect();
        if new.is_empty() {
            return;
        }
        for i in &new {
            self.logos.insert(i.clone(), None);
        }
        let asleep = self.asleep;
        cx.spawn(async move |this, cx| {
            let found = cx.background_spawn(async move { new.into_iter().map(|i| { let l = data::image_logo(&i, asleep); (i, l) }).collect::<Vec<_>>() }).await;
            let _ = this.update(cx, |t, cx| {
                for (i, l) in found {
                    match l {
                        Some(l) => t.logos.insert(i, l),
                        // Looked up once the VM is awake.
                        None => t.logos.remove(&i),
                    };
                }
                cx.notify();
            });
        })
        .detach();
    }

    /// Looks for an update now and every few hours. Only an app bundle updates itself.
    fn watch_updates(&self, cx: &mut Context<Self>) {
        if update::running_app().is_none() {
            return;
        }
        cx.spawn(async move |this, cx| loop {
            if this.update(cx, |t, cx| t.check_updates(false, cx)).is_err() {
                return;
            }
            cx.background_executor().timer(update::EVERY).await;
        })
        .detach();
    }

    /// `manual`: the user asked, so "up to date" and errors are shown.
    fn check_updates(&mut self, manual: bool, cx: &mut Context<Self>) {
        if matches!(self.update.status, UpdateStatus::Checking | UpdateStatus::Installing) {
            return;
        }
        if update::running_app().is_none() {
            return;
        }
        self.update.status = UpdateStatus::Checking;
        cx.notify();
        cx.spawn(async move |this, cx| {
            let found = cx.background_spawn(async move { update::check() }).await;
            let _ = this.update(cx, |t, cx| {
                t.update.status = match found {
                    Ok(Some(r)) => {
                        if manual {
                            t.update.dismissed = None;
                        }
                        UpdateStatus::Available(r)
                    }
                    Ok(None) => {
                        if manual {
                            t.show_info(format!("Firdock {} is the latest version.", update::current()), cx);
                        }
                        UpdateStatus::UpToDate
                    }
                    // A quiet background check that can't reach the feed isn't worth a message.
                    Err(e) if manual => UpdateStatus::Failed(e),
                    Err(_) => UpdateStatus::Idle,
                };
                cx.notify();
            });
        })
        .detach();
    }

    fn install_update(&mut self, cx: &mut Context<Self>) {
        let UpdateStatus::Available(r) = self.update.status.clone() else { return };
        self.update.status = UpdateStatus::Installing;
        cx.notify();
        cx.spawn(async move |this, cx| {
            let res = cx.background_spawn(async move { update::prepare(&r).and_then(|app| update::swap_and_relaunch(&app)) }).await;
            let _ = this.update(cx, |t, cx| match res {
                // The new version opens as this one quits. The engine keeps running.
                Ok(()) => cx.quit(),
                Err(e) => {
                    t.update.status = UpdateStatus::Failed(e);
                    cx.notify();
                }
            });
        })
        .detach();
    }

    fn roll_back_update(&mut self, cx: &mut Context<Self>) {
        match update::roll_back() {
            Ok(()) => cx.quit(),
            Err(e) => self.show_error(e, cx),
        }
    }

    /// The card above the toasts: an update to install, its progress or failure, or what changed after one.
    fn render_update(&mut self, cx: &mut Context<Self>) -> Option<AnyElement> {
        let u = &self.update;
        let (title, body, tint, actions): (String, String, Rgba, Vec<AnyElement>) = if let Some((v, notes)) = &u.whats_new {
            let mut actions = vec![button("upd-ok", "Got it", true)
                .on_click(cx.listener(|t, _, _, cx| {
                    t.update.whats_new = None;
                    cx.notify();
                }))
                .into_any_element()];
            if let Some((_, old)) = update::previous() {
                actions.push(button("upd-back", &format!("Back to {old}"), false).on_click(cx.listener(|t, _, _, cx| t.roll_back_update(cx))).into_any_element());
            }
            let body = if notes.is_empty() { "You're on the latest version.".to_string() } else { notes.clone() };
            (format!("Firdock updated to {v}"), body + " The engine moves to it the next time it restarts.", accent(), actions)
        } else {
            match &u.status {
                UpdateStatus::Available(r) if u.dismissed.as_ref() != Some(&r.version) => (
                    if r.critical { format!("Important update: Firdock {}", r.version) } else { format!("Firdock {} is available", r.version) },
                    if r.notes.is_empty() { "A new version is ready to install.".into() } else { r.notes.clone() },
                    if r.critical { red() } else { accent() },
                    vec![
                        button("upd-install", "Install & Relaunch", true).on_click(cx.listener(|t, _, _, cx| t.install_update(cx))).into_any_element(),
                        button("upd-later", "Later", false)
                            .on_click(cx.listener(|t, _, _, cx| {
                                if let UpdateStatus::Available(r) = &t.update.status {
                                    t.update.dismissed = Some(r.version.clone());
                                }
                                cx.notify();
                            }))
                            .into_any_element(),
                    ],
                ),
                UpdateStatus::Installing => ("Installing the update…".into(), "Firdock relaunches in a moment. Your containers keep running.".into(), accent(), vec![]),
                UpdateStatus::Failed(e) => (
                    "Couldn't update Firdock".into(),
                    e.clone(),
                    red(),
                    vec![button("upd-close", "Close", false)
                        .on_click(cx.listener(|t, _, _, cx| {
                            t.update.status = UpdateStatus::Idle;
                            cx.notify();
                        }))
                        .into_any_element()],
                ),
                _ => return None,
            }
        };
        Some(
            div()
                .id("update-card")
                .w(px(344.))
                .flex()
                .items_start()
                .gap_3()
                .p_3()
                .rounded_xl()
                .bg(card())
                .border_1()
                .border_color(Hsla::from(tint).opacity(0.35))
                .shadow_lg()
                .occlude()
                .child(
                    div()
                        .flex_none()
                        .size(px(34.))
                        .rounded_lg()
                        .bg(Hsla::from(tint).opacity(0.14))
                        .flex()
                        .items_center()
                        .justify_center()
                        .child(icon("refresh", 17.).text_color(tint)),
                )
                .child(
                    div()
                        .flex()
                        .flex_col()
                        .flex_1()
                        .min_w_0()
                        .gap(px(3.))
                        .child(div().text_sm().text_color(text()).child(title))
                        .child(div().text_xs().text_color(muted()).child(body))
                        .when(!actions.is_empty(), |d| d.child(div().mt_2().flex().gap_2().children(actions))),
                )
                .into_any_element(),
        )
    }

    fn show_info(&mut self, message: String, cx: &mut Context<Self>) {
        self.show_toast(message, true, cx);
    }

    fn show_error(&mut self, message: String, cx: &mut Context<Self>) {
        self.show_toast(message, false, cx);
    }

    fn show_toast(&mut self, message: String, info: bool, cx: &mut Context<Self>) {
        self.toast = Some(message.clone().into());
        self.toast_info = info;
        cx.notify();
        cx.spawn(async move |this, cx| {
            cx.background_executor().timer(TOAST_FOR).await;
            let _ = this.update(cx, |r, cx| {
                if r.toast.as_ref().is_some_and(|c| c.as_ref() == message.as_str()) {
                    r.toast = None;
                    cx.notify();
                }
            });
        })
        .detach();
    }

    fn docker_call(&mut self, method: &'static str, path: String, cx: &mut Context<Self>) {
        cx.spawn(async move |this, cx| {
            let r = cx.background_spawn(async move { data::docker(method, &path).map(|_| ()) }).await;
            if let Err(e) = r {
                let _ = this.update(cx, |t, cx| t.show_error(e, cx));
            }
        })
        .detach();
    }

    fn machine_call(&mut self, op: &'static str, name: String, cx: &mut Context<Self>) {
        cx.spawn(async move |this, cx| {
            let r = cx.background_spawn(async move { data::agent(json!({"op": op, "name": name}), |_| {}) }).await;
            let list = cx.background_spawn(async { data::machines() }).await;
            let _ = this.update(cx, |t, cx| {
                if let Some(l) = list {
                    t.machines = l;
                }
                if let Err(e) = r {
                    t.show_error(e, cx);
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn set_engine(&mut self, start: bool, cx: &mut Context<Self>) {
        self.engine = if start { Engine::Starting } else { Engine::Stopping };
        cx.notify();
        cx.spawn(async move |this, cx| {
            let ok = cx.background_spawn(async move { data::run_cli(&[if start { "start" } else { "stop" }]) }).await;
            let _ = this.update(cx, |t, cx| {
                t.engine = Engine::Checking;
                if !ok {
                    t.show_error(format!("{} could not do that. See {}/log/daemon.log", crate::channel::name(), crate::channel::home()), cx);
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn create_machine(&mut self, cx: &mut Context<Self>) {
        let Some(sheet) = self.sheet.take() else { return };
        let distro = DISTROS[sheet.distro].to_string();
        let name = if sheet.name.is_empty() { distro.clone() } else { sheet.name };
        let arch = if sheet.x86 { "amd64" } else { "arm64" };
        let user = std::env::var("USER").unwrap_or_else(|_| "user".into()).to_lowercase();
        let uid = unsafe { libc::getuid() };
        self.creating = Some("Starting".into());
        cx.notify();
        let (tx, mut rx) = unbounded::<String>();
        cx.spawn(async move |this, cx| {
            while let Some(step) = rx.next().await {
                let _ = this.update(cx, |t, cx| {
                    t.creating = Some(step);
                    cx.notify();
                });
            }
        })
        .detach();
        cx.spawn(async move |this, cx| {
            let req = json!({"op": "create", "image": distro, "name": name, "arch": arch, "user": user, "uid": uid});
            let r = cx.background_spawn(async move { data::agent(req, |s| { let _ = tx.unbounded_send(s); }) }).await;
            let list = cx.background_spawn(async { data::machines() }).await;
            let _ = this.update(cx, |t, cx| {
                t.creating = None;
                if let Some(l) = list {
                    t.machines = l;
                }
                if let Err(e) = r {
                    t.show_error(e, cx);
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn run_confirmed(&mut self, cx: &mut Context<Self>) {
        let Some(c) = self.confirm.take() else { return };
        match c.action {
            Action::DeleteContainer(id) => {
                if self.selected.as_deref() == Some(&id) {
                    self.selected = None;
                }
                self.docker_call("DELETE", format!("/containers/{id}?force=1"), cx);
            }
            Action::DeleteProject(ids) => {
                if self.selected.as_ref().is_some_and(|s| ids.contains(s)) {
                    self.selected = None;
                }
                for id in ids {
                    self.docker_call("DELETE", format!("/containers/{id}?force=1"), cx);
                }
            }
            Action::DeleteImage(id) => self.docker_call("DELETE", format!("/images/{id}"), cx),
            Action::DeleteVolume(name) => self.docker_call("DELETE", format!("/volumes/{name}"), cx),
            Action::DeleteMachine(name) => {
                if self.selected_machine.as_deref() == Some(&name) {
                    self.selected_machine = None;
                }
                self.machine_call("delete", name, cx);
            }
        }
        cx.notify();
    }

    fn copy(&mut self, s: String, cx: &mut Context<Self>) {
        cx.write_to_clipboard(ClipboardItem::new_string(s.clone()));
        self.copied = Some(s.clone().into());
        cx.notify();
        cx.spawn(async move |this, cx| {
            cx.background_executor().timer(Duration::from_millis(1200)).await;
            let _ = this.update(cx, |t, cx| {
                if t.copied.as_ref().is_some_and(|c| c.as_ref() == s.as_str()) {
                    t.copied = None;
                    cx.notify();
                }
            });
        })
        .detach();
    }

    fn matches(&self, s: &str) -> bool {
        self.search.is_empty() || s.to_lowercase().contains(&self.search.to_lowercase())
    }

    fn open_sheet(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.name_input.update(cx, |i, cx| i.clear(cx));
        self.sheet = Some(Sheet::default());
        window.focus(&self.name_input.read(cx).focus);
        cx.notify();
    }

    fn open_import(&mut self, cx: &mut Context<Self>) {
        let sources = data::import_sources();
        self.import = Some(Import { sources, source: 0, items: Vec::new(), checked: HashSet::new(), free: data::free_disk(), start: false, loading: true, running: false, step: None, done: false, error: None });
        self.load_import(cx);
        cx.notify();
    }

    fn load_import(&mut self, cx: &mut Context<Self>) {
        let Some(i) = self.import.as_mut() else { return };
        i.items.clear();
        i.checked.clear();
        i.error = None;
        i.loading = true;
        let Some(source) = i.sources.get(i.source).cloned() else {
            i.loading = false;
            return;
        };
        cx.spawn(async move |this, cx| {
            let socket = source.socket.clone();
            let r = cx.background_spawn(async move { data::import_inventory(&socket) }).await;
            let _ = this.update(cx, |t, cx| {
                let Some(i) = t.import.as_mut().filter(|i| i.sources.get(i.source) == Some(&source)) else { return };
                i.loading = false;
                match r {
                    Ok(items) => i.items = items,
                    Err(e) => i.error = Some(e),
                }
                cx.notify();
            });
            let socket = source.socket.clone();
            let sizes = cx.background_spawn(async move { data::import_sizes(&socket) }).await;
            let _ = this.update(cx, |t, cx| {
                let Some(i) = t.import.as_mut().filter(|i| i.sources.get(i.source) == Some(&source)) else { return };
                for (name, size) in sizes {
                    if let Some(item) = i.items.iter_mut().find(|x| x.kind == "Volumes" && x.name == name) {
                        item.size = size;
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn start_import(&mut self, cx: &mut Context<Self>) {
        let Some(i) = self.import.as_mut() else { return };
        let Some(from) = i.sources.get(i.source).map(|s| s.from) else { return };
        let names: Vec<String> = i.checked.iter().cloned().collect();
        let start = i.start;
        i.running = true;
        i.error = None;
        i.step = Some("Starting".into());
        cx.notify();
        let (tx, mut rx) = unbounded::<String>();
        cx.spawn(async move |this, cx| {
            while let Some(step) = rx.next().await {
                let _ = this.update(cx, |t, cx| {
                    if let Some(i) = t.import.as_mut() {
                        i.step = Some(step);
                        cx.notify();
                    }
                });
            }
        })
        .detach();
        cx.spawn(async move |this, cx| {
            let r = cx.background_spawn(async move { data::run_import(from, &names, start, |s| { let _ = tx.unbounded_send(s); }) }).await;
            let _ = this.update(cx, |t, cx| {
                if let Some(i) = t.import.as_mut() {
                    i.running = false;
                    i.free = data::free_disk();
                    match r {
                        Ok(()) => i.done = true,
                        Err(e) => i.error = Some(e),
                    }
                    cx.notify();
                }
            });
        })
        .detach();
    }

    fn render_import(&mut self, cx: &mut Context<Self>) -> Option<AnyElement> {
        let i = self.import.as_ref()?;
        let total: u64 = i.items.iter().filter(|x| i.checked.contains(&x.name)).map(|x| x.size).sum();
        let fits = total + IMPORT_MARGIN <= i.free;
        let mut tabs = div().flex().gap_1();
        for (n, s) in i.sources.iter().enumerate() {
            let on = n == i.source;
            let busy = i.running;
            tabs = tabs.child(
                div()
                    .id(SharedString::from(format!("src-{n}")))
                    .flex()
                    .items_center()
                    .h(px(26.))
                    .px_3()
                    .rounded_md()
                    .text_xs()
                    .text_color(if on { text() } else { muted() })
                    .when(on, |d| d.bg(white(0.1)))
                    .when(!on, |d| d.bg(white(0.03)).hover(|s| s.bg(white(0.06))))
                    .child(s.label)
                    .on_click(cx.listener(move |t, _, _, cx| {
                        if !busy {
                            if let Some(i) = t.import.as_mut() {
                                i.source = n;
                            }
                            t.load_import(cx);
                            cx.notify();
                        }
                    })),
            );
        }
        let body: AnyElement = if i.sources.is_empty() {
            empty_state("alert", "No other engine found", "Start OrbStack or Docker Desktop, then try again.").into_any_element()
        } else if i.done {
            empty_state("check", "Import finished", "Your source engine wasn't changed.").into_any_element()
        } else if i.running {
            div()
                .flex()
                .flex_col()
                .flex_1()
                .items_center()
                .justify_center()
                .gap_2()
                .child(icon("loading", 22.).text_color(accent()))
                .child(div().text_sm().text_color(text()).child(format!("{}…", i.step.clone().unwrap_or_default())))
                .child(div().text_xs().text_color(muted()).child("Your source engine isn't being changed."))
                .into_any_element()
        } else if i.loading {
            div().flex().flex_1().items_center().justify_center().text_xs().text_color(faint()).child("Reading what's there…").into_any_element()
        } else if i.items.is_empty() {
            empty_state("box", "Nothing to import", "This engine has no containers, volumes or images.").into_any_element()
        } else {
            let mut list = div().id("import-list").flex().flex_col().flex_1().min_h_0().overflow_y_scroll();
            for kind in ["Containers", "Volumes", "Images"] {
                let members: Vec<ImportItem> = i.items.iter().filter(|x| x.kind == kind).cloned().collect();
                if members.is_empty() {
                    continue;
                }
                list = list.child(section_label(kind));
                for item in members {
                    let on = i.checked.contains(&item.name);
                    let key = item.name.clone();
                    list = list.child(
                        div()
                            .id(SharedString::from(format!("imp-{kind}-{}", item.name)))
                            .flex()
                            .flex_none()
                            .items_center()
                            .gap_2()
                            .h(px(28.))
                            .px_2()
                            .rounded_md()
                            .hover(|s| s.bg(white(0.04)))
                            .child(div().flex().flex_none().items_center().justify_center().size(px(14.)).rounded_sm().border_1().border_color(if on { accent() } else { white(0.2).into() }).when(on, |d| d.bg(accent()).child(icon("check", 10.).text_color(rgb(0x16161a)))))
                            .child(div().flex_1().min_w_0().truncate().text_sm().text_color(text()).child(item.name.clone()))
                            .when(!item.detail.is_empty(), |d| d.child(div().flex_shrink().min_w_0().truncate().text_xs().text_color(faint()).child(item.detail.clone())))
                            .when(item.size > 0, |d| d.child(div().flex_none().text_xs().text_color(muted()).child(data::fmt_bytes(item.size))))
                            .on_click(cx.listener(move |t, _, _, cx| {
                                if let Some(i) = t.import.as_mut() {
                                    if !i.checked.remove(&key) {
                                        i.checked.insert(key.clone());
                                    }
                                }
                                cx.notify();
                            })),
                    );
                }
            }
            list.into_any_element()
        };
        let selected = i.checked.len();
        let can_import = selected > 0 && fits && !i.running && !i.done && !i.loading;
        let (running, done, start_new, error) = (i.running, i.done, i.start, i.error.clone());
        let summary = if done || running {
            String::new()
        } else if selected == 0 {
            format!("{} free on this Mac", data::fmt_bytes(i.free))
        } else {
            format!("{selected} selected · {} of {} free", data::fmt_bytes(total), data::fmt_bytes(i.free))
        };
        Some(
            overlay()
                .child(
                    modal_card(600.)
                        .h(px(520.))
                        .child(div().flex().flex_none().items_center().justify_between().mb_3().child(div().text_color(text()).child("Import")).child(tabs))
                        .child(body)
                        .children(error.map(|e| div().flex_none().mt_2().text_xs().text_color(red()).child(e)))
                        .when(!fits && selected > 0 && !done, |d| d.child(div().flex_none().mt_2().text_xs().text_color(red()).child("That won't fit. Choose less, keeping 5 GB free.")))
                        .child(
                            div()
                                .flex()
                                .flex_none()
                                .items_center()
                                .gap_2()
                                .mt_3()
                                .child(div().flex_1().min_w_0().truncate().text_xs().text_color(muted()).child(summary))
                                .when(!running && !done, |d| {
                                    d.child(
                                        div()
                                            .id("imp-start")
                                            .flex()
                                            .items_center()
                                            .gap_1()
                                            .text_xs()
                                            .text_color(if start_new { text() } else { muted() })
                                            .child(icon("check", 12.).text_color(if start_new { accent() } else { faint() }))
                                            .child("Start containers after")
                                            .on_click(cx.listener(|t, _, _, cx| {
                                                if let Some(i) = t.import.as_mut() {
                                                    i.start = !i.start;
                                                }
                                                cx.notify();
                                            })),
                                    )
                                })
                                .when(!running, |d| {
                                    d.child(button("imp-close", if done { "Done" } else { "Cancel" }, done).on_click(cx.listener(|t, _, _, cx| {
                                        t.import = None;
                                        cx.notify();
                                    })))
                                })
                                .when(!running && !done, |d| {
                                    d.child(button("imp-go", "Import", true).when(!can_import, |b| b.opacity(0.4)).on_click(cx.listener(move |t, _, _, cx| {
                                        if can_import {
                                            t.start_import(cx);
                                        }
                                    })))
                                }),
                        ),
                )
                .into_any_element(),
        )
    }

    fn nav_row(&self, section: Section, name: &str, label: &str, count: usize, cx: &mut Context<Self>) -> impl IntoElement {
        let selected = self.section == section;
        div()
            .id(SharedString::from(format!("nav-{label}")))
            .flex()
            .items_center()
            .gap(px(10.))
            .pl_3()
            .pr_3()
            .h(px(34.))
            .rounded_lg()
            .when(selected, |d| d.bg(white(0.06)))
            .when(!selected, |d| d.hover(|s| s.bg(white(0.035))))
            .child(icon(name, 16.).text_color(if selected { text() } else { muted() }))
            .child(div().flex_1().text_sm().text_color(if selected { text() } else { muted() }).child(label.to_string()))
            .when(count > 0, |d| d.child(div().text_xs().text_color(faint()).child(count.to_string())))
            .on_click(cx.listener(move |t, _, _, cx| {
                t.section = section;
                t.search_input.update(cx, |i, cx| i.clear(cx));
                cx.notify();
            }))
    }

    fn render_sidebar(&mut self, cx: &mut Context<Self>) -> impl IntoElement {
        let running = self.containers.iter().filter(|c| c.running()).count();
        let machines_on = self.machines.iter().filter(|m| m.running()).count();
        let on = self.engine == Engine::Running;
        let status_tip = match self.engine {
            Engine::Running if self.asleep => "Nothing is running, so the VM is off and uses no memory. It starts by itself when it's needed.".to_string(),
            Engine::Running => "Show memory use".to_string(),
            Engine::Starting => "The engine is starting".to_string(),
            Engine::Stopping => "The engine is stopping".to_string(),
            Engine::Checking => "Connecting to the engine".to_string(),
            Engine::Stopped => format!("The {} engine is stopped", crate::channel::name()),
        };
        let status = match self.engine {
            Engine::Checking => "checking…".to_string(),
            Engine::Starting => "starting…".to_string(),
            Engine::Stopping => "stopping…".to_string(),
            Engine::Stopped => "stopped".to_string(),
            Engine::Running if self.asleep => "asleep".to_string(),
            Engine::Running => format!("{} running", running + machines_on),
        };
        div()
            .flex()
            .flex_col()
            .flex_none()
            .w(px(224.))
            .h_full()
            .bg(surface(GLASS))
            .border_r_1()
            .border_color(white(0.06))
            .child(div().h(px(44.)).flex_none())
            .child(
                div()
                    .flex()
                    .flex_none()
                    .items_center()
                    .gap_2()
                    .px_5()
                    .pb_2()
                    .child(icon("logo", 16.).text_color(rgb(0xb70326)))
                    .child(div().text_sm().text_color(text()).child(crate::channel::name())),
            )
            .child(
                div()
                    .flex()
                    .flex_col()
                    .flex_1()
                    .gap(px(2.))
                    .px_2()
                    .child(self.nav_row(Section::Containers, "box", "Containers", running, cx))
                    .child(self.nav_row(Section::Images, "layers", "Images", self.images.len(), cx))
                    .child(self.nav_row(Section::Volumes, "drive", "Volumes", self.volumes.len(), cx))
                    .child(self.nav_row(Section::Machines, "monitor", "Machines", machines_on, cx)),
            )
            .when(on, |d| {
                d.child(
                    div().flex_none().px_2().pb_2().child(
                        div()
                            .id("import")
                            .flex()
                            .items_center()
                            .gap(px(10.))
                            .pl_3()
                            .h(px(30.))
                            .rounded_lg()
                            .text_sm()
                            .text_color(muted())
                            .hover(|s| s.bg(white(0.035)))
                            .child(icon("plus", 14.).text_color(muted()))
                            .child("Import…")
                            .on_click(cx.listener(|t, _, _, cx| t.open_import(cx))),
                    ),
                )
            })
            .child({
                let (label, color) = match &self.update.status {
                    UpdateStatus::Available(r) => (format!("Update to {}", r.version), accent()),
                    UpdateStatus::Checking => ("Checking for updates…".to_string(), faint()),
                    UpdateStatus::Installing => ("Installing update…".to_string(), accent()),
                    _ => (format!("{} {}", crate::channel::name(), update::current()), faint()),
                };
                let available = matches!(self.update.status, UpdateStatus::Available(_));
                if update::running_app().is_none() {
                    // Firdock Dev and `cargo run`: nothing to check, so just say what this is.
                    let label = if crate::channel::stable() { format!("Firdock {} · local build", update::current()) } else { format!("Firdock Dev {} · rebuild to update", update::current()) };
                    div().flex_none().px_2().pb_1().child(div().id("version").flex().items_center().pl_3().h(px(26.)).text_xs().text_color(faint()).truncate().child(label)).into_any_element()
                } else {
                div().flex_none().px_2().pb_1().child(
                    div()
                        .id("version")
                        .tooltip(tip(if available { "Show the update" } else { "Check for updates" }))
                        .flex()
                        .items_center()
                        .gap(px(10.))
                        .pl_3()
                        .h(px(26.))
                        .rounded_lg()
                        .text_xs()
                        .text_color(color)
                        .hover(|s| s.bg(white(0.035)))
                        .child(icon("refresh", 12.).text_color(color))
                        .child(label)
                        .on_click(cx.listener(move |t, _, _, cx| {
                            if available {
                                t.update.dismissed = None;
                                cx.notify();
                            } else {
                                t.check_updates(true, cx);
                            }
                        })),
                )
                .into_any_element()
                }
            })
            .child(
                div()
                    .id("engine-status")
                    .tooltip(tip(status_tip))
                    .when(on, |d| d.cursor_pointer().hover(|s| s.bg(white(0.035))))
                    .on_click(cx.listener(move |t, _, _, cx| {
                        if on {
                            t.toggle_resources(cx);
                        }
                    }))
                    .flex()
                    .flex_none()
                    .items_center()
                    .gap_2()
                    .pl_5()
                    .pr_2()
                    .h(px(38.))
                    .border_t_1()
                    .border_color(white(0.06))
                    .text_xs()
                    .text_color(faint())
                    .child(icon("plug", 13.).text_color(if on { green() } else { faint() }))
                    .child(div().flex_1().min_w_0().truncate().child(status))
                    .when(matches!(self.engine, Engine::Running | Engine::Stopped), |d| {
                        d.child(icon_button("engine", if on { "stop" } else { "play" }, 13., if on { "Stop engine" } else { "Start engine" }).on_click(cx.listener(move |t, _, _, cx| {
                            cx.stop_propagation();
                            t.set_engine(!on, cx)
                        })))
                    }),
            )
    }

    fn search_box(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let focus = self.search_input.read(cx).focus.clone();
        div()
            .id("search")
            .flex()
            .flex_none()
            .items_center()
            .gap_2()
            .mx_2()
            .mb_2()
            .h(px(28.))
            .px_2()
            .rounded_md()
            .bg(white(0.04))
            .text_xs()
            .child(icon("search", 12.).text_color(faint()))
            .child(self.search_input.clone())
            .on_click(cx.listener(move |_, _, window, _| window.focus(&focus)))
    }

    fn container_row(&self, c: &Container, indent: bool, cx: &mut Context<Self>) -> impl IntoElement {
        let selected = self.selected.as_deref() == Some(&c.id);
        let (id, id2, id3) = (c.id.clone(), c.id.clone(), c.id.clone());
        let running = c.running();
        let (domain, name) = (c.domain(), c.name.clone());
        // Databases publish ports too, but there's no page to open.
        let web = running && !c.ports.is_empty() && image_kind(&c.image) != "drive";
        let group = SharedString::from(format!("row-{}", c.id));
        let state = if running { green() } else if c.state == "paused" { muted() } else { faint() };
        div()
            .id(SharedString::from(format!("c-{}", c.id)))
            .group(group.clone())
            .flex()
            .flex_none()
            .items_center()
            .gap(px(10.))
            .pl(px(if indent { 30. } else { 10. }))
            .pr_1()
            .h(px(48.))
            .rounded_lg()
            .when(selected, |d| d.bg(white(0.06)))
            .when(!selected, |d| d.hover(|s| s.bg(white(0.035))))
            .child(container_avatar(&c.image, self.logos.get(&c.image).copied().flatten(), state))
            .child(
                div()
                    .flex()
                    .flex_col()
                    .flex_1()
                    .min_w_0()
                    .child(div().truncate().text_sm().text_color(text()).child(c.label().to_string()))
                    .child(div().truncate().text_xs().text_color(muted()).child(c.image.clone())),
            )
            .when(web, |d| {
                d.child(row_action(format!("web-{}", c.id), "globe", "Open in browser", &group).on_click(cx.listener(move |_, _, _, cx| {
                    cx.stop_propagation();
                    data::open_url(&format!("https://{domain}"));
                })))
            })
            .child(row_action(format!("toggle-{}", c.id), if running { "stop" } else { "play" }, if running { "Stop" } else { "Start" }, &group).on_click(cx.listener(move |t, _, _, cx| {
                cx.stop_propagation();
                t.docker_call("POST", format!("/containers/{id2}/{}", if running { "stop" } else { "start" }), cx);
            })))
            .child(row_action(format!("del-{}", c.id), "delete", "Delete", &group).on_click(cx.listener(move |t, _, _, cx| {
                cx.stop_propagation();
                t.confirm = Some(Confirm { title: format!("Delete {name}?"), body: "Its own files are removed. Volumes and images stay.".into(), action: Action::DeleteContainer(id3.clone()) });
                cx.notify();
            })))
            .on_click(cx.listener(move |t, _, _, cx| {
                t.selected = Some(id.clone());
                t.filter_input.update(cx, |i, cx| i.clear(cx));
                cx.notify();
            }))
    }

    fn render_list(&mut self, cx: &mut Context<Self>) -> AnyElement {
        if self.engine != Engine::Running {
            let stopped = self.engine == Engine::Stopped;
            return div()
                .flex()
                .flex_col()
                .flex_1()
                .items_center()
                .justify_center()
                .gap_2()
                .child(icon("box", 26.).text_color(faint()))
                .child(div().mt_1().text_color(text()).child(match self.engine {
                    Engine::Starting => "Starting…",
                    Engine::Stopping => "Stopping…",
                    Engine::Checking => "Connecting…",
                    _ => "Firdock is stopped",
                }))
                .child(div().mb_3().text_xs().text_color(muted()).child("Containers and machines run once it's started."))
                .when(stopped, |d| d.child(button("start", &format!("Start {}", crate::channel::name()), true).on_click(cx.listener(|t, _, _, cx| t.set_engine(true, cx)))))
                .into_any_element();
        }
        match self.section {
            Section::Containers => self.render_containers(cx),
            Section::Images => self.render_images(cx),
            Section::Volumes => self.render_volumes(cx),
            Section::Machines => self.render_machines(cx),
        }
    }

    fn render_containers(&mut self, cx: &mut Context<Self>) -> AnyElement {
        if self.containers.is_empty() {
            return empty_state("box", "No containers yet", "Run one with: docker --context firdock run nginx").into_any_element();
        }
        let shown: Vec<Container> = self.containers.iter().filter(|c| self.matches(&c.name) || self.matches(&c.image)).cloned().collect();
        let mut projects: Vec<String> = shown.iter().filter_map(|c| c.project.clone()).collect();
        projects.sort();
        projects.dedup();
        if shown.is_empty() {
            return div().flex().flex_col().flex_1().min_h_0().child(self.search_box(cx)).child(no_matches()).into_any_element();
        }
        let mut list = div().id("containers").flex().flex_col().flex_1().gap(px(1.)).overflow_y_scroll().px_2().pb_2();
        for p in projects {
            let members: Vec<&Container> = shown.iter().filter(|c| c.project.as_deref() == Some(&p)).collect();
            let collapsed = self.collapsed.contains(&p);
            let on = members.iter().filter(|c| c.running()).count();
            let key = p.clone();
            let any_on = on > 0;
            let ids: Vec<String> = members.iter().map(|c| c.id.clone()).collect();
            let (ids2, ids3, name) = (ids.clone(), ids.clone(), p.clone());
            let group = SharedString::from(format!("proj-{p}"));
            list = list.child(
                div()
                    .id(SharedString::from(format!("p-{p}")))
                    .group(group.clone())
                    .flex()
                    .flex_none()
                    .items_center()
                    .gap(px(10.))
                    .pl_1()
                    .pr_1()
                    .h(px(44.))
                    .mt_1()
                    .rounded_lg()
                    .hover(|s| s.bg(white(0.035)))
                    .child(icon(if collapsed { "chevron_right" } else { "chevron_down" }, 12.).text_color(faint()))
                    .child(div().flex_none().when(!any_on, |d| d.opacity(0.45)).child(stack_icon()))
                    .child(
                        div()
                            .flex()
                            .flex_col()
                            .flex_1()
                            .min_w_0()
                            .child(div().truncate().text_sm().text_color(text()).child(p.clone()))
                            .child(div().text_xs().text_color(muted()).child(format!("{on} of {} running", members.len()))),
                    )
                    .child(row_action(format!("ptoggle-{p}"), if any_on { "stop" } else { "play" }, if any_on { "Stop all" } else { "Start all" }, &group).on_click(cx.listener(move |t, _, _, cx| {
                        cx.stop_propagation();
                        for id in &ids2 {
                            t.docker_call("POST", format!("/containers/{id}/{}", if any_on { "stop" } else { "start" }), cx);
                        }
                    })))
                    .child(row_action(format!("pdel-{p}"), "delete", "Delete project", &group).on_click(cx.listener(move |t, _, _, cx| {
                        cx.stop_propagation();
                        t.confirm = Some(Confirm {
                            title: format!("Delete {name}?"),
                            body: format!("Its {} containers are removed. Volumes and images stay.", ids3.len()),
                            action: Action::DeleteProject(ids3.clone()),
                        });
                        cx.notify();
                    })))
                    .on_click(cx.listener(move |t, _, _, cx| {
                        if !t.collapsed.remove(&key) {
                            t.collapsed.insert(key.clone());
                        }
                        cx.notify();
                    })),
            );
            if !collapsed {
                for c in members {
                    list = list.child(self.container_row(c, true, cx));
                }
            }
        }
        for c in shown.iter().filter(|c| c.project.is_none()) {
            list = list.child(self.container_row(c, false, cx));
        }
        div().flex().flex_col().flex_1().min_h_0().child(self.search_box(cx)).child(list).into_any_element()
    }

    fn render_images(&mut self, cx: &mut Context<Self>) -> AnyElement {
        if self.images.is_empty() {
            return empty_state("layers", "No images yet", "Images appear here once you pull or build one.").into_any_element();
        }
        let shown: Vec<Image> = self.images.iter().filter(|i| self.matches(&i.name)).cloned().collect();
        if shown.is_empty() {
            return div().flex().flex_col().flex_1().min_h_0().child(self.search_box(cx)).child(no_matches()).into_any_element();
        }
        let mut list = div().id("images").flex().flex_col().flex_1().gap(px(1.)).overflow_y_scroll().px_2().pb_2();
        for i in shown {
            let group = SharedString::from(format!("i-{}", i.id));
            let (id, id2, name) = (i.id.clone(), i.id.clone(), i.name.clone());
            let selected = self.selected_image.as_deref() == Some(&i.id);
            let (repo, tag) = i.repo_tag();
            let logo = self.logos.get(&i.name).copied().flatten();
            let sub = [(!tag.is_empty()).then_some(tag), Some(data::fmt_bytes(i.size)), i.in_use.then(|| "in use".to_string())].into_iter().flatten().collect::<Vec<_>>().join(" · ");
            list = list.child(
                div()
                    .id(SharedString::from(format!("img-{}", i.id)))
                    .group(group.clone())
                    .flex()
                    .flex_none()
                    .items_center()
                    .gap(px(10.))
                    .pl(px(10.))
                    .pr_1()
                    .h(px(48.))
                    .rounded_lg()
                    .when(selected, |d| d.bg(white(0.06)))
                    .when(!selected, |d| d.hover(|s| s.bg(white(0.035))))
                    .child(avatar(&image_base(&i.name), image_kind(&i.name), logo, i.in_use.then(green), 30.))
                    .child(
                        div()
                            .flex()
                            .flex_col()
                            .flex_1()
                            .min_w_0()
                            .child(div().truncate().text_sm().text_color(text()).child(repo))
                            .child(div().truncate().text_xs().text_color(muted()).child(sub)),
                    )
                    .child(row_action(format!("del-{}", i.id), "delete", "Delete image", &group).on_click(cx.listener(move |t, _, _, cx| {
                        cx.stop_propagation();
                        t.confirm = Some(Confirm { title: format!("Delete {name}?"), body: "You can pull it again later.".into(), action: Action::DeleteImage(id.clone()) });
                        cx.notify();
                    })))
                    .on_click(cx.listener(move |t, _, _, cx| {
                        t.selected_image = Some(id2.clone());
                        cx.notify();
                    })),
            );
        }
        div().flex().flex_col().flex_1().min_h_0().child(self.search_box(cx)).child(list).into_any_element()
    }

    fn render_volumes(&mut self, cx: &mut Context<Self>) -> AnyElement {
        if self.volumes.is_empty() {
            return empty_state("drive", "No volumes yet", "Named volumes keep data outside containers.").into_any_element();
        }
        let shown: Vec<Volume> = self.volumes.iter().filter(|v| self.matches(&v.name)).cloned().collect();
        if shown.is_empty() {
            return div().flex().flex_col().flex_1().min_h_0().child(self.search_box(cx)).child(no_matches()).into_any_element();
        }
        let mut list = div().id("volumes").flex().flex_col().flex_1().gap(px(1.)).overflow_y_scroll().px_2().pb_2();
        for v in shown {
            let group = SharedString::from(format!("v-{}", v.name));
            let name = v.name.clone();
            let pick = v.name.clone();
            let selected = self.selected_volume.as_deref() == Some(&v.name);
            let users = self.volume_users(&v.name);
            let sub = [v.size.map(data::fmt_bytes), Some(if users.is_empty() { "unused".to_string() } else { format!("used by {}", users.join(", ")) })].into_iter().flatten().collect::<Vec<_>>().join(" · ");
            list = list.child(
                div()
                    .id(SharedString::from(format!("vol-{}", v.name)))
                    .group(group.clone())
                    .flex()
                    .flex_none()
                    .items_center()
                    .gap(px(10.))
                    .pl(px(10.))
                    .pr_1()
                    .h(px(48.))
                    .rounded_lg()
                    .when(selected, |d| d.bg(white(0.06)))
                    .when(!selected, |d| d.hover(|s| s.bg(white(0.035))))
                    .on_click(cx.listener(move |t, _, _, cx| {
                        t.selected_volume = Some(pick.clone());
                        if !matches!(t.tab, Tab::Files | Tab::Info) {
                            t.tab = Tab::Files;
                        }
                        cx.notify();
                    }))
                    .child(avatar(&v.name, "drive", None, (!users.is_empty()).then(green), 30.))
                    .child(
                        div()
                            .flex()
                            .flex_col()
                            .flex_1()
                            .min_w_0()
                            .child(div().truncate().text_sm().text_color(text()).child(v.name.clone()))
                            .child(div().truncate().text_xs().text_color(muted()).child(sub)),
                    )
                    .child(row_action(format!("del-{}", v.name), "delete", "Delete volume", &group).on_click(cx.listener(move |t, _, _, cx| {
                        cx.stop_propagation();
                        t.confirm = Some(Confirm { title: format!("Delete {name}?"), body: "This permanently deletes the volume's data.".into(), action: Action::DeleteVolume(name.clone()) });
                        cx.notify();
                    }))),
            );
        }
        div().flex().flex_col().flex_1().min_h_0().child(self.search_box(cx)).child(list).into_any_element()
    }

    /// Containers that mount a volume, by name.
    fn volume_users(&self, volume: &str) -> Vec<String> {
        self.containers.iter().filter(|c| c.volumes.iter().any(|v| v == volume)).map(|c| c.label().to_string()).collect()
    }

    fn render_machines(&mut self, cx: &mut Context<Self>) -> AnyElement {
        if self.machines.is_empty() && self.creating.is_none() {
            return empty_state("monitor", "No machines yet", "A machine is a full Linux distro that shares your Mac folders.")
                .child(div().mt_3().child(button("new-empty", "Create machine", true).on_click(cx.listener(|t, _, window, cx| {
                    t.open_sheet(window, cx);
                }))))
                .into_any_element();
        }
        let mut list = div().id("machines").flex().flex_col().flex_1().gap(px(1.)).overflow_y_scroll().px_2().pb_2();
        if let Some(step) = &self.creating {
            list = list.child(
                div()
                    .flex()
                    .flex_none()
                    .items_center()
                    .gap(px(10.))
                    .px_3()
                    .h(px(48.))
                    .text_sm()
                    .text_color(muted())
                    .child(icon("loading", 14.).text_color(accent()))
                    .child(format!("{step}…")),
            );
        }
        let shown: Vec<Machine> = self.machines.iter().filter(|m| self.matches(&m.name) || self.matches(&m.distro)).cloned().collect();
        if shown.is_empty() && self.creating.is_none() {
            return div().flex().flex_col().flex_1().min_h_0().child(self.search_box(cx)).child(no_matches()).into_any_element();
        }
        for m in shown {
            let selected = self.selected_machine.as_deref() == Some(&m.name);
            let group = SharedString::from(format!("m-{}", m.name));
            let running = m.running();
            let (n1, n2, n3) = (m.name.clone(), m.name.clone(), m.name.clone());
            list = list.child(
                div()
                    .id(SharedString::from(format!("mach-{}", m.name)))
                    .group(group.clone())
                    .flex()
                    .flex_none()
                    .items_center()
                    .gap(px(10.))
                    .pl(px(10.))
                    .pr_1()
                    .h(px(48.))
                    .rounded_lg()
                    .when(selected, |d| d.bg(white(0.06)))
                    .when(!selected, |d| d.hover(|s| s.bg(white(0.035))))
                    .child(avatar(&m.distro, "monitor", data::distro_logo(&m.distro), Some(if running { green() } else { faint() }), 30.))
                    .child(
                        div()
                            .flex()
                            .flex_col()
                            .flex_1()
                            .min_w_0()
                            .child(div().truncate().text_sm().text_color(text()).child(m.name.clone()))
                            .child(div().truncate().text_xs().text_color(muted()).child(format!("{} {}{}", m.distro, m.release, if m.arch == "amd64" { " · x86" } else { "" }))),
                    )
                    .when(running, |d| {
                        d.child(row_action(format!("sh-{}", m.name), "shell", "Open shell", &group).on_click(cx.listener(move |_, _, _, cx| {
                            cx.stop_propagation();
                            data::machine_shell(&n1);
                        })))
                    })
                    .child(row_action(format!("mt-{}", m.name), if running { "stop" } else { "play" }, if running { "Stop" } else { "Start" }, &group).on_click(cx.listener(move |t, _, _, cx| {
                        cx.stop_propagation();
                        t.machine_call(if running { "stop" } else { "start" }, n2.clone(), cx);
                    })))
                    .on_click(cx.listener(move |t, _, _, cx| {
                        t.selected_machine = Some(n3.clone());
                        cx.notify();
                    })),
            );
        }
        div().flex().flex_col().flex_1().min_h_0().child(self.search_box(cx)).child(list).into_any_element()
    }

    /// Rows that jump to the containers using something, for the Info panes.
    fn used_by_card(&mut self, users: Vec<(String, String, bool)>, empty: &str, cx: &mut Context<Self>) -> Div {
        if users.is_empty() {
            return info_card().child(div().h(px(32.)).px_3().flex().items_center().text_sm().text_color(faint()).child(empty.to_string()));
        }
        let mut card = info_card();
        for (id, label, running) in users {
            let pick = id.clone();
            card = card.child(
                div()
                    .id(SharedString::from(format!("by-{id}")))
                    .flex()
                    .items_center()
                    .gap_2()
                    .h(px(32.))
                    .px_3()
                    .text_sm()
                    .cursor_pointer()
                    .hover(|s| s.bg(white(0.04)))
                    .child(dot(if running { green() } else { faint() }))
                    .child(div().flex_1().min_w_0().truncate().text_color(text()).child(label))
                    .child(icon("chevron_right", 12.).text_color(faint()))
                    .on_click(cx.listener(move |t, _, _, cx| {
                        t.section = Section::Containers;
                        t.selected = Some(pick.clone());
                        cx.notify();
                    })),
            );
        }
        card
    }

    fn render_image(&mut self, i: Image, cx: &mut Context<Self>) -> AnyElement {
        let (id, name) = (i.id.clone(), i.name.clone());
        let bar = top_bar().child(pane_title(i.name.clone())).child(icon_button("img-del", "delete", 14., "Delete image").on_click(cx.listener(move |t, _, _, cx| {
            t.confirm = Some(Confirm { title: format!("Delete {name}?"), body: "You can pull it again later.".into(), action: Action::DeleteImage(id.clone()) });
            cx.notify();
        })));
        let users: Vec<(String, String, bool)> = self.containers.iter().filter(|c| c.image_id == i.id).map(|c| (c.id.clone(), c.label().to_string(), c.running())).collect();
        let logo = self.logos.get(&i.name).copied().flatten();
        let (repo, _) = i.repo_tag();
        let header = detail_header(
            avatar(&image_base(&i.name), image_kind(&i.name), logo, None, 44.),
            repo,
            if i.untagged() { "Untagged image".to_string() } else { format!("{} tag{}", i.tags.len(), if i.tags.len() == 1 { "" } else { "s" }) },
            Some(if users.is_empty() { ("Unused", muted()) } else { ("In use", green()) }),
        );
        let mut tags = info_card();
        for (n, t) in i.tags.iter().enumerate() {
            tags = tags.child(self.copy_row(format!("tag-{n}"), t.clone(), cx));
        }
        let created = if i.created == 0 { "Unknown".to_string() } else { format!("{} · {}", data::fmt_date(i.created), data::fmt_ago(i.created)) };
        let used = self.used_by_card(users, "No container uses this image.", cx);
        let body = div()
            .id("image-info")
            .flex()
            .flex_col()
            .flex_1()
            .overflow_y_scroll()
            .p_4()
            .child(header)
            .child(section_label("Details"))
            .child(info_card().child(info_row("Size", data::fmt_bytes(i.size))).child(info_row("Created", created)).child(info_row("ID", i.id.trim_start_matches("sha256:").chars().take(12).collect())))
            .when(!i.untagged(), |d| d.child(section_label("Tags")).child(tags))
            .child(section_label("Used by"))
            .child(used);
        div().flex().flex_col().flex_1().min_w_0().min_h_0().child(bar).child(body).into_any_element()
    }

    fn render_volume(&mut self, v: Volume, cx: &mut Context<Self>) -> AnyElement {
        let name = v.name.clone();
        let bar = top_bar()
            .child(pane_title(v.name.clone()))
            .child(self.tab_button(Tab::Files, "Files", cx))
            .child(self.tab_button(Tab::Info, "Info", cx))
            .child(div().w(px(6.)))
            .child(icon_button("vol-del", "delete", 14., "Delete volume").on_click(cx.listener(move |t, _, _, cx| {
                t.confirm = Some(Confirm { title: format!("Delete {name}?"), body: "This permanently deletes the volume's data.".into(), action: Action::DeleteVolume(name.clone()) });
                cx.notify();
            })));
        let users: Vec<(String, String, bool)> = self.containers.iter().filter(|c| c.volumes.iter().any(|x| x == &v.name)).map(|c| (c.id.clone(), c.label().to_string(), c.running())).collect();
        let content = if self.tab == Tab::Info {
            let header = detail_header(avatar(&v.name, "drive", None, None, 44.), v.name.clone(), "Volume".to_string(), Some(if users.is_empty() { ("Unused", muted()) } else { ("In use", green()) }));
            let created = v.created.map(|c| format!("{} · {}", data::fmt_date(c), data::fmt_ago(c))).unwrap_or_else(|| "Unknown".to_string());
            let used = self.used_by_card(users, "No container uses this volume.", cx);
            div()
                .id("volume-info")
                .flex()
                .flex_col()
                .flex_1()
                .overflow_y_scroll()
                .p_4()
                .child(header)
                .child(section_label("Details"))
                .child(info_card().child(info_row("Size", v.size.map(data::fmt_bytes).unwrap_or_else(|| "Measuring…".to_string()))).child(info_row("Created", created)))
                .child(section_label("Used by"))
                .child(used)
                .into_any_element()
        } else {
            self.render_files(Target { kind: "volume", name: v.name.clone() }, true, cx)
        };
        div().flex().flex_col().flex_1().min_w_0().min_h_0().child(bar).child(content).into_any_element()
    }

    fn render_detail(&mut self, window: &mut Window, cx: &mut Context<Self>) -> AnyElement {
        match self.section {
            Section::Containers => match self.containers.iter().find(|c| Some(&c.id) == self.selected.as_ref()).cloned() {
                Some(c) => self.render_container(c, window, cx),
                None => empty_state("box", "Nothing selected", "Select a container to see its logs and details.").into_any_element(),
            },
            Section::Machines => match self.machines.iter().find(|m| Some(&m.name) == self.selected_machine.as_ref()).cloned() {
                Some(m) => self.render_machine(m, window, cx),
                None => empty_state("monitor", "Nothing selected", "Select a machine to see its details.").into_any_element(),
            },
            Section::Images => match self.images.iter().find(|i| Some(&i.id) == self.selected_image.as_ref()).cloned() {
                Some(i) => self.render_image(i, cx),
                None => empty_state("layers", "Nothing selected", "Select an image to see its tags, size and what uses it.").into_any_element(),
            },
            Section::Volumes => match self.volumes.iter().find(|v| Some(&v.name) == self.selected_volume.as_ref()).cloned() {
                Some(v) => self.render_volume(v, cx),
                None => empty_state("drive", "Nothing selected", "Select a volume to browse its files and see what uses it.").into_any_element(),
            },
        }
    }

    fn tab_button(&self, tab: Tab, label: &str, cx: &mut Context<Self>) -> impl IntoElement {
        let on = self.tab == tab;
        div()
            .id(SharedString::from(format!("tab-{label}")))
            .flex()
            .items_center()
            .h(px(26.))
            .px_3()
            .rounded_md()
            .text_xs()
            .text_color(if on { text() } else { muted() })
            .when(on, |d| d.bg(white(0.08)))
            .when(!on, |d| d.hover(|s| s.bg(white(0.04))))
            .child(label.to_string())
            .on_click(cx.listener(move |t, _, _, cx| {
                t.tab = tab;
                cx.notify();
            }))
    }

    fn render_terminal(&mut self, key: String, argv: Vec<String>, running: bool, window: &mut Window, cx: &mut Context<Self>) -> AnyElement {
        if !running {
            return empty_state("shell", "Not running", "Start it to open a terminal.").into_any_element();
        }
        if !self.terminals.contains_key(&key) {
            let pty = match TermView::spawn(argv) {
                Ok(p) => p,
                Err(e) => return empty_state("alert", "Couldn't open a terminal", &e.to_string()).into_any_element(),
            };
            let view = cx.new(|cx| TermView::new(pty, cx));
            window.focus(&view.read(cx).focus);
            cx.observe(&view, |_, _, cx| cx.notify()).detach();
            self.terminals.insert(key.clone(), view);
        }
        let view = self.terminals[&key].clone();
        if view.read(cx).alive {
            return view.into_any_element();
        }
        div()
            .relative()
            .flex_1()
            .min_h_0()
            .child(view)
            .child(div().absolute().bottom_3().right_3().child(button("reopen", "Session ended. Open a new one", false).on_click(cx.listener(move |t, _, _, cx| {
                t.terminals.remove(&key);
                cx.notify();
            }))))
            .into_any_element()
    }

    fn load_files(&mut self, target: Target, path: String, cx: &mut Context<Self>) {
        self.files = Some(Files { target: target.clone(), path: path.clone(), entries: Vec::new(), truncated: false, loading: true, error: None, preview: None });
        self.file_scroll = UniformListScrollHandle::new();
        cx.notify();
        let (t2, p2) = (target.clone(), path.clone());
        cx.spawn(async move |this, cx| {
            let r = cx.background_spawn(async move { data::list_files(t2.kind, &t2.name, &p2) }).await;
            let _ = this.update(cx, |t, cx| {
                // Ignore the answer if the user has moved on since asking.
                if let Some(f) = t.files.as_mut().filter(|f| f.target == target && f.path == path) {
                    f.loading = false;
                    match r {
                        Ok((entries, truncated)) => {
                            f.entries = entries;
                            f.truncated = truncated;
                        }
                        Err(e) => f.error = Some(e),
                    }
                    cx.notify();
                }
            });
        })
        .detach();
    }

    fn open_file(&mut self, target: Target, path: String, name: String, cx: &mut Context<Self>) {
        cx.spawn(async move |this, cx| {
            let p2 = path.clone();
            let t2 = target.clone();
            let r = cx.background_spawn(async move { data::read_file(t2.kind, &t2.name, &p2) }).await;
            let _ = this.update(cx, |t, cx| match r {
                Ok((text, size, truncated)) => {
                    if let Some(f) = t.files.as_mut().filter(|f| f.target == target) {
                        let lines = text.map(|x| x.lines().map(|l| SharedString::from(l.to_string())).collect());
                        f.preview = Some(Preview { name, path, size, lines, truncated });
                        cx.notify();
                    }
                }
                Err(e) => t.show_error(e, cx),
            });
        })
        .detach();
    }

    fn save_file(&mut self, target: Target, path: String, cx: &mut Context<Self>) {
        cx.spawn(async move |this, cx| {
            let r = cx.background_spawn(async move { data::save_file(target.kind, &target.name, &path) }).await;
            let _ = this.update(cx, |t, cx| match r {
                Ok(p) => t.show_info(format!("Saved to {p}"), cx),
                Err(e) => t.show_error(format!("Couldn't save: {e}"), cx),
            });
        })
        .detach();
    }

    fn render_files(&mut self, target: Target, running: bool, cx: &mut Context<Self>) -> AnyElement {
        if !running {
            return empty_state("folder", "Not running", "Start it to browse its files.").into_any_element();
        }
        if self.files.as_ref().is_none_or(|f| f.target != target) {
            self.load_files(target.clone(), "/".into(), cx);
        }
        let Some(f) = self.files.as_ref() else { return div().into_any_element() };
        if let Some(p) = &f.preview {
            let (t, path) = (target.clone(), p.path.clone());
            let bar = div()
                .flex()
                .flex_none()
                .items_center()
                .gap_1()
                .h(px(32.))
                .pl_1()
                .pr_2()
                .border_b_1()
                .border_color(border())
                .text_xs()
                .child(icon_button("back", "arrow_left", 12., "Back").on_click(cx.listener(|t, _, _, cx| {
                    if let Some(f) = t.files.as_mut() {
                        f.preview = None;
                    }
                    cx.notify();
                })))
                .child(div().flex_1().min_w_0().truncate().text_color(text()).child(p.name.clone()))
                .child(div().flex_none().mr_2().text_color(faint()).child(data::fmt_bytes(p.size)))
                .child(div().id("save").flex_none().px_2().h(px(22.)).flex().items_center().rounded_md().bg(white(0.06)).text_color(text()).hover(|s| s.bg(white(0.1))).child("Save to Downloads").on_click(cx.listener(move |r, _, _, cx| r.save_file(t.clone(), path.clone(), cx))));
            let body: AnyElement = match &p.lines {
                None => empty_state("note", "Binary file", "It can't be previewed, but you can save it.").into_any_element(),
                Some(lines) if lines.is_empty() => empty_state("note", "Empty file", "").into_any_element(),
                Some(lines) => {
                    let lines = lines.clone();
                    uniform_list("preview", lines.len(), move |range, _, _| {
                        lines[range.clone()]
                            .iter()
                            .zip(range)
                            .map(|(l, i)| {
                                div()
                                    .flex()
                                    .h(px(18.))
                                    .px_3()
                                    .gap_3()
                                    .whitespace_nowrap()
                                    .overflow_hidden()
                                    .child(div().flex_none().w(px(36.)).text_right().text_color(faint()).child((i + 1).to_string()))
                                    .child(div().text_color(rgb(0xc8c8d0)).child(l.clone()))
                            })
                            .collect()
                    })
                    .flex_1()
                    .font_family(MONO)
                    .text_size(px(11.5))
                    .into_any_element()
                }
            };
            return div()
                .flex()
                .flex_col()
                .flex_1()
                .min_h_0()
                .child(bar)
                .child(body)
                .when(p.truncated, |d| d.child(div().flex_none().px_3().py_1().border_t_1().border_color(border()).text_xs().text_color(faint()).child("Showing the first 256 KB. Save the file to see all of it.")))
                .into_any_element();
        }

        // Breadcrumbs: each part of the path jumps back there.
        let mut crumbs = div().flex().flex_1().min_w_0().items_center().gap_1().overflow_hidden();
        let t = target.clone();
        crumbs = crumbs.child(div().id("crumb-root").flex_none().px_1().rounded_sm().text_color(muted()).hover(|s| s.bg(white(0.08))).child("/").on_click(cx.listener(move |r, _, _, cx| r.load_files(t.clone(), "/".into(), cx))));
        let mut so_far = String::new();
        let parts: Vec<String> = f.path.split('/').filter(|p| !p.is_empty()).map(String::from).collect();
        for (i, part) in parts.iter().enumerate() {
            so_far = join_path(if so_far.is_empty() { "/" } else { &so_far }, part);
            let (t, dest) = (target.clone(), so_far.clone());
            let last = i + 1 == parts.len();
            crumbs = crumbs
                .when(i > 0, |d| d.child(div().flex_none().text_color(faint()).child("/")))
                .child(div().id(SharedString::from(format!("crumb-{i}"))).flex_none().px_1().rounded_sm().text_color(if last { text() } else { muted() }).hover(|s| s.bg(white(0.08))).child(part.clone()).on_click(cx.listener(move |r, _, _, cx| r.load_files(t.clone(), dest.clone(), cx))));
        }
        let t = target.clone();
        let path_now = f.path.clone();
        let bar = div()
            .flex()
            .flex_none()
            .items_center()
            .gap_1()
            .h(px(32.))
            .pl_2()
            .pr_1()
            .border_b_1()
            .border_color(border())
            .text_xs()
            .child(crumbs)
            .child(icon_button("files-refresh", "refresh", 12., "Refresh").on_click(cx.listener(move |r, _, _, cx| r.load_files(t.clone(), path_now.clone(), cx))));
        let body: AnyElement = if let Some(e) = &f.error {
            empty_state("alert", "Couldn't open this folder", e).into_any_element()
        } else if f.loading {
            div().flex().flex_1().items_center().justify_center().text_xs().text_color(faint()).child("Loading…").into_any_element()
        } else if f.entries.is_empty() {
            empty_state("folder", "Empty folder", "").into_any_element()
        } else {
            let entries = f.entries.clone();
            let dir = f.path.clone();
            let root = cx.entity();
            let t = target.clone();
            uniform_list("files", entries.len(), move |range, _, _| {
                entries[range.clone()]
                    .iter()
                    .zip(range)
                    .map(|(e, i)| {
                        let is_dir = e.kind == "dir";
                        let opens = is_dir || e.kind == "file" || e.kind == "link";
                        let (root, t, dest, name, kind) = (root.clone(), t.clone(), join_path(&dir, &e.name), e.name.clone(), e.kind.clone());
                        div()
                            .id(i)
                            .w_full()
                            .flex()
                            .items_center()
                            .gap_2()
                            .h(px(28.))
                            .px_3()
                            .text_sm()
                            .hover(|s| s.bg(white(0.035)))
                            .child(icon(if is_dir { "folder" } else { "note" }, 13.).text_color(if is_dir { accent() } else { faint() }))
                            .child(div().flex_1().min_w_0().truncate().text_color(text()).child(e.name.clone()))
                            .children(e.target.as_ref().map(|t| div().flex_shrink().min_w_0().truncate().text_xs().text_color(faint()).child(format!("→ {t}"))))
                            .when(e.kind == "file", |d| d.child(div().flex_none().text_xs().text_color(muted()).child(data::fmt_bytes(e.size))))
                            .on_click(move |_, _, cx| {
                                if !opens {
                                    return;
                                }
                                let (t, dest, name) = (t.clone(), dest.clone(), name.clone());
                                let is_folder = kind == "dir";
                                root.update(cx, |r, cx| {
                                    if is_folder {
                                        r.load_files(t, dest, cx);
                                    } else {
                                        r.open_file(t, dest, name, cx);
                                    }
                                });
                            })
                    })
                    .collect()
            })
            .flex_1()
            .track_scroll(self.file_scroll.clone())
            .into_any_element()
        };
        div()
            .flex()
            .flex_col()
            .flex_1()
            .min_h_0()
            .child(bar)
            .child(body)
            .when(f.truncated, |d| d.child(div().flex_none().px_3().py_1().border_t_1().border_color(border()).text_xs().text_color(faint()).child("Showing the first 5,000 items.")))
            .into_any_element()
    }

    fn render_container(&mut self, c: Container, window: &mut Window, cx: &mut Context<Self>) -> AnyElement {
        let running = c.running();
        let (id2, id3, id4) = (c.id.clone(), c.id.clone(), c.id.clone());
        let (domain, name) = (c.domain(), c.name.clone());
        let bar = top_bar()
            .child(pane_title(c.label().to_string()))
            .child(self.tab_button(Tab::Logs, "Logs", cx))
            .child(self.tab_button(Tab::Terminal, "Terminal", cx))
            .child(self.tab_button(Tab::Files, "Files", cx))
            .child(self.tab_button(Tab::Info, "Info", cx))
            .child(div().w(px(6.)))
            .when(running, |d| {
                d.child(icon_button("web", "globe", 14., "Open in browser").on_click(cx.listener(move |_, _, _, _| data::open_url(&format!("https://{domain}")))))
                    .child(icon_button("restart", "refresh", 14., "Restart").on_click(cx.listener(move |t, _, _, cx| t.docker_call("POST", format!("/containers/{id2}/restart"), cx))))
            })
            .child(icon_button("runstop", if running { "stop" } else { "play" }, 14., if running { "Stop" } else { "Start" }).on_click(cx.listener(move |t, _, _, cx| {
                t.docker_call("POST", format!("/containers/{id3}/{}", if running { "stop" } else { "start" }), cx)
            })))
            .child(icon_button("delete", "delete", 14., "Delete container").on_click(cx.listener(move |t, _, _, cx| {
                t.confirm = Some(Confirm {
                    title: format!("Delete {name}?"),
                    body: "Its own files are removed. Volumes and images stay.".into(),
                    action: Action::DeleteContainer(id4.clone()),
                });
                cx.notify();
            })));
        let body = match self.tab {
            Tab::Logs => self.render_logs(cx),
            Tab::Terminal => self.render_terminal(format!("container:{}", c.id), data::container_shell_argv(&c.id), running, window, cx),
            Tab::Files => self.render_files(Target { kind: "container", name: c.id.clone() }, running, cx),
            Tab::Info => self.render_info(&c, cx),
        };
        div().flex().flex_col().flex_1().min_w_0().min_h_0().child(bar).child(body).into_any_element()
    }

    fn render_logs(&mut self, cx: &mut Context<Self>) -> AnyElement {
        self.sync_logs(cx);
        let focus = self.filter_input.read(cx).focus.clone();
        let following = self.log_list.is_following();
        if following {
            self.log_unseen = 0;
        }
        let (shown, total) = (self.log_shown.len(), self.logs.len());
        let chip = |id: &'static str, label: &'static str, on: bool| {
            div()
                .id(id)
                .flex()
                .items_center()
                .px_2()
                .h(px(22.))
                .rounded_md()
                .text_xs()
                .when(on, |d| d.bg(white(0.1)).text_color(text()))
                .when(!on, |d| d.text_color(muted()).hover(|s| s.bg(white(0.05)).text_color(text())))
                .child(label)
        };
        let level = self.log_level;
        let levels = div()
            .flex()
            .flex_none()
            .p(px(2.))
            .gap(px(2.))
            .rounded_lg()
            .bg(white(0.04))
            .children([(LevelFilter::All, "lv-all", "All"), (LevelFilter::Warnings, "lv-warn", "Warnings"), (LevelFilter::Errors, "lv-err", "Errors")].map(|(lv, id, label)| {
                chip(id, label, level == lv).tooltip(tip(format!("Show {}", label.to_lowercase()))).on_click(cx.listener(move |t, _, _, cx| {
                    cx.stop_propagation();
                    if t.log_level != lv {
                        t.log_level = lv;
                        t.refilter_logs();
                        cx.notify();
                    }
                }))
            }));
        let toolbar = div()
            .id("log-toolbar")
            .flex()
            .flex_none()
            .items_center()
            .gap_2()
            .h(px(38.))
            .pl_3()
            .pr_2()
            .border_b_1()
            .border_color(border())
            .text_xs()
            .child(icon("search", 12.).text_color(faint()))
            .child(div().flex_1().min_w_0().child(self.filter_input.clone()))
            .child(levels)
            .child(chip("wrap", "Wrap", self.log_wrap).tooltip(tip("Wrap long lines")).on_click(cx.listener(|t, _, _, cx| {
                cx.stop_propagation();
                t.log_wrap = !t.log_wrap;
                t.log_list.reset(t.log_shown.len());
                cx.notify();
            })))
            .child(chip("time", "Time", self.log_time).tooltip(tip("Show the time of each line")).on_click(cx.listener(|t, _, _, cx| {
                cx.stop_propagation();
                t.log_time = !t.log_time;
                t.log_list.reset(t.log_shown.len());
                cx.notify();
            })))
            .child(div().flex_none().w(px(70.)).text_right().text_color(faint()).child(if shown == total { format!("{total} lines") } else { format!("{shown} of {total}") }))
            .child(icon_button("log-copy", "copy", 13., "Copy all lines").on_click(cx.listener(|t, _, _, cx| {
                cx.stop_propagation();
                let all: Vec<&str> = t.log_shown.iter().filter_map(|&i| t.logs.get(i)).map(|l| l.text.as_ref()).collect();
                let n = all.len();
                t.copy(all.join("\n"), cx);
                t.show_info(format!("Copied {n} lines"), cx);
            })))
            .child(icon_button("log-clear", "delete", 13., "Clear logs").on_click(cx.listener(|t, _, _, cx| {
                cx.stop_propagation();
                t.logs.clear();
                t.log_shown.clear();
                t.log_unseen = 0;
                t.log_list.reset(0);
                cx.notify();
            })))
            .on_click(cx.listener(move |_, _, window, _| window.focus(&focus)));
        let body: AnyElement = if shown == 0 {
            let msg = if self.log_stream.is_none() || total > 0 { "No lines match" } else { "No logs yet" };
            div().flex().flex_1().items_center().justify_center().text_xs().text_color(faint()).child(msg).into_any_element()
        } else {
            list(self.log_list.clone(), cx.processor(|t, ix, _, cx| t.render_log_row(ix, cx)))
                .flex_1()
                .py_1()
                .font_family(MONO)
                .text_size(px(11.5))
                .into_any_element()
        };
        let unseen = self.log_unseen;
        div()
            .relative()
            .flex()
            .flex_col()
            .flex_1()
            .min_h_0()
            .child(toolbar)
            .child(body)
            .when(!following && shown > 0, |d| {
                d.child(
                    div().absolute().bottom_4().left_0().right_0().flex().justify_center().child(
                        div()
                            .id("jump")
                            .flex()
                            .items_center()
                            .gap_2()
                            .px_3()
                            .h(px(28.))
                            .rounded_full()
                            .bg(card())
                            .border_1()
                            .border_color(white(0.12))
                            .shadow_lg()
                            .text_xs()
                            .text_color(text())
                            .hover(|s| s.bg(rgb(0x26262e)))
                            .child(icon("chevron_down", 12.).text_color(accent()))
                            .child(if unseen > 0 { format!("{unseen} new · Jump to latest") } else { "Jump to latest".to_string() })
                            .on_click(cx.listener(|t, _, _, cx| {
                                t.log_list.scroll_to_end();
                                t.log_unseen = 0;
                                cx.notify();
                            })),
                    ),
                )
            })
            .into_any_element()
    }

    fn render_log_row(&mut self, ix: usize, cx: &mut Context<Self>) -> AnyElement {
        let Some(line) = self.log_shown.get(ix).and_then(|&i| self.logs.get(i)).cloned() else {
            return div().into_any_element();
        };
        let (tag, tag_color, text_color) = match line.level {
            Level::Error => (Some("ERR"), red(), rgb(0xf4b3b5)),
            Level::Warn => (Some("WARN"), rgb(0xf5c66d), rgb(0xf3dca8)),
            Level::Info => (Some("INFO"), rgb(0x7fb4e6), rgb(0xc8c8d0)),
            Level::Debug => (Some("DBG"), faint(), muted()),
            Level::Plain => (None, faint(), rgb(0xc8c8d0)),
        };
        // Matches of the filter, highlighted. Byte ranges only line up when lowercasing kept the lengths.
        let filter = self.log_filter.to_lowercase();
        let mut marks = Vec::new();
        if !filter.is_empty() && line.lower.len() == line.text.len() {
            let mut from = 0;
            while let Some(i) = line.lower[from..].find(&filter) {
                let start = from + i;
                marks.push((start..start + filter.len(), HighlightStyle { background_color: Some(Hsla::from(accent()).opacity(0.38)), color: Some(hsla(0., 0., 1., 1.)), ..Default::default() }));
                from = start + filter.len();
            }
        }
        let content = StyledText::new(line.text.clone()).with_highlights(marks);
        let copy = line.text.to_string();
        // List rows don't inherit the list's text style, so each row sets the log font itself.
        div()
            .id(("log", ix))
            .font_family(MONO)
            .text_size(px(11.5))
            .line_height(px(17.))
            .flex()
            .items_start()
            .gap_2()
            .pl_3()
            .pr_3()
            .py(px(1.5))
            .border_l_2()
            .border_color(if line.stderr && line.level == Level::Plain { Hsla::from(red()).opacity(0.5) } else { hsla(0., 0., 0., 0.) })
            .hover(|s| s.bg(white(0.035)))
            .cursor_pointer()
            .when(self.log_time, |d| d.child(div().flex_none().w(px(56.)).text_color(faint()).child(line.time.clone())))
            .child(
                div()
                    .flex_none()
                    .w(px(36.))
                    .pt(px(1.))
                    .children(tag.map(|t| div().text_size(px(9.5)).font_weight(FontWeight::SEMIBOLD).text_color(tag_color).child(t))),
            )
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .text_color(text_color)
                    .when(!self.log_wrap, |d| d.whitespace_nowrap().overflow_hidden().text_ellipsis())
                    .child(content),
            )
            .on_click(cx.listener(move |t, _, _, cx| {
                t.copy(copy.clone(), cx);
                t.show_info("Line copied".into(), cx);
            }))
            .into_any_element()
    }

    fn copy_row(&self, id: String, value: String, cx: &mut Context<Self>) -> impl IntoElement {
        let copied = self.copied.as_ref().is_some_and(|c| c.as_ref() == value.as_str());
        let v = value.split(' ').next().unwrap_or(&value).to_string();
        div()
            .flex()
            .items_center()
            .justify_between()
            .h(px(32.))
            .pl_3()
            .pr_1()
            .text_sm()
            .text_color(text())
            .child(div().min_w_0().truncate().child(value))
            .child(icon_button(id, if copied { "check" } else { "copy" }, 13., if copied { "Copied" } else { "Copy" }).on_click(cx.listener(move |t, _, _, cx| t.copy(v.clone(), cx))))
    }

    fn render_info(&mut self, c: &Container, cx: &mut Context<Self>) -> AnyElement {
        let mut domains = info_card();
        for (i, d) in std::iter::once(c.domain()).chain(c.domains.iter().cloned()).enumerate() {
            domains = domains.child(self.copy_row(format!("dom-{i}"), d, cx));
        }
        let mut ports = info_card();
        for (i, p) in c.ports.iter().enumerate() {
            ports = ports.child(self.copy_row(format!("port-{i}"), p.clone(), cx));
        }
        div()
            .id("info")
            .flex()
            .flex_col()
            .flex_1()
            .overflow_y_scroll()
            .p_4()
            .child(
                info_card()
                    .child(info_row("Status", c.status.clone()))
                    .child(info_row("Image", c.image.clone()))
                    .child(info_row("Name", c.name.clone()))
                    .child(info_row("ID", c.id.chars().take(12).collect())),
            )
            .child(section_label("Domains"))
            .child(domains)
            .when(!c.ports.is_empty(), |d| d.child(section_label("Ports")).child(ports))
            .into_any_element()
    }

    fn render_machine(&mut self, m: Machine, window: &mut Window, cx: &mut Context<Self>) -> AnyElement {
        let running = m.running();
        let (n2, n3) = (m.name.clone(), m.name.clone());
        let domain = format!("{}.firdock.local", m.name);
        let bar = top_bar()
            .child(pane_title(m.name.clone()))
            .child(self.tab_button(Tab::Terminal, "Terminal", cx))
            .child(self.tab_button(Tab::Files, "Files", cx))
            .child(self.tab_button(Tab::Info, "Info", cx))
            .child(div().w(px(6.)))
            .child(icon_button("m-run", if running { "stop" } else { "play" }, 14., if running { "Stop machine" } else { "Start machine" }).on_click(cx.listener(move |t, _, _, cx| t.machine_call(if running { "stop" } else { "start" }, n2.clone(), cx))))
            .child(icon_button("m-del", "delete", 14., "Delete machine").on_click(cx.listener(move |t, _, _, cx| {
                t.confirm = Some(Confirm {
                    title: format!("Delete {n3}?"),
                    body: "This deletes the machine and everything in it. Files in your Mac folders stay.".into(),
                    action: Action::DeleteMachine(n3.clone()),
                });
                cx.notify();
            })));
        let body = div()
            .id("m-info")
            .flex()
            .flex_col()
            .flex_1()
            .overflow_y_scroll()
            .p_4()
            .child(detail_header(
                avatar(&m.distro, "monitor", data::distro_logo(&m.distro), None, 44.),
                m.name.clone(),
                format!("{} {}{}", m.distro, m.release, if m.arch == "amd64" { " · x86" } else { "" }),
                Some(if running { ("Running", green()) } else { ("Stopped", muted()) }),
            ))
            .child(section_label("Details"))
            .child(
                info_card()
                    .child(info_row("Status", if running { "Running".into() } else { "Stopped".into() }))
                    .child(info_row("Distribution", format!("{} {}", m.distro, m.release)))
                    .child(info_row("Architecture", if m.arch == "amd64" { "x86 through Rosetta".into() } else { "Apple Silicon".into() }))
                    .child(info_row("Address", m.ip.clone())),
            )
            .child(section_label("Domain"))
            .child(info_card().child(self.copy_row("m-dom".into(), domain, cx)));
        let content = match self.tab {
            Tab::Terminal => self.render_terminal(format!("machine:{}", m.name), data::machine_shell_argv(&m.name), running, window, cx),
            Tab::Files => self.render_files(Target { kind: "machine", name: m.name.clone() }, running, cx),
            _ => body.into_any_element(),
        };
        div().flex().flex_col().flex_1().min_w_0().min_h_0().child(bar).child(content).into_any_element()
    }

    fn render_confirm(&mut self, cx: &mut Context<Self>) -> Option<AnyElement> {
        let c = self.confirm.as_ref()?;
        Some(
            overlay()
                .child(
                    modal_card(380.)
                        .child(div().text_color(text()).child(c.title.clone()))
                        .child(div().mt_1().text_sm().text_color(muted()).child(c.body.clone()))
                        .child(
                            div()
                                .flex()
                                .justify_end()
                                .gap_2()
                                .mt_4()
                                .child(button("cancel", "Cancel", false).on_click(cx.listener(|t, _, _, cx| {
                                    t.confirm = None;
                                    cx.notify();
                                })))
                                .child(button("confirm", "Delete", true).on_click(cx.listener(|t, _, _, cx| t.run_confirmed(cx)))),
                        ),
                )
                .into_any_element(),
        )
    }

    fn render_sheet(&mut self, cx: &mut Context<Self>) -> Option<AnyElement> {
        let s = self.sheet.as_ref()?;
        let name = s.name.clone();
        let default = DISTROS[s.distro];
        let final_name = if name.is_empty() { default } else { &name };
        let valid = final_name.chars().all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-' || c == '.')
            && final_name.starts_with(|c: char| c.is_ascii_lowercase() || c.is_ascii_digit())
            && !final_name.ends_with('.')
            && !final_name.contains("..");
        let taken = self.machines.iter().any(|m| m.name == final_name);
        let mut chips = div().flex().flex_wrap().gap_1();
        for (i, d) in DISTROS.iter().enumerate() {
            let on = s.distro == i;
            chips = chips.child(
                div()
                    .id(SharedString::from(format!("d-{d}")))
                    .px_2()
                    .h(px(26.))
                    .flex()
                    .items_center()
                    .rounded_md()
                    .text_xs()
                    .text_color(if on { text() } else { muted() })
                    .when(on, |x| x.bg(white(0.1)))
                    .when(!on, |x| x.bg(white(0.03)).hover(|s| s.bg(white(0.06))))
                    .child(d.to_string())
                    .on_click(cx.listener(move |t, _, _, cx| {
                        if let Some(s) = t.sheet.as_mut() {
                            s.distro = i;
                        }
                        cx.notify();
                    })),
            );
        }
        let focus = self.name_input.read(cx).focus.clone();
        let x86 = s.x86;
        let can_create = valid && !taken;
        Some(
            overlay()
                .child(
                    modal_card(440.)
                        .child(div().text_color(text()).child("New machine"))
                        .child(section_label("Distribution"))
                        .child(chips)
                        .child(section_label("Name"))
                        .child(
                            div()
                                .id("m-name")
                                .flex()
                                .items_center()
                                .h(px(30.))
                                .px_2()
                                .rounded_md()
                                .bg(white(0.04))
                                .border_1()
                                .border_color(white(0.08))
                                .text_sm()
                                .child(self.name_input.clone())
                                .on_click(cx.listener(move |_, _, window, _| window.focus(&focus)))
                                .on_key_down(cx.listener(move |t, e: &KeyDownEvent, _, cx| {
                                    if e.keystroke.key == "escape" {
                                        t.sheet = None;
                                    } else if e.keystroke.key == "enter" && can_create {
                                        t.create_machine(cx);
                                    }
                                    cx.notify();
                                })),
                        )
                        .when(!valid, |d| d.child(div().mt_1().text_xs().text_color(red()).child("Use lowercase letters, digits, dashes and dots.")))
                        .when(taken, |d| d.child(div().mt_1().text_xs().text_color(red()).child("A machine with this name already exists.")))
                        .child(
                            div()
                                .id("x86")
                                .mt_3()
                                .flex()
                                .items_center()
                                .gap_2()
                                .text_sm()
                                .text_color(if x86 { text() } else { muted() })
                                .child(icon("check", 13.).text_color(if x86 { accent() } else { faint() }))
                                .child("Intel (x86) through Rosetta")
                                .on_click(cx.listener(|t, _, _, cx| {
                                    if let Some(s) = t.sheet.as_mut() {
                                        s.x86 = !s.x86;
                                    }
                                    cx.notify();
                                })),
                        )
                        .child(
                            div()
                                .flex()
                                .justify_end()
                                .gap_2()
                                .mt_4()
                                .child(button("s-cancel", "Cancel", false).on_click(cx.listener(|t, _, _, cx| {
                                    t.sheet = None;
                                    cx.notify();
                                })))
                                .child(button("s-create", "Create", true).when(!can_create, |d| d.opacity(0.4)).on_click(cx.listener(move |t, _, _, cx| {
                                    if can_create {
                                        t.create_machine(cx);
                                    }
                                }))),
                        ),
                )
                .into_any_element(),
        )
    }
}

fn no_matches() -> Div {
    div().flex().flex_1().items_center().justify_center().text_xs().text_color(faint()).child("No matches")
}

fn overlay() -> Stateful<Div> {
    // Occluding keeps clicks from reaching the rows underneath.
    div().id("overlay").absolute().inset_0().flex().items_center().justify_center().bg(hsla(0., 0., 0., 0.45)).occlude()
}

fn modal_card(width: f32) -> Stateful<Div> {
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

impl Render for Root {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let list_title = match self.section {
            Section::Containers => "Containers",
            Section::Images => "Images",
            Section::Volumes => "Volumes",
            Section::Machines => "Machines",
        };
        let on = self.engine == Engine::Running;
        let sidebar = self.render_sidebar(cx);
        let list = self.render_list(cx);
        let detail = self.render_detail(window, cx);
        let confirm = self.render_confirm(cx);
        let sheet = self.render_sheet(cx);
        let import = self.render_import(cx);
        let resources = self.render_resources(cx);
        let toast = self.toast.clone();
        let toast_info = self.toast_info;
        let update_card = self.render_update(cx);
        div()
            .relative()
            .flex()
            .size_full()
            .font_family(FONT)
            .text_color(text())
            .child(sidebar)
            .child(
                div()
                    .flex()
                    .flex_1()
                    .min_w_0()
                    .h_full()
                    .bg(bg())
                    .child(
                        div()
                            .flex()
                            .flex_col()
                            .flex_none()
                            .w(px(320.))
                            .h_full()
                            .border_r_1()
                            .border_color(border())
                            .child(
                                top_bar()
                                    .child(pane_title(list_title.to_string()))
                                    .when(self.section == Section::Machines && on, |d| {
                                        d.child(icon_button("new", "plus", 14., "New machine").on_click(cx.listener(|t, _, window, cx| {
                                            if t.creating.is_none() {
                                                t.open_sheet(window, cx);
                                            }
                                        })))
                                    }),
                            )
                            .child(div().h(px(8.)).flex_none())
                            .child(list),
                    )
                    .child(div().flex().flex_col().flex_1().min_w_0().h_full().child(detail)),
            )
            .children(confirm)
            .children(sheet)
            .children(import)
            .children(resources)
            .child(div().absolute().bottom_4().right_4().flex().flex_col().items_end().gap_2().children(update_card).children(toast.map(|m| {
                div().child(
                    div()
                        .flex()
                        .items_center()
                        .gap_2()
                        .max_w(px(420.))
                        .px_3()
                        .py_2()
                        .rounded_lg()
                        .bg(card())
                        .border_1()
                        .border_color(white(0.1))
                        .shadow_lg()
                        .text_sm()
                        .child(if toast_info { icon("check", 14.).text_color(green()) } else { icon("alert", 14.).text_color(red()) })
                        .child(div().flex_1().min_w_0().text_color(text()).child(m)),
                )
            })))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Clicking the status row at the bottom of the sidebar opens the memory popover, and clicking
    /// anywhere else closes it.
    // `use gpui::*` brings gpui's own `test` macro into scope, so name the standard one.
    #[::core::prelude::v1::test]
    fn status_row_opens_the_memory_popover() {
        let mut app = TestAppContext::single();
        let (root, cx) = app.add_window_view(|window, cx| Root::new(window, cx));
        // The status watcher finds no engine in a test and says Stopped, so let it, then pretend it's up.
        cx.run_until_parked();
        root.update(cx, |r, _| r.engine = Engine::Running);
        cx.run_until_parked();
        let size = cx.update(|window, _| window.viewport_size());
        let row = point(px(60.), size.height - px(19.));
        assert!(!root.read_with(cx, |r, _| r.resources));
        cx.simulate_click(row, Modifiers::none());
        cx.run_until_parked();
        assert!(root.read_with(cx, |r, _| r.resources), "the click did not reach the status row");
        // The popover is on screen: a frame later its backdrop must exist and take the next click.
        cx.simulate_click(point(px(600.), px(300.)), Modifiers::none());
        cx.run_until_parked();
        assert!(!root.read_with(cx, |r, _| r.resources), "the backdrop did not close the popover");
    }
}
