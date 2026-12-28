//! Firdock patch: answers VoiceOver and other assistive tools for what's in the view, from the tree of the last
//! frame. Each node they've come across has one `GPUIAccessElement`, which only knows its view and its number, and
//! stays the same as long as the node does, because that's how the tools recognise it.

use super::{BoolExt, NSRange, NSStringExt, ns_string, window::get_window_state};
use crate::{
    AccessNode, AccessRequest, AccessRole, AccessTree, Bounds, ForegroundExecutor, Pixels, Point,
    RequestFrameOptions, SharedString, point, px, set_accessibility_wanted,
};
use cocoa::{
    base::{id, nil},
    foundation::{NSArray, NSDictionary, NSPoint, NSRect, NSSize},
};
use collections::FxHashMap;
use objc::{
    class,
    declare::ClassDecl,
    msg_send,
    runtime::{BOOL, Class, NO, Object, Sel, YES},
    sel, sel_impl,
};
use smol::Timer;
use std::{
    cell::{Cell, RefCell},
    ffi::c_void,
    ops::Range,
    ptr,
    rc::Rc,
    time::{Duration, Instant},
};

const STORE_IVAR: &str = "accessStore";
const VIEW_IVAR: &str = "accessView";
const NODE_IVAR: &str = "accessNode";
/// Without VoiceOver, a tool that hasn't asked for this long has gone, and nothing is collected for it any more.
const GONE_AFTER: Duration = Duration::from_secs(60);
/// Moving the focus is said at once, and would cut off what's said right before. And who types or goes through a
/// list quickly only wants to hear where that ends.
const SETTLED: Duration = Duration::from_millis(300);

static mut ELEMENT_CLASS: *const Class = ptr::null();

#[link(name = "AppKit", kind = "framework")]
unsafe extern "C" {
    static NSAccessibilityFocusedUIElementChangedNotification: id;
    static NSAccessibilityValueChangedNotification: id;
    static NSAccessibilityTitleChangedNotification: id;
    static NSAccessibilitySelectedTextChangedNotification: id;
    static NSAccessibilitySelectedChildrenChangedNotification: id;
    static NSAccessibilityLayoutChangedNotification: id;
    static NSAccessibilityUIElementDestroyedNotification: id;
    static NSAccessibilityAnnouncementRequestedNotification: id;
    static NSAccessibilityAnnouncementKey: id;
    static NSAccessibilityPriorityKey: id;
    fn NSAccessibilityPostNotification(element: id, notification: id);
    fn NSAccessibilityPostNotificationWithUserInfo(element: id, notification: id, info: id);
    fn NSAccessibilityRoleDescription(role: id, subrole: id) -> id;
    fn NSAccessibilityActionDescription(action: id) -> id;
    fn NSAccessibilityUnignoredAncestor(element: id) -> id;
}

/// What was announced and what changed, for tests.
#[cfg(feature = "drive")]
pub static ACCESS_NEWS: parking_lot::Mutex<Vec<String>> = parking_lot::Mutex::new(Vec::new());

struct Store {
    tree: Rc<AccessTree>,
    elements: FxHashMap<u64, id>,
    asked: Cell<Instant>,
    callback: Option<Box<dyn FnMut(AccessRequest)>>,
}

