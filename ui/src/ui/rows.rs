//! The list on the left: a row for each container, image, volume or machine, and the keys that go through
//! them. Only the rows in view are made, so a thousand images scroll like ten.
use super::*;
use crate::menu::At;
use std::collections::BTreeMap;

/// Every row is this tall, with the gap to the next one.
const TALL: f32 = 49.;

#[derive(Clone, PartialEq, Debug)]
pub(super) enum Row {
    Project(String),
    /// By its ID, and whether it's shown under its project.
    Container(String, bool),
    Image(String),
    Volume(String),
    Machine(String),
    Network(String),
    Build(String),
    /// A pod, a service or a namespace of the cluster, as `cluster.rs` names it.
    Kube(String),
    /// A machine that's being made.
    Making,
    /// An image on its way, or one that didn't come, by the number of its job.
    Pull(String),
}

impl Row {
    /// What tells it from the others in its section.
    pub(super) fn key(&self) -> &str {
        match self {
            Row::Project(k) | Row::Container(k, _) | Row::Image(k) | Row::Volume(k) | Row::Machine(k) | Row::Network(k) | Row::Build(k) | Row::Kube(k) | Row::Pull(k) => k,
            Row::Making => "",
        }
    }
}

/// What a row shows.
pub(super) struct Face {
    pub badge: AnyElement,
    pub title: String,
    /// The second line, and its colour when it isn't the usual one.
    pub sub: String,
    pub tint: Option<Rgba>,
    pub actions: Vec<AnyElement>,
}

impl Root {
    /// Whether the filter lets a container through, by its own name, its image's or its project's.
    pub(super) fn shows(&self, c: &Container) -> bool {
        self.matches(&c.name) || self.matches(&c.image) || c.project.as_ref().is_some_and(|p| self.matches(p))
    }

    /// Keep each Compose project together. Its running count includes services hidden by the filter.
    fn container_rows(&self) -> Vec<Row> {
        #[derive(Default)]
        struct Project<'a> {
            running: bool,
            visible: Vec<&'a Container>,
        }

        // The Docker list already arrives in name order. Partition it only for this sidebar.
        let mut projects = BTreeMap::<&str, Project>::new();
        let mut standalone = Vec::new();
        for c in &self.containers {
            if let Some(name) = c.project.as_deref() {
                let project = projects.entry(name).or_default();
                project.running |= c.running();
                if self.shows(c) {
                    project.visible.push(c);
                }
            } else if self.shows(c) {
                standalone.push(c);
            }
        }

