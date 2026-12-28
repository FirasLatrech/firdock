//! The menu bar icon and its menu. Closing the window frees its memory, and this stays as the way
//! back in. It only reads Docker once something else has started it, so it can't wake Docker up.
//!
//! The menu is made anew when the daemon says that something has changed. Nothing runs in between.
use crate::usage::{self, Meter, Who};
use crate::{data, open_window};
use futures::channel::mpsc::{unbounded, UnboundedReceiver, UnboundedSender};
use futures::StreamExt;
use gpui::*;
use objc::declare::ClassDecl;
use objc::runtime::{Class, Object, Sel};
use objc::{class, msg_send, sel, sel_impl};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::OnceLock;
use std::time::Duration;

type Id = *mut Object;
const NIL: Id = std::ptr::null_mut();
/// How long to wait for more changes before the menu is made anew.
const SETTLE: Duration = Duration::from_millis(300);
/// Below half a core, nobody asks who it is.
const BUSY: f32 = 50.;
// How many rows a section shows before the rest move under "…".
const MAX_ROWS: usize = 8;
const MENUBAR_HEIGHT: f64 = 16.;
// The logo's measured width over height.
const LOGO_ASPECT: f64 = 268. / 271.;

#[repr(C)]
struct NSSize {
    width: f64,
    height: f64,
}

unsafe impl objc::Encode for NSSize {
    fn encode() -> objc::Encoding {
        unsafe { objc::Encoding::from_str("{CGSize=dd}") }
    }
}

static CLICKS: OnceLock<UnboundedSender<String>> = OnceLock::new();
static EVENTS: OnceLock<UnboundedSender<Event>> = OnceLock::new();
static MENU_OPEN: AtomicBool = AtomicBool::new(false);

// Each menu item carries what it does as "verb" or "verb:target".
extern "C" fn on_act(_: &Object, _: Sel, item: Id) {
    unsafe {
        let s: Id = msg_send![item, representedObject];
        if s.is_null() {
            return;
        }
        let c: *const std::os::raw::c_char = msg_send![s, UTF8String];
        if let (Some(tx), Ok(text)) = (CLICKS.get(), std::ffi::CStr::from_ptr(c).to_str()) {
            let _ = tx.unbounded_send(text.to_string());
        }
    }
}

extern "C" fn menu_will_open(_: &Object, _: Sel, _: Id) {
    opened(true);
}

extern "C" fn menu_did_close(_: &Object, _: Sel, _: Id) {
    opened(false);
}

fn opened(open: bool) {
    MENU_OPEN.store(open, Ordering::SeqCst);
    if let Some(tx) = EVENTS.get() {
        let _ = tx.unbounded_send(if open { Event::Opened } else { Event::Closed });
    }
}

fn target() -> Id {
    let mut decl = ClassDecl::new("FirdockMenuTarget", class!(NSObject)).expect("menu target class");
    unsafe {
        decl.add_method(sel!(act:), on_act as extern "C" fn(&Object, Sel, Id));
        decl.add_method(sel!(menuWillOpen:), menu_will_open as extern "C" fn(&Object, Sel, Id));
        decl.add_method(sel!(menuDidClose:), menu_did_close as extern "C" fn(&Object, Sel, Id));
        let cls: &Class = decl.register();
        msg_send![cls, new]
    }
}

fn ns_string(s: &str) -> Id {
    let bytes = std::ffi::CString::new(s).unwrap_or_default();
    unsafe { msg_send![class!(NSString), stringWithUTF8String: bytes.as_ptr()] }
}

/// Dark traffic lights and blur behind the sidebar, whatever macOS is set to.
pub fn dark_chrome() {
    unsafe {
        let app: Id = msg_send![class!(NSApplication), sharedApplication];
        let dark: Id = msg_send![class!(NSAppearance), appearanceNamed: ns_string("NSAppearanceNameDarkAqua")];
        let _: () = msg_send![app, setAppearance: dark];
    }
}

