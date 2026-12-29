//! What uses the CPU, the memory, the network and the disk right now, and a way to stop it.
use super::*;
use crate::menu::{At, Item};
use crate::usage::{self, fmt_cpu, fmt_rate, Line, Meter, Reading, Silence, Use, Who};

const ROW: f32 = 36.;
/// Between the number of one column and the graph of the next.
const APART: f32 = 12.;
/// Below this a graph next to a number says nothing.
const MIN_SPARK: f32 = 36.;
const MAX_SPARK: f32 = 140.;

#[derive(Clone, Copy, PartialEq, Default)]
pub(super) enum Column {
    Name,
    #[default]
    Cpu,
    Memory,
    Network,
    Disk,
}

impl Column {
    fn of(self, u: &Use) -> f32 {
        match self {
            Column::Name => 0.,
            Column::Cpu => u.cpu,
            Column::Memory => u.memory as f32,
            Column::Network => u.network(),
            Column::Disk => u.disk(),
        }
    }

    /// What a graph's top stands for at least, so that next to nothing looks like next to nothing.
    fn least(self) -> f32 {
        match self {
            Column::Cpu => 100.,
            Column::Memory => 256e6,
            _ => 1e6,
        }
    }

    fn word(self, u: &Use) -> String {
        match self {
            Column::Name => String::new(),
            Column::Cpu => fmt_cpu(u.cpu),
            Column::Memory => data::fmt_bytes(u.memory),
            Column::Network if u.net.is_none() => "–".into(),
            Column::Network => fmt_rate(u.network()),
            Column::Disk => fmt_rate(u.disk()),
        }
    }
}

#[derive(Default)]
pub(super) struct Activity {
    meter: Meter,
    silence: Option<Silence>,
    /// What's being measured: everything, or one container or machine. Each time gets a number of its own.
    watched: Option<Option<String>>,
    turn: u64,
    /// The numbers have been drawn since they last changed.
    drawn: bool,
    sort: Column,
    upwards: bool,
    /// Where each row was, for as long as the pointer is over them: they mustn't move away under it.
    places: HashMap<Who, usize>,
    pointed: bool,
    /// The graph under the pointer, and how far along.
    hover: Option<(SharedString, f32)>,
    /// The table as it was last drawn, and the row the arrows are on.
    entries: Vec<Entry>,
    pub(super) picked: Option<Row>,
}

/// A row of the table.
#[derive(Clone)]
struct Entry {
    who: Who,
    name: String,
    note: String,
    inside: bool,
}

impl Entry {
    /// The same in the other lists. Docker and Linux themselves aren't in any.
    fn row(&self) -> Option<Row> {
        match &self.who {
            Who::Container(id) => Some(Row::Container(id.clone(), self.inside)),
            Who::Project(name) => Some(Row::Project(name.clone())),
            Who::Machine(name) => Some(Row::Machine(name.clone())),
            _ => None,
        }
    }
}

impl Activity {
    /// The rows the arrows go through.
    pub(super) fn rows(&self) -> Vec<Row> {
        self.entries.iter().filter_map(Entry::row).collect()
    }
}

/// The last two minutes of one number, as places from 0 to 1. Each run of points is a line of its own, so
/// there's a gap where nothing was measured.
fn trace(line: Option<&Line>, now: Duration, column: Column, top: f32) -> Vec<Vec<(f32, f32)>> {
    let mut runs: Vec<Vec<(f32, f32)>> = Vec::new();
    let mut last = None;
    for (at, u) in line.into_iter().flat_map(|l| &l.points) {
        let age = now.saturating_sub(*at).as_secs_f32() / usage::SPAN.as_secs_f32();
        if age > 1. {
            continue;
        }
        if last.is_none_or(|l| *at - l > usage::EVERY * 3) {
            runs.push(Vec::new());
        }
        last = Some(*at);
        runs.last_mut().unwrap().push((1. - age, (column.of(u) / top).clamp(0., 1.)));
    }
    runs
}

/// A step for each measurement over a light area. It's made of rectangles, because GPUI's own paths take some
/// 70 MB for textures, and keep them for as long as the window is open.
fn paint(runs: &[Vec<(f32, f32)>], b: Bounds<Pixels>, window: &mut Window) {
    let hue = Hsla::from(accent());
    let (thick, usual) = (px(1.5), b.size.width * (usage::EVERY.as_secs_f32() / usage::SPAN.as_secs_f32()));
    for run in runs {
        let mut before: Option<Point<Pixels>> = None;
        for p in run {
            let at = spot(*p, b);
            let from = before.map_or(at.x - usual, |b| b.x).max(b.left());
            window.paint_quad(fill(Bounds::new(point(from, at.y), size(at.x - from, b.bottom() - at.y)), hue.opacity(0.16)));
            window.paint_quad(fill(Bounds::new(point(from, at.y - thick / 2.), size(at.x - from, thick)), hue));
            if let Some(last) = before {
                let (top, low) = (last.y.min(at.y), last.y.max(at.y));
                window.paint_quad(fill(Bounds::new(point(from - thick / 2., top - thick / 2.), size(thick, low - top + thick)), hue));
            }
            before = Some(at);
        }
    }
}