        let mut rows = Vec::new();
        for running in [true, false] {
            for (&name, project) in &projects {
                if project.running != running || project.visible.is_empty() {
                    continue;
                }
                rows.push(Row::Project(name.to_string()));
                // A search temporarily unfolds projects without changing the saved folds.
                if !self.collapsed.contains(name) || !self.search.is_empty() {
                    for up in [true, false] {
                        rows.extend(project.visible.iter().filter(|c| c.running() == up).map(|c| Row::Container(c.id.clone(), true)));
                    }
                }
            }
            rows.extend(standalone.iter().filter(|c| c.running() == running).map(|c| Row::Container(c.id.clone(), false)));
        }
        rows.extend(self.projects_down().into_iter().filter(|p| self.matches(p)).map(Row::Project));
        rows
    }

    /// The rows of the section, top to bottom, as far as the filter lets them through.
    pub(super) fn rows(&self, cx: &App) -> Vec<Row> {
        match self.section {
            Section::Containers => self.container_rows(),
            Section::CleanUp => Vec::new(),
            Section::Images => self.pulls(cx).into_iter().chain(self.images.iter().filter(|i| self.matches(&i.name) || i.tags.iter().any(|t| self.matches(t))).map(|i| Row::Image(i.id.clone()))).collect(),
            Section::Volumes => self.volumes.iter().filter(|v| self.matches(&v.name)).map(|v| Row::Volume(v.name.clone())).collect(),
            Section::Machines => {
                let making = self.creating.is_some().then_some(Row::Making);
                making.into_iter().chain(self.machines.iter().filter(|m| self.matches(&m.name) || self.matches(&m.distro)).map(|m| Row::Machine(m.name.clone()))).collect()
            }
            Section::Networks => self.network_rows(),
            Section::Builds => self.build_rows(),
            Section::Kubernetes => self.cluster_rows(),
            Section::Activity => self.activity.rows(),
            Section::Settings => Vec::new(),
        }
    }

    /// The row whose page is open.
    pub(super) fn current(&self) -> Option<Row> {
        match self.section {
            Section::Containers => match &self.selected {
                Some(id) => self.containers.iter().find(|c| c.id == *id).map(|c| Row::Container(id.clone(), c.project.is_some())),
                None => self.selected_project.clone().map(Row::Project),
            },
            Section::Images => self.selected_image.clone().map(Row::Image).or_else(|| self.actions.pull.map(|p| Row::Pull(p.to_string()))),
            Section::CleanUp => None,
            Section::Volumes => self.selected_volume.clone().map(Row::Volume),
            Section::Machines => self.selected_machine.clone().map(Row::Machine),
            Section::Networks => self.networks.selected.clone().map(Row::Network),
            Section::Builds => self.builds.selected.clone().map(Row::Build),
            Section::Kubernetes => self.cluster.selected.clone().map(Row::Kube),
            Section::Activity => self.activity.picked.clone(),
            Section::Settings => None,
        }
    }

    /// Opens the page of a row.
    pub(super) fn pick(&mut self, row: &Row, cx: &mut Context<Self>) {
        if self.section == Section::Activity {
            return self.pick_activity(row, cx);
        }
        match row {
            Row::Container(id, _) => (self.selected, self.selected_project) = (Some(id.clone()), None),
            Row::Project(name) => (self.selected, self.selected_project) = (None, Some(name.clone())),
            Row::Image(id) => self.selected_image = Some(id.clone()),
            Row::Volume(name) => self.selected_volume = Some(name.clone()),
            Row::Machine(name) => self.selected_machine = Some(name.clone()),
            Row::Network(id) => self.networks.selected = Some(id.clone()),
            Row::Build(id) => self.builds.selected = Some(id.clone()),
            Row::Kube(key) => self.cluster.select(key),
            Row::Pull(id) => (self.selected_image, self.actions.pull) = (None, id.parse().ok()),
            Row::Making => {}
        }
        self.keep_tab();
        self.remember(cx);
        cx.notify();
    }

    fn click_row(&mut self, row: &Row, e: &ClickEvent, window: &mut Window, cx: &mut Context<Self>) {
        window.focus(&self.list_focus);
        let order: Vec<String> = self.rows(cx).iter().map(|r| r.key().to_string()).collect();
        if !self.row_clicked(self.section, row.key(), &order, e.modifiers(), cx) {
            self.pick(row, cx);
        }
    }

    pub(super) fn fold(&mut self, project: &str, folded: bool, cx: &mut Context<Self>) {
        if folded {
            self.collapsed.insert(project.to_string());
            // The page of a container that can't be seen in the list any more would be hard to place.
            if self.selected.as_ref().is_some_and(|id| self.containers.iter().any(|c| c.id == *id && c.project.as_deref() == Some(project))) {
                self.pick(&Row::Project(project.to_string()), cx);
            }
        } else {
            self.collapsed.remove(project);
        }
        self.remember(cx);
        cx.notify();
    }

    /// The keys of the list: arrows, the ends, folding, Return for the page, and letters for the filter.
    pub(super) fn list_key(&mut self, e: &KeyDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        let m = e.keystroke.modifiers;
        let rows = self.rows(cx);
        let current = self.current();
        let at = current.as_ref().and_then(|c| rows.iter().position(|r| r == c));
        let last = rows.len().saturating_sub(1);
        let page = ((f32::from(self.list_scroll.0.borrow().base_handle.bounds().size.height) / TALL) as usize).max(2) - 1;
        let to = match e.keystroke.key.as_str() {
            "up" if m.platform => 0,
            "down" if m.platform => last,
            "up" if !m.alt && !m.control => at.map_or(last, |i| i.saturating_sub(1)),
            "down" if !m.alt && !m.control => at.map_or(0, |i| (i + 1).min(last)),
            "home" => 0,
            "end" => last,
            "pageup" => at.map_or(0, |i| i.saturating_sub(page)),
            "pagedown" => at.map_or(last, |i| (i + page).min(last)),
            "left" | "right" if !m.modified() => {
                let right = e.keystroke.key == "right";
                match current {
                    Some(Row::Project(p)) => self.fold(&p, !right, cx),
                    Some(Row::Kube(key)) if self.fold_space(&key, right, cx) => {}
                    // From a container up to its project, as in every tree on the Mac.
                    Some(Row::Container(id, true)) if !right => {
                        if let Some(p) = self.containers.iter().find(|c| c.id == id).and_then(|c| c.project.clone()) {
                            self.pick(&Row::Project(p), cx);
                        }
                    }
                    _ => return,
                }
                return cx.stop_propagation();
            }
            "enter" if !m.modified() => {
                self.enter_page(window, cx);
                return cx.stop_propagation();
            }
            _ => {
                // A letter starts the filter, which goes on taking what's typed.
                let typed = e.keystroke.key_char.as_ref().filter(|c| !m.platform && !m.control && c.chars().all(|c| !c.is_control() && c != ' '));
                if let Some(c) = typed.filter(|c| !c.is_empty()) {
                    let text = self.search.clone() + c;
                    window.focus(&self.search_input.read(cx).focus);
                    self.search_input.update(cx, |i, cx| i.set(&text, cx));
                    cx.stop_propagation();
                }
                return;
            }
        };
        cx.stop_propagation();
        let Some(row) = rows.get(to) else { return };
        self.list_scroll.scroll_to_item(to, ScrollStrategy::Top);
        let order: Vec<String> = rows.iter().map(|r| r.key().to_string()).collect();
        if m.shift && self.row_clicked(self.section, row.key(), &order, m, cx) {
            return;
        }
        self.walk(cx);
        self.pick(row, cx);
    }

    /// Going through rows with a key held down: their pages only load what's costly once it stops.
    fn walk(&mut self, cx: &mut Context<Self>) {
        self.steps += 1;
        self.walking = true;
        let step = self.steps;
        cx.spawn(async move |this, cx| {
            cx.background_executor().timer(Duration::from_millis(180)).await;
            let _ = this.update(cx, |t, cx| {
                if t.steps == step {
                    t.walking = false;
                    cx.notify();
                }
            });
        })
        .detach();
    }

    /// From the filter down into the list, to the first row if the open one isn't there.
    pub(super) fn enter_list(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        window.focus(&self.list_focus);
        let rows = self.rows(cx);
        let at = self.current().and_then(|c| rows.iter().position(|r| *r == c));
        if let (None, Some(first)) = (at, rows.first()) {
            self.pick(first, cx);
        }
        self.list_scroll.scroll_to_item(at.unwrap_or(0), ScrollStrategy::Top);
        cx.notify();
    }

    pub(super) fn show_current(&self, cx: &App) {
        if let Some(i) = self.current().and_then(|c| self.rows(cx).iter().position(|r| *r == c)) {
            self.list_scroll.scroll_to_item(i, ScrollStrategy::Center);
        }
    }

    pub(super) fn render_rows(&mut self, window: &Window, cx: &mut Context<Self>) -> AnyElement {
        let rows = self.rows(cx);
        let body = if rows.is_empty() {
            no_matches().into_any_element()
        } else {
            let focused = self.list_focus.is_focused(window);
            let count = rows.len();
            let list = uniform_list(
                "rows",
                count,
                cx.processor(move |t, range: Range<usize>, _, cx| range.filter_map(|i| rows.get(i)).map(|r| div().h(px(TALL)).px(px(4.)).child(t.render_row(r, focused, cx))).collect::<Vec<_>>()),
            )
            .size_full()
            .track_scroll(self.list_scroll.clone());
            div()
                .id("list")
                .access(|a| a.role(AccessRole::List).label(SECTIONS.iter().find(|s| s.0 == self.section).map_or("", |s| s.2)))
                .relative()
                .flex_1()
                .min_h_0()
                .mx(px(3.))
                .mb(px(3.))
                .rounded_lg()
                .border_1()
                .border_color(white(0.))
                .track_focus(&self.list_focus)
                .focus_visible(ring)
                .on_key_down(cx.listener(Self::list_key))
                .child(list)
                .child(scroll_bar("rows-bar", self.list_scroll.0.borrow().base_handle.clone()))
                .into_any_element()
        };
        div().flex().flex_col().flex_1().min_h_0().child(self.search_box(cx)).child(body).into_any_element()
    }

    fn render_row(&mut self, row: &Row, focused: bool, cx: &mut Context<Self>) -> AnyElement {
        let section = self.section;
        let current = self.current().as_ref() == Some(row);
        let on = current || self.is_picked(section, row.key());
        let group = SharedString::from(format!("row-{}", row.key()));
        let Some(face) = self.face(row, &group, cx) else { return div().into_any_element() };
        let (indent, fold) = match row {
            Row::Container(_, true) => (30., None),
            Row::Project(p) => (4., Some(p.clone())),
            Row::Kube(key) if cluster::is_inside(key) => (30., None),
            Row::Kube(space) => (4., Some(space.clone())),
            _ => (10., None),
        };
        let folded = fold.as_ref().is_some_and(|p| self.collapsed.contains(p) && self.search.is_empty());
        let (click, menu) = (row.clone(), row.clone());
        let is_folder = fold.is_some();
        div()
            .id(SharedString::from(format!("r-{}", row.key())))
            .access(|a| {
                let runs = matches!(row, Row::Container(..) | Row::Project(_) | Row::Machine(_));
                let a = a.role(AccessRole::Row).label(self.words_of(row, &face)).selected(on).current(current).says_changes(current && runs).menu();
                let (root, row) = (cx.entity(), row.clone());
                let a = a.on_focus(move |window, cx| root.update(cx, |t, cx| t.go_on_to(&row, window, cx)));
                if is_folder { a.expanded(!folded) } else { a }
            })
            .group(group.clone())
            .flex()
            .items_center()
            .gap(px(10.))
            .pl(px(indent))
            .pr_1()
            .h(px(TALL - 1.))
            .rounded_lg()
            .when(on, |d| d.bg(white(if focused { 0.11 } else { 0.065 })))
            .when(!on, |d| d.hover(|s| s.bg(white(0.035))).active(|s| s.bg(white(0.07))))
            .children(fold.map(|p| {
                icon_button(format!("fold-{p}"), if folded { "chevron_right" } else { "chevron_down" }, 12., if folded { "Unfold" } else { "Fold" }).size(px(18.)).mr(px(-6.)).on_click(cx.listener(move |t, _, _, cx| {
                    cx.stop_propagation();
                    t.fold(&p, !folded, cx);
                }))
            }))
            .child(face.badge)
            .child(
                div()
                    .flex()
                    .flex_col()
                    .flex_1()
                    .min_w_0()
                    .child(name(format!("t-{}", row.key()), &face.title).text_sm().text_color(text()))
                    .child(name(format!("s-{}", row.key()), &face.sub).text_xs().text_color(face.tint.unwrap_or(muted()))),
            )
            .children(face.actions)
            .on_click(cx.listener(move |t, e: &ClickEvent, window, cx| t.click_row(&click, e, window, cx)))
            .on_mouse_down(MouseButton::Right, cx.listener(move |t, e: &MouseDownEvent, window, cx| {
                window.focus(&t.list_focus);
                if !t.is_picked(section, menu.key()) {
                    t.pick(&menu, cx);
                }
                let items = t.picked_menu(section, menu.key(), cx);
                menu::open(At::Point(e.position), items, window, cx);
            }))
            .into_any_element()
    }

    /// A row in words. The dot on its badge says in a colour whether it runs.
    fn words_of(&self, row: &Row, face: &Face) -> String {
        let state = match row {
            // What it says about it instead: that it's just being stopped, that it's paused, or why it ended.
            Row::Container(id, _) => self.containers.iter().find(|c| c.id == *id).filter(|c| c.state != "paused" && c.trouble().is_none() && !self.busy.contains_key(id)).map(Container::running),
            Row::Machine(m) => self.machines.iter().find(|x| x.name == *m).filter(|_| !self.busy.contains_key(&format!("machine:{m}"))).map(Machine::running),
            _ => None,
        };
        let state = state.map(|on| if on { "running" } else { "stopped" });
        [Some(face.title.as_str()), state, Some(face.sub.as_str())].into_iter().flatten().filter(|t| !t.is_empty()).collect::<Vec<_>>().join(", ")
    }

    /// The keyboard goes to a row, as with the arrows.
    fn go_on_to(&mut self, row: &Row, window: &mut Window, cx: &mut Context<Self>) {
        window.focus(&self.list_focus);
        self.walk(cx);
        self.pick(row, cx);
    }

    fn face(&mut self, row: &Row, group: &SharedString, cx: &mut Context<Self>) -> Option<Face> {
        Some(match row {
            Row::Container(id, _) => {
                let c = self.containers.iter().find(|c| c.id == *id)?.clone();
                self.container_face(&c, group, cx)
            }
            Row::Project(p) => {
                let members: Vec<Container> = self.containers.iter().filter(|c| c.project.as_ref() == Some(p)).cloned().collect();
                if members.is_empty() {
                    return Some(self.down_face(p, group, cx));
                }
                let on = members.iter().filter(|c| c.running()).count();
                let failed = members.iter().filter(|c| c.trouble().is_some()).count();
                let (name, stop) = (p.clone(), on > 0);
                let sub = format!("{on} of {} running", members.len());
                Face {
                    badge: div().flex_none().when(on == 0, |d| d.opacity(0.45)).child(stack_icon()).into_any_element(),
                    title: p.clone(),
                    sub: if failed > 0 { format!("{sub} · {failed} failed") } else { sub },
                    tint: (failed > 0).then(red),
                    actions: vec![
                        row_action(format!("ptoggle-{p}"), if stop { "stop" } else { "play" }, if stop { "Stop all" } else { "Start all" }, group)
                            .on_click(cx.listener(move |t, _, _, cx| {
                                cx.stop_propagation();
                                t.run_project(&name, if stop { "stop" } else { "start" }, cx);
                            }))
                            .into_any_element(),
                        self.delete_action(row, "Take down…", group, cx),
                    ],
                }
            }
            Row::Image(id) => {
                let i = self.images.iter().find(|i| i.id == *id)?.clone();
                let (repo, tag) = i.repo_tag();
                let logo = self.logos.get(&i.name).copied().flatten();
                let more = (i.tags.len() > 1).then(|| format!("{} tags", i.tags.len()));
                Face {
                    badge: avatar(&image_base(&i.name), image_kind(&i.name), logo, i.in_use.then(green), 30.).into_any_element(),
                    title: repo,
                    sub: [Some(tag).filter(|t| !t.is_empty()), more, Some(data::fmt_bytes(i.size)), i.in_use.then(|| "in use".to_string())].into_iter().flatten().collect::<Vec<_>>().join(" · "),
                    tint: None,
                    actions: vec![self.run_action(&i, group, cx), self.delete_action(row, "Delete image", group, cx)],
                }
            }
            Row::Volume(v) => {
                let v = self.volumes.iter().find(|x| x.name == *v)?.clone();
                let users = self.volume_users(&v.name);
                let used = if users.is_empty() { "unused".to_string() } else { format!("used by {}", users.join(", ")) };
                Face {
                    badge: avatar(&v.name, "drive", None, (!users.is_empty()).then(green), 30.).into_any_element(),
                    title: v.name.clone(),
                    sub: [v.size.map(data::fmt_bytes), Some(used)].into_iter().flatten().collect::<Vec<_>>().join(" · "),
                    tint: None,
                    actions: vec![self.delete_action(row, "Delete volume", group, cx)],
                }
            }
            Row::Machine(m) => {
                let m = self.machines.iter().find(|x| x.name == *m)?.clone();
                self.machine_face(&m, group, cx)
            }
            Row::Network(id) => self.network_face(id, group, cx)?,
            Row::Build(id) => self.build_face(id, group, cx)?,
            Row::Kube(key) => self.cluster_face(key, group, cx)?,
            Row::Pull(id) => self.pull_face(id, group, cx)?,
            Row::Making => Face {
                badge: div().size(px(30.)).flex().items_center().justify_center().child(icon("loading", 16.).text_color(accent())).into_any_element(),
                title: "New machine".into(),
                sub: format!("{}…", self.creating.clone().unwrap_or_default()),
                tint: None,
                actions: Vec::new(),
            },
        })
    }

    pub(super) fn delete_action(&self, row: &Row, label: &'static str, group: &SharedString, cx: &mut Context<Self>) -> AnyElement {
        let what = row.clone();
        row_action(format!("del-{}", row.key()), "delete", label, group)
            .on_click(cx.listener(move |t, _, _, cx| {
                cx.stop_propagation();
                t.ask_delete(&what, cx);
            }))
            .into_any_element()
    }

    fn container_face(&self, c: &Container, group: &SharedString, cx: &mut Context<Self>) -> Face {
        let running = c.running();
        let (id, door) = (c.id.clone(), details::front_door(c));
        let busy = self.busy.get(&c.id).copied();
        let trouble = c.trouble();
        let state = match (&trouble, running) {
            (Some(_), false) => red(),
            (Some(_), true) => amber(),
            (None, true) => green(),
            _ => faint(),
        };
        let (sub, tint) = match (busy, trouble) {
            (Some(b), _) => (format!("{b}…"), None),
            (None, Some(t)) => (t, Some(if running { amber() } else { red() })),
            _ if c.state == "paused" => (format!("Paused · {}", c.image), None),
            _ => (c.image.clone(), None),
        };
        let mut actions = Vec::new();
        if let Some(address) = c.address(self.own_addresses).filter(|_| running && !details::has_page(c)) {
            actions.push(
                row_action(format!("address-{}", c.id), "copy", "Copy its address", group)
                    .on_click(cx.listener(move |t, _, _, cx| {
                        cx.stop_propagation();
                        t.show_info(format!("Copied {address}"), cx);
                        t.copy(address.clone(), cx);
                    }))
                    .into_any_element(),
            );
        }
        if running && !c.ports.is_empty() && details::has_page(c) {
            actions.push(
                row_action(format!("web-{}", c.id), "globe", "Open in browser", group)
                    .on_click(move |_, _, cx| {
                        cx.stop_propagation();
                        crate::mac::open(&door);
                    })
                    .into_any_element(),
            );
        }
        let on = running || c.state == "paused";
        actions.push(if busy.is_some() {
            div().flex().flex_none().items_center().justify_center().size(px(25.)).child(icon("loading", 13.).text_color(accent())).into_any_element()
        } else {
            row_action(format!("toggle-{}", c.id), if on { "stop" } else { "play" }, if on { "Stop" } else { "Start" }, group)
                .on_click(cx.listener(move |t, _, _, cx| {
                    cx.stop_propagation();
                    t.run_container(&id, if on { "stop" } else { "start" }, cx);
                }))
                .into_any_element()
        });
        actions.push(self.delete_action(&Row::Container(c.id.clone(), false), "Delete container", group, cx));
        Face { badge: container_avatar(&c.image, self.logos.get(&c.image).copied().flatten(), state).into_any_element(), title: c.label().to_string(), sub, tint, actions }
    }

    fn machine_face(&self, m: &Machine, group: &SharedString, cx: &mut Context<Self>) -> Face {
        let running = m.running();
        let (shell, id) = (m.name.clone(), m.name.clone());
        let busy = self.busy.get(&format!("machine:{}", m.name)).copied();
        let mut actions = Vec::new();
        if running {
            actions.push(
                row_action(format!("sh-{}", m.name), "shell", "Open a shell in Terminal", group)
                    .on_click(move |_, _, cx| {
                        cx.stop_propagation();
                        data::machine_shell(&shell);
                    })
                    .into_any_element(),
            );
        }
        actions.push(if busy.is_some() {
            div().flex().flex_none().items_center().justify_center().size(px(25.)).child(icon("loading", 13.).text_color(accent())).into_any_element()
        } else {
            row_action(format!("mt-{}", m.name), if running { "stop" } else { "play" }, if running { "Stop" } else { "Start" }, group)
                .on_click(cx.listener(move |t, _, _, cx| {
                    cx.stop_propagation();
                    t.machine_call(if running { "stop" } else { "start" }, id.clone(), cx);
                }))
                .into_any_element()
        });
        Face {
            badge: avatar(&m.distro, "monitor", data::distro_logo(&m.distro), Some(if running { green() } else { faint() }), 30.).into_any_element(),
            title: m.name.clone(),
            sub: busy.map_or_else(|| format!("{} {}{}", m.distro, m.release, if m.arch == "amd64" { " · x86" } else { "" }), |b| format!("{b}…")),
            tint: None,
            actions,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn with_containers(check: impl FnOnce(&mut Root, &App)) {
        let mut app = TestAppContext::single();
        let (root, cx) = app.add_window_view(|window, cx| Root::new(window, cx));
        cx.run_until_parked();
        let container = |name: &str, project: Option<&str>, state: &str| {
            json!({"Id": name, "Names": [format!("/{name}")], "Ports": [], "State": state,
                   "Image": if state == "exited" { "batch" } else { "server" },
                   "Labels": {"com.docker.compose.project": project}})
        };
        let list = json!([
            container("web", Some("store"), "running"),
            container("worker", Some("blog"), "exited"),
            container("tools", None, "running"),
            container("backup", Some("store"), "exited"),
            container("cache", None, "paused"),
            container("api", Some("store"), "running"),
            container("sandbox", None, "running"),
            container("db", Some("docs"), "running"),
        ]);
        root.update(cx, |t, cx| {
            t.section = Section::Containers;
            t.containers = data::parse_containers(&list).unwrap().0;
            t.actions.known = Default::default();
            t.collapsed.clear();
            t.search.clear();
            check(t, cx);
        });
    }

    fn names(t: &Root, cx: &App) -> Vec<String> {
        t.rows(cx).iter().map(|row| row.key().to_string()).collect()
    }

    #[::core::prelude::v1::test]
    fn running_projects_services_and_standalones_come_first() {
        with_containers(|t, cx| {
            assert_eq!(names(t, cx), ["docs", "db", "store", "api", "web", "backup", "sandbox", "tools", "blog", "worker", "cache"]);
            t.collapsed.extend(["store".into(), "docs".into(), "blog".into()]);
            assert_eq!(names(t, cx), ["docs", "store", "sandbox", "tools", "blog", "cache"]);
        });
    }

    #[::core::prelude::v1::test]
    fn search_shows_matching_children_but_ranks_the_whole_project() {
        with_containers(|t, cx| {
            t.collapsed.insert("store".into());
            t.search = "BATCH".into();
            // The matching backup is stopped, but other services in its project are running.
            assert_eq!(names(t, cx), ["store", "backup", "blog", "worker"]);
            t.search = "backup".into();
            assert_eq!(names(t, cx), ["store", "backup"]);
            t.search.clear();
            assert_eq!(names(t, cx), ["docs", "db", "store", "sandbox", "tools", "blog", "worker", "cache"]);
        });
    }

    #[::core::prelude::v1::test]
    fn status_changes_move_the_group_without_changing_selection() {
        with_containers(|t, cx| {
            t.selected = Some("api".into());
            for c in &mut t.containers {
                if c.project.as_deref() == Some("store") {
                    c.state = "exited".into();
                }
            }
            assert_eq!(names(t, cx), ["docs", "db", "sandbox", "tools", "blog", "worker", "store", "api", "backup", "web", "cache"]);
            t.containers.iter_mut().find(|c| c.id == "web").unwrap().state = "running".into();
            assert_eq!(names(t, cx), ["docs", "db", "store", "web", "api", "backup", "sandbox", "tools", "blog", "worker", "cache"]);
            assert_eq!(t.current(), Some(Row::Container("api".into(), true)));
        });
    }
}
