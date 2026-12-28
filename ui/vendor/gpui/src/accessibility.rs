//! Firdock patch: what VoiceOver and other assistive tools are told about a window. GPUI draws everything itself,
//! so macOS sees an empty view unless the view answers for what's on it.
//!
//! Whatever can be clicked is a button named by the words on it, without doing anything for that. An element says
//! more with `access`, which isn't even called while no tool has asked:
//!
//! ```ignore
//! div().id("wrap").access(|a| a.role(AccessRole::Switch).label("Wrap lines").checked(on)).on_click(…)
//! ```
//!
//! While a frame is painted, elements and texts note themselves in `Frame::access`, and afterwards that becomes a
//! tree of nodes. `platform/mac/accessibility.rs` answers macOS from the last tree.

use crate::{
    App, Bounds, ClickEvent, ClickListener, FocusHandle, GlobalElementId, Interactivity,
    KeyboardButton, KeyboardClickEvent, MouseButton, MouseDownEvent, MouseUpEvent, Pixels,
    PlatformInput, Point, SharedString, Window, point, px,
};
use collections::FxHashMap;
use std::{
    cell::RefCell,
    hash::{Hash, Hasher},
    ops::Range,
    rc::Rc,
    sync::atomic::{AtomicBool, Ordering},
};

static WANTED: AtomicBool = AtomicBool::new(false);

/// Whether an assistive tool has asked about a window lately. Until then nothing is collected.
pub fn accessibility_wanted() -> bool {
    WANTED.load(Ordering::Relaxed)
}

pub(crate) fn set_accessibility_wanted(wanted: bool) -> bool {
    WANTED.swap(wanted, Ordering::Relaxed)
}

/// What something is, for an assistive tool.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
#[allow(missing_docs)]
pub enum AccessRole {
    #[default]
    Button,
    Text,
    Tab,
    TabGroup,
    CheckBox,
    Switch,
    Radio,
    RadioGroup,
    Slider,
    Progress,
    TextField,
    SearchField,
    TextArea,
    Menu,
    MenuItem,
    List,
    /// Of a list. It's named by its words and may have buttons in it.
    Row,
    Group,
    /// Lies over the window until it's answered.
    Dialog,
    /// Isn't told itself, but its label names the control in it that has no name, and helps with the others.
    Naming,
    /// Isn't told itself either. Its words are for `said`.
    Status,
    /// The box of a check box: makes what it's in one.
    Tick,
}

impl AccessRole {
    /// Its words are its name, and aren't told once more.
    fn swallows(self) -> bool {
        use AccessRole::*;
        matches!(self, Button | Tab | CheckBox | Switch | Radio | Slider | Progress | MenuItem | Row)
    }

    pub(crate) fn types(self) -> bool {
        matches!(self, AccessRole::TextField | AccessRole::SearchField | AccessRole::TextArea)
    }

    /// Its name is mostly written right before it.
    fn follows_name(self) -> bool {
        self.types() || self == AccessRole::RadioGroup
    }

    /// The keyboard is on one of the things in it.
    fn passes_focus(self) -> bool {
        matches!(self, AccessRole::List | AccessRole::TabGroup | AccessRole::Menu)
    }
}

type Act = Rc<dyn Fn(&mut Window, &mut App)>;

/// What an element says about itself.
#[derive(Clone, Default)]
pub struct Access {
    pub(crate) role: AccessRole,
    pub(crate) label: Option<SharedString>,
    pub(crate) value: Option<SharedString>,
    pub(crate) placeholder: Option<SharedString>,
    pub(crate) help: Option<SharedString>,
    pub(crate) disabled: bool,
    pub(crate) selected: Option<bool>,
    pub(crate) current: bool,
    /// The inner `None`: only some of what it stands for.
    pub(crate) checked: Option<Option<bool>>,
    pub(crate) expanded: Option<bool>,
    /// Where it stands, the least and the most.
    pub(crate) number: Option<(f64, f64, f64)>,
    /// What's selected in the value, in UTF-16.
    pub(crate) selection: Option<Range<usize>>,
    /// Whether it's said when it shows up or changes, and whether that's urgent.
    pub(crate) said: Option<bool>,
    pub(crate) says_changes: bool,
    pub(crate) menu: bool,
    pub(crate) focus: Option<Act>,
    pub(crate) adjust: Option<Rc<dyn Fn(bool, &mut Window, &mut App)>>,
    pub(crate) write: Option<Rc<dyn Fn(&str, &mut Window, &mut App)>>,
}