/// Where a point is drawn. Half a line's width stays free, or the top and the bottom would be cut off.
fn spot((x, y): (f32, f32), b: Bounds<Pixels>) -> Point<Pixels> {
    point(b.left() + b.size.width * x, b.bottom() - px(0.75) - (b.size.height - px(1.5)) * y)
}

fn spark(runs: Vec<Vec<(f32, f32)>>, width: f32) -> impl IntoElement {
    canvas(|_, _, _| (), move |b, _, window, _| paint(&runs, b, window)).flex_none().w(px(width)).h(px(18.))
}

impl Root {
    /// Keeps measuring everything, or only one container or machine, for as long as whatever calls this is
    /// drawn. Once it isn't, because something else is shown or the window is covered, nothing runs any more.
    /// The window has a change left to draw then, so this is called again as soon as it's back.
    pub(super) fn measure(&mut self, one: Option<&str>, cx: &mut Context<Self>) {
        let one = one.map(String::from);
        self.activity.drawn = true;
        if self.asleep || self.activity.watched.as_ref() == Some(&one) {
            return;
        }
        self.activity.watched = Some(one.clone());
        self.activity.turn += 1;
        let turn = self.activity.turn;
        cx.spawn(async move |this, cx| {
            let mut pause = usage::FIRST;
            loop {
                let asked = one.clone();
                let reading = cx.background_spawn(async move { usage::read(asked.as_deref()) }).await;
                if !this.update(cx, |t, cx| t.measured(turn, reading, cx)).unwrap_or(false) {
                    return;
                }
                cx.background_executor().timer(pause).await;
                pause = usage::EVERY;
                if !this.update(cx, |t, _| t.goes_on(turn)).unwrap_or(false) {
                    return;
                }
            }
        })
        .detach();
    }

    fn measured(&mut self, turn: u64, reading: Result<Reading, Silence>, cx: &mut Context<Self>) -> bool {
        if self.activity.turn != turn {
            return false;
        }
        match reading {
            Ok(r) => {
                let containers = &self.containers;
                self.activity.meter.add(r, |id| containers.iter().find(|c| c.id == id)?.project.clone());
                self.activity.silence = None;
            }
            Err(s) => {
                self.activity.meter.clear();
                self.activity.silence = Some(s);
            }
        }
        self.activity.drawn = false;
        cx.notify();
        true
    }

    fn goes_on(&mut self, turn: u64) -> bool {
        if self.activity.turn != turn {
            return false;
        }
        let on = self.activity.drawn && !self.asleep;
        if !on {
            self.activity.watched = None;
        }
        on
    }

    /// Stops containers, or ends them at once, without giving them time to finish.
    fn stop_running(&mut self, ids: &[String], at_once: bool, cx: &mut Context<Self>) {
        for id in ids {
            if at_once {
                self.docker_call("POST", format!("/containers/{id}/kill"), cx);
            } else {
                self.run_container(id, "stop", cx);
            }
        }
    }

    /// The running containers of a row, by ID.
    fn containers_of(&self, who: &Who) -> Vec<String> {
        match who {
            Who::Container(id) => vec![id.clone()],
            Who::Project(p) => self.containers.iter().filter(|c| c.running() && c.project.as_ref() == Some(p)).map(|c| c.id.clone()).collect(),
            _ => Vec::new(),
        }
    }

    pub(super) fn pick_activity(&mut self, row: &Row, cx: &mut Context<Self>) {
        self.activity.picked = Some(row.clone());
        // Some rows can't be picked, so its place is another one than among those that can.
        if let Some(i) = self.activity.entries.iter().position(|e| e.row().as_ref() == Some(row)) {
            self.list_scroll.scroll_to_item(i, ScrollStrategy::Top);
        }
        cx.notify();
    }

    /// Opens the page of what a row is about.
    pub(super) fn open_from_activity(&mut self, row: &Row, window: &mut Window, cx: &mut Context<Self>) {
        self.activity.picked = Some(row.clone());
        let section = if matches!(row, Row::Machine(_)) { Section::Machines } else { Section::Containers };
        self.go_to(section, row, window, cx);
        // Its graphs go on there.
        if !matches!(row, Row::Project(_)) {
            self.show_tab(Tab::Info, window, cx);
            window.focus(&self.list_focus);
        }
    }

    fn weight(&self, who: &Who) -> f32 {
        // Over a few points, so that rows of about the same size don't keep changing places.
        let recent: Vec<f32> = self.activity.meter.line(who).into_iter().flat_map(|l| l.points.iter().rev().take(3)).map(|(_, u)| self.activity.sort.of(u)).collect();
        recent.iter().sum::<f32>() / recent.len().max(1) as f32
    }

