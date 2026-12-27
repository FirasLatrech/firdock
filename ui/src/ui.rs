//! The window, styled after Firkit: dense, dark and monochrome, with a translucent sidebar.
use crate::data::{self, Container, FileEntry, Image, ImportItem, ImportSource, Machine, Volume};
use crate::input::TextInput;
use crate::logs::{self, Level};
use crate::menu;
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

mod activity;
mod builds;
mod containers;
mod files;
mod images;
mod importing;
mod log_view;
mod machines;
mod networks;
mod parts;
mod resources;
mod sidebar;
mod updates;
mod volumes;
use parts::*;
// Named, because gpui has its own things of these names.
use parts::{green, red, surface, white};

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

#[derive(Clone, Copy, PartialEq)]
enum Section {
    Containers,
    Images,
    Volumes,
    Networks,
    Builds,
    Machines,
    Activity,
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
    DeleteNetwork(String),
    /// A network and the container that leaves it.
    LeaveNetwork(String, String),
    DeleteBuild(String),
    ClearBuildCache,
}

impl Action {
    fn verb(&self) -> &'static str {
        if matches!(self, Action::LeaveNetwork(..)) { "Disconnect" } else { "Delete" }
    }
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
    /// What has the keyboard when nothing else does, so its keys always work.
    focus: FocusHandle,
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
    activity: activity::Activity,
    networks: networks::Networks,
    builds: builds::Builds,
    /// Brand logos by image: None while unknown or when there is none.
    logos: HashMap<String, Option<&'static str>>,
}

fn watch_events() -> UnboundedReceiver<()> {
    let (tx, rx) = unbounded();
    std::thread::spawn(move || {
        while !tx.is_closed() {
            data::watch(|| tx.unbounded_send(()).is_ok());
            data::wait_for_engine();
        }
    });
    rx
}

/// Shows what uses the CPU in the window, which is open already.
pub fn show_activity(cx: &mut App) {
    if let Some(w) = cx.windows().first().and_then(|w| w.downcast::<Root>()) {
        let _ = w.update(cx, |t, _, cx| {
            t.section = Section::Activity;
            cx.notify();
        });
    }
}

impl Root {
    pub fn new(window: &mut Window, cx: &mut Context<Self>) -> Self {
        let search_input = cx.new(|cx| TextInput::search("Filter", cx));
        let filter_input = cx.new(|cx| TextInput::search("Filter logs", cx));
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
        let focus = cx.focus_handle();
        window.focus(&focus);
        cx.on_focus_lost(window, |t, window, _| window.focus(&t.focus)).detach();
        let this = Root {
            focus,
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
            activity: Default::default(),
            networks: Default::default(),
            builds: Default::default(),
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
                r.wake_builds(cx);
                if let Some(data::Lists { containers: c, images: i, volumes: mut v, networks }) = fresh {
                    if r.take_networks(networks) {
                        cx.notify();
                    }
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
            Action::DeleteNetwork(id) => self.delete_network(id, cx),
            Action::LeaveNetwork(network, container) => self.leave_network(network, container, cx),
            Action::DeleteBuild(id) => self.forget_build(id, cx),
            Action::ClearBuildCache => self.clear_build_cache(cx),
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
            Section::Networks => self.render_networks(cx),
            Section::Builds => self.render_builds(cx),
            Section::Machines => self.render_machines(cx),
            // Takes the whole width.
            Section::Activity => div().into_any_element(),
        }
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
            Section::Networks => self.render_network(cx),
            Section::Builds => self.render_build(window, cx),
            Section::Activity => div().into_any_element(),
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

    /// Keys that nothing with the keyboard wanted.
    fn key_down(&mut self, e: &KeyDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        let m = e.keystroke.modifiers;
        match e.keystroke.key.as_str() {
            "tab" if m.shift => window.focus_prev(),
            "tab" if !m.modified() => window.focus_next(),
            _ => return,
        }
        cx.stop_propagation();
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
                                .child(button("confirm", c.action.verb(), true).on_click(cx.listener(|t, _, _, cx| t.run_confirmed(cx)))),
                        ),
                )
                .into_any_element(),
        )
    }
}

impl Render for Root {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let list_title = match self.section {
            Section::Containers => "Containers",
            Section::Images => "Images",
            Section::Volumes => "Volumes",
            Section::Networks => "Networks",
            Section::Builds => "Builds",
            Section::Machines => "Machines",
            Section::Activity => "Activity",
        };
        let on = self.engine == Engine::Running;
        if self.section != Section::Builds || !on {
            self.leave_builds();
        }
        // Beside the sidebar and the list, which take 544.
        self.activity.narrow = window.viewport_size().width < px(850.);
        let wide = (on && self.section == Section::Activity).then(|| self.render_activity(window, cx));
        let sidebar = self.render_sidebar(cx);
        let list = self.render_list(cx);
        let detail = self.render_detail(window, cx);
        let confirm = self.render_confirm(cx);
        let sheet = self.render_sheet(window, cx).or_else(|| self.render_network_sheet(window, cx));
        let import = self.render_import(cx);
        let resources = self.render_resources(cx);
        let toast = self.toast.clone();
        let toast_info = self.toast_info;
        let update_card = self.render_update(cx);
        div()
            .key_context("Root")
            .track_focus(&self.focus)
            .on_key_down(cx.listener(Self::key_down))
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
                    .when(wide.is_none(), |d| d.child(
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
                                    })
                                    .when(self.section == Section::Networks && on, |d| d.child(icon_button("new-net", "plus", 14., "New network").on_click(cx.listener(|t, _, window, cx| t.open_new_network(window, cx))))),
                            )
                            .child(div().h(px(8.)).flex_none())
                            .child(list),
                    )
                    .child(div().flex().flex_col().flex_1().min_w_0().h_full().child(detail)))
                    .children(wide),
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
            .children(menu::layer(window, cx))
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