pub(super) unsafe fn build_element_class() {
    unsafe {
        let mut decl = ClassDecl::new("GPUIAccessElement", class!(NSAccessibilityElement)).unwrap();
        decl.add_ivar::<id>(VIEW_IVAR);
        decl.add_ivar::<u64>(NODE_IVAR);
        decl.add_method(sel!(isAccessibilityElement), yes as extern "C" fn(&Object, Sel) -> BOOL);
        decl.add_method(sel!(isAccessibilitySelectorAllowed:), is_allowed as extern "C" fn(&Object, Sel, Sel) -> BOOL);
        decl.add_method(sel!(accessibilityRole), role as extern "C" fn(&Object, Sel) -> id);
        decl.add_method(sel!(accessibilitySubrole), subrole as extern "C" fn(&Object, Sel) -> id);
        decl.add_method(sel!(accessibilityRoleDescription), role_description as extern "C" fn(&Object, Sel) -> id);
        decl.add_method(sel!(accessibilityLabel), label as extern "C" fn(&Object, Sel) -> id);
        decl.add_method(sel!(accessibilityHelp), help as extern "C" fn(&Object, Sel) -> id);
        decl.add_method(sel!(accessibilityPlaceholderValue), placeholder as extern "C" fn(&Object, Sel) -> id);
        decl.add_method(sel!(accessibilityValue), value as extern "C" fn(&Object, Sel) -> id);
        decl.add_method(sel!(setAccessibilityValue:), set_value as extern "C" fn(&Object, Sel, id));
        decl.add_method(sel!(accessibilityValueDescription), value_description as extern "C" fn(&Object, Sel) -> id);
        decl.add_method(sel!(accessibilityMinValue), least as extern "C" fn(&Object, Sel) -> id);
        decl.add_method(sel!(accessibilityMaxValue), most as extern "C" fn(&Object, Sel) -> id);
        decl.add_method(sel!(accessibilityParent), parent as extern "C" fn(&Object, Sel) -> id);
        decl.add_method(sel!(accessibilityChildren), children as extern "C" fn(&Object, Sel) -> id);
        decl.add_method(sel!(accessibilitySelectedChildren), selected_children as extern "C" fn(&Object, Sel) -> id);
        decl.add_method(sel!(accessibilityTabs), children as extern "C" fn(&Object, Sel) -> id);
        decl.add_method(sel!(accessibilityWindow), window as extern "C" fn(&Object, Sel) -> id);
        decl.add_method(sel!(accessibilityTopLevelUIElement), window as extern "C" fn(&Object, Sel) -> id);
        decl.add_method(sel!(accessibilityFrame), frame as extern "C" fn(&Object, Sel) -> NSRect);
        decl.add_method(sel!(isAccessibilityEnabled), is_enabled as extern "C" fn(&Object, Sel) -> BOOL);
        decl.add_method(sel!(isAccessibilitySelected), is_selected as extern "C" fn(&Object, Sel) -> BOOL);
        decl.add_method(sel!(isAccessibilityExpanded), is_expanded as extern "C" fn(&Object, Sel) -> BOOL);
        decl.add_method(sel!(isAccessibilityModal), is_modal as extern "C" fn(&Object, Sel) -> BOOL);
        decl.add_method(sel!(isAccessibilityFocused), is_focused as extern "C" fn(&Object, Sel) -> BOOL);
        decl.add_method(sel!(setAccessibilityFocused:), set_focused as extern "C" fn(&Object, Sel, BOOL));
        decl.add_method(sel!(accessibilityPerformPress), press as extern "C" fn(&Object, Sel) -> BOOL);
        decl.add_method(sel!(accessibilityPerformIncrement), more as extern "C" fn(&Object, Sel) -> BOOL);
        decl.add_method(sel!(accessibilityPerformDecrement), less as extern "C" fn(&Object, Sel) -> BOOL);
        decl.add_method(sel!(accessibilityPerformShowMenu), show_menu as extern "C" fn(&Object, Sel) -> BOOL);
        decl.add_method(sel!(accessibilityCustomActions), custom_actions as extern "C" fn(&Object, Sel) -> id);
        decl.add_method(sel!(accessibilityActionNames), action_names as extern "C" fn(&Object, Sel) -> id);
        decl.add_method(sel!(accessibilityActionDescription:), action_description as extern "C" fn(&Object, Sel, id) -> id);
        decl.add_method(sel!(accessibilityPerformAction:), perform_action as extern "C" fn(&Object, Sel, id));
        decl.add_method(sel!(accessibilityNumberOfCharacters), number_of_characters as extern "C" fn(&Object, Sel) -> isize);
        decl.add_method(sel!(accessibilitySelectedText), selected_text as extern "C" fn(&Object, Sel) -> id);
        decl.add_method(sel!(accessibilitySelectedTextRange), selected_range as extern "C" fn(&Object, Sel) -> NSRange);
        decl.add_method(sel!(accessibilityVisibleCharacterRange), visible_range as extern "C" fn(&Object, Sel) -> NSRange);
        decl.add_method(sel!(accessibilityInsertionPointLineNumber), insertion_line as extern "C" fn(&Object, Sel) -> isize);
        decl.add_method(sel!(accessibilityStringForRange:), string_for_range as extern "C" fn(&Object, Sel, NSRange) -> id);
        decl.add_method(sel!(accessibilityRangeForLine:), range_for_line as extern "C" fn(&Object, Sel, isize) -> NSRange);
        decl.add_method(sel!(accessibilityLineForIndex:), line_for_index as extern "C" fn(&Object, Sel, isize) -> isize);
        decl.add_method(sel!(accessibilityFrameForRange:), frame_for_range as extern "C" fn(&Object, Sel, NSRange) -> NSRect);
        ELEMENT_CLASS = decl.register();
    }
}

pub(super) unsafe fn add_view_methods(decl: &mut ClassDecl) {
    unsafe {
        decl.add_ivar::<*mut c_void>(STORE_IVAR);
        decl.add_method(sel!(accessibilityChildren), view_children as extern "C" fn(&Object, Sel) -> id);
        decl.add_method(sel!(accessibilityHitTest:), view_hit_test as extern "C" fn(&Object, Sel, NSPoint) -> id);
        decl.add_method(sel!(accessibilityFocusedUIElement), view_focused as extern "C" fn(&Object, Sel) -> id);
    }
}

pub(super) unsafe fn give_store(view: id) {
    let store = Store { tree: Default::default(), elements: Default::default(), asked: Cell::new(Instant::now()), callback: None };
    unsafe { (*view).set_ivar(STORE_IVAR, Box::into_raw(Box::new(RefCell::new(store))) as *mut c_void) };
}

/// The view goes away. A tool may hold on to its elements, which know nothing any more.
pub(super) unsafe fn drop_store(view: &Object) {
    unsafe {
        let raw = *view.get_ivar::<*mut c_void>(STORE_IVAR) as *mut RefCell<Store>;
        if !raw.is_null() {
            for (_, element) in Box::from_raw(raw).borrow_mut().elements.drain() {
                retire(element);
            }
        }
    }
}