    fn entries(&mut self) -> Vec<Entry> {
        let mut groups: Vec<(Entry, Vec<Entry>)> = Vec::new();
        for c in self.containers.iter().filter(|c| c.running() || c.state == "paused") {
            let named = |p: &String| self.matches(p);
            if !(self.matches(&c.name) || self.matches(&c.image) || c.project.as_ref().is_some_and(named)) {
                continue;
            }
            let note = match self.busy.get(&c.id) {
                Some(b) => format!("{}…", b.to_lowercase()),
                None if c.state == "paused" => "paused".to_string(),
                None => c.trouble().map_or_else(|| c.image.clone(), |t| t.to_lowercase()),
            };
            let row = Entry { who: Who::Container(c.id.clone()), name: c.label().to_string(), note, inside: c.project.is_some() };
            match &c.project {
                None => groups.push((row, Vec::new())),
                Some(p) => {
                    let who = Who::Project(p.clone());
                    let at = groups.iter().position(|(g, _)| g.who == who).unwrap_or_else(|| {
                        groups.push((Entry { who, name: p.clone(), note: String::new(), inside: false }, Vec::new()));
                        groups.len() - 1
                    });
                    groups[at].1.push(row);
                }
            }
        }
        for m in self.machines.iter().filter(|m| m.running() && (self.matches(&m.name) || self.matches(&m.distro))) {
            let note = self.busy.get(&format!("machine:{}", m.name)).map_or_else(|| format!("{} {}", m.distro, m.release), |b| format!("{}…", b.to_lowercase()));
            groups.push((Entry { who: Who::Machine(m.name.clone()), name: m.name.clone(), note, inside: false }, Vec::new()));
        }
        if self.search.is_empty() {
            for (who, name) in [(Who::Brief, "Builds and short runs"), (Who::Engine, "Docker engine"), (Who::Linux, "Linux and shared files")] {
                if who != Who::Brief || self.activity.meter.now(&who).is_some() {
                    groups.push((Entry { who, name: name.into(), note: String::new(), inside: false }, Vec::new()));
                }
            }
        }
        let own = |r: &Entry| matches!(r.who, Who::Brief | Who::Engine | Who::Linux);
        let order = |a: &Entry, b: &Entry| {
            let by_name = a.name.to_lowercase().cmp(&b.name.to_lowercase()).then_with(|| a.note.cmp(&b.note));
            let place = |r: &Entry| self.activity.places.get(&r.who).copied().unwrap_or(usize::MAX);
            let held = if self.activity.pointed { place(a).cmp(&place(b)) } else { std::cmp::Ordering::Equal };
            let by_use = match self.activity.sort {
                // What can't be stopped or opened isn't looked for by its name.
                Column::Name => return held.then(own(a).cmp(&own(b))).then(if self.activity.upwards { by_name.reverse() } else { by_name }),
                _ => self.weight(&b.who).total_cmp(&self.weight(&a.who)),
            };
            held.then(if self.activity.upwards { by_use.reverse() } else { by_use }).then(by_name)
        };
        groups.sort_by(|a, b| order(&a.0, &b.0));
        let mut rows = Vec::new();
        for (mut head, mut members) in groups {
            members.sort_by(order);
            if let Who::Project(p) = &head.who {
                head.note = plural(members.len(), "container");
                // Who filters wants to see what's found, folded or not.
                if self.collapsed.contains(p) && self.search.is_empty() {
                    members.clear();
                }
            }
            rows.push(head);
            rows.extend(members);
        }
        if !self.activity.pointed {
            self.activity.places = rows.iter().enumerate().map(|(i, r)| (r.who.clone(), i)).collect();
        }
        rows
    }