#[allow(missing_docs)]
impl Access {
    pub fn role(mut self, role: AccessRole) -> Self {
        self.role = role;
        self
    }

    /// Its name, if that isn't what's written on it. What follows a tab is a shortcut, and isn't said.
    pub fn label(mut self, label: impl Into<SharedString>) -> Self {
        let label = label.into();
        self.label = Some(match label.split_once('\t') {
            Some((name, _)) => name.to_string().into(),
            None => label,
        });
        self
    }

    /// What's in a field, or in words where a slider stands.
    pub fn value(mut self, value: impl Into<SharedString>) -> Self {
        self.value = Some(value.into());
        self
    }

    pub fn placeholder(mut self, words: impl Into<SharedString>) -> Self {
        self.placeholder = Some(words.into());
        self
    }

    pub fn help(mut self, words: impl Into<SharedString>) -> Self {
        self.help = Some(words.into());
        self
    }

    pub fn disabled(mut self, disabled: bool) -> Self {
        self.disabled = disabled;
        self
    }

    /// Also makes it the one the keyboard is on, when its list has the focus.
    pub fn selected(mut self, selected: bool) -> Self {
        (self.selected, self.current) = (Some(selected), selected);
        self
    }

    /// The one the keyboard is on, where several can be selected.
    pub fn current(mut self, current: bool) -> Self {
        self.current = current;
        self
    }

    /// `None`: only some of what it stands for.
    pub fn checked(mut self, checked: impl Into<Option<bool>>) -> Self {
        self.checked = Some(checked.into());
        self
    }

    pub fn expanded(mut self, expanded: bool) -> Self {
        self.expanded = Some(expanded);
        self
    }

    pub fn number(mut self, value: f64, least: f64, most: f64) -> Self {
        self.number = Some((value, least, most));
        self
    }

    /// What's selected in the value, in UTF-16.
    pub fn selection(mut self, range: Range<usize>) -> Self {
        self.selection = Some(range);
        self
    }

    /// It's said out loud when it shows up and when its words change. If it's urgent, over what's being said.
    pub fn said(mut self, urgent: bool) -> Self {
        self.said = Some(urgent);
        self
    }

    /// Its new name is said when that changes, but not when it shows up.
    pub fn says_changes(mut self, on: bool) -> Self {
        self.says_changes = on;
        self
    }

    /// A right click on it opens a menu.
    pub fn menu(mut self) -> Self {
        self.menu = true;
        self
    }

    /// What it means to give it the keyboard, when that isn't its own focus handle.
    pub fn on_focus(mut self, f: impl Fn(&mut Window, &mut App) + 'static) -> Self {
        self.focus = Some(Rc::new(f));
        self
    }

    /// One step more, or less.
    pub fn on_adjust(mut self, f: impl Fn(bool, &mut Window, &mut App) + 'static) -> Self {
        self.adjust = Some(Rc::new(f));
        self
    }

    /// Another text for a field.
    pub fn on_write(mut self, f: impl Fn(&str, &mut Window, &mut App) + 'static) -> Self {
        self.write = Some(Rc::new(f));
        self
    }
}

/// What a tool wants done with a node.
#[derive(Clone, Debug)]
pub(crate) enum AccessRequest {
    Press(u64),
    Menu(u64),
    Focus(u64),
    Reveal(u64),
    Adjust(u64, bool),
    Write(u64, String),
}

/// Something that scrolls: how far it is, and its place.
pub(crate) type Scroller = Rc<(Rc<RefCell<Point<Pixels>>>, Bounds<Pixels>)>;

#[derive(Clone)]
pub(crate) enum AccessOp {
    Open(Box<AccessNode>),
    Text(Box<AccessNode>),
    Close,
    /// What follows lies over everything before.
    Modal,
}