pub(super) fn on_request(view: &Object, callback: Box<dyn FnMut(AccessRequest)>) {
    if let Some(store) = store(view) {
        store.borrow_mut().callback = Some(callback);
    }
}

fn store(view: &Object) -> Option<&RefCell<Store>> {
    unsafe { (*view.get_ivar::<*mut c_void>(STORE_IVAR) as *const RefCell<Store>).as_ref() }
}

/// Whether VoiceOver is on. A test run can't turn it on, and pretends as soon as something has asked.
pub fn voice_over_runs() -> bool {
    if cfg!(feature = "drive") { crate::accessibility_wanted() } else { is_voice_over_on() }
}

fn is_voice_over_on() -> bool {
    unsafe {
        let workspace: id = msg_send![class!(NSWorkspace), sharedWorkspace];
        let on: BOOL = msg_send![workspace, isVoiceOverEnabled];
        on == YES
    }
}

unsafe fn retire(element: id) {
    unsafe {
        (*element).set_ivar(VIEW_IVAR, nil);
        NSAccessibilityPostNotification(element, NSAccessibilityUIElementDestroyedNotification);
        let _: () = msg_send![element, release];
    }
}

enum News {
    Layout,
    Focus,
    /// What has the focus is called something else now.
    Name(u64),
    Value(u64),
    Selection(u64),
    Picked(u64),
    Said(SharedString),
}

/// Takes the tree of a new frame, and tells the tools what's different in it.
pub(super) fn update(view: id, tree: Rc<AccessTree>, executor: &ForegroundExecutor) {
    let Some(store) = store(unsafe { &*view }) else { return };
    if store.borrow().asked.get().elapsed() > GONE_AFTER && !is_voice_over_on() {
        set_accessibility_wanted(false);
        let gone = {
            let mut store = store.borrow_mut();
            store.tree = Default::default();
            std::mem::take(&mut store.elements)
        };
        return gone.into_values().for_each(|e| unsafe { retire(e) });
    }
    let (old, told, gone) = {
        let mut store = store.borrow_mut();
        let old = std::mem::replace(&mut store.tree, tree.clone());
        let gone: Vec<u64> = store.elements.keys().copied().filter(|n| !tree.index.contains_key(n)).collect();
        let gone: Vec<id> = gone.iter().filter_map(|n| store.elements.remove(n)).collect();
        (old, store.elements.keys().copied().collect::<Vec<_>>(), gone)
    };
    let (news, said) = if old.nodes.is_empty() { Default::default() } else { (compare(&old, &tree, &told), to_say(&old, &tree)) };
    if news.is_empty() && said.is_empty() && gone.is_empty() {
        return;
    }
    // Not right here: the app is in the middle of a frame, and a tool may ask back at once.
    let view: id = unsafe { msg_send![view, retain] };
    executor
        .spawn(async move {
            unsafe {
                gone.into_iter().for_each(|e| retire(e));
                let moved = news.iter().any(|n| matches!(n, News::Focus));
                news.iter().for_each(|n| post(view, n, false));
                if !said.is_empty() && (moved || said.iter().any(|s| !s.2)) {
                    Timer::after(SETTLED).await;
                }
                for (node, text, urgent) in said {
                    let still = || self::store(&*view).is_some_and(|s| s.borrow().tree.still_says(node, &text));
                    if urgent || still() {
                        post(view, &News::Said(text), urgent);
                    }
                }
                let _: () = msg_send![view, release];
            }
        })
        .detach();
}

fn compare(old: &AccessTree, new: &AccessTree, told: &[u64]) -> Vec<News> {
    let mut news = Vec::new();
    if old.index.len() != new.index.len() || new.index.keys().any(|n| !old.index.contains_key(n)) {
        news.push(News::Layout);
    }
    let named = |t: &AccessTree| t.focus.map(|at| (t.nodes[at].id, t.nodes[at].access.label.clone()));
    if old.focus_of() != new.focus_of() {
        news.push(News::Focus);
    } else if let Some((node, _)) = named(new).filter(|n| named(old).as_ref() != Some(n)) {
        news.push(News::Name(node));
    }
    for n in told {
        let (Some(a), Some(b)) = (old.node(*n), new.node(*n)) else { continue };
        if b.access.role == AccessRole::Text {
            continue;
        }
        // Which one of its group is on is the value of a tab.
        let on = |n: &AccessNode| n.access.selected.filter(|_| matches!(n.access.role, AccessRole::Tab | AccessRole::Radio));
        if (a.access.checked, on(a), a.access.number, &a.access.value) != (b.access.checked, on(b), b.access.number, &b.access.value) {
            news.push(News::Value(*n));
        }
        if a.access.selection != b.access.selection {
            news.push(News::Selection(*n));
        }
        let picked = |t: &AccessTree, node: &AccessNode| -> Vec<u64> { node.children.iter().map(|c| &t.nodes[*c]).filter(|c| c.access.selected == Some(true)).map(|c| c.id).collect() };
        if b.access.role == AccessRole::List && picked(old, a) != picked(new, b) {
            news.push(News::Picked(*n));
        }
    }
    news
}