    pub(super) fn render_activity(&mut self, window: &mut Window, cx: &mut Context<Self>) -> AnyElement {
        self.measure(None, cx);
        let pane = |body: AnyElement, search: Option<AnyElement>| div().flex().flex_col().flex_1().min_w_0().h_full().child(top_bar().child(pane_title("Activity".into())).children(search)).child(body).into_any_element();
        if self.asleep || self.activity.silence == Some(Silence::Asleep) {
            return pane(empty_state("activity", "Nothing is running", "So the VM is off, and uses neither memory nor CPU. It starts by itself when it's needed.").into_any_element(), None);
        }
        if self.activity.silence == Some(Silence::Outdated) {
            return pane(empty_state("refresh", "Restart the engine to see this", "It still runs the version from before the update. Stop it and start it again at the bottom left.").into_any_element(), None);
        }
        let width = f32::from(window.viewport_size().width) - sidebar_width(window);
        // Four numbers and a name always fit. What's left over goes to the graphs first.
        let spark = Some(((width - 600.) / 3.5).min(MAX_SPARK)).filter(|w| *w >= MIN_SPARK);
        let rows = self.entries();
        self.activity.entries = rows.clone();
        let nothing = !rows.iter().any(|r| matches!(r.who, Who::Container(_) | Who::Machine(_)));
        // One scale for each column, so the graphs of different rows can be compared.
        let top = |column: Column| {
            let points = rows.iter().filter_map(|r| self.activity.meter.line(&r.who)).flat_map(|l| &l.points);
            points.map(|(_, u)| column.of(u)).fold(column.least(), f32::max) * 1.05
        };
        let tops = (top(Column::Cpu), top(Column::Memory));
        let tiles = div()
            .flex()
            .flex_none()
            .gap_2()
            .p_3()
            .children([Column::Cpu, Column::Memory, Column::Network, Column::Disk].map(|c| self.usage_tile(&Who::Vm, c, cx)));
        let head = div()
            .flex()
            .flex_none()
            .items_center()
            .h(px(28.))
            .pl_3()
            .pr_3()
            .border_b_1()
            .border_color(border())
            .child(self.column_head(Column::Name, "Name", None, cx))
            .child(self.column_head(Column::Cpu, "CPU", Some(56. + spark.unwrap_or(0.)), cx))
            .child(self.column_head(Column::Memory, "Memory", Some(68. + spark.map_or(0., |w| w + APART)), cx))
            .child(self.column_head(Column::Network, "Network", Some(84.), cx))
            .child(self.column_head(Column::Disk, "Disk", Some(84.), cx))
            .child(div().flex_none().w(px(32.)));
        let count = rows.len();
        let found = !(rows.is_empty() && !self.search.is_empty());
        let focused = self.list_focus.is_focused(window);
        let table = uniform_list("activity", count, cx.processor(move |t, range: Range<usize>, _, cx| range.map(|i| t.activity_row(&rows[i], spark, tops, focused, cx)).collect::<Vec<_>>())).size_full().px_1().track_scroll(self.list_scroll.clone());
        let body = div()
            .flex()
            .flex_col()
            .flex_1()
            .min_h_0()
            .child(tiles)
            .child(head)
            .child(
                div()
                    .id("activity-rows")
                    .access(|a| a.role(AccessRole::List).label("What uses the VM"))
                    .relative()
                    .flex()
                    .flex_col()
                    .flex_1()
                    .min_h_0()
                    .rounded_lg()
                    .border_1()
                    .border_color(white(0.))
                    .track_focus(&self.list_focus)
                    .focus_visible(ring)
                    .on_key_down(cx.listener(Self::list_key))
                    .on_hover(cx.listener(|t, over: &bool, _, cx| {
                        t.activity.pointed = *over;
                        cx.notify();
                    }))
                    .map(|d| if found { d.child(table).child(scroll_bar("activity-bar", self.list_scroll.0.borrow().base_handle.clone())) } else { d.child(no_matches()) }),
            )
            .when(nothing && self.search.is_empty(), |d| d.child(div().flex_none().px_3().pb_4().text_center().text_xs().text_color(muted()).child("The VM can keep memory from earlier work until it sleeps.")));
        // It has room below it for a list, which a bar hasn't.
        let search = div().flex_none().w(px(190.)).mt_2().child(self.search_box(cx)).into_any_element();
        pane(body.into_any_element(), Some(search))
    }

    fn column_head(&self, column: Column, label: &str, width: Option<f32>, cx: &mut Context<Self>) -> impl IntoElement {
        let on = self.activity.sort == column;
        let arrow = icon("chevron_down", 10.).text_color(muted());
        // Names start with A, everything else with the most.
        let up = self.activity.upwards;
        div()
            .id(SharedString::from(format!("sort-{label}")))
            .access(|a| a.label(format!("Sort by {label}")).selected(on))
            .flex()
            .items_center()
            .gap_1()
            .h_full()
            .text_xs()
            .text_color(if on { text() } else { muted() })
            .hover(|s| s.text_color(text()))
            .cursor_pointer()
            .map(|d| match width {
                Some(w) => d.flex_none().w(px(w)).justify_end(),
                None => d.flex_1().min_w_0().pl(px(22.)),
            })
            .child(label.to_string())
            .when(on, |d| d.child(if up { arrow.with_transformation(Transformation::rotate(percentage(0.5))) } else { arrow }))
            .on_click(cx.listener(move |t, _, _, cx| {
                let a = &mut t.activity;
                a.upwards = a.sort == column && !a.upwards;
                a.sort = column;
                cx.notify();
            }))
    }

