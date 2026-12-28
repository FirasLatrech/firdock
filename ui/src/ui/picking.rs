//! Picking several rows at once with ⌘ and Shift, what can be done with all of them, and what a right click on
//! one row offers.
use super::kit::*;
use super::*;
use crate::menu::Item;

/// The rows picked together. One row alone is just the one whose page is open.
#[derive(Default)]
pub(super) struct Picked {
    section: Option<Section>,
    /// Containers, images, volumes or machines, by what tells them apart.
    ids: HashSet<String>,
    /// Where a Shift click measures from.
    anchor: Option<String>,
}

/// The rows from one to another, whichever comes first.
fn between(order: &[String], from: &str, to: &str) -> Vec<String> {
    let at = |id: &str| order.iter().position(|o| o == id);
    match (at(from), at(to)) {
        (Some(a), Some(b)) => order[a.min(b)..=a.max(b)].to_vec(),
        _ => vec![to.to_string()],
    }
}

impl Root {
    /// What a row stands for: a project is all its containers, but none that the filter hides.
    fn members_of(&self, section: Section, key: &str) -> Vec<String> {
        let inside: Vec<String> = match section {
            Section::Containers => self.containers.iter().filter(|c| c.project.as_deref() == Some(key) && self.shows(c)).map(|c| c.id.clone()).collect(),
            _ => Vec::new(),
        };
        if inside.is_empty() { vec![key.to_string()] } else { inside }
    }

    /// Those that are still there and on the list. A picked one may have been deleted meanwhile, or be hidden by a
    /// filter that was typed later, and nothing may happen to what nobody sees.
    fn picked_ids(&self, section: Section, cx: &App) -> Vec<String> {
        let p = &self.actions.picked;
        if p.section != Some(section) {
            return Vec::new();
        }
        let shown: HashSet<String> = self.rows(cx).iter().flat_map(|r| self.members_of(section, r.key())).collect();
        let has = |id: &String| p.ids.contains(id) && shown.contains(id);
        match section {
            Section::Containers => self.containers.iter().map(|c| c.id.clone()).filter(has).collect(),
            Section::Images => self.images.iter().map(|i| i.id.clone()).filter(has).collect(),
            Section::Volumes => self.volumes.iter().map(|v| v.name.clone()).filter(has).collect(),
            Section::Machines => self.machines.iter().map(|m| m.name.clone()).filter(has).collect(),
            _ => Vec::new(),
        }
    }

    /// A click on a row, given all rows as shown. True when it was meant for picking several.
    pub(super) fn row_clicked(&mut self, section: Section, id: &str, order: &[String], held: Modifiers, cx: &mut Context<Self>) -> bool {
        if !held.platform && !held.shift {
            self.actions.picked = Picked { section: Some(section), ids: HashSet::new(), anchor: Some(id.to_string()) };
            return false;
        }
        let open = self.current().map(|r| r.key().to_string()).filter(|k| order.contains(k));
        if self.actions.picked.section != Some(section) {
            self.actions.picked = Picked { section: Some(section), ..Default::default() };
        }
        if self.actions.picked.ids.is_empty() {
            // The one whose page is open is the first of them.
            let first: Vec<String> = open.iter().flat_map(|k| self.members_of(section, k)).collect();
            self.actions.picked.ids.extend(first);
            self.actions.picked.anchor = open;
        }
        let row = self.members_of(section, id);
        let p = &mut self.actions.picked;
        if held.shift {
            let from = p.anchor.get_or_insert(id.to_string()).clone();
            let range = between(order, &from, id);
            let all: HashSet<String> = range.iter().flat_map(|k| self.members_of(section, k)).collect();
            self.actions.picked.ids = all;
        } else {
            if row.iter().all(|r| p.ids.contains(r)) {
                p.ids.retain(|i| !row.contains(i));
            } else {
                p.ids.extend(row);
            }
            p.anchor = Some(id.to_string());
        }
        cx.notify();
        true
    }

    pub(super) fn is_picked(&self, section: Section, id: &str) -> bool {
        let p = &self.actions.picked;
        p.section == Some(section) && !p.ids.is_empty() && self.members_of(section, id).iter().all(|m| p.ids.contains(m))
    }

    /// ⌘A: everything the filter lets through.
    pub(super) fn pick_all(&mut self, cx: &mut Context<Self>) {
        let section = self.section;
        let ids = self.rows(cx).iter().flat_map(|r| self.members_of(section, r.key())).collect();
        self.actions.picked = Picked { section: Some(section), ids, anchor: None };
        cx.notify();
    }