/// What to say out loud: a dialog that has opened, and texts that weren't there before.
fn to_say(old: &AccessTree, new: &AccessTree) -> Vec<(u64, SharedString, bool)> {
    // One dialog may take the place of another.
    let dialog = |t: &AccessTree| t.dialog.map(|at| (t.nodes[at].id, t.nodes[at].access.label.clone()));
    let opened = new.dialog.filter(|_| dialog(old) != dialog(new)).map(|at| (new.nodes[at].id, new.words_in(at), true));
    let fresh = new.said.iter().filter(|(n, text, _)| !old.said.iter().any(|(o, t, _)| o == n && t == text)).cloned();
    // The row of a container that has stopped, for one.
    let renamed = new.index.values().map(|at| &new.nodes[*at]).filter(|n| n.access.says_changes && old.node(n.id).is_some_and(|o| o.access.says_changes && o.access.label != n.access.label));
    let renamed = renamed.map(|n| (n.id, n.access.label.clone().unwrap_or_default(), false));
    let mut all: Vec<(u64, SharedString, bool)> = Vec::new();
    for s in opened.into_iter().chain(fresh).chain(renamed) {
        if !all.iter().any(|(_, text, _)| *text == s.1) {
            all.push(s);
        }
    }
    all
}

unsafe fn post(view: id, news: &News, urgent: bool) {
    unsafe {
        // It may have been closed meanwhile.
        let window: id = msg_send![view, window];
        if window == nil {
            return;
        }
        #[cfg(feature = "drive")]
        note(view, news, urgent);
        let element = |n: &u64| element(&*view, *n);
        match news {
            News::Layout => NSAccessibilityPostNotification(NSAccessibilityUnignoredAncestor(view), NSAccessibilityLayoutChangedNotification),
            News::Focus => NSAccessibilityPostNotification(focused(&*view), NSAccessibilityFocusedUIElementChangedNotification),
            News::Name(n) => NSAccessibilityPostNotification(element(n), NSAccessibilityTitleChangedNotification),
            News::Value(n) => NSAccessibilityPostNotification(element(n), NSAccessibilityValueChangedNotification),
            News::Selection(n) => NSAccessibilityPostNotification(element(n), NSAccessibilitySelectedTextChangedNotification),
            News::Picked(n) => NSAccessibilityPostNotification(element(n), NSAccessibilitySelectedChildrenChangedNotification),
            News::Said(text) => {
                // NSAccessibilityPriorityHigh and NSAccessibilityPriorityMedium.
                let priority: id = msg_send![class!(NSNumber), numberWithInteger: if urgent { 90isize } else { 50 }];
                let objects = NSArray::arrayWithObjects(nil, &[ns_string(text), priority]);
                let keys = NSArray::arrayWithObjects(nil, &[NSAccessibilityAnnouncementKey, NSAccessibilityPriorityKey]);
                let info = NSDictionary::dictionaryWithObjects_forKeys_(nil, objects, keys);
                NSAccessibilityPostNotificationWithUserInfo(window, NSAccessibilityAnnouncementRequestedNotification, info);
            }
        }
    }
}

#[cfg(feature = "drive")]
fn note(view: id, news: &News, urgent: bool) {
    let Some(tree) = store(unsafe { &*view }).map(|s| s.borrow().tree.clone()) else { return };
    let name = |n: &u64| tree.node(*n).map_or(String::new(), |n| n.label().to_string());
    ACCESS_NEWS.lock().push(match news {
        News::Layout => return,
        News::Focus => format!("focus: {}", tree.focus.map_or("", |at| tree.nodes[at].label())),
        News::Name(n) => format!("name: {}", name(n)),
        News::Value(n) => format!("value: {}", name(n)),
        News::Selection(n) => format!("selection: {}", name(n)),
        News::Picked(n) => format!("picked in: {}", name(n)),
        News::Said(text) => format!("said{}: {text}", if urgent { " at once" } else { "" }),
    });
}

/// A tool asks about the view. The first time, that needs a frame to answer from. A window that's covered isn't
/// drawn, so it has to catch up.
fn ask(view: &Object) {
    let Some(store) = store(view) else { return };
    store.borrow().asked.set(Instant::now());
    let first = !set_accessibility_wanted(true);
    draw(view, first);
    if first && store.borrow().tree.nodes.is_empty() {
        // It's asked in the middle of something. Then it can only be right after that.
        let executor = unsafe { get_window_state(view) }.lock().executor.clone();
        let view: id = unsafe { msg_send![view, retain] };
        executor
            .spawn(async move {
                unsafe {
                    draw(&*view, true);
                    let _: () = msg_send![view, release];
                }
            })
            .detach();
    }
}