    fn activity_row(&mut self, row: &Entry, spark_width: Option<f32>, tops: (f32, f32), focused: bool, cx: &mut Context<Self>) -> AnyElement {
        let now = self.activity.meter.now(&row.who);
        let line = self.activity.meter.line(&row.who);
        let at = self.activity.meter.at();
        let number = |column: Column, width: f32| {
            let quiet = now.is_none_or(|u| column.of(&u) < 1.);
            div().flex_none().w(px(width)).text_xs().text_right().text_color(if quiet { faint() } else { text() }).child(now.map_or("…".to_string(), |u| column.word(&u)))
        };
        let graph = |column: Column, top: f32| spark_width.map(|w| spark(trace(line, at, column, top), w));
        let (network, disk) = (number(Column::Network, 84.), number(Column::Disk, 84.));
        let network = match now.and_then(|u| u.net) {
            Some((r, s)) if r + s >= 1. => network.id("net").tooltip(tip(format!("{} received, {} sent", fmt_rate(r), fmt_rate(s)))).into_any_element(),
            None if now.is_some() && matches!(row.who, Who::Container(_)) => network.id("net").tooltip(tip("It uses the network of the VM or of another container")).into_any_element(),
            _ => network.into_any_element(),
        };
        let disk = match now {
            Some(u) if u.disk() >= 1. => disk.id("disk").tooltip(tip(format!("{} read, {} written", fmt_rate(u.read), fmt_rate(u.written)))).into_any_element(),
            _ => disk.into_any_element(),
        };
        let cells = div()
            .flex()
            .flex_none()
            .items_center()
            .children(graph(Column::Cpu, tops.0))
            .child(number(Column::Cpu, 56.))
            .children(graph(Column::Memory, tops.1).map(|g| div().flex_none().pl(px(APART)).child(g)))
            .child(number(Column::Memory, 68.))
            // What the VM's own parts read or send isn't known.
            .map(|d| if matches!(row.who, Who::Brief | Who::Linux) { d.child(div().w(px(168.))) } else { d.child(network).child(disk) });
        let key = match &row.who {
            Who::Container(id) => format!("a-{id}"),
            Who::Machine(name) => format!("am-{name}"),
            Who::Project(name) => format!("ap-{name}"),
            other => format!("a-{other:?}"),
        };
        let group = SharedString::from(key.clone());
        let ids = self.containers_of(&row.who);
        let stopping = !ids.is_empty() && ids.iter().all(|id| self.busy.get(id) == Some(&"Stopping"));
        // Not at once, or a double click would end what was only to be stopped.
        let hangs = stopping && ids.iter().all(|id| self.actions.stopping.get(id).is_some_and(|since| since.elapsed() >= details::HANGS));
        let stop = |label: &str| {
            let label = if hangs { "Still stopping. End it now" } else if stopping { "Stopping…" } else { label };
            row_action(format!("{key}-stop"), if hangs { "x" } else { "stop" }, label.to_string(), &group).on_click(cx.listener(move |t, _, _, cx| {
                cx.stop_propagation();
                if hangs || !stopping {
                    t.stop_running(&ids, hangs, cx);
                }
            }))
        };
        let own = div().flex().flex_none().items_center().justify_center().size(px(22.));
        let mark = |name: &str| own.child(icon(name, 14.).text_color(muted()));
        let (badge, action, hint) = match &row.who {
            Who::Container(id) => {
                let image = self.containers.iter().find(|c| &c.id == id).map(|c| c.image.clone()).unwrap_or_default();
                let logo = self.logos.get(&image).copied().flatten();
                (avatar(&image_base(&image), image_kind(&image), logo, None, 22.).into_any_element(), Some(stop("Stop").into_any_element()), None)
            }
            Who::Project(_) => (stack_icon().size(px(22.)).into_any_element(), Some(stop("Stop all").into_any_element()), None),
            Who::Machine(name) => {
                let distro = self.machines.iter().find(|m| &m.name == name).map(|m| m.distro.clone()).unwrap_or_default();
                let n = name.clone();
                let action = row_action(format!("{key}-stop"), "stop", "Stop", &group).on_click(cx.listener(move |t, _, _, cx| {
                    cx.stop_propagation();
                    t.machine_call("stop", n.clone(), cx);
                }));
                (avatar(&distro, "monitor", data::distro_logo(&distro), None, 22.).into_any_element(), Some(action.into_any_element()), None)
            }
            Who::Brief => (mark("hammer").into_any_element(), None, Some("Steps of builds, and containers that ended before they could be listed")),
            Who::Engine => (mark("box").into_any_element(), None, Some("Docker itself: what pulls images, builds them and looks after your containers")),
            _ => (mark("monitor").into_any_element(), None, Some("VM memory outside Docker and your workloads, including file caches and memory Linux has freed but macOS still counts.")),
        };
        let fold = match &row.who {
            Who::Project(p) => Some((p.clone(), self.collapsed.contains(p) && self.search.is_empty())),
            _ => None,
        };
        let (open, menu) = (row.row(), row.clone());
        let on = open.is_some() && open == self.activity.picked;
        let builds = row.who == Who::Brief;
        div()
            .id(SharedString::from(key.clone()))
            .access(|a| {
                // The numbers stand under the names of their columns.
                let uses = |u: crate::usage::Use| [("CPU", Column::Cpu), ("memory", Column::Memory), ("network", Column::Network), ("disk", Column::Disk)].map(|(name, c)| format!("{name} {}", c.word(&u))).join(", ");
                let words = [Some(row.name.to_string()), Some(row.note.to_string()), now.map(uses)].into_iter().flatten().filter(|w| !w.is_empty()).collect::<Vec<_>>().join(", ");
                let a = a.role(AccessRole::Row).label(words).selected(on);
                let a = if open.is_some() { a.menu() } else { a };
                match &fold {
                    Some((_, folded)) => a.expanded(!folded),
                    None => a,
                }
            })
            .group(group.clone())
            .flex()
            .w_full()
            .h(px(ROW))
            .items_center()
            .gap(px(8.))
            .pl(px(if row.inside { 50. } else { 8. }))
            .pr_2()
            .rounded_lg()
            .when(on, |d| d.bg(white(if focused { 0.11 } else { 0.065 })))
            .when(!on && (open.is_some() || builds), |d| d.hover(|s| s.bg(white(0.035))).active(|s| s.bg(white(0.07))))
            .when_some(hint, |d, h| d.tooltip(tip(h)))
            .when(!row.inside, |d| {
                d.child(div().flex().flex_none().w(px(16.)).children(fold.map(|(p, folded)| {
                    icon_button(format!("afold-{p}"), if folded { "chevron_right" } else { "chevron_down" }, 12., if folded { "Unfold" } else { "Fold" }).size(px(18.)).on_click(cx.listener(move |t, _, _, cx| {
                        cx.stop_propagation();
                        t.fold(&p, !folded, cx);
                    }))
                })))
            })
            .child(badge)
            .child(
                div()
                    .flex()
                    .flex_1()
                    .min_w_0()
                    .items_baseline()
                    .gap_2()
                    .child(div().flex_shrink().min_w_0().truncate().text_sm().text_color(if matches!(row.who, Who::Brief | Who::Engine | Who::Linux) { muted() } else { text() }).child(row.name.clone()))
                    .child(div().flex_1().min_w_0().truncate().text_xs().text_color(muted()).child(row.note.clone())),
            )
            .child(cells)
            .child(div().flex().flex_none().w(px(24.)).justify_end().children(action))
            .on_mouse_down(MouseButton::Right, cx.listener(move |t, e: &MouseDownEvent, window, cx| {
                window.focus(&t.list_focus);
                if let Some(row) = menu.row() {
                    t.activity.picked = Some(row.clone());
                    let items = t.activity_menu(&menu, row, cx);
                    menu::open(At::Point(e.position), items, window, cx);
                }
            }))
            .on_click(cx.listener(move |t, _, window, cx| match &open {
                Some(row) => t.open_from_activity(row, window, cx),
                None if builds => t.open_section(Section::Builds, cx),
                None => {}
            }))
            .into_any_element()
    }