    /// Back to one row. False when there weren't several.
    pub(super) fn drop_picked(&mut self, cx: &mut Context<Self>) -> bool {
        let several = !self.actions.picked.ids.is_empty();
        self.actions.picked.ids.clear();
        cx.notify();
        several
    }

    /// ⌘⌫ on several. False when there aren't several.
    pub(super) fn delete_picked(&mut self, cx: &mut Context<Self>) -> bool {
        let (section, ids) = (self.section, self.picked_ids(self.section, cx));
        if ids.len() < 2 {
            return false;
        }
        match section {
            Section::Containers => self.ask_delete_containers(ids, cx),
            Section::Images => self.ask_delete_images(ids, cx),
            Section::Volumes => self.ask_delete_volumes(ids, cx),
            _ => return false,
        }
        true
    }

    /// Starts, stops or restarts all picked containers that aren't there yet.
    fn run_picked(&mut self, verb: &'static str, cx: &mut Context<Self>) {
        for id in self.picked_ids(Section::Containers, cx) {
            let on = self.containers.iter().any(|c| c.id == id && (c.running() || c.state == "paused"));
            if on == (verb != "start") {
                self.run_container(&id, verb, cx);
            }
        }
    }

    /// What can be done with all picked rows: what it's called, its icon, and whether it deletes.
    fn picked_actions(&self, section: Section, ids: &[String]) -> Vec<(&'static str, &'static str, bool)> {
        match section {
            Section::Containers => {
                let on = self.containers.iter().filter(|c| ids.contains(&c.id) && (c.running() || c.state == "paused")).count();
                let mut all = Vec::new();
                if on < ids.len() {
                    all.push(("Start", "play", false));
                }
                if on > 0 {
                    all.extend([("Stop", "stop", false), ("Restart", "refresh", false)]);
                }
                all.push(("Delete…", "delete", true));
                all
            }
            Section::Images => vec![("Export as one tar…", "upload", false), ("Delete…", "delete", true)],
            Section::Volumes => vec![("Delete…", "delete", true)],
            _ => Vec::new(),
        }
    }

    fn do_with_picked(&mut self, what: &str, cx: &mut Context<Self>) {
        match what {
            "Start" => self.run_picked("start", cx),
            "Stop" => self.run_picked("stop", cx),
            "Restart" => self.run_picked("restart", cx),
            "Export as one tar…" => {
                let ids = self.picked_ids(Section::Images, cx);
                self.export_images(ids, cx)
            }
            _ => {
                self.delete_picked(cx);
            }
        }
    }

    /// What a right click on a row offers: for that row, or for all picked ones if it's one of them.
    pub(super) fn picked_menu(&mut self, section: Section, id: &str, cx: &mut Context<Self>) -> Vec<Item> {
        let ids = self.picked_ids(section, cx);
        if ids.len() > 1 && self.is_picked(section, id) {
            let item = |(label, icon, red): (&'static str, &'static str, bool), cx: &mut Context<Self>| {
                let i = Item::new(label).icon(icon).on_click(cx.listener(move |t, _, _, cx| t.do_with_picked(label, cx)));
                if red { i.danger() } else { i }
            };
            return self.picked_actions(section, &ids).into_iter().map(|a| item(a, cx)).collect();
        }
        match section {
            Section::Containers if self.containers.iter().any(|c| c.id == id) => self.container_items(id, cx),
            Section::Containers => self.project_items(id, cx),
            Section::Images => self.image_items(id, cx),
            Section::Volumes => self.volume_items(id, cx),
            Section::Machines => self.machine_items(id, cx),
            Section::Networks => self.network_menu(id, cx),
            Section::Builds => self.build_items(id, cx),
            Section::Kubernetes => self.cluster_menu(id, cx),
            _ => Vec::new(),
        }
    }

    fn build_items(&self, id: &str, cx: &mut Context<Self>) -> Vec<Item> {
        let Some(b) = self.builds.get(id) else { return Vec::new() };
        let (name, whole, row, over) = (b.name(), id.to_string(), Row::Build(id.to_string()), b.ended.is_some());
        vec![
            Item::new("Copy its name").icon("copy").on_click(cx.listener(move |t, _, _, cx| t.copy(name.clone(), cx))),
            Item::new("Copy its ID").icon("copy").on_click(cx.listener(move |t, _, _, cx| t.copy(whole.clone(), cx))),
            Item::separator(),
            Item::new("Delete…").icon("delete").danger().on_click(cx.listener(move |t, _, _, cx| t.ask_delete(&row, cx))).enabled(over && !self.asleep),
        ]
    }