fn draw(view: &Object, all: bool) {
    let state = unsafe { get_window_state(view) };
    let callback = {
        let mut state = state.lock();
        if !all && state.is_drawing() { None } else { state.request_frame_callback.take() }
    };
    if let Some(mut callback) = callback {
        callback(RequestFrameOptions { force_render: all, ..Default::default() });
        state.lock().request_frame_callback = Some(callback);
    }
}

fn element(view: &Object, node: u64) -> id {
    let Some(store) = store(view) else { return nil };
    if let Some(element) = store.borrow().elements.get(&node) {
        return *element;
    }
    unsafe {
        let element: id = msg_send![ELEMENT_CLASS, alloc];
        let element: id = msg_send![element, init];
        (*element).set_ivar(VIEW_IVAR, view as *const Object as id);
        (*element).set_ivar(NODE_IVAR, node);
        store.borrow_mut().elements.insert(node, element);
        element
    }
}

fn elements(view: &Object, nodes: impl Iterator<Item = u64>) -> id {
    let all: Vec<id> = nodes.map(|n| element(view, n)).collect();
    unsafe { NSArray::arrayWithObjects(nil, &all) }
}

fn focused(view: &Object) -> id {
    let tree = store(view).map(|s| s.borrow().tree.clone()).unwrap_or_default();
    match tree.focus {
        Some(at) => element(view, tree.nodes[at].id),
        None => unsafe { NSAccessibilityUnignoredAncestor(view as *const Object as id) },
    }
}

extern "C" fn view_children(this: &Object, _: Sel) -> id {
    ask(this);
    let tree = store(this).map(|s| s.borrow().tree.clone()).unwrap_or_default();
    elements(this, tree.roots.iter().map(|at| tree.nodes[*at].id))
}

extern "C" fn view_focused(this: &Object, _: Sel) -> id {
    ask(this);
    focused(this)
}

extern "C" fn view_hit_test(this: &Object, _: Sel, place: NSPoint) -> id {
    ask(this);
    let tree = store(this).map(|s| s.borrow().tree.clone()).unwrap_or_default();
    match tree.at(from_screen(this, place)) {
        Some(at) => element(this, tree.nodes[at].id),
        None => unsafe { NSAccessibilityUnignoredAncestor(this as *const Object as id) },
    }
}

fn from_screen(view: &Object, place: NSPoint) -> Point<Pixels> {
    unsafe {
        let window: id = msg_send![view, window];
        let place: NSPoint = msg_send![window, convertPointFromScreen: place];
        let place: NSPoint = msg_send![view, convertPoint: place fromView: nil];
        let bounds: NSRect = msg_send![view, bounds];
        point(px(place.x as f32), px((bounds.size.height - place.y) as f32))
    }
}

fn to_screen(view: &Object, b: Bounds<Pixels>) -> NSRect {
    unsafe {
        let bounds: NSRect = msg_send![view, bounds];
        let rect = NSRect::new(
            NSPoint::new(b.left().into(), bounds.size.height - f64::from(b.bottom())),
            NSSize::new(b.size.width.into(), b.size.height.into()),
        );
        let rect: NSRect = msg_send![view, convertRect: rect toView: nil];
        let window: id = msg_send![view, window];
        msg_send![window, convertRectToScreen: rect]
    }
}

/// What a node says, unless it's gone.
fn with<R>(this: &Object, f: impl FnOnce(&AccessNode, &AccessTree, &Object) -> R) -> Option<R> {
    unsafe {
        let view = (*this.get_ivar::<id>(VIEW_IVAR)).as_ref()?;
        let tree = store(view)?.borrow().tree.clone();
        Some(f(tree.node(*this.get_ivar::<u64>(NODE_IVAR))?, &tree, view))
    }
}

fn string(text: &str) -> id {
    if text.is_empty() { nil } else { unsafe { ns_string(text) } }
}

fn number(n: f64) -> id {
    unsafe { msg_send![class!(NSNumber), numberWithDouble: n] }
}

fn names(role: AccessRole) -> (&'static str, &'static str) {
    match role {
        AccessRole::Button => ("AXButton", ""),
        AccessRole::Text => ("AXStaticText", ""),
        AccessRole::Tab => ("AXRadioButton", "AXTabButton"),
        AccessRole::TabGroup => ("AXTabGroup", ""),
        AccessRole::CheckBox => ("AXCheckBox", ""),
        AccessRole::Switch => ("AXCheckBox", "AXSwitch"),
        AccessRole::Radio => ("AXRadioButton", ""),
        AccessRole::RadioGroup => ("AXRadioGroup", ""),
        AccessRole::Slider => ("AXSlider", ""),
        AccessRole::Progress => ("AXProgressIndicator", ""),
        AccessRole::TextField => ("AXTextField", ""),
        AccessRole::SearchField => ("AXTextField", "AXSearchField"),
        AccessRole::TextArea => ("AXTextArea", ""),
        AccessRole::Menu => ("AXMenu", ""),
        AccessRole::MenuItem => ("AXMenuItem", ""),
        AccessRole::List => ("AXList", ""),
        AccessRole::Dialog => ("AXGroup", "AXDialog"),
        // Not a row of a table, which would need cells. VoiceOver can go into it, to its buttons.
        AccessRole::Row | AccessRole::Group | AccessRole::Naming | AccessRole::Status | AccessRole::Tick => ("AXGroup", ""),
    }
}