    fn activity_menu(&mut self, entry: &Entry, row: Row, cx: &mut Context<Self>) -> Vec<Item> {
        let name = entry.name.clone();
        let mut items = vec![
            Item::new("Show details").icon("chevron_right").on_click(cx.listener(move |t, _, window, cx| t.open_from_activity(&row, window, cx))),
            Item::new("Copy name").icon("copy").on_click(cx.listener(move |t, _, _, cx| t.copy(name.clone(), cx))),
            Item::separator(),
        ];
        let stop = |label: &str| Item::new(label.to_string()).icon("stop").keys_of(commands::StartStop);
        if let Who::Machine(m) = entry.who.clone() {
            items.push(stop("Stop").on_click(cx.listener(move |t, _, _, cx| t.machine_call("stop", m.clone(), cx))));
            return items;
        }
        let ids = self.containers_of(&entry.who);
        let now = ids.clone();
        items.push(stop(if ids.len() == 1 { "Stop" } else { "Stop all" }).on_click(cx.listener(move |t, _, _, cx| t.stop_running(&ids, false, cx))));
        items.push(Item::new("End at once").icon("x").danger().on_click(cx.listener(move |t, _, _, cx| t.stop_running(&now, true, cx))));
        items
    }

    /// One number, what it's made of, and its last two minutes. Pointing at the graph shows an earlier moment.
    fn usage_tile(&mut self, who: &Who, column: Column, cx: &mut Context<Self>) -> AnyElement {
        let meter = &self.activity.meter;
        let (line, at) = (meter.line(who), meter.at());
        let label = match column {
            Column::Cpu => "CPU",
            Column::Memory => "Memory",
            // What goes on between containers isn't in the VM's own number.
            Column::Network if *who == Who::Vm => "Outside network",
            Column::Network => "Network",
            _ => "Disk",
        };
        let id = SharedString::from(format!("tile-{label}"));
        let top = line.into_iter().flat_map(|l| &l.points).map(|(_, u)| column.of(u)).fold(column.least(), f32::max) * 1.1;
        let runs = trace(line, at, column, top);
        // The point nearest to the pointer, with what it says.
        let place = |t: &Duration| 1. - at.saturating_sub(*t).as_secs_f32() / usage::SPAN.as_secs_f32();
        let picked = self.activity.hover.as_ref().filter(|(h, _)| *h == id).and_then(|(_, x)| line?.points.iter().min_by(|a, b| (place(&a.0) - x).abs().total_cmp(&(place(&b.0) - x).abs())).copied());
        let shown = picked.or_else(|| Some((at, meter.now(who)?)));
        let limit = line.and_then(|l| l.limit);
        let (value, detail) = match shown {
            None => ("…".to_string(), String::new()),
            Some((_, u)) => {
                let detail = match column {
                    Column::Cpu if meter.cores > 0 => format!("{:.1} of {} cores", u.cpu / 100., meter.cores),
                    Column::Cpu => format!("{:.1} cores", u.cpu / 100.),
                    Column::Memory if *who == Who::Vm => format!("of {} at most", data::fmt_bytes(meter.memory)),
                    Column::Memory => limit.map_or("no limit".into(), |l| format!("of {} at most", data::fmt_bytes(l))),
                    Column::Network => u.net.map_or("shared with others".into(), |(r, s)| format!("↓ {}  ↑ {}", data::fmt_bytes(r as u64), data::fmt_bytes(s as u64))),
                    _ => format!("↓ {}  ↑ {}", data::fmt_bytes(u.read as u64), data::fmt_bytes(u.written as u64)),
                };
                (column.word(&u), detail)
            }
        };
        let detail = match picked {
            Some((t, _)) => match (at.saturating_sub(t)).as_secs() {
                0 => "now".to_string(),
                s => format!("{s} seconds ago"),
            },
            None => detail,
        };
        let mark = picked.map(|(t, u)| (place(&t), (column.of(&u) / top).clamp(0., 1.)));
        let hint = match (column, who) {
            (Column::Cpu, Who::Vm) => "The whole VM, as macOS counts it. 100% is one core",
            (Column::Memory, Who::Vm) => "The whole VM, as macOS counts it",
            (Column::Network, Who::Vm) => "Between the VM and the outside. Traffic between containers isn't in it",
            (Column::Disk, Who::Vm) => "Read ↓ and written ↑ by the VM, as macOS counts it",
            (Column::Cpu, _) => "100% is one core",
            (Column::Memory, _) => "Without files that were read and can be read again",
            (Column::Network, _) => "Received ↓ and sent ↑",
            _ => "Read ↓ and written ↑ on the VM's disk. Files in Mac folders aren't in it",
        };
        let (root, pointed) = (cx.entity(), id.clone());
        let compact = self.page_width < ROOMY && *who != Who::Vm;
        let graph = canvas(
            |_, _, _| (),
            move |b, _, window, _| {
                window.paint_quad(fill(Bounds::new(point(b.left(), b.bottom() - px(1.)), size(b.size.width, px(1.))), white(0.07)));
                paint(&runs, b, window);
                if let Some(at) = mark.map(|m| spot(m, b)) {
                    window.paint_quad(fill(Bounds::new(point(at.x - px(0.5), b.top()), size(px(1.), b.size.height)), white(0.2)));
                    window.paint_quad(fill(Bounds::centered_at(at, size(px(7.), px(7.))), accent()).corner_radii(px(3.5)));
                }
                window.on_mouse_event(move |e: &MouseMoveEvent, phase, _, cx| {
                    if phase != DispatchPhase::Bubble {
                        return;
                    }
                    let x = b.contains(&e.position).then(|| (e.position.x - b.left()) / b.size.width);
                    root.update(cx, |t, cx| {
                        let mine = t.activity.hover.as_ref().is_some_and(|(h, _)| *h == pointed);
                        if x.is_some() || mine {
                            t.activity.hover = x.map(|x| (pointed.clone(), x));
                            cx.notify();
                        }
                    });
                });
            },
        );
        let tile = div().id(id).flex().flex_col().flex_1().min_w(px(112.)).p(px(10.)).rounded_lg().bg(white(0.03)).border_1().border_color(border());
        let title = div().id(SharedString::from(format!("{label}-label"))).flex_none().tooltip(tip(hint)).text_xs().text_color(muted()).child(label);
        if compact {
            let line = div().flex().items_baseline().justify_between().gap_2().child(title).child(div().truncate().text_sm().text_color(text()).child(value));
            return tile.min_w(px(160.)).child(line).child(graph.w_full().h(px(20.)).mt_1()).into_any_element();
        }
        tile.child(title)
            .child(div().truncate().text_size(px(19.)).line_height(px(26.)).text_color(text()).child(value))
            .child(div().truncate().text_xs().text_color(muted()).child(detail))
            .child(graph.w_full().h(px(34.)).mt_2())
            .into_any_element()
    }