#[derive(Clone, Default)]
pub(crate) struct AccessNode {
    pub id: u64,
    pub access: Access,
    pub bounds: Bounds<Pixels>,
    /// What isn't cut off of it.
    pub seen: Bounds<Pixels>,
    /// Nothing was said about it, but it can be clicked.
    plain: bool,
    clicks: Vec<ClickListener>,
    handle: Option<FocusHandle>,
    focused: bool,
    scroller: Option<Scroller>,
    /// The words right before a field, which are its name unless somebody knows better.
    before: Option<SharedString>,
    guessed: bool,
    pub parent: Option<usize>,
    pub children: Vec<usize>,
}

impl AccessNode {
    pub fn can_press(&self) -> bool {
        !self.access.disabled && (!self.clicks.is_empty() || self.access.role.types())
    }

    pub fn can_scroll(&self) -> bool {
        self.scroller.is_some()
    }

    pub fn can_focus(&self) -> bool {
        self.access.focus.is_some() || self.handle.as_ref().is_some_and(|h| h.tab_stop)
    }

    pub fn label(&self) -> &str {
        let unnamed = self.access.placeholder.as_ref().filter(|_| self.access.role.types());
        self.access.label.as_ref().or(unnamed).map_or("", |t| t)
    }

    pub fn value(&self) -> &str {
        self.access.value.as_ref().map_or("", |t| t)
    }

    pub fn is_out_of_sight(&self) -> bool {
        self.seen.size.width <= px(0.5) || self.seen.size.height <= px(0.5)
    }
}

#[derive(Default)]
pub(crate) struct AccessTree {
    pub nodes: Vec<AccessNode>,
    pub roots: Vec<usize>,
    /// The nodes that can be reached from the window, by what they're called.
    pub index: FxHashMap<u64, usize>,
    pub focus: Option<usize>,
    pub dialog: Option<usize>,
    /// Texts to say as they show up: where they are, what they say, and whether that's urgent.
    pub said: Vec<(u64, SharedString, bool)>,
}

/// Texts one after the other, with a pause between them that a voice makes too.
fn joined<'a>(texts: impl Iterator<Item = &'a str>, pause: &str) -> Option<SharedString> {
    let mut all = String::new();
    for text in texts.map(str::trim).filter(|t| !t.is_empty()) {
        if !all.is_empty() {
            all += if all.ends_with(['.', '?', '!', ':', '…']) { " " } else { pause };
        }
        all += text;
    }
    (!all.is_empty()).then(|| all.into())
}

impl AccessTree {
    pub fn new(ops: &[AccessOp]) -> Self {
        let mut tree = AccessTree::default();
        let mut open: Vec<usize> = Vec::new();
        let mut before: Option<SharedString> = None;
        // Two things of the same name in one place are told apart by which one came first.
        let mut twins: FxHashMap<u64, u64> = FxHashMap::default();
        for op in ops {
            match op {
                AccessOp::Open(node) | AccessOp::Text(node) => {
                    let mut node = (**node).clone();
                    let n = twins.entry(node.id).or_default();
                    *n += 1;
                    if *n > 1 {
                        node.id = hash(&(node.id, *n));
                    }
                    node.parent = open.last().copied();
                    let at = tree.nodes.len();
                    let is_text = matches!(op, AccessOp::Text(_));
                    if is_text {
                        before = node.access.value.clone();
                    } else if node.access.role.follows_name() {
                        node.before = before.take();
                    }
                    tree.children_of(node.parent).push(at);
                    tree.nodes.push(node);
                    if !is_text {
                        open.push(at);
                    }
                }
                AccessOp::Close => {
                    if let Some(at) = open.pop() {
                        tree.finish(at);
                        // The words on a button don't name the field after it.
                        if tree.nodes[at].access.role.swallows() && tree.nodes[at].access.label.is_some() {
                            before = None;
                        }
                    }
                }
                AccessOp::Modal => {
                    // Only what it's in stays.
                    tree.roots = open.first().copied().into_iter().collect();
                    for (i, at) in open.iter().enumerate() {
                        tree.nodes[*at].children = open.get(i + 1).copied().into_iter().collect();
                    }
                    before = None;
                }
            }
        }
        tree.roots = tree.in_reach(&tree.roots);
        for at in tree.roots.clone() {
            tree.reach(at);
        }
        tree.focus = tree.find_focus();
        tree
    }

    fn children_of(&mut self, parent: Option<usize>) -> &mut Vec<usize> {
        match parent {
            Some(p) => &mut self.nodes[p].children,
            None => &mut self.roots,
        }
    }