extern "C" fn yes(_: &Object, _: Sel) -> BOOL {
    YES
}

/// What there is to ask of a node, and to do with it.
extern "C" fn is_allowed(this: &Object, _: Sel, what: Sel) -> BOOL {
    with(this, |n, _, _| {
        let a = &n.access;
        if what == sel!(accessibilityPerformPress) {
            n.can_press()
        } else if what == sel!(accessibilityPerformShowMenu) {
            a.menu
        } else if what == sel!(accessibilityPerformIncrement) || what == sel!(accessibilityPerformDecrement) {
            a.adjust.is_some() && !a.disabled
        } else if what == sel!(setAccessibilityFocused:) {
            n.can_focus()
        } else if what == sel!(setAccessibilityValue:) {
            a.write.is_some()
        } else if what == sel!(isAccessibilitySelected) {
            a.selected.is_some()
        } else if what == sel!(isAccessibilityExpanded) {
            a.expanded.is_some()
        } else if what == sel!(accessibilityMinValue) || what == sel!(accessibilityMaxValue) || what == sel!(accessibilityValueDescription) {
            a.number.is_some()
        } else if what == sel!(accessibilityPlaceholderValue) {
            a.placeholder.is_some()
        } else if what == sel!(accessibilitySelectedChildren) {
            a.role == AccessRole::List
        } else if what == sel!(accessibilityTabs) {
            a.role == AccessRole::TabGroup
        } else if what == sel!(accessibilityCustomActions) {
            a.role == AccessRole::Row
        } else if what == sel!(accessibilityNumberOfCharacters)
            || what == sel!(accessibilitySelectedText)
            || what == sel!(accessibilitySelectedTextRange)
            || what == sel!(accessibilityVisibleCharacterRange)
            || what == sel!(accessibilityInsertionPointLineNumber)
            || what == sel!(accessibilityStringForRange:)
            || what == sel!(accessibilityRangeForLine:)
            || what == sel!(accessibilityLineForIndex:)
            || what == sel!(accessibilityFrameForRange:)
        {
            a.role.types()
        } else {
            [
                sel!(isAccessibilityElement),
                sel!(isAccessibilitySelectorAllowed:),
                sel!(accessibilityRole),
                sel!(accessibilitySubrole),
                sel!(accessibilityRoleDescription),
                sel!(accessibilityLabel),
                sel!(accessibilityHelp),
                sel!(accessibilityValue),
                sel!(accessibilityParent),
                sel!(accessibilityChildren),
                sel!(accessibilityWindow),
                sel!(accessibilityTopLevelUIElement),
                sel!(accessibilityFrame),
                sel!(isAccessibilityEnabled),
                sel!(isAccessibilityModal),
                sel!(isAccessibilityFocused),
            ]
            .contains(&what)
        }
    })
    .unwrap_or(false)
    .to_objc()
}

extern "C" fn role(this: &Object, _: Sel) -> id {
    string(with(this, |n, _, _| names(n.access.role).0).unwrap_or("AXUnknown"))
}

extern "C" fn subrole(this: &Object, _: Sel) -> id {
    string(with(this, |n, _, _| names(n.access.role).1).unwrap_or(""))
}

extern "C" fn role_description(this: &Object, _: Sel) -> id {
    with(this, |n, _, _| {
        if n.access.role == AccessRole::Row {
            return string("row");
        }
        let (role, subrole) = names(n.access.role);
        unsafe { NSAccessibilityRoleDescription(string(role), string(subrole)) }
    })
    .unwrap_or(nil)
}

extern "C" fn label(this: &Object, _: Sel) -> id {
    with(this, |n, _, _| string(n.label())).unwrap_or(nil)
}

extern "C" fn help(this: &Object, _: Sel) -> id {
    with(this, |n, _, _| string(n.access.help.as_ref().map_or("", |t| t))).unwrap_or(nil)
}

extern "C" fn placeholder(this: &Object, _: Sel) -> id {
    with(this, |n, _, _| string(n.access.placeholder.as_ref().map_or("", |t| t))).unwrap_or(nil)
}

extern "C" fn value(this: &Object, _: Sel) -> id {
    with(this, |n, _, _| {
        let a = &n.access;
        if a.role.types() {
            return unsafe { ns_string(n.value()) };
        }
        match (a.checked, a.number, a.role) {
            (Some(on), ..) => number(on.map_or(2., |on| on as u8 as f64)),
            (_, Some((at, ..)), _) => number(at),
            (.., AccessRole::Tab | AccessRole::Radio) => number((a.selected == Some(true)) as u8 as f64),
            _ => string(n.value()),
        }
    })
    .unwrap_or(nil)
}

extern "C" fn set_value(this: &Object, _: Sel, value: id) {
    let is_text: BOOL = unsafe { msg_send![value, isKindOfClass: class!(NSString)] };
    if is_text == YES {
        let text = unsafe { value.to_str() }.to_string();
        request(this, |n| n.access.write.is_some(), |n| AccessRequest::Write(n, text));
    }
}