    /// The same numbers for one container or machine, on its own page. They're measured while they're shown.
    pub(super) fn usage_card(&mut self, who: Who, cx: &mut Context<Self>) -> AnyElement {
        let (Who::Container(one) | Who::Machine(one)) = &who else { return div().into_any_element() };
        self.measure(Some(&one.clone()), cx);
        if self.activity.silence.is_some() {
            return div().into_any_element();
        }
        div()
            .flex()
            .flex_wrap()
            .gap_2()
            .mb_4()
            .children([Column::Cpu, Column::Memory, Column::Network, Column::Disk].map(|c| self.usage_tile(&who, c, cx)))
            .into_any_element()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    // `use gpui::*` brings gpui's own `test` macro into scope, so name the standard one.
    #[::core::prelude::v1::test]
    fn rows_are_ranked_and_stay_put_under_the_pointer() {
        let mut app = TestAppContext::single();
        let (root, cx) = app.add_window_view(|window, cx| Root::new(window, cx));
        cx.run_until_parked();
        let list = json!(["web", "db", "api", "job"].map(|n| json!({
            "Id": n, "Names": [format!("/{n}")], "Image": "x", "State": "running", "Ports": [],
            "Labels": if n == "web" || n == "job" { json!({}) } else { json!({"com.docker.compose.project": "shop", "com.docker.compose.service": n}) },
        })));
        let reading = |secs: u64, cpu: [u64; 4]| {
            let used = |c: u64| json!({"cpu": c, "memory": 1, "disk": [0, 0], "net": [0, 0]});
            let containers = json!({"web": used(cpu[0]), "db": used(cpu[1]), "api": used(cpu[2]), "job": used(cpu[3])});
            usage::parse(&json!({"at": secs * 1_000_000, "cpus": 8, "memory": 1, "containers": containers, "machines": {}, "engine": used(0)})).unwrap()
        };
        root.update(cx, |t, cx| {
            t.engine = Engine::Running;
            t.containers = data::parse_containers(&list).unwrap().0;
            let shop = |id: &str| (id == "db" || id == "api").then(|| "shop".to_string());
            let names = |t: &mut Root| t.entries().into_iter().map(|r| r.name).collect::<Vec<_>>();
            t.activity.meter.add(reading(1, [0; 4]), shop);
            t.activity.meter.add(reading(2, [500_000, 100_000, 700_000, 10_000]), shop);
            // The project counts as the sum of its two.
            assert_eq!(names(t), ["shop", "api", "db", "web", "job", "Docker engine", "Linux and shared files"]);
            // The job wakes up, but nothing moves away under the pointer.
            t.activity.pointed = true;
            for i in 3..7 {
                t.activity.meter.add(reading(i, [500_000, 100_000, 700_000, i * 5_000_000]), shop);
            }
            assert_eq!(names(t)[..5], ["shop", "api", "db", "web", "job"]);
            t.activity.pointed = false;
            assert_eq!(names(t)[0], "job");
            // By name, what isn't a container comes last.
            t.activity.sort = Column::Name;
            assert_eq!(names(t), ["job", "shop", "api", "db", "web", "Docker engine", "Linux and shared files"]);
            t.collapsed.insert("shop".into());
            assert_eq!(names(t)[..3], ["job", "shop", "web"]);
            t.search = "db".into();
            assert_eq!(names(t), ["shop", "db"], "found, although it's folded");
            // The arrows skip what can't be picked.
            t.search.clear();
            t.activity.entries = t.entries();
            t.section = Section::Activity;
            assert_eq!(t.rows(cx).iter().map(|r| r.key().to_string()).collect::<Vec<_>>(), ["job", "shop", "web"]);
            t.pick(&Row::Project("shop".into()), cx);
            assert_eq!((t.current(), t.selected_project.clone()), (Some(Row::Project("shop".into())), None));
        });
    }

    #[::core::prelude::v1::test]
    fn graphs_have_gaps_where_nothing_was_measured() {
        let point = |s: u64, cpu: f32| (Duration::from_secs(s), Use { cpu, ..Default::default() });
        let line = Line { points: [point(10, 9.), point(100, 50.), point(102, 100.), point(130, 25.)].into(), limit: None };
        let runs = trace(Some(&line), Duration::from_secs(140), Column::Cpu, 100.);
        let whole: Vec<Vec<(i32, i32)>> = runs.iter().map(|r| r.iter().map(|(x, y)| ((x * 120.).round() as i32, (y * 100.).round() as i32)).collect()).collect();
        assert_eq!(whole, [vec![(80, 50), (82, 100)], vec![(110, 25)]], "what's older than two minutes is off the graph");
        assert!(trace(None, Duration::ZERO, Column::Cpu, 1.).is_empty());
    }
}