    fn machine_items(&self, name: &str, cx: &mut Context<Self>) -> Vec<Item> {
        let Some(m) = self.machines.iter().find(|m| m.name == name) else { return Vec::new() };
        let (toggle, shell, copy, delete, on) = (m.name.clone(), m.name.clone(), m.name.clone(), Row::Machine(m.name.clone()), m.running());
        vec![
            Item::new("Open a shell in Terminal").icon("shell").on_click(move |_, _, _| data::machine_shell(&shell)).enabled(on),
            Item::new(if on { "Stop" } else { "Start" }).icon(if on { "stop" } else { "play" }).on_click(cx.listener(move |t, _, _, cx| t.machine_call(if on { "stop" } else { "start" }, toggle.clone(), cx))),
            Item::separator(),
            Item::new("Copy its name").icon("copy").on_click(cx.listener(move |t, _, _, cx| t.copy(copy.clone(), cx))),
            Item::separator(),
            Item::new("Delete…").icon("delete").danger().on_click(cx.listener(move |t, _, _, cx| t.ask_delete(&delete, cx))),
        ]
    }

    /// The page for several rows, in place of one row's.
    pub(super) fn render_picked(&mut self, cx: &mut Context<Self>) -> Option<AnyElement> {
        let section = self.section;
        let ids = self.picked_ids(section, cx);
        if ids.len() < 2 {
            return None;
        }
        let what = match section {
            Section::Containers => "containers",
            Section::Images => "images",
            Section::Volumes => "volumes",
            _ => "machines",
        };
        let size: u64 = match section {
            Section::Images => self.images.iter().filter(|i| ids.contains(&i.id)).map(|i| i.size).sum(),
            Section::Volumes => self.volumes.iter().filter(|v| ids.contains(&v.name)).filter_map(|v| v.size).sum(),
            _ => 0,
        };
        let names: Vec<(String, String)> = match section {
            Section::Containers => self.containers.iter().filter(|c| ids.contains(&c.id)).map(|c| (c.name.clone(), c.status.clone())).collect(),
            Section::Images => self.images.iter().filter(|i| ids.contains(&i.id)).map(|i| (i.name.clone(), data::fmt_bytes(i.size))).collect(),
            Section::Volumes => self.volumes.iter().filter(|v| ids.contains(&v.name)).map(|v| (v.name.clone(), v.size.map(data::fmt_bytes).unwrap_or_default())).collect(),
            _ => ids.iter().map(|i| (i.clone(), String::new())).collect(),
        };
        let title = format!("{} {what}", ids.len());
        let buttons = self.picked_actions(section, &ids).into_iter().map(|(label, _, red)| {
            let b = if red { red_button("picked-delete", label) } else { button(format!("picked-{label}"), label, false).cursor_pointer() };
            b.on_click(cx.listener(move |t, _, _, cx| t.do_with_picked(label, cx))).into_any_element()
        });
        let buttons: Vec<AnyElement> = buttons.collect();
        let mut card = info_card();
        for (i, (name, more)) in names.into_iter().enumerate() {
            card = card.child(
                div()
                    .id(("picked", i))
                    .flex()
                    .items_center()
                    .gap_3()
                    .h(px(32.))
                    .px_3()
                    .text_sm()
                    .when(i > 0, |d| d.border_t_1().border_color(white(0.04)))
                    .child(div().flex_1().min_w_0().truncate().text_color(text()).child(name))
                    .child(div().flex_none().text_xs().text_color(muted()).child(more)),
            );
        }
        let bar_top = top_bar().child(pane_title(format!("{title} picked"))).child(icon_button("picked-drop", "x", 12., "Pick none").on_click(cx.listener(|t, _, _, cx| {
            t.drop_picked(cx);
        })));
        let body = div()
            .id("picked-page")
            .flex()
            .flex_col()
            .flex_1()
            .overflow_y_scroll()
            .p_4()
            .gap_3()
            .child(div().flex().flex_col().child(div().text_size(px(20.)).text_color(text()).child(title)).when(size > 0, |d| d.child(div().text_xs().text_color(muted()).child(format!("{} together", data::fmt_bytes(size))))))
            .child(div().flex().flex_wrap().gap_2().children(buttons))
            .child(card);
        Some(div().flex().flex_col().flex_1().min_w_0().min_h_0().child(bar_top).child(body).into_any_element())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[::core::prelude::v1::test]
    fn a_range_goes_both_ways() {
        let order: Vec<String> = ["a", "b", "c", "d"].map(String::from).to_vec();
        assert_eq!(between(&order, "b", "d"), ["b", "c", "d"]);
        assert_eq!(between(&order, "c", "a"), ["a", "b", "c"]);
        assert_eq!(between(&order, "gone", "c"), ["c"]);
    }

    fn containers() -> Vec<Container> {
        let raw = json!([
            {"Id": "a", "Names": ["/a"], "State": "running", "Ports": []},
            {"Id": "b", "Names": ["/b"], "State": "exited", "Ports": []},
            {"Id": "p1", "Names": ["/p1"], "State": "running", "Ports": [], "Labels": {"com.docker.compose.project": "p"}},
            {"Id": "p2", "Names": ["/p2"], "State": "running", "Ports": [], "Labels": {"com.docker.compose.project": "p"}},
        ]);
        data::parse_containers(&raw).unwrap().0
    }

    #[::core::prelude::v1::test]
    fn clicks_pick_as_in_the_finder() {
        let mut app = TestAppContext::single();
        let (root, cx) = app.add_window_view(|window, cx| Root::new(window, cx));
        cx.run_until_parked();
        root.update(cx, |t, cx| {
            t.containers = containers();
            let order: Vec<String> = ["p", "p1", "p2", "a", "b"].map(String::from).to_vec();
            let (none, cmd, shift) = (Modifiers::none(), Modifiers { platform: true, ..Default::default() }, Modifiers { shift: true, ..Default::default() });
            let s = Section::Containers;
            assert!(!t.row_clicked(s, "a", &order, none, cx), "a plain click opens its page");
            t.selected = Some("a".into());
            assert!(t.row_clicked(s, "b", &order, cmd, cx));
            assert!(t.is_picked(s, "a") && t.is_picked(s, "b"), "the open one comes along");
            assert!(t.row_clicked(s, "p", &order, cmd, cx));
            assert!(t.is_picked(s, "p1") && t.is_picked(s, "p2") && t.is_picked(s, "p"), "a project is all its containers");
            t.row_clicked(s, "p1", &order, cmd, cx);
            assert!(!t.is_picked(s, "p1") && !t.is_picked(s, "p"));
            assert_eq!(t.picked_ids(s, cx), ["a", "b", "p2"]);
            t.row_clicked(s, "a", &order, none, cx);
            t.row_clicked(s, "p1", &order, shift, cx);
            assert_eq!(t.picked_ids(s, cx), ["a", "p1", "p2"], "from where the last click was");
            // One of them is deleted meanwhile.
            t.containers.retain(|c| c.id != "p1");
            assert_eq!(t.picked_ids(s, cx).len(), 2);
            assert!(!t.is_picked(Section::Images, "a"));
            assert!(t.drop_picked(cx) && !t.drop_picked(cx));
        });
    }

    /// "Stop" on several asks nothing, so it may only reach what's on the screen.
    #[::core::prelude::v1::test]
    fn what_the_filter_hides_is_never_picked() {
        let mut app = TestAppContext::single();
        let (root, cx) = app.add_window_view(|window, cx| Root::new(window, cx));
        cx.run_until_parked();
        root.update(cx, |t, cx| {
            t.containers = containers();
            let s = Section::Containers;
            t.pick_all(cx);
            assert_eq!(t.picked_ids(s, cx), ["a", "b", "p1", "p2"]);
            t.search = "p1".into();
            assert_eq!(t.picked_ids(s, cx), ["p1"], "a filter typed later hides the others");
            t.pick_all(cx);
            t.search.clear();
            assert_eq!(t.picked_ids(s, cx), ["p1"], "its project's row doesn't bring the others along");
            t.search = "p1".into();
            t.drop_picked(cx);
            t.row_clicked(s, "p", &["p".to_string(), "p1".to_string()], Modifiers { shift: true, ..Default::default() }, cx);
            t.search.clear();
            assert_eq!(t.picked_ids(s, cx), ["p1"]);
        });
    }
}
