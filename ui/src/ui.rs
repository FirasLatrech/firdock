//! The window, styled after Firkit: dense, dark and monochrome, with a translucent sidebar.
use crate::commands;
use crate::data::{self, Container, FileEntry, Image, ImportItem, ImportSource, Machine, Volume};
use crate::explain::explain;
use crate::input::{code::CodeField, TextInput};
use crate::lines::Lines;
use crate::memory::Memory;
use crate::menu;
use crate::pane::{Gutter, Pane};
use crate::terminal::TermView;
use crate::update::{self, Status as UpdateStatus, Updater};
use crate::work::About;
use futures::channel::mpsc::{unbounded, UnboundedReceiver, UnboundedSender};
use futures::future::{select, Either};
use futures::StreamExt;
use gpui::prelude::*;
use gpui::*;
use serde_json::json;
use std::collections::{HashMap, HashSet};
use std::ops::Range;
use std::rc::Rc;
use std::time::Duration;

mod actions;
mod activity;
mod builds;
mod cluster;
mod containers;
mod controls;
mod details;
mod files;
mod image_actions;
mod images;
mod importing;
mod keyboard;
mod kit;
mod log_view;
mod machines;
mod networks;
mod palette;
mod parts;
mod picking;
mod project;
mod pulling;
mod resources;
mod rows;
mod settings;
mod running;
mod sidebar;
mod tidying;
mod updates;
mod volume_actions;
mod volumes;
mod welcome;
pub use actions::{asked_to_quit, quit, report_problem, watch_close};
use log_view::{LogEvent, LogView};
use parts::*;
use rows::Row;
// Named, because gpui has its own things of these names.
use parts::{green, name, red, surface, white};

// Firkit's default Glass setting.
const GLASS: f32 = 0.82;
const FONT: &str = "Cal Sans";
const STATUS_REFRESH: Duration = Duration::from_secs(60);
// While the engine comes or goes, nobody says when that changes.
const POLL: Duration = Duration::from_secs(2);
const TOAST_FOR: Duration = Duration::from_secs(4);
// An error takes longer to read, and may offer its details.
const ERROR_FOR: Duration = Duration::from_secs(12);
// The same margin the CLI insists on, so the button never offers what it would refuse.
const IMPORT_MARGIN: u64 = 5_000_000_000;
const DISTROS: [&str; 12] = ["ubuntu", "debian", "fedora", "alpine", "arch", "rocky", "alma", "opensuse", "kali", "void", "devuan", "gentoo"];

/// In the order they're remembered in, so a new one comes last.
#[derive(Clone, Copy, PartialEq)]
enum Section {
    Containers,
    Images,
    Volumes,
    Networks,
    Builds,
    Machines,
    Activity,
    CleanUp,
    Settings,
    Kubernetes,
}

/// The sections in the order of the sidebar, which is also the order of their keys, ⌘1 to ⌘9. The settings have ⌘,.
const SECTIONS: [(Section, &str, &str); 10] = [
    (Section::Containers, "box", "Containers"),
    (Section::Images, "layers", "Images"),
    (Section::Volumes, "drive", "Volumes"),
    (Section::Networks, "network", "Networks"),
    (Section::Builds, "hammer", "Builds"),
    (Section::Machines, "monitor", "Machines"),
    (Section::Kubernetes, "wheel", "Kubernetes"),
    (Section::Activity, "activity", "Activity"),
    (Section::CleanUp, "clean", "Clean up"),
    (Section::Settings, "settings", "Settings"),
];

/// For the menu bar.
pub fn section_names() -> Vec<&'static str> {
    SECTIONS.iter().map(|s| s.2).collect()
}

#[derive(Clone, Copy, PartialEq)]
enum Engine {
    Checking,
    Stopped,
    Starting,
    Running,
    Stopping,
}

#[derive(Clone, Copy, PartialEq, Debug)]
enum Tab {
    Logs,
    Terminal,
    Files,
    Info,
    /// Of a build.
    Steps,
}

/// In the order they're remembered in.
const TABS: [Tab; 5] = [Tab::Logs, Tab::Terminal, Tab::Files, Tab::Info, Tab::Steps];

#[derive(Clone, PartialEq)]
struct Target {
    kind: &'static str,
    name: String,
}

struct Preview {
    name: String,
    path: String,
    size: u64,
    /// None for a file that isn't text.
    pane: Option<Entity<Pane>>,
    truncated: bool,
}

struct Files {
    target: Target,
    path: String,
    entries: Vec<FileEntry>,
    truncated: bool,
    /// The folder or file that's being opened, and since when, so only a wait that's noticed is shown.
    opening: Option<(String, std::time::Instant)>,
    error: Option<String>,
    preview: Option<Preview>,
    /// The row the arrows are on.
    picked: Option<usize>,
}

fn join_path(dir: &str, name: &str) -> String {
    if dir == "/" { format!("/{name}") } else { format!("{dir}/{name}") }
}

