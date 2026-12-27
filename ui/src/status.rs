//! The menu bar icon and its menu. Closing the window frees its memory, and this stays as the way
//! back in. It only reads Docker once something else has started it, so it can't wake Docker up.
use crate::{data, open_window};
use futures::channel::mpsc::{unbounded, UnboundedSender};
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
const REFRESH: Duration = Duration::from_secs(5);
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
    MENU_OPEN.store(true, Ordering::SeqCst);
}

extern "C" fn menu_did_close(_: &Object, _: Sel, _: Id) {
    MENU_OPEN.store(false, Ordering::SeqCst);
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

struct Builder {
    target: Id,
}

impl Builder {
    unsafe fn menu(&self) -> Id {
        let m: Id = msg_send![class!(NSMenu), new];
        let _: () = msg_send![m, setAutoenablesItems: false];
        let _: () = msg_send![m, autorelease];
        m
    }

    unsafe fn item(&self, menu: Id, title: &str, symbol: Option<&str>, act: Option<&str>, key: &str) -> Id {
        let it: Id = msg_send![class!(NSMenuItem), alloc];
        let it: Id = msg_send![it, initWithTitle: ns_string(title) action: sel!(act:) keyEquivalent: ns_string(key)];
        let _: () = msg_send![it, autorelease];
        let _: () = msg_send![it, setTarget: self.target];
        match act {
            Some(a) => {
                let _: () = msg_send![it, setRepresentedObject: ns_string(a)];
            }
            None => {
                let _: () = msg_send![it, setEnabled: false];
            }
        }
        if let Some(s) = symbol {
            let image: Id = msg_send![class!(NSImage), imageWithSystemSymbolName: ns_string(s) accessibilityDescription: NIL];
            let _: () = msg_send![it, setImage: image];
        }
        let _: () = msg_send![menu, addItem: it];
        it
    }

    // A row that opens a submenu, and the submenu.
    unsafe fn parent(&self, menu: Id, title: &str, symbol: &str) -> Id {
        let it = self.item(menu, title, Some(symbol), Some("none"), "");
        let _: () = msg_send![it, setAction: std::ptr::null::<Sel>()];
        let sub = self.menu();
        let _: () = msg_send![it, setSubmenu: sub];
        sub
    }

    unsafe fn separator(&self, menu: Id) {
        let s: Id = msg_send![class!(NSMenuItem), separatorItem];
        let _: () = msg_send![menu, addItem: s];
    }

    unsafe fn header(&self, menu: Id, title: &str) {
        let h: Id = msg_send![class!(NSMenuItem), sectionHeaderWithTitle: ns_string(title)];
        let _: () = msg_send![menu, addItem: h];
    }

    unsafe fn container_actions(&self, menu: Id, c: &data::Container) {
        if c.running() {
            self.item(menu, "Open in Browser", Some("safari"), Some(&format!("browser:{}", c.domain())), "");
            self.item(menu, "Open Terminal", Some("terminal"), Some(&format!("cterm:{}", c.id)), "");
            self.separator(menu);
            self.item(menu, "Restart", Some("arrow.clockwise"), Some(&format!("crestart:{}", c.id)), "");
            self.item(menu, "Stop", Some("stop.fill"), Some(&format!("cstop:{}", c.id)), "");
        } else {
            self.item(menu, "Start", Some("play.fill"), Some(&format!("cstart:{}", c.id)), "");
        }
    }

    // Compose projects and loose containers, in one list with the same order as the app.
    unsafe fn containers(&self, menu: Id, list: &[data::Container]) {
        enum Row<'a> {
            Project(String, Vec<&'a data::Container>),
            One(&'a data::Container),
        }
        let mut projects: Vec<String> = list.iter().filter_map(|c| c.project.clone()).collect();
        projects.sort();
        projects.dedup();
        let mut rows: Vec<Row> = projects.into_iter().map(|p| { let m = list.iter().filter(|c| c.project.as_ref() == Some(&p)).collect(); Row::Project(p, m) }).collect();
        rows.extend(list.iter().filter(|c| c.project.is_none()).map(Row::One));
        let mut into = menu;
        for (i, row) in rows.iter().enumerate() {
            if i == MAX_ROWS {
                into = self.parent(menu, "…", "ellipsis");
            }
            match row {
                Row::Project(name, members) => {
                    let sub = self.parent(into, name, "square.stack.3d.up.fill");
                    let on: Vec<&&data::Container> = members.iter().filter(|c| c.running()).collect();
                    for c in members {
                        let s = self.parent(sub, c.label(), if c.running() { "circle.fill" } else { "circle" });
                        self.container_actions(s, c);
                    }
                    let verb = if on.is_empty() { "cstart" } else { "cstop" };
                    let ids: Vec<&str> = members.iter().map(|c| c.id.as_str()).collect();
                    self.separator(sub);
                    self.item(sub, if on.is_empty() { "Start All" } else { "Stop All" }, Some(if on.is_empty() { "play.fill" } else { "stop.fill" }), Some(&format!("{verb}:{}", ids.join(","))), "");
                }
                Row::One(c) => {
                    let sub = self.parent(into, &c.name, if c.running() { "shippingbox.fill" } else { "shippingbox" });
                    self.container_actions(sub, c);
                }
            }
        }
    }

    unsafe fn machines(&self, menu: Id, list: &[data::Machine]) {
        let mut into = menu;
        for (i, m) in list.iter().enumerate() {
            if i == MAX_ROWS {
                into = self.parent(menu, "…", "ellipsis");
            }
            let sub = self.parent(into, &m.name, "desktopcomputer");
            if m.running() {
                self.item(sub, "Open Shell", Some("terminal"), Some(&format!("mshell:{}", m.name)), "");
                self.separator(sub);
                self.item(sub, "Stop", Some("stop.fill"), Some(&format!("mstop:{}", m.name)), "");
            } else {
                self.item(sub, "Start", Some("play.fill"), Some(&format!("mstart:{}", m.name)), "");
            }
        }
    }
}

#[derive(PartialEq, Default)]
struct State {
    running: bool,
    asleep: bool,
    /// As shown, so the menu isn't rebuilt for every byte.
    memory: Option<String>,
    containers: Vec<data::Container>,
    machines: Vec<data::Machine>,
}

unsafe fn build(status: Id, target: Id, s: &State) {
    let b = Builder { target };
    let pool: Id = msg_send![class!(NSAutoreleasePool), new];
    let m = b.menu();
    let _: () = msg_send![m, setDelegate: target];
    b.item(m, &format!("Open {}", crate::channel::name()), Some("macwindow"), Some("open"), "n");
    if !s.containers.is_empty() {
        b.separator(m);
        b.header(m, "Containers");
        b.containers(m, &s.containers);
    }
    if !s.machines.is_empty() {
        b.separator(m);
        b.header(m, "Machines");
        b.machines(m, &s.machines);
    }
    b.separator(m);
    match &s.memory {
        _ if s.asleep => {
            b.item(m, "Asleep · starts when needed", Some("moon.zzz"), None, "");
        }
        Some(mem) => {
            b.item(m, &format!("Running · {mem}"), Some("memorychip"), None, "");
        }
        None if !s.running => {
            b.item(m, "Stopped", Some("moon.zzz"), None, "");
        }
        None => {}
    }
    if s.running {
        b.item(m, &format!("Stop {}", crate::channel::name()), Some("stop.fill"), Some("stop"), "");
    } else {
        b.item(m, &format!("Start {}", crate::channel::name()), Some("play.fill"), Some("start"), "");
    }
    b.separator(m);
    b.item(m, "Settings…", Some("gearshape"), Some("settings"), ",");
    b.item(m, "Quit", Some("xmark"), Some("quit"), "q");
    let _: () = msg_send![status, setMenu: m];
    let _: () = msg_send![pool, drain];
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

pub fn install(cx: &mut App) {
    let (tx, mut rx) = unbounded::<String>();
    let _ = CLICKS.set(tx);
    let (status, t);
    unsafe {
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
        t = target();
        build(item, t, &State::default());
        status = item as usize;
    }
    let target_ptr = t as usize;

    cx.spawn(async move |cx: &mut AsyncApp| {
        while let Some(click) = rx.next().await {
            let (verb, arg) = click.split_once(':').unwrap_or((click.as_str(), ""));
            match verb {
                "open" => {
                    let _ = cx.update(|cx| {
                        open_window(cx);
                        cx.activate(true);
                    });
                }
                "settings" => {
                    let _ = cx.update(|cx| {
                        crate::open_settings(cx);
                        cx.activate(true);
                    });
                }
                "quit" => {
                    let _ = cx.update(|cx| cx.quit());
                }
                _ => {
                    let (v, a) = (verb.to_string(), arg.to_string());
                    cx.background_spawn(async move { run(&v, &a) }).detach();
                }
            }
        }
    })
    .detach();

    cx.spawn(async move |cx: &mut AsyncApp| {
        let mut shown = State::default();
        let mut stale = true;
        loop {
            let state = cx
                .background_spawn(async move {
                    let Some(now) = data::overview() else { return State::default() };
                    State {
                        running: true,
                        asleep: now.asleep,
                        memory: now.vm_pid.and_then(data::footprint).map(data::fmt_bytes),
                        containers: data::containers(),
                        machines: now.machines.unwrap_or_default(),
                    }
                })
                .await;
            if state != shown {
                shown = state;
                stale = true;
            }
            // Rows mustn't change under the pointer, so a change waits until the menu is closed.
            if stale && !MENU_OPEN.load(Ordering::SeqCst) {
                let _ = cx.update(|_| unsafe { build(status as Id, target_ptr as Id, &shown) });
                stale = false;
            }
            cx.background_executor().timer(REFRESH).await;
        }
    })
    .detach();
}