extern "C" fn value_description(this: &Object, _: Sel) -> id {
    with(this, |n, _, _| string(n.value())).unwrap_or(nil)
}

extern "C" fn least(this: &Object, _: Sel) -> id {
    with(this, |n, _, _| n.access.number.map(|n| n.1)).flatten().map_or(nil, number)
}

extern "C" fn most(this: &Object, _: Sel) -> id {
    with(this, |n, _, _| n.access.number.map(|n| n.2)).flatten().map_or(nil, number)
}

extern "C" fn parent(this: &Object, _: Sel) -> id {
    with(this, |n, tree, view| match n.parent {
        Some(p) => element(view, tree.nodes[p].id),
        None => unsafe { NSAccessibilityUnignoredAncestor(view as *const Object as id) },
    })
    .unwrap_or(nil)
}

extern "C" fn children(this: &Object, _: Sel) -> id {
    with(this, |n, tree, view| elements(view, n.children.iter().map(|c| tree.nodes[*c].id))).unwrap_or(nil)
}

extern "C" fn selected_children(this: &Object, _: Sel) -> id {
    with(this, |n, tree, view| elements(view, n.children.iter().map(|c| &tree.nodes[*c]).filter(|c| c.access.selected == Some(true)).map(|c| c.id))).unwrap_or(nil)
}

extern "C" fn window(this: &Object, _: Sel) -> id {
    with(this, |_, _, view| unsafe { msg_send![view, window] }).unwrap_or(nil)
}

fn no_place() -> NSRect {
    NSRect::new(NSPoint::new(0., 0.), NSSize::new(0., 0.))
}

extern "C" fn frame(this: &Object, _: Sel) -> NSRect {
    with(this, |n, _, view| to_screen(view, if n.is_out_of_sight() { n.bounds } else { n.seen })).unwrap_or(no_place())
}

extern "C" fn is_enabled(this: &Object, _: Sel) -> BOOL {
    with(this, |n, _, _| !n.access.disabled).unwrap_or(false).to_objc()
}

extern "C" fn is_selected(this: &Object, _: Sel) -> BOOL {
    with(this, |n, _, _| n.access.selected == Some(true)).unwrap_or(false).to_objc()
}

extern "C" fn is_expanded(this: &Object, _: Sel) -> BOOL {
    with(this, |n, _, _| n.access.expanded == Some(true)).unwrap_or(false).to_objc()
}

extern "C" fn is_modal(this: &Object, _: Sel) -> BOOL {
    with(this, |n, _, _| n.access.role == AccessRole::Dialog).unwrap_or(false).to_objc()
}

extern "C" fn is_focused(this: &Object, _: Sel) -> BOOL {
    with(this, |n, tree, _| tree.focus.is_some_and(|at| tree.nodes[at].id == n.id)).unwrap_or(false).to_objc()
}

/// Has the app do something, right after answering: a tool waits for the answer, and what it does may take long.
fn request(this: &Object, can: impl FnOnce(&AccessNode) -> bool, make: impl FnOnce(u64) -> AccessRequest) -> BOOL {
    let Some((true, node, view)) = with(this, |n, _, view| (can(n), n.id, view as *const Object as id)) else { return NO };
    let request = make(node);
    unsafe {
        let executor = get_window_state(&*view).lock().executor.clone();
        let view: id = msg_send![view, retain];
        executor
            .spawn(async move {
                let callback = store(&*view).and_then(|s| s.borrow_mut().callback.take());
                if let Some(mut callback) = callback {
                    callback(request);
                    on_request(&*view, callback);
                }
                let _: () = msg_send![view, release];
            })
            .detach();
    }
    YES
}

extern "C" fn set_focused(this: &Object, _: Sel, on: BOOL) {
    if on == YES {
        request(this, |n| n.can_focus(), AccessRequest::Focus);
    }
}

extern "C" fn press(this: &Object, _: Sel) -> BOOL {
    request(this, |n| n.can_press(), AccessRequest::Press)
}

extern "C" fn more(this: &Object, _: Sel) -> BOOL {
    request(this, |n| n.access.adjust.is_some(), |n| AccessRequest::Adjust(n, true))
}

extern "C" fn less(this: &Object, _: Sel) -> BOOL {
    request(this, |n| n.access.adjust.is_some(), |n| AccessRequest::Adjust(n, false))
}

extern "C" fn show_menu(this: &Object, _: Sel) -> BOOL {
    request(this, |n| n.access.menu, AccessRequest::Menu)
}

/// The buttons in a row, so that they can be had without going into it.
extern "C" fn custom_actions(this: &Object, _: Sel) -> id {
    with(this, |n, tree, view| {
        let buttons = n.children.iter().map(|c| &tree.nodes[*c]).filter(|c| c.can_press() && !c.label().is_empty());
        let actions: Vec<id> = buttons
            .map(|c| unsafe {
                let action: id = msg_send![class!(NSAccessibilityCustomAction), alloc];
                let action: id = msg_send![action, initWithName: ns_string(c.label()) target: element(view, c.id) selector: sel!(accessibilityPerformPress)];
                msg_send![action, autorelease]
            })
            .collect();
        unsafe { NSArray::arrayWithObjects(nil, &actions) }
    })
    .unwrap_or(nil)
}