    /// Gives a node its name, now that everything in it is known, and leaves it out if it says nothing.
    fn finish(&mut self, at: usize) {
        let role = self.nodes[at].access.role;
        let parent = self.nodes[at].parent;
        if role == AccessRole::Tick {
            let checked = self.nodes[at].access.checked;
            self.children_of(parent).pop();
            if let Some(p) = parent.map(|p| &mut self.nodes[p].access) {
                (p.role, p.checked) = (AccessRole::CheckBox, checked);
            }
            return;
        }
        let children = self.nodes[at].children.clone();
        let (texts, mut others): (Vec<usize>, Vec<usize>) =
            children.iter().partition(|c| self.nodes[**c].access.role == AccessRole::Text);
        if role == AccessRole::Naming {
            let naming = &self.nodes[at].access;
            let (label, help) = (naming.label.clone(), naming.help.clone());
            for c in others {
                let node = &mut self.nodes[c];
                let named = node.access.label.take().filter(|_| !node.guessed || label.is_none());
                let more = if named.is_none() { help.clone() } else { label.clone() };
                node.access.label = named.or(label.clone());
                node.access.help = node.access.help.take().or(more);
            }
            return self.dissolve(at, children);
        }
        // The frame of a field only leads into it, and has other things in it that don't belong together.
        if self.nodes[at].plain && others.iter().any(|c| self.nodes[*c].access.role.types()) {
            return self.dissolve(at, children);
        }
        let texts: Vec<SharedString> = texts.iter().filter_map(|t| self.nodes[*t].access.value.clone()).collect();
        let first = if role == AccessRole::Dialog { self.first_words(at) } else { None };
        if role == AccessRole::Button {
            // A button says in words how far it is.
            others.retain(|c| self.nodes[*c].access.role != AccessRole::Progress);
        }
        let node = &mut self.nodes[at];
        if role == AccessRole::TextArea && node.access.value.is_none() {
            node.access.value = Some(texts.join("\n").into());
        }
        if node.access.label.is_none() {
            node.guessed = role.follows_name();
            node.access.label = match role {
                _ if role.follows_name() => node.before.take(),
                AccessRole::Dialog => first,
                _ if role.swallows() || node.access.said.is_some() => joined(texts.iter().map(|t| t.as_ref()), ", "),
                _ => None,
            };
        }
        if role.swallows() {
            node.children = others.clone();
        }
        if node.plain {
            if node.access.label.is_none() {
                return self.dissolve(at, others);
            }
            // Something to click with more to click in it.
            if !others.is_empty() && role == AccessRole::Button {
                node.access.role = AccessRole::Row;
            }
        }
        if let (Some(urgent), Some(label)) = (node.access.said, node.access.label.clone()) {
            let id = node.id;
            self.said.push((id, label, urgent));
        }
        if role == AccessRole::Status {
            self.dissolve(at, children);
        }
    }

    /// The first text in a node, which is the title of a dialog.
    fn first_words(&self, at: usize) -> Option<SharedString> {
        let node = &self.nodes[at];
        if node.access.role == AccessRole::Text {
            return node.access.value.clone();
        }
        node.children.iter().find_map(|c| self.first_words(*c))
    }

    /// Puts what's in a node into its place.
    fn dissolve(&mut self, at: usize, children: Vec<usize>) {
        let parent = self.nodes[at].parent;
        for c in &children {
            self.nodes[*c].parent = parent;
        }
        let siblings = self.children_of(parent);
        siblings.pop();
        siblings.extend(children);
    }

    /// Leaves out what's cut off and can't be scrolled into sight either.
    fn in_reach(&self, nodes: &[usize]) -> Vec<usize> {
        let can = |n: &AccessNode| !n.is_out_of_sight() || n.scroller.is_some() || !n.children.is_empty();
        nodes.iter().copied().filter(|n| can(&self.nodes[*n])).collect()
    }

    /// Notes a node that a tool can come to, and what's in it.
    fn reach(&mut self, at: usize) {
        let node = &self.nodes[at];
        self.index.insert(node.id, at);
        if node.access.role == AccessRole::Dialog {
            self.dialog = Some(at);
        }
        let children = self.in_reach(&node.children);
        for c in &children {
            self.reach(*c);
        }
        self.nodes[at].children = children;
    }