#[derive(Clone)]
enum Action {
    DeleteMachine(String),
    DeleteNetwork(String),
    /// A network and the container that leaves it.
    LeaveNetwork(String, String),
    DeleteBuild(String),
    DeleteBuildCache,
    DeletePod(String),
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

struct Toast {
    text: SharedString,
    /// What was really said, for whoever wants to know.
    details: Option<String>,
    /// News, not a failure.
    info: bool,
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
    /// The stops of Tab: the sections, the list, the tabs, the files, and whatever a dialog begins with.
    nav_focus: FocusHandle,
    list_focus: FocusHandle,
    tabs_focus: FocusHandle,
    files_focus: FocusHandle,
    dialog_focus: FocusHandle,
    dialog_open: bool,
    /// What had the keyboard before the dialog, and whether a ring showed that.
    before_dialog: Option<(FocusHandle, bool)>,
    section: Section,
    engine: Engine,
    ip: String,
    containers: Vec<Container>,
    images: Vec<Image>,
    volumes: Vec<Volume>,
    machines: Vec<Machine>,
    selected: Option<String>,
    selected_project: Option<String>,
    selected_machine: Option<String>,
    selected_volume: Option<String>,
    selected_image: Option<String>,
    terminals: HashMap<String, Entity<TermView>>,
    /// Why a terminal couldn't be opened, by what it was for.
    no_terminal: HashMap<String, String>,
    /// The terminal takes the keyboard as soon as it's there.
    enter_terminal: bool,
    files: Option<Files>,
    file_scroll: UniformListScrollHandle,
    tab: Tab,
    logs: Entity<LogView>,
    search: String,
    search_input: Entity<TextInput>,
    name_input: Entity<TextInput>,
    list_scroll: UniformListScrollHandle,
    list_width: f32,
    /// How far from the edge of the list the mouse holds it.
    resizing: Option<f32>,
    page_width: f32,
    /// Compose projects that are folded.
    collapsed: HashSet<String>,
    /// Going through the list with an arrow key held down, and how many steps that were.
    walking: bool,
    steps: usize,
    /// What Docker is doing with a container or machine right now, by its ID or name.
    busy: HashMap<String, &'static str>,
    /// Why a container stopped, by its ID and the time it did.
    ends: HashMap<String, String>,
    palette: Option<palette::Palette>,
    /// Something to read in full: a title and the text.
    details: Option<(SharedString, Entity<Pane>)>,
    memory: Memory,
    remembering: bool,
    /// Asks for the lists again.
    refresh: UnboundedSender<()>,
    /// Whether something has happened since the volumes were measured.
    unmeasured: bool,
    confirm: Option<Confirm>,
    sheet: Option<Sheet>,
    import: Option<Import>,
    creating: Option<String>,
    toast: Option<Toast>,
    toasts: usize,
    copied: Option<SharedString>,
    update: Updater,
    /// The VM is off until something needs it.
    asleep: bool,
    own_addresses: bool,
    /// The memory macOS charges the VM, measured while it's shown.
    vm_memory: Option<u64>,
    /// The memory popover above the status row, and what each container uses while it's open.
    resources: bool,
    resources_gen: u64,
    container_mem: Vec<(String, u64)>,
    activity: activity::Activity,
    networks: networks::Networks,
    builds: builds::Builds,
    cluster: cluster::Cluster,
    /// Brand logos by image: None while unknown or when there is none.
    logos: HashMap<String, Option<&'static str>>,
    setup: settings::State,
    welcome: Option<welcome::Welcome>,
    /// Pulling, running, tidying: see `actions.rs`.
    actions: actions::Actions,
}

/// Tells both each time something in the VM changed, or the engine came or went.
fn watch_events(status: UnboundedSender<()>, lists: UnboundedSender<()>) {
    std::thread::spawn(move || {
        while !status.is_closed() {
            data::watch(|| status.unbounded_send(()).is_ok() && lists.unbounded_send(()).is_ok());
            let _ = status.unbounded_send(());
            data::wait_for_engine();
        }
    });
}

/// Waits for news or for a time, whichever comes first, and says whether it was news. None when there won't be any again.
async fn news_or(events: &mut UnboundedReceiver<()>, wait: Duration, cx: &AsyncApp) -> Option<bool> {
    match select(cx.background_executor().timer(wait), events.next()).await {
        Either::Left(_) => Some(false),
        Either::Right((news, _)) => news.map(|_| true),
    }
}

/// How long to wait for news before looking anyway. A test doesn't have a minute.
fn patience() -> Duration {
    let set = if cfg!(feature = "drive") { std::env::var("FIRDOCK_UI_REFRESH").ok().and_then(|s| s.parse().ok()) } else { None };
    set.map_or(STATUS_REFRESH, Duration::from_secs)
}

/// Shows what uses the CPU in the window, which is open already.
pub fn show_activity(cx: &mut App) {
    if let Some(w) = cx.windows().first().and_then(|w| w.downcast::<Root>()) {
        let _ = w.update(cx, |t, _, cx| t.open_section(Section::Activity, cx));
    }
}

impl Root {
    pub fn new(window: &mut Window, cx: &mut Context<Self>) -> Self {
        let memory = Memory::load();
        let search_input = cx.new(|cx| TextInput::search("Filter", cx));
        let name_input = cx.new(|cx| TextInput::new("Same as the distribution", cx));
        let logs = cx.new(LogView::new);
        cx.observe(&search_input, |t, e, cx| {
            if t.search != e.read(cx).value {
                t.search = e.read(cx).value.clone();
                cx.notify();
            }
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
        cx.subscribe(&logs, |t, _, e: &LogEvent, cx| match e {
            LogEvent::Info(said) => t.show_info(said.clone(), cx),
            LogEvent::Error(said) => t.show_error(said.clone(), cx),
            LogEvent::Details(title, said) => t.show_details(title, said, cx),
        })
        .detach();
        logs.update(cx, |l, cx| l.recall(&memory, cx));
        cx.observe(&logs, |t, _, cx| t.remember(cx)).detach();
        let (focus, list_focus) = (cx.focus_handle(), cx.focus_handle().tab_stop(true));
        window.focus(&list_focus);
        window.set_fallback_focus(&focus);
        cx.observe_window_bounds(window, |t, window, cx| {
            t.memory.set_window(window);
            t.remember(cx);
        })
        .detach();
        let (refresh, lists) = unbounded();
        let (tx, status) = unbounded();
        watch_events(tx, refresh.clone());
        let selected = |i: usize| memory.selected.get(i).cloned().flatten();
        let mut this = Root {
            focus,
            nav_focus: cx.focus_handle().tab_stop(true),
            list_focus,
            tabs_focus: cx.focus_handle().tab_stop(true),
            files_focus: cx.focus_handle().tab_stop(true),
            dialog_focus: cx.focus_handle().tab_stop(true),
            dialog_open: false,
            before_dialog: None,
            section: SECTIONS.iter().find(|s| s.0 as usize == memory.section).map_or(Section::Containers, |s| s.0),
            engine: Engine::Checking,
            ip: String::new(),
            containers: Vec::new(),
            images: Vec::new(),
            volumes: Vec::new(),
            machines: Vec::new(),
            selected: selected(0).filter(|s| !s.starts_with("project:")),
            selected_project: selected(0).and_then(|s| s.strip_prefix("project:").map(String::from)),
            selected_image: selected(1),
            selected_volume: selected(2),
            selected_machine: selected(3),
            terminals: HashMap::new(),
            no_terminal: HashMap::new(),
            enter_terminal: false,
            files: None,
            file_scroll: UniformListScrollHandle::new(),
            networks: networks::Networks::with(selected(4)),
            builds: builds::Builds::with(selected(5)),
            cluster: cluster::Cluster::with(selected(6)),
            activity: Default::default(),
            tab: TABS.get(memory.tab).copied().unwrap_or(Tab::Logs),
            logs,
            search: String::new(),
            search_input,
            name_input,
            list_scroll: UniformListScrollHandle::new(),
            list_width: memory.list_width.unwrap_or(LIST_WIDTH),
            resizing: None,
            page_width: ROOMY,
            collapsed: memory.folded.iter().cloned().collect(),
            walking: false,
            steps: 0,
            busy: HashMap::new(),
            ends: HashMap::new(),
            palette: None,
            details: None,
            memory,
            remembering: false,
            refresh,
            unmeasured: true,
            confirm: None,
            sheet: None,
            import: None,
            creating: None,
            toast: None,
            toasts: 0,
            copied: None,
            update: Updater { whats_new: update::take_whats_new(), ..Default::default() },
            logos: HashMap::new(),
            asleep: false,
            own_addresses: false,
            vm_memory: None,
            resources: false,
            resources_gen: 0,
            container_mem: Vec::new(),
            setup: settings::State::new(cx),
            welcome: None,
            actions: actions::Actions::new(cx),
        };
        cx.observe_window_activation(window, |t, window, cx| t.window_activated(window, cx)).detach();
        if crate::setup::first_time() {
            this.open_welcome(cx);
        }
        this.watch_status(status, cx);
        this.watch_updates(cx);
        this.watch_docker(lists, cx);
        this
    }

    /// Writes down what's open, a moment after the last change.
    fn remember(&mut self, cx: &mut Context<Self>) {
        let before = self.memory.clone();
        let logs = self.logs.read(cx).pane.read(cx);
        let (wrap, times) = (logs.wraps(), logs.has_clock());
        let m = &mut self.memory;
        m.section = self.section as usize;
        m.tab = TABS.iter().position(|t| *t == self.tab).unwrap_or(0);
        let project = self.selected_project.as_ref().map(|p| format!("project:{p}"));
        m.selected = vec![self.selected.clone().or(project), self.selected_image.clone(), self.selected_volume.clone(), self.selected_machine.clone(), self.networks.selected.clone(), self.builds.selected.clone(), self.cluster.selected.clone()];
        m.list_width = Some(self.list_width);
        m.folded = self.collapsed.iter().cloned().collect();
        m.folded.sort();
        (m.wrap, m.times) = (Some(wrap), times);
        if *m == before && !self.remembering || std::mem::replace(&mut self.remembering, true) {
            return;
        }
        cx.spawn(async move |this, cx| {
            cx.background_executor().timer(Duration::from_millis(700)).await;
            if let Ok(m) = this.update(cx, |t, _| {
                t.remembering = false;
                t.memory.clone()
            }) {
                cx.background_spawn(async move { m.save() }).await;
            }
        })
        .detach();
    }

    /// Follows the engine: whether it's on, asleep or off, and its machines.
    fn watch_status(&self, mut events: UnboundedReceiver<()>, cx: &mut Context<Self>) {
        cx.spawn(async move |this, cx| loop {
            while futures::FutureExt::now_or_never(events.next()).is_some_and(|e| e.is_some()) {}
            let (now, cluster) = cx.background_spawn(async { (data::overview(), crate::cluster::look()) }).await;
            let settled = this.update(cx, |r, cx| {
                let settled = r.take_overview(now, cx);
                r.take_cluster(cluster, cx);
                settled
            });
            let Ok(settled) = settled else { return };
            if news_or(&mut events, if settled { patience() } else { POLL }, cx).await.is_none() {
                return;
            }
        })
        .detach();
    }

    /// Returns whether the engine is up or off, so that the daemon or its folder says when something changes.
    fn take_overview(&mut self, now: Option<data::Overview>, cx: &mut Context<Self>) -> bool {
        // Only a change on screen is worth a redraw.
        let shown = |r: &Root| (r.engine, r.asleep, r.ip.clone(), r.own_addresses);
        let before = shown(self);
        if !matches!(self.engine, Engine::Starting | Engine::Stopping) {
            match &now {
                // On its way up. Waking from sleep takes a moment, and what's listed stays right.
                Some(o) if o.ip.is_empty() && !o.asleep => {
                    if self.engine != Engine::Running {
                        self.engine = Engine::Checking;
                    }
                }
                Some(o) => {
                    self.ip = o.ip.clone();
                    self.asleep = o.asleep;
                    // Asleep, nobody can say. It'll be as it was.
                    self.own_addresses = o.own_addresses || o.asleep && self.own_addresses;
                    self.engine = Engine::Running;
                }
                None => {
                    self.engine = Engine::Stopped;
                    self.asleep = false;
                    self.containers.clear();
                    self.images.clear();
                    self.volumes.clear();
                    self.machines.clear();
                    self.logs.update(cx, |l, cx| l.close(cx));
                    self.terminals.clear();
                    self.busy.clear();
                    self.files = None;
                }
            }
        }
        let mut changed = shown(self) != before;
        if let Some(m) = now.and_then(|o| o.machines) {
            if m != self.machines {
                self.terminals.retain(|k, _| k.starts_with("container:") || m.iter().any(|x| x.running() && k.strip_prefix("machine:") == Some(x.name.as_str())));
                self.machines = m;
                changed = true;
            }
        }
        if changed {
            cx.notify();
        }
        matches!(self.engine, Engine::Running | Engine::Stopped)
    }

    // Refreshes when the daemon reports a change, with a slow timer so a missed one can't stick.
    fn watch_docker(&self, mut events: UnboundedReceiver<()>, cx: &mut Context<Self>) {
        cx.spawn(async move |this, cx| {
            let mut news = true;
            loop {
                // Measuring counts as use, and a VM in use never sleeps. So that takes news, and someone who looks.
                let sizes = this.update(cx, |r, _| {
                    r.unmeasured |= news;
                    r.section == Section::Volumes && r.actions.active && std::mem::take(&mut r.unmeasured)
                });
                let sizes = sizes.unwrap_or(false);
                let (fresh, awake) = cx.background_spawn(async move {
                    let awake = crate::builds::awake();
                    (data::lists(sizes && awake), awake)
                }).await;
                let alive = this.update(cx, |r, cx| {
                    r.wake_builds(cx);
                    if let Some(data::Lists { containers: c, images: i, volumes: mut v, networks }) = fresh {
                        r.take_networks(networks, cx);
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
                            r.lists_changed(news && awake, cx);
                            cx.notify();
                        }
                    }
                });
                // Docker words a container's status by age ("Up 5 minutes"), so it goes stale without events.
                let Some(came) = news_or(&mut events, patience(), cx).await.filter(|_| alive.is_ok()) else { return };
                news = came;
                // Coalesce a burst of events into one refresh.
                cx.background_executor().timer(Duration::from_millis(200)).await;
                while futures::FutureExt::now_or_never(events.next()).is_some_and(|e| e.is_some()) { news = true }
            }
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
        self.show_toast(Toast { text: message.into(), details: None, info: true }, cx);
    }

    /// Says in plain words what went wrong. What was really said is one click away.
    fn show_error(&mut self, message: String, cx: &mut Context<Self>) {
        let said = explain(&message);
        self.show_toast(Toast { text: said.short.into(), details: said.details, info: false }, cx);
    }

    fn show_toast(&mut self, toast: Toast, cx: &mut Context<Self>) {
        let wait = if toast.info { TOAST_FOR } else { ERROR_FOR };
        self.toast = Some(toast);
        self.toasts += 1;
        let this_one = self.toasts;
        cx.notify();
        cx.spawn(async move |this, cx| {
            cx.background_executor().timer(wait).await;
            let _ = this.update(cx, |r, cx| {
                if r.toasts == this_one && r.toast.take().is_some() {
                    cx.notify();
                }
            });
        })
        .detach();
    }

    fn show_details(&mut self, title: &str, said: &str, cx: &mut Context<Self>) {
        let pane = cx.new(|cx| {
            let mut p = Pane::new(Gutter::None, cx);
            p.show(Lines::from_text(said), false, cx);
            p
        });
        self.details = Some((title.to_string().into(), pane));
        cx.notify();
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

    /// Starts, stops or restarts a container, and shows that it does.
    fn run_container(&mut self, id: &str, verb: &'static str, cx: &mut Context<Self>) {
        let doing = match verb {
            "start" => "Starting",
            "stop" => "Stopping",
            _ => "Restarting",
        };
        if self.busy.contains_key(id) {
            return;
        }
        self.busy.insert(id.to_string(), doing);
        cx.notify();
        let id = id.to_string();
        if verb != "start" {
            self.watch_stopping(&id, cx);
        }
        cx.spawn(async move |this, cx| {
            let path = format!("/containers/{id}/{verb}");
            let r = cx.background_spawn(async move { data::docker("POST", &path).map(|_| ()) }).await;
            let _ = this.update(cx, |t, cx| {
                t.busy.remove(&id);
                t.actions.stopping.remove(&id);
                if let Err(e) = r {
                    t.show_error(e, cx);
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn run_project(&mut self, project: &str, verb: &'static str, cx: &mut Context<Self>) {
        let wanted = |c: &&Container| c.project.as_deref() == Some(project) && (verb != "stop" || c.running());
        let ids: Vec<String> = self.containers.iter().filter(wanted).map(|c| c.id.clone()).collect();
        for id in ids {
            self.run_container(&id, verb, cx);
        }
    }

    fn set_engine(&mut self, start: bool, cx: &mut Context<Self>) {
        self.engine = if start { Engine::Starting } else { Engine::Stopping };
        cx.notify();
        cx.spawn(async move |this, cx| {
            let ok = cx.background_spawn(async move { data::run_cli(&[if start { "start" } else { "stop" }]) }).await;
            let _ = this.update(cx, |t, cx| {
                t.engine = Engine::Checking;
                if !ok {
                    let log = std::fs::read_to_string(crate::channel::home() + "/log/daemon.log").unwrap_or_default();
                    let last: Vec<&str> = log.lines().rev().take(40).collect();
                    let details = last.into_iter().rev().collect::<Vec<_>>().join("\n");
                    let text = format!("{} couldn't {}. Try again, or restart the Mac if it keeps happening.", crate::channel::name(), if start { "start" } else { "stop" });
                    t.show_toast(Toast { text: text.into(), details: Some(details).filter(|d| !d.is_empty()), info: false }, cx);
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn run_confirmed(&mut self, cx: &mut Context<Self>) {
        let Some(c) = self.confirm.take() else { return };
        match c.action {
            Action::DeleteMachine(name) => {
                if self.selected_machine.as_deref() == Some(&name) {
                    self.selected_machine = None;
                }
                self.machine_call("delete", name, cx);
            }
            Action::DeleteNetwork(id) => self.delete_network(id, cx),
            Action::LeaveNetwork(network, container) => self.leave_network(network, container, cx),
            Action::DeleteBuild(id) => self.forget_build(id, cx),
            Action::DeleteBuildCache => self.delete_build_cache(cx),
            Action::DeletePod(key) => self.delete_pod(&key, cx),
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

    fn render_list(&mut self, window: &Window, cx: &mut Context<Self>) -> AnyElement {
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
        let nothing = |icon: &'static str, title: &str, hint: &str| empty_state(icon, title, hint);
        match self.section {
            Section::Containers if self.containers.is_empty() && self.projects_down().is_empty() => nothing("box", "No containers yet", "Run an image here, or in a terminal, for example with")
                .child(self.command_line("docker run -d -p 8080:80 nginx", cx))
                .child(div().mt_3().child(button("run-empty", "Run an image", true).on_click(cx.listener(|t, _, window, cx| t.open_run("", window, cx)))))
                .into_any_element(),
            Section::Images if self.images.is_empty() && self.pulls(cx).is_empty() => nothing("layers", "No images yet", "Images appear here once you pull or build one.")
                .child(div().mt_3().child(button("pull-empty", "Pull an image", true).on_click(cx.listener(|t, _, window, cx| t.open_pull(window, cx)))))
                .into_any_element(),
            Section::Volumes if self.volumes.is_empty() => nothing("drive", "No volumes yet", "Named volumes keep data when a container is deleted.").into_any_element(),
            Section::Machines if self.machines.is_empty() && self.creating.is_none() => nothing("monitor", "No machines yet", "A machine is a full Linux that shares your Mac folders.")
                .child(div().mt_3().child(button("new-empty", "Create machine", true).on_click(cx.listener(|t, _, window, cx| t.open_sheet(window, cx)))))
                .into_any_element(),
            Section::Networks => self.render_networks(window, cx),
            Section::Builds => self.render_builds(window, cx),
            Section::Kubernetes => self.render_cluster(window, cx),
            _ => self.render_rows(window, cx),
        }
    }

    /// A command to copy, with this engine's context.
    fn command_line(&self, command: &str, cx: &mut Context<Self>) -> impl IntoElement {
        let command = command.replacen("docker ", &format!("docker --context {} ", crate::channel::context()), 1);
        let copied = self.copied.as_ref().is_some_and(|c| c.as_ref() == command);
        let copy = command.clone();
        div()
            .flex()
            .items_center()
            .gap_1()
            .max_w_full()
            .pl_3()
            .pr_1()
            .py(px(3.))
            .rounded_md()
            .bg(white(0.05))
            .font_family("Menlo")
            .text_size(px(11.))
            .text_color(text())
            .child(div().min_w_0().text_left().child(command))
            .child(icon_button("copy-command", if copied { "check" } else { "copy" }, 13., if copied { "Copied" } else { "Copy" }).on_click(cx.listener(move |t, _, _, cx| t.copy(copy.clone(), cx))))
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
                    .on_click(cx.listener(move |t, _, window, cx| {
                        let row = Row::Container(pick.clone(), t.containers.iter().any(|c| c.id == pick && c.project.is_some()));
                        t.go_to(Section::Containers, &row, window, cx);
                    })),
            );
        }
        card
    }

    fn render_detail(&mut self, window: &mut Window, cx: &mut Context<Self>) -> AnyElement {
        if self.section == Section::Settings {
            return self.render_settings(cx);
        }
        if self.engine != Engine::Running {
            return div().into_any_element();
        }
        if let Some(page) = self.render_picked(cx) {
            return page;
        }
        let nothing = |icon: &'static str, hint: &str| empty_state(icon, "Nothing selected", hint).into_any_element();
        match self.section {
            Section::Containers => match (self.current_container().cloned(), self.selected_project.clone()) {
                (Some(c), _) => self.render_container(c, window, cx),
                (None, Some(p)) if self.has_project(&p) => self.render_project(p, window, cx),
                _ => nothing("box", "Select a container to see its logs and details."),
            },
            Section::CleanUp => self.render_clean_up(window, cx),
            Section::Machines => match self.machines.iter().find(|m| Some(&m.name) == self.selected_machine.as_ref()).cloned() {
                Some(m) => self.render_machine(m, window, cx),
                None => nothing("monitor", "Select a machine to see its details."),
            },
            Section::Images => match self.images.iter().find(|i| Some(&i.id) == self.selected_image.as_ref()).cloned() {
                Some(i) => self.render_image(i, cx),
                None if self.current().is_some() => self.render_pulling(cx).unwrap_or_else(|| div().into_any_element()),
                None => nothing("layers", "Select an image to see its size, its tags and what uses it."),
            },
            Section::Volumes => match self.volumes.iter().find(|v| Some(&v.name) == self.selected_volume.as_ref()).cloned() {
                Some(v) => self.render_volume(v, window, cx),
                None => nothing("drive", "Select a volume to see its files and what uses it."),
            },
            Section::Networks => match self.network() {
                Some(n) => self.render_network(n, cx),
                None => nothing("network", "Select a network to see who is on it and how to reach them."),
            },
            Section::Builds => match self.build() {
                Some(b) => self.render_build(b, cx),
                None => nothing("hammer", "Select a build to see its steps, its log and what went wrong."),
            },
            Section::Kubernetes => self.render_cluster_page(cx),
            Section::Activity => div().into_any_element(),
            Section::Settings => div().into_any_element(),
        }
    }

    fn tab_button(&self, tab: Tab, label: &str, cx: &mut Context<Self>) -> impl IntoElement {
        let on = self.tab == tab;
        div()
            .id(SharedString::from(format!("tab-{label}")))
            .access(|a| a.role(AccessRole::Tab).selected(on))
            .flex()
            .items_center()
            .h(px(26.))
            .px(px(10.))
            .rounded_md()
            .text_xs()
            .text_color(if on { text() } else { muted() })
            .when(on, |d| d.bg(white(0.08)))
            .when(!on, |d| d.hover(|s| s.bg(white(0.04)).text_color(text())).active(|s| s.bg(white(0.08))))
            .child(label.to_string())
            .on_click(cx.listener(move |t, _, window, cx| {
                cx.stop_propagation();
                t.show_tab(tab, window, cx)
            }))
    }

    fn render_terminal(&mut self, key: String, argv: Vec<String>, running: bool, window: &mut Window, cx: &mut Context<Self>) -> AnyElement {
        if !running {
            self.enter_terminal = false;
            return empty_state("shell", "Not running", "Start it to open a terminal.").into_any_element();
        }
        if !self.terminals.contains_key(&key) && !self.no_terminal.contains_key(&key) {
            // Passing by with an arrow key doesn't ask for a session in every container on the way.
            if self.walking {
                return div().into_any_element();
            }
            match TermView::spawn(argv) {
                Ok(pty) => {
                    let view = cx.new(|cx| TermView::new(pty, cx));
                    cx.observe(&view, |_, _, cx| cx.notify()).detach();
                    self.terminals.insert(key.clone(), view);
                }
                Err(e) => {
                    self.no_terminal.insert(key.clone(), e.to_string());
                }
            }
        }
        let again = {
            let key = key.clone();
            move |t: &mut Root, cx: &mut Context<Root>| {
                t.terminals.remove(&key);
                t.no_terminal.remove(&key);
                t.enter_terminal = true;
                cx.notify();
            }
        };
        if let Some(why) = self.no_terminal.get(&key).cloned() {
            let said = explain(&why);
            return self.trouble("Couldn't open a terminal", &said.short, Some(why), again, cx);
        }
        let view = self.terminals[&key].clone();
        if std::mem::take(&mut self.enter_terminal) {
            window.focus(&view.read(cx).focus);
        }
        let (alive, silent, failure) = view.read_with(cx, |t, _| (t.alive, t.is_silent(), t.failure()));
        if let Some(said) = failure {
            let low = said.to_lowercase();
            let bare = low.contains("executable file") || low.contains("no such file") || low.contains("not found");
            let (title, why) = if bare {
                ("There's no shell in this container", "Its image has only what the program needs. You can still look at its files.".to_string())
            } else {
                ("The terminal ended right away", explain(&said).short)
            };
            return self.trouble(title, &why, Some(said), again, cx);
        }
        div()
            .relative()
            .flex_1()
            .min_h_0()
            .child(view)
            .when(alive && silent, |d| d.child(div().absolute().top(px(12.)).left(px(24.)).text_xs().text_color(muted()).child("Connecting…")))
            .when(!alive, |d| d.child(div().absolute().bottom_3().right_3().child(button("reopen", "The session ended. Open a new one", false).bg(card()).border_color(white(0.12)).on_click(cx.listener(move |t, _, _, cx| again(t, cx))))))
            .into_any_element()
    }

    /// The page of something that didn't work: what, why, the details for whoever wants them, and another try.
    fn trouble(&self, title: &str, why: &str, details: Option<String>, again: impl Fn(&mut Root, &mut Context<Root>) + 'static, cx: &mut Context<Self>) -> AnyElement {
        let heading = title.to_string();
        empty_state("alert", title, why)
            .child(
                div()
                    .mt_3()
                    .flex()
                    .gap_2()
                    .child(button("again", "Try again", true).on_click(cx.listener(move |t, _, _, cx| again(t, cx))))
                    .children(details.map(|d| button("why", "Details", false).on_click(cx.listener(move |t, _, _, cx| t.show_details(&heading, &d, cx))))),
            )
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
            .child(name(format!("{id}-value"), &value).flex_1())
            .child(icon_button(id, if copied { "check" } else { "copy" }, 13., if copied { "Copied" } else { "Copy" }).on_click(cx.listener(move |t, _, _, cx| t.copy(v.clone(), cx))))
    }

    fn render_confirm(&mut self, cx: &mut Context<Self>) -> Option<AnyElement> {
        let c = self.confirm.as_ref()?;
        let card = modal_card(380.)
            .child(div().text_color(text()).child(c.title.clone()))
            .child(div().mt_1().text_sm().text_color(muted()).child(c.body.clone()))
            .child(
                div()
                    .flex()
                    .justify_end()
                    .gap_2()
                    .mt_4()
                    .child(button("cancel", "Cancel", false).track_focus(&self.dialog_focus).on_click(cx.listener(|t, _, _, cx| {
                        t.confirm = None;
                        cx.notify();
                    })))
                    .child(button("confirm", c.action.verb(), true).bg(red()).on_click(cx.listener(|t, _, _, cx| t.run_confirmed(cx)))),
            );
        Some(overlay().child(Self::question(card, |t, _, cx| t.run_confirmed(cx), cx)).into_any_element())
    }

    fn render_details(&mut self, window: &Window, cx: &mut Context<Self>) -> Option<AnyElement> {
        let (title, pane) = self.details.clone()?;
        let said = pane.read(cx).all_text().trim_end().to_string();
        let copied = self.copied.as_ref().is_some_and(|c| c.as_ref() == said.as_str());
        let room = window.viewport_size();
        // As tall as the text, within reason. A line may take several rows.
        let rows: usize = said.lines().map(|l| l.chars().count() / 78 + 1).sum();
        Some(
            overlay()
                .child(
                    modal_card(620.)
                        .max_w(room.width - px(48.))
                        .h((room.height - px(80.)).min(px(140. + 20. * rows.clamp(2, 16) as f32)))
                        .child(div().flex_none().text_color(text()).child(title))
                        .child(div().flex_1().min_h_0().my_3().rounded_lg().bg(bg()).border_1().border_color(border()).overflow_hidden().child(pane))
                        .child(
                            div()
                                .flex()
                                .flex_none()
                                .justify_end()
                                .gap_2()
                                .child(button("details-copy", if copied { "Copied" } else { "Copy" }, false).on_click(cx.listener(move |t, _, _, cx| t.copy(said.clone(), cx))))
                                .child(button("details-close", "Close", true).on_click(cx.listener(|t, _, _, cx| {
                                    t.details = None;
                                    cx.notify();
                                }))),
                        ),
                )
                .into_any_element(),
        )
    }

    fn render_toast(&self, cx: &mut Context<Self>) -> Option<impl IntoElement> {
        let toast = self.toast.as_ref()?;
        let details = toast.details.clone();
        let title = toast.text.to_string();
        Some(
            div()
                .id("toast")
                .access(|a| a.role(AccessRole::Status).said(!toast.info))
                .occlude()
                .flex()
                .items_center()
                .gap_2()
                .max_w(px(440.))
                .pl_3()
                .pr(px(6.))
                .py(px(6.))
                .rounded_lg()
                .bg(card())
                .border_1()
                .border_color(white(0.12))
                .shadow_lg()
                .text_sm()
                .child(if toast.info { icon("check", 14.).text_color(green()) } else { icon("alert", 14.).text_color(red()) })
                .child(div().flex_1().min_w_0().text_color(text()).child(toast.text.clone()))
                .children(details.map(|d| {
                    div().id("toast-details").flex_none().px_2().py(px(3.)).rounded_md().text_xs().text_color(text()).bg(white(0.07)).hover(|s| s.bg(white(0.12))).child("Details").on_click(cx.listener(move |t, _, _, cx| {
                        t.toast = None;
                        t.show_details(&title, &d, cx);
                    }))
                }))
                .child(icon_button("toast-close", "x", 10., "Close").on_click(cx.listener(|t, _, _, cx| {
                    t.toast = None;
                    cx.notify();
                }))),
        )
    }

    /// The list, as wide as the window and the user let it be, and the edge to pull it by.
    fn render_list_pane(&mut self, width: f32, window: &Window, cx: &mut Context<Self>) -> impl IntoElement {
        let title = SECTIONS.iter().find(|s| s.0 == self.section).map_or("", |s| s.2);
        let on = self.engine == Engine::Running;
        let list = self.render_list(window, cx);
        div()
            .relative()
            .flex()
            .flex_col()
            .flex_none()
            .w(px(width))
            .h_full()
            .border_r_1()
            .border_color(border())
            .when(self.section == Section::CleanUp && on, |d| d.hidden())
            .child(top_bar().child(pane_title(title.to_string())).children(self.new_button(cx).filter(|_| on)).when(self.section == Section::Machines && on, |d| {
                d.child(icon_button("new", "plus", 14., "New machine").on_click(cx.listener(|t, _, window, cx| {
                    if t.creating.is_none() {
                        t.open_sheet(window, cx);
                    }
                })))
            }).when(self.section == Section::Networks && on, |d| d.child(icon_button("new-network", "plus", 14., "New network").on_click(cx.listener(|t, _, window, cx| t.open_new_network(window, cx))))))
            .child(div().h(px(8.)).flex_none())
            .child(list)
            .child(deferred(
                div().id("list-edge").absolute().top_0().bottom_0().right(px(-4.)).w(px(7.)).occlude().cursor(CursorStyle::ResizeLeftRight).on_mouse_down(
                    MouseButton::Left,
                    cx.listener(move |t, e: &MouseDownEvent, _, cx| {
                        cx.stop_propagation();
                        if e.click_count == 2 {
                            t.list_width = LIST_WIDTH;
                            t.remember(cx);
                        } else {
                            t.resizing = Some(width - f32::from(e.position.x));
                        }
                        cx.notify();
                    }),
                ),
            ))
    }

    /// While the edge of the list is pulled, the mouse belongs to it wherever it goes.
    fn render_pull(&self, cx: &mut Context<Self>) -> Option<impl IntoElement> {
        let held = self.resizing?;
        Some(
            div()
                .id("list-pull")
                .absolute()
                .inset_0()
                .occlude()
                .cursor(CursorStyle::ResizeLeftRight)
                .on_mouse_move(cx.listener(move |t, e: &MouseMoveEvent, window, cx| {
                    if e.pressed_button != Some(MouseButton::Left) {
                        t.resizing = None;
                    } else {
                        let most = f32::from(window.viewport_size().width) - sidebar_width(window) - PAGE_WIDTH;
                        t.list_width = (f32::from(e.position.x) + held).clamp(LIST_LEAST, most.clamp(LIST_LEAST, LIST_MOST));
                    }
                    cx.notify();
                }))
                .on_mouse_up(MouseButton::Left, cx.listener(|t, _, _, cx| {
                    t.resizing = None;
                    t.remember(cx);
                    cx.notify();
                })),
        )
    }
}

/// How wide the list is at first, and may be. The page beside it keeps enough for its bar.
const LIST_WIDTH: f32 = 320.;
const LIST_LEAST: f32 = 200.;
const LIST_MOST: f32 = 560.;
const PAGE_WIDTH: f32 = 400.;
/// A narrower page has fewer buttons in its bar, and a menu with all of them.
const ROOMY: f32 = 500.;

/// In a narrow window the sections are icons only.
fn is_narrow(window: &Window) -> bool {
    window.viewport_size().width < px(920.)
}

fn sidebar_width(window: &Window) -> f32 {
    if is_narrow(window) { 76. } else { 208. }
}

impl Render for Root {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        self.follow_dialogs(window, cx);
        let room = f32::from(window.viewport_size().width) - sidebar_width(window) - PAGE_WIDTH;
        let list_width = self.list_width.min(room.max(LIST_LEAST));
        // Settings and the clean-up have no list, and take its place as well. So does a cluster with nothing in it.
        let with_list = match self.section {
            Section::Settings | Section::CleanUp => false,
            Section::Kubernetes => self.cluster.has_list() || self.engine != Engine::Running,
            _ => true,
        };
        self.page_width = room + PAGE_WIDTH - if with_list { list_width } else { 0. };
        let sidebar = self.render_sidebar(window, cx);
        self.leave_builds();
        self.leave_cluster();
        // What uses the CPU takes the whole page. Until there is an engine, it's like the others.
        let pages: Vec<AnyElement> = if self.section == Section::Activity && self.engine == Engine::Running {
            vec![self.render_activity(window, cx)]
        } else {
            let list = with_list.then(|| self.render_list_pane(list_width, window, cx).into_any_element());
            let detail = div().flex().flex_col().flex_1().min_w_0().h_full().child(self.render_detail(window, cx)).into_any_element();
            list.into_iter().chain([detail]).collect()
        };
        if !self.shows_logs() {
            self.logs.update(cx, |l, _| l.pause());
        }
        let confirm = self.render_confirm(cx);
        let sheet = self.render_sheet(window, cx).or_else(|| self.render_network_sheet(window, cx));
        let import = self.render_import(window, cx);
        let welcome = self.render_welcome(window, cx);
        let question = self.settings_question(window, cx);
        let details = self.render_details(window, cx);
        let palette = self.render_palette(window, cx);
        let resources = self.render_resources(window, cx);
        let toast = self.render_toast(cx);
        let update_card = self.render_update(cx);
        let pull = self.render_pull(cx);
        let actions = self.render_actions(window, cx);
        let page = div()
            .key_context("Root")
            .track_focus(&self.focus)
            .on_key_down(cx.listener(Self::key_down))
            .relative()
            .flex()
            .size_full()
            .font_family(FONT)
            .text_color(text())
            .child(sidebar)
            .child(div().flex().flex_1().min_w_0().h_full().bg(bg()).children(pages))
            .children(resources)
            // Over the clean-up page's bar, not on it: a message there would take the clicks meant for its button.
            .child(div().absolute().bottom(px(if self.section == Section::CleanUp { tidying::FOOT + 16. } else { 16. })).right_4().flex().flex_col().items_end().gap_2().children(update_card).children(toast))
            .children(confirm)
            .children(sheet)
            .children(import)
            .children(welcome)
            .children(question)
            .children(actions)
            .children(details)
            .children(palette)
            .children(pull)
            .children(menu::layer(window, cx));
        self.commands(page, cx)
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