/// A menu as it will look, so it can be looked at without showing it.
#[derive(Clone, PartialEq, Debug)]
enum Item {
    /// What it does is "verb" or "verb:target". Without that it can't be clicked.
    Row { title: String, symbol: &'static str, act: Option<String>, key: &'static str },
    Menu { title: String, symbol: &'static str, items: Vec<Item> },
    Header(&'static str),
    Line,
}

fn row(title: &str, symbol: &'static str, act: impl Into<String>) -> Item {
    Item::Row { title: title.into(), symbol, act: Some(act.into()), key: "" }
}

fn container_items(c: &data::Container) -> Vec<Item> {
    if !c.running() {
        return vec![row("Start", "play.fill", format!("cstart:{}", c.id))];
    }
    vec![
        row("Open in Browser", "safari", format!("browser:{}", c.domain())),
        row("Open Terminal", "terminal", format!("cterm:{}", c.id)),
        Item::Line,
        row("Restart", "arrow.clockwise", format!("crestart:{}", c.id)),
        row("Stop", "stop.fill", format!("cstop:{}", c.id)),
    ]
}

fn unhealthy(c: &data::Container) -> bool {
    c.running() && c.status.contains("(unhealthy)")
}

// Compose projects and loose containers, in one list with the same order as the app.
fn containers(list: &[data::Container]) -> Vec<Item> {
    const ALERT: &str = "exclamationmark.triangle.fill";
    let mut projects: Vec<&String> = list.iter().filter_map(|c| c.project.as_ref()).collect();
    projects.sort();
    projects.dedup();
    let mut rows: Vec<Item> = Vec::new();
    for p in projects {
        let members: Vec<&data::Container> = list.iter().filter(|c| c.project.as_ref() == Some(p)).collect();
        let on = members.iter().any(|c| c.running());
        let mut items: Vec<Item> = members.iter().map(|c| Item::Menu { title: c.label().into(), symbol: if unhealthy(c) { ALERT } else if c.running() { "circle.fill" } else { "circle" }, items: container_items(c) }).collect();
        let ids: Vec<&str> = members.iter().map(|c| c.id.as_str()).collect();
        items.push(Item::Line);
        items.push(if on { row("Stop All", "stop.fill", format!("cstop:{}", ids.join(","))) } else { row("Start All", "play.fill", format!("cstart:{}", ids.join(","))) });
        rows.push(Item::Menu { title: p.clone(), symbol: if members.iter().any(|c| unhealthy(c)) { ALERT } else { "square.stack.3d.up.fill" }, items });
    }
    rows.extend(list.iter().filter(|c| c.project.is_none()).map(|c| Item::Menu { title: c.name.clone(), symbol: if unhealthy(c) { ALERT } else if c.running() { "shippingbox.fill" } else { "shippingbox" }, items: container_items(c) }));
    rows
}

fn machines(list: &[data::Machine]) -> Vec<Item> {
    list.iter()
        .map(|m| {
            let items = match m.running() {
                true => vec![row("Open Shell", "terminal", format!("mshell:{}", m.name)), Item::Line, row("Stop", "stop.fill", format!("mstop:{}", m.name))],
                false => vec![row("Start", "play.fill", format!("mstart:{}", m.name))],
            };
            Item::Menu { title: m.name.clone(), symbol: "desktopcomputer", items }
        })
        .collect()
}

/// The first rows, and the others behind "…".
fn short(mut rows: Vec<Item>) -> Vec<Item> {
    if rows.len() > MAX_ROWS {
        let items = rows.split_off(MAX_ROWS);
        rows.push(Item::Menu { title: "…".into(), symbol: "ellipsis", items });
    }
    rows
}

#[derive(PartialEq, Default, Clone)]
struct State {
    running: bool,
    asleep: bool,
    vm_pid: Option<i32>,
    containers: Vec<data::Container>,
    machines: Vec<data::Machine>,
}

impl State {
    /// Asks the daemon only, which knows without waking the VM.
    fn read() -> State {
        let Some(now) = data::overview() else { return State::default() };
        State { running: true, asleep: now.asleep, vm_pid: now.vm_pid, containers: data::containers(), machines: now.machines.unwrap_or_default() }
    }

    /// Whether the menu would look different. Docker words how long something runs, which isn't in it.
    fn looks_like(&self, other: &State) -> bool {
        let about = |s: &State| (s.running, s.asleep, menu(s));
        about(self) == about(other)
    }

    /// How it is, in a few words.
    fn summary(&self) -> String {
        if !self.running {
            return "Stopped".into();
        }
        if self.asleep {
            return "Asleep · starts when needed".into();
        }
        let on = self.containers.iter().filter(|c| c.running()).count() + self.machines.iter().filter(|m| m.running()).count();
        let sick = self.containers.iter().filter(|c| unhealthy(c)).count();
        format!("{on} running{}", if sick > 0 { format!(", {sick} unhealthy") } else { String::new() })
    }
}

/// The row at the top. While the menu is open, it says what the VM uses and who uses most of the CPU.
fn status_title(summary: &str, memory: Option<u64>, cpu: Option<f32>, most: Option<&str>) -> String {
    let mut title = summary.to_string();
    if let Some(m) = memory {
        title += &format!(" · {}", data::fmt_bytes(m));
    }
    if let Some(c) = cpu {
        title += &format!(" · {} CPU", crate::usage::fmt_cpu(c));
    }
    if let Some(who) = most {
        title += &format!(", mostly {who}");
    }
    title
}

fn menu(s: &State) -> Vec<Item> {
    let on = s.running && !s.asleep;
    let symbol = if on { "waveform.path.ecg" } else { "moon.zzz" };
    let mut m = vec![
        Item::Row { title: s.summary(), symbol, act: on.then(|| "activity".into()), key: "" },
        Item::Line,
        Item::Row { title: format!("Open {}", crate::channel::name()), symbol: "macwindow", act: Some("open".into()), key: "n" },
    ];
    for (name, rows) in [("Containers", containers(&s.containers)), ("Machines", machines(&s.machines))] {
        if !rows.is_empty() {
            m.extend([Item::Line, Item::Header(name)]);
            m.extend(short(rows));
        }
    }
    m.push(Item::Line);
    m.push(if s.running { row(&format!("Stop {}", crate::channel::name()), "stop.fill", "stop") } else { row(&format!("Start {}", crate::channel::name()), "play.fill", "start") });
    m.extend([Item::Line, Item::Row { title: "Settings…".into(), symbol: "gearshape", act: Some("settings".into()), key: "," }]);
    m.extend([Item::Row { title: "Quit".into(), symbol: "xmark", act: Some("quit".into()), key: "q" }]);
    m
}

unsafe fn new_menu() -> Id {
    let m: Id = msg_send![class!(NSMenu), new];
    let _: () = msg_send![m, setAutoenablesItems: false];
    let _: () = msg_send![m, autorelease];
    m
}

unsafe fn new_row(target: Id, title: &str, symbol: &str, act: Option<&str>, key: &str) -> Id {
    let it: Id = msg_send![class!(NSMenuItem), alloc];
    let it: Id = msg_send![it, initWithTitle: ns_string(title) action: sel!(act:) keyEquivalent: ns_string(key)];
    let _: () = msg_send![it, autorelease];
    let _: () = msg_send![it, setTarget: target];
    match act {
        Some(a) => {
            let _: () = msg_send![it, setRepresentedObject: ns_string(a)];
        }
        None => {
            let _: () = msg_send![it, setEnabled: false];
        }
    }
    let image: Id = msg_send![class!(NSImage), imageWithSystemSymbolName: ns_string(symbol) accessibilityDescription: NIL];
    let _: () = msg_send![it, setImage: image];
    it
}

unsafe fn fill(menu: Id, items: &[Item], target: Id) {
    for item in items {
        let it: Id = match item {
            Item::Row { title, symbol, act, key } => new_row(target, title, symbol, act.as_deref(), key),
            Item::Menu { title, symbol, items } => {
                let it = new_row(target, title, symbol, Some("none"), "");
                let _: () = msg_send![it, setAction: std::ptr::null::<Sel>()];
                let sub = new_menu();
                fill(sub, items, target);
                let _: () = msg_send![it, setSubmenu: sub];
                it
            }
            Item::Header(title) => msg_send![class!(NSMenuItem), sectionHeaderWithTitle: ns_string(title)],
            Item::Line => msg_send![class!(NSMenuItem), separatorItem],
        };
        let _: () = msg_send![menu, addItem: it];
    }
}

/// The icon's button in the menu bar, and the menu, which outlives being shown.
#[derive(Clone, Copy)]
struct Shown {
    /// None when a script uses the app: then there is no icon.
    status: Option<usize>,
    target: usize,
    menu: usize,
}

impl Shown {
    unsafe fn build(&mut self, s: &State) {
        let pool: Id = msg_send![class!(NSAutoreleasePool), new];
        let (target, old) = (self.target as Id, self.menu as Id);
        let m = new_menu();
        let _: () = msg_send![m, setDelegate: target];
        fill(m, &menu(s), target);
        let _: Id = msg_send![m, retain];
        self.menu = m as usize;
        #[cfg(feature = "drive")]
        MENU.store(self.menu, Ordering::SeqCst);
        if let Some(status) = self.status {
            let status = status as Id;
            let _: () = msg_send![status, setMenu: m];
            // Dimmed, like others in the menu bar that have nothing to do.
            let button: Id = msg_send![status, button];
            let idle = !s.running || s.asleep;
            let _: () = msg_send![button, setAppearsDisabled: idle];
            let words = format!("{}: {}", crate::channel::name(), s.summary());
            let _: () = msg_send![button, setToolTip: ns_string(&words)];
            let _: () = msg_send![button, setAccessibilityLabel: ns_string(&words)];
        }
        if !old.is_null() {
            let _: () = msg_send![old, release];
        }
        let _: () = msg_send![pool, drain];
    }

    unsafe fn set_status(&self, title: &str) {
        let pool: Id = msg_send![class!(NSAutoreleasePool), new];
        let first: Id = msg_send![self.menu as Id, itemAtIndex: 0isize];
        let _: () = msg_send![first, setTitle: ns_string(title)];
        let _: () = msg_send![pool, drain];
    }
}

fn run(verb: &str, target: &str) {
    match verb {
        "browser" => data::open_url(&format!("https://{target}")),
        "cterm" => data::container_terminal(target),
        "mshell" => data::machine_shell(target),
        "start" | "stop" => {
            data::run_cli(&[verb]);
        }
        "cstart" | "cstop" | "crestart" => {
            let action = verb.trim_start_matches('c');
            for id in target.split(',') {
                let _ = data::docker("POST", &format!("/containers/{id}/{action}"));
            }
        }
        "mstart" | "mstop" => {
            let _ = data::agent(serde_json::json!({"op": verb.trim_start_matches('m'), "name": target}), |_| {});
        }
        _ => {}
    }
}

/// The menu as it is now, for a script to look at.
#[cfg(feature = "drive")]
static MENU: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);

/// What the menu has to react to.
enum Event {
    Changed,
    Opened,
    Closed,
}

unsafe fn icon_in_menu_bar() -> Id {
    let bar: Id = msg_send![class!(NSStatusBar), systemStatusBar];
    let item: Id = msg_send![bar, statusItemWithLength: -1.0f64];
    let _: () = msg_send![item, retain];
    let button: Id = msg_send![item, button];
    let bytes = include_bytes!("../assets/menubar.png");
    let data: Id = msg_send![class!(NSData), dataWithBytes: bytes.as_ptr() length: bytes.len()];
    let image: Id = msg_send![class!(NSImage), alloc];
    let image: Id = msg_send![image, initWithData: data];
    // The PNG is drawn at twice the bar's height for Retina screens.
    let size = NSSize { width: MENUBAR_HEIGHT * LOGO_ASPECT, height: MENUBAR_HEIGHT };
    let _: () = msg_send![image, setSize: size];
    let _: () = msg_send![image, setTemplate: true];
    let _: () = msg_send![button, setImage: image];
    item
}

/// With a script using the app there is no icon, but everything else is the same.
pub fn install(cx: &mut App) {
    let (tx, mut rx) = unbounded::<String>();
    let _ = CLICKS.set(tx);
    let (tell, events) = unbounded();
    let _ = EVENTS.set(tell.clone());
    let mut shown = unsafe {
        let status = (!cfg!(feature = "drive")).then(|| icon_in_menu_bar() as usize);
        Shown { status, target: target() as usize, menu: 0 }
    };
    unsafe { shown.build(&State::default()) };

    cx.spawn(async move |cx: &mut AsyncApp| {
        while let Some(click) = rx.next().await {
            let (verb, arg) = click.split_once(':').unwrap_or((click.as_str(), ""));
            match verb {
                "open" | "activity" => {
                    let activity = verb == "activity";
                    let _ = cx.update(|cx| {
                        open_window(cx);
                        cx.activate(true);
                        if activity {
                            crate::ui::show_activity(cx);
                        }
                    });
                }
                "settings" => {
                    let _ = cx.update(|cx| {
                        crate::open_settings(cx);
                        cx.activate(true);
                    });
                }
                "quit" => {
                    let _ = cx.update(crate::ui::quit);
                }
                _ => {
                    let (v, a) = (verb.to_string(), arg.to_string());
                    cx.background_spawn(async move { run(&v, &a) }).detach();
                }
            }
        }
    })
    .detach();

    // The daemon says when something has changed, and its socket says when there is a daemon.
    std::thread::spawn(move || loop {
        data::watch(|| tell.unbounded_send(Event::Changed).is_ok());
        if tell.unbounded_send(Event::Changed).is_err() {
            return;
        }
        data::wait_for_engine();
    });
    cx.spawn(async move |cx: &mut AsyncApp| follow(shown, events, cx).await).detach();
}

async fn follow(mut shown: Shown, mut events: UnboundedReceiver<Event>, cx: &mut AsyncApp) {
    let (mut built, mut now) = (State::default(), State::default());
    while let Some(mut event) = events.next().await {
        // A burst is one change.
        if matches!(event, Event::Changed) {
            cx.background_executor().timer(SETTLE).await;
        }
        let mut changed = false;
        loop {
            match event {
                Event::Changed => changed = true,
                Event::Opened if built.running && !built.asleep => {
                    let state = built.clone();
                    cx.spawn(async move |cx: &mut AsyncApp| tell_use(shown, state, cx).await).detach();
                }
                _ => {}
            }
            match futures::FutureExt::now_or_never(events.next()) {
                Some(Some(next)) => event = next,
                _ => break,
            }
        }
        if changed {
            now = cx.background_spawn(async { State::read() }).await;
        }
        // Rows mustn't change under the pointer, so a change waits until the menu is closed.
        if !MENU_OPEN.load(Ordering::SeqCst) && !now.looks_like(&built) {
            let _ = cx.update(|_| unsafe { shown.build(&now) });
            built = now.clone();
        }
    }
}

/// Keeps the row at the top right for as long as the menu is open.
async fn tell_use(shown: Shown, state: State, cx: &mut AsyncApp) {
    let summary = state.summary();
    let mut meter = Meter::default();
    let mut pause = usage::FIRST;
    while MENU_OPEN.load(Ordering::SeqCst) {
        let pid = state.vm_pid;
        let (memory, reading) = cx.background_spawn(async move { (pid.and_then(data::footprint), usage::read(None)) }).await;
        if let Ok(r) = reading {
            meter.add(r, |_| None);
        }
        let title = status_title(&summary, memory, meter.now(&Who::Vm).map(|v| v.cpu), biggest(&meter, &state).as_deref());
        if !MENU_OPEN.load(Ordering::SeqCst) || cx.update(|_| unsafe { shown.set_status(&title) }).is_err() {
            return;
        }
        cx.background_executor().timer(pause).await;
        pause = usage::EVERY;
    }
}

/// Who uses most of the CPU, if it's worth a word.
fn biggest(meter: &Meter, state: &State) -> Option<String> {
    let total = meter.now(&Who::Vm)?.cpu;
    let (who, cpu) = meter.all().filter(|w| matches!(w, Who::Container(_) | Who::Machine(_))).filter_map(|w| Some((w, meter.now(w)?.cpu))).max_by(|a, b| a.1.total_cmp(&b.1))?;
    if cpu < BUSY || cpu < total / 2. {
        return None;
    }
    match who {
        Who::Container(id) => state.containers.iter().find(|c| &c.id == id).map(|c| c.label().to_string()),
        Who::Machine(name) => Some(name.clone()),
        _ => None,
    }
}

/// What AppKit has been given, each row as "title | what it does", for a script to look at.
#[cfg(feature = "drive")]
pub fn listed() -> Vec<String> {
    unsafe fn text(s: Id) -> String {
        if s.is_null() {
            return String::new();
        }
        let c: *const std::os::raw::c_char = msg_send![s, UTF8String];
        std::ffi::CStr::from_ptr(c).to_string_lossy().into_owned()
    }
    unsafe fn list(menu: Id, depth: usize, out: &mut Vec<String>) {
        let count: isize = msg_send![menu, numberOfItems];
        for i in 0..count {
            let it: Id = msg_send![menu, itemAtIndex: i];
            let (title, act, sub): (Id, Id, Id) = (msg_send![it, title], msg_send![it, representedObject], msg_send![it, submenu]);
            let line: bool = msg_send![it, isSeparatorItem];
            out.push(format!("{}{} | {}", "  ".repeat(depth), if line { "---".into() } else { text(title) }, text(act)));
            if !sub.is_null() {
                list(sub, depth + 1, out);
            }
        }
    }
    let mut out = Vec::new();
    unsafe { list(MENU.load(Ordering::SeqCst) as Id, 0, &mut out) };
    out
}

/// As if someone had opened or closed the menu, or clicked a row in it.
#[cfg(feature = "drive")]
pub fn pretend(what: &str) {
    match what {
        "open" => opened(true),
        "close" => opened(false),
        click => {
            if let Some(tx) = CLICKS.get() {
                let _ = tx.unbounded_send(click.to_string());
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    // `use gpui::*` brings gpui's own `test` macro into scope, so name the standard one.
    fn container(name: &str, project: Option<&str>, status: &str) -> data::Container {
        let labels = project.map_or(serde_json::json!({}), |p| serde_json::json!({"com.docker.compose.project": p, "com.docker.compose.service": name}));
        let state = if status.starts_with("Up") { "running" } else { "exited" };
        data::parse_containers(&serde_json::json!([{"Id": format!("id-{name}"), "Names": [format!("/{name}")], "State": state, "Status": status, "Ports": [], "Labels": labels}])).unwrap().0.remove(0)
    }

    fn titles(items: &[Item]) -> Vec<&str> {
        items.iter().map(|i| match i { Item::Row { title, .. } | Item::Menu { title, .. } => title.as_str(), Item::Header(t) => t, Item::Line => "-" }).collect()
    }

    #[::core::prelude::v1::test]
    fn the_menu_says_how_it_is_and_what_can_be_done() {
        let mut s = State::default();
        assert_eq!(titles(&menu(&s)), ["Stopped", "-", "Open Firdock Dev", "-", "Start Firdock Dev", "-", "Settings…", "Quit"]);
        s = State { running: true, containers: vec![container("db", Some("shop"), "Up 5 minutes (unhealthy)"), container("web", None, "Up 2 hours"), container("old", None, "Exited (0)")], ..Default::default() };
        assert_eq!(titles(&menu(&s)), ["2 running, 1 unhealthy", "-", "Open Firdock Dev", "-", "Containers", "shop", "web", "old", "-", "Stop Firdock Dev", "-", "Settings…", "Quit"]);
        let Item::Menu { symbol, items, .. } = &menu(&s)[5] else { panic!() };
        assert_eq!((*symbol, titles(items)), ("exclamationmark.triangle.fill", vec!["db", "-", "Stop All"]));
        s.asleep = true;
        assert_eq!(titles(&menu(&s))[0], "Asleep · starts when needed");
    }

    #[::core::prelude::v1::test]
    fn long_lists_go_on_in_a_menu_of_their_own() {
        let all: Vec<_> = (0..12).map(|i| container(&format!("c{i:02}"), None, "Exited (0)")).collect();
        let rows = short(containers(&all));
        assert_eq!((rows.len(), titles(&rows)[MAX_ROWS]), (MAX_ROWS + 1, "…"));
        let Item::Menu { items, .. } = &rows[MAX_ROWS] else { panic!() };
        assert_eq!(titles(items), ["c08", "c09", "c10", "c11"]);
    }

    #[::core::prelude::v1::test]
    fn only_what_can_be_seen_counts_as_a_change() {
        let one = |status: &str| State { running: true, containers: vec![container("web", None, status)], ..Default::default() };
        assert!(one("Up 5 minutes").looks_like(&one("Up 6 minutes")));
        assert!(!one("Up 5 minutes").looks_like(&one("Up 5 minutes (unhealthy)")) && !one("Up 5 minutes").looks_like(&one("Exited (1)")));
    }

    #[::core::prelude::v1::test]
    fn the_status_grows_with_what_is_known() {
        assert_eq!(status_title("2 running", None, None, None), "2 running");
        assert_eq!(status_title("2 running", Some(1_200_000_000), None, None), "2 running · 1.2 GB");
        assert_eq!(status_title("2 running", Some(400_000_000), Some(312.4), Some("worker")), "2 running · 400 MB · 312% CPU, mostly worker");
    }
}