    fn find_focus(&self) -> Option<usize> {
        // Who opens a dialog without a field in it is in there too, though the keyboard has nothing to do yet.
        let at = self.index.values().copied().filter(|n| self.nodes[*n].focused).max().or(self.dialog)?;
        if !self.nodes[at].access.role.passes_focus() {
            return Some(at);
        }
        let mut below = vec![at];
        while let Some(n) = below.pop() {
            if n != at && self.nodes[n].access.current {
                return Some(n);
            }
            below.extend(self.nodes[n].children.iter().rev());
        }
        Some(at)
    }

    /// What has the keyboard. The list of another section is another one, though it's in the same place.
    pub fn focus_of(&self) -> Option<(u64, &str)> {
        let node = &self.nodes[self.focus?];
        Some((node.id, if node.access.role.passes_focus() { node.label() } else { "" }))
    }

    pub fn node(&self, id: u64) -> Option<&AccessNode> {
        self.index.get(&id).map(|at| &self.nodes[*at])
    }

    pub fn still_says(&self, node: u64, text: &SharedString) -> bool {
        self.said.iter().any(|(n, t, _)| *n == node && t == text) || self.node(node).is_some_and(|n| n.access.label.as_ref() == Some(text))
    }

    /// What's on top at a place.
    pub fn at(&self, place: Point<Pixels>) -> Option<usize> {
        self.index.values().copied().filter(|n| self.nodes[*n].seen.contains(&place)).max()
    }

    /// What a dialog says before there's something to do in it, for when it opens.
    pub fn words_in(&self, at: usize) -> SharedString {
        let mut all: Vec<&str> = vec![self.nodes[at].label()];
        let mut below: Vec<usize> = self.nodes[at].children.iter().rev().copied().collect();
        while let Some(n) = below.pop() {
            let node = &self.nodes[n];
            match node.access.role {
                AccessRole::Text => all.push(node.value()),
                AccessRole::Group => below.extend(node.children.iter().rev()),
                _ => {
                    // The name of the first field is said with the field.
                    if all.len() > 1 && all.last() == Some(&node.label()) {
                        all.pop();
                    }
                    break;
                }
            }
        }
        // The title is there as a text as well.
        all.dedup();
        joined(all.into_iter(), ". ").unwrap_or_default()
    }
}

fn hash(what: &impl Hash) -> u64 {
    let mut h = collections::FxHasher::default();
    what.hash(&mut h);
    h.finish()
}

impl Window {
    /// Notes an element and what it says about itself. Returns whether `close_access` has to follow.
    pub(crate) fn open_access(
        &mut self,
        element: &mut Interactivity,
        id: Option<&GlobalElementId>,
        bounds: Bounds<Pixels>,
    ) -> bool {
        if !accessibility_wanted() {
            return false;
        }
        let access = element.access.take();
        if access.is_none() && element.click_listeners.is_empty() {
            return false;
        }
        // Whatever is behind a menu or a dialog can't be clicked either.
        if access.as_ref().is_some_and(|a| matches!(a.role, AccessRole::Menu | AccessRole::Dialog)) {
            self.begin_access_modal();
        }
        // The card of a dialog only keeps clicks from what's behind it.
        let is_card = access.as_ref().is_some_and(|a| a.role == AccessRole::Dialog);
        let clicks = if is_card { Vec::new() } else { element.click_listeners.clone() };
        let node = AccessNode {
            id: id.map_or_else(|| hash(&(&self.element_id_stack, "nameless")), hash),
            plain: access.is_none(),
            access: access.map_or_else(Default::default, |a| *a),
            clicks,
            handle: element.tracked_focus_handle.clone(),
            focused: element.tracked_focus_handle.as_ref().is_some_and(|h| h.is_focused(self)),
            seen: self.seen(bounds),
            bounds,
            scroller: self.access_scrollers.last().cloned(),
            ..Default::default()
        };
        self.next_frame.access.push(AccessOp::Open(Box::new(node)));
        true
    }

    /// What's painted from now on lies over everything before, which can't be reached meanwhile.
    pub(crate) fn begin_access_modal(&mut self) {
        if accessibility_wanted() {
            self.next_frame.access.push(AccessOp::Modal);
        }
    }

    pub(crate) fn close_access(&mut self) {
        self.next_frame.access.push(AccessOp::Close);
    }