/// The actions by name, as tools know them. One of them has no method of its own: with it VoiceOver scrolls to what
/// it reads.
fn actions(node: &AccessNode) -> Vec<(&'static str, AccessRequest)> {
    let (id, a) = (node.id, &node.access);
    let mut all = Vec::new();
    if node.can_press() {
        all.push(("AXPress", AccessRequest::Press(id)));
    }
    if a.adjust.is_some() && !a.disabled {
        all.extend([("AXIncrement", AccessRequest::Adjust(id, true)), ("AXDecrement", AccessRequest::Adjust(id, false))]);
    }
    if a.menu {
        all.push(("AXShowMenu", AccessRequest::Menu(id)));
    }
    if node.can_scroll() {
        all.push(("AXScrollToVisible", AccessRequest::Reveal(id)));
    }
    all
}

extern "C" fn action_names(this: &Object, _: Sel) -> id {
    let names: Vec<id> = with(this, |n, _, _| actions(n)).unwrap_or_default().iter().map(|a| string(a.0)).collect();
    unsafe { NSArray::arrayWithObjects(nil, &names) }
}

extern "C" fn action_description(_: &Object, _: Sel, name: id) -> id {
    unsafe { NSAccessibilityActionDescription(name) }
}

extern "C" fn perform_action(this: &Object, _: Sel, name: id) {
    let name = unsafe { name.to_str() };
    if let Some((_, action)) = with(this, |n, _, _| actions(n)).unwrap_or_default().into_iter().find(|a| a.0 == name) {
        request(this, |_| true, |_| action);
    }
}

// Texts are counted in UTF-16, as everywhere in AppKit.
fn length(text: &str) -> usize {
    text.encode_utf16().count()
}

fn part(text: &str, range: Range<usize>) -> String {
    String::from_utf16_lossy(&text.encode_utf16().skip(range.start).take(range.len()).collect::<Vec<_>>())
}

/// Where each line begins and ends, with its line break.
fn lines(text: &str) -> Vec<Range<usize>> {
    let mut at = 0;
    text.split_inclusive('\n')
        .map(|l| {
            let from = at;
            at += length(l);
            from..at
        })
        .collect()
}

fn line_of(text: &str, index: usize) -> usize {
    lines(text).iter().rposition(|l| l.start <= index).unwrap_or(0)
}

fn with_text<R>(this: &Object, f: impl FnOnce(&str, Range<usize>) -> R) -> Option<R> {
    with(this, |n, _, _| {
        let text = n.value();
        let end = length(text);
        f(text, n.access.selection.clone().unwrap_or(end..end))
    })
}

extern "C" fn number_of_characters(this: &Object, _: Sel) -> isize {
    with_text(this, |t, _| length(t) as isize).unwrap_or(0)
}

extern "C" fn selected_text(this: &Object, _: Sel) -> id {
    with_text(this, |t, s| unsafe { ns_string(&part(t, s)) }).unwrap_or(nil)
}

extern "C" fn selected_range(this: &Object, _: Sel) -> NSRange {
    with_text(this, |_, s| s.into()).unwrap_or(NSRange::invalid())
}

extern "C" fn visible_range(this: &Object, _: Sel) -> NSRange {
    with_text(this, |t, _| (0..length(t)).into()).unwrap_or(NSRange::invalid())
}

extern "C" fn insertion_line(this: &Object, _: Sel) -> isize {
    with_text(this, |t, s| line_of(t, s.start) as isize).unwrap_or(0)
}

extern "C" fn string_for_range(this: &Object, _: Sel, range: NSRange) -> id {
    with_text(this, |t, _| range.to_range().map_or(nil, |r| unsafe { ns_string(&part(t, r)) })).unwrap_or(nil)
}

extern "C" fn range_for_line(this: &Object, _: Sel, line: isize) -> NSRange {
    with_text(this, |t, _| lines(t).get(line.max(0) as usize).cloned().map_or(NSRange::invalid(), Into::into)).unwrap_or(NSRange::invalid())
}

extern "C" fn line_for_index(this: &Object, _: Sel, index: isize) -> isize {
    with_text(this, |t, _| line_of(t, index.max(0) as usize) as isize).unwrap_or(0)
}

/// The lines a range is on, where they're told one by one, or else all of it.
extern "C" fn frame_for_range(this: &Object, _: Sel, range: NSRange) -> NSRect {
    with(this, |n, tree, view| {
        let text = n.value();
        let range = range.to_range().unwrap_or(0..0);
        let (first, last) = (line_of(text, range.start), line_of(text, range.end.saturating_sub(1).max(range.start)));
        let rows = n.children.get(first..=last).unwrap_or(&[]).iter().map(|c| tree.nodes[*c].bounds);
        to_screen(view, rows.reduce(|a, b| a.union(&b)).unwrap_or(n.bounds))
    })
    .unwrap_or(no_place())
}