    /// Notes a text that's painted. `key` tells it from the others in its place, if it's not simply the n-th.
    pub fn note_access_text(&mut self, key: Option<u64>, text: &str, bounds: Bounds<Pixels>) {
        if !accessibility_wanted() || text.trim().is_empty() {
            return;
        }
        let node = AccessNode {
            id: hash(&(&self.element_id_stack, key, "text")),
            access: Access { role: AccessRole::Text, value: Some(text.to_string().into()), ..Default::default() },
            seen: self.seen(bounds),
            bounds,
            scroller: self.access_scrollers.last().cloned(),
            ..Default::default()
        };
        self.next_frame.access.push(AccessOp::Text(Box::new(node)));
    }

    fn seen(&self, bounds: Bounds<Pixels>) -> Bounds<Pixels> {
        let seen = bounds.intersect(&self.content_mask().bounds);
        Bounds::new(seen.origin, seen.size.max(&Default::default()))
    }

    /// Makes the tree of the frame that was just painted, and hands it to the platform.
    pub(crate) fn tell_access(&mut self) {
        if accessibility_wanted() {
            let tree = Rc::new(AccessTree::new(&self.rendered_frame.access));
            self.access_tree = Some(tree.clone());
            self.platform_window.update_access(tree);
        } else {
            self.access_tree = None;
        }
    }

    /// Does what an assistive tool asks for, as the mouse or the keyboard would.
    pub(crate) fn do_access(&mut self, request: AccessRequest, cx: &mut App) {
        let Some(tree) = self.access_tree.clone() else { return };
        let (AccessRequest::Press(id) | AccessRequest::Menu(id) | AccessRequest::Focus(id) | AccessRequest::Reveal(id) | AccessRequest::Adjust(id, _) | AccessRequest::Write(id, _)) = &request;
        let Some(node) = tree.node(*id) else { return };
        match request {
            AccessRequest::Press(_) if !node.can_press() => {}
            AccessRequest::Press(_) if node.clicks.is_empty() => self.give_focus(node, cx),
            AccessRequest::Press(_) => {
                let click = ClickEvent::Keyboard(KeyboardClickEvent { button: KeyboardButton::Enter, bounds: node.bounds });
                cx.propagate_event = true;
                self.default_prevented = false;
                for listener in &node.clicks {
                    listener(&click, self, cx);
                }
            }
            AccessRequest::Menu(_) => {
                let (position, button) = (node.seen.center(), MouseButton::Right);
                self.dispatch_event(PlatformInput::MouseDown(MouseDownEvent { button, position, click_count: 1, ..Default::default() }), cx);
                self.dispatch_event(PlatformInput::MouseUp(MouseUpEvent { button, position, click_count: 1, ..Default::default() }), cx);
            }
            AccessRequest::Focus(_) => {
                self.reveal(node);
                self.give_focus(node, cx);
            }
            AccessRequest::Reveal(_) => self.reveal(node),
            AccessRequest::Adjust(_, more) => {
                if let Some(adjust) = &node.access.adjust {
                    adjust(more, self, cx);
                }
            }
            AccessRequest::Write(_, text) => {
                if let Some(write) = &node.access.write {
                    write(&text, self, cx);
                }
            }
        }
    }

    fn give_focus(&mut self, node: &AccessNode, cx: &mut App) {
        if let Some(focus) = &node.access.focus {
            focus(self, cx);
        } else if let Some(handle) = &node.handle {
            self.focus(handle);
            self.set_focus_visible(true);
        }
    }

    /// Scrolls just as far as it takes to see it.
    fn reveal(&mut self, node: &AccessNode) {
        let Some((offset, view)) = node.scroller.as_deref() else { return };
        let way = |from: Pixels, to: Pixels, start: Pixels, end: Pixels| {
            if from < start || to - from > end - start { start - from } else { (end - to).min(px(0.)) }
        };
        let by = point(
            way(node.bounds.left(), node.bounds.right(), view.left(), view.right()),
            way(node.bounds.top(), node.bounds.bottom(), view.top(), view.bottom()),
        );
        if by != Point::default() {
            let mut offset = offset.borrow_mut();
            // Where it can't go that far, the next frame puts it right.
            *offset = *offset + by;
            drop(offset);
            self.refresh();
        }
    }
}
