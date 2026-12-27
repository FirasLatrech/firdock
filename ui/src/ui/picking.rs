//! Picking several rows at once, and what a right click on one offers.
use super::*;
use crate::menu::Item;

impl Root {
    /// A click on a row, given all rows as shown. True when it was meant for picking several.
    pub(super) fn row_clicked(&mut self, _: Section, _: &str, _: &[String], _: Modifiers, _: &mut Context<Self>) -> bool {
        false
    }

    pub(super) fn is_picked(&self, _: Section, _: &str) -> bool {
        false
    }

    pub(super) fn picked_menu(&mut self, section: Section, id: &str, cx: &mut Context<Self>) -> Vec<Item> {
        let copy = |label: &str, value: String, cx: &mut Context<Self>| Item::new(label.to_string()).icon("copy").on_click(cx.listener(move |t, _, _, cx| t.copy(value.clone(), cx)));
        let delete = |row: Row, cx: &mut Context<Self>| Item::new("Delete…").icon("delete").danger().keys_of(commands::Delete).on_click(cx.listener(move |t, _, _, cx| t.ask_delete(&row, cx)));
        let mut items = Vec::new();
        if section == Section::Containers {
            if let Some(c) = self.containers.iter().find(|c| c.id == id).cloned() {
                let (a, b, run, on) = (c.id.clone(), c.id.clone(), c.running(), c.running() || c.state == "paused");
                let domain = c.domain();
                if run {
                    items.push(Item::new("Open in browser").icon("globe").keys_of(commands::OpenInBrowser).on_click(move |_, _, _| data::open_url(&format!("https://{domain}"))));
                    items.push(Item::new("Open terminal").icon("shell").keys_of(commands::OpenShell).on_click(cx.listener(|t, _, window, cx| t.show_tab(Tab::Terminal, window, cx))));
                    items.push(Item::separator());
                }
                items.push(Item::new(if on { "Stop" } else { "Start" }).icon(if on { "stop" } else { "play" }).keys_of(commands::StartStop).on_click(cx.listener(move |t, _, _, cx| t.run_container(&a, if on { "stop" } else { "start" }, cx))));
                items.push(Item::new("Restart").icon("refresh").keys_of(commands::Restart).enabled(true).on_click(cx.listener(move |t, _, _, cx| t.run_container(&b, "restart", cx))).enabled(run));
                items.extend([Item::separator(), copy("Copy name", c.name.clone(), cx), copy("Copy ID", c.id.chars().take(12).collect(), cx), copy("Copy address", c.domain(), cx), Item::separator(), delete(Row::Container(c.id.clone(), false), cx)]);
            } else {
                let (name, on) = (id.to_string(), self.containers.iter().any(|c| c.project.as_deref() == Some(id) && c.running()));
                items.push(Item::new(if on { "Stop all" } else { "Start all" }).icon(if on { "stop" } else { "play" }).on_click(cx.listener(move |t, _, _, cx| t.run_project(&name, if on { "stop" } else { "start" }, cx))));
                items.extend([copy("Copy name", id.to_string(), cx), Item::separator(), delete(Row::Project(id.to_string()), cx)]);
            }
            return items;
        }
        if section == Section::Machines {
            let Some(m) = self.machines.iter().find(|m| m.name == id).cloned() else { return items };
            let (name, shell, on) = (m.name.clone(), m.name.clone(), m.running());
            items.push(Item::new("Open a shell in Terminal").icon("shell").on_click(move |_, _, _| data::machine_shell(&shell)).enabled(on));
            items.push(Item::new(if on { "Stop" } else { "Start" }).icon(if on { "stop" } else { "play" }).keys_of(commands::StartStop).on_click(cx.listener(move |t, _, _, cx| t.machine_call(if on { "stop" } else { "start" }, name.clone(), cx))));
            items.extend([Item::separator(), copy("Copy name", m.name.clone(), cx), Item::separator(), delete(Row::Machine(m.name.clone()), cx)]);
            return items;
        }
        if section == Section::Networks {
            return self.network_menu(id, cx);
        }
        if section == Section::Builds {
            let Some(b) = self.builds.get(id) else { return items };
            let over = b.ended.is_some();
            return vec![copy("Copy name", b.name(), cx), copy("Copy ID", id.to_string(), cx), Item::separator(), delete(Row::Build(id.to_string()), cx).enabled(over && !self.asleep)];
        }
        let row = if section == Section::Images { Row::Image(id.to_string()) } else { Row::Volume(id.to_string()) };
        let label = self.images.iter().find(|i| i.id == id).map_or(id.to_string(), |i| i.name.clone());
        vec![copy("Copy name", label, cx), Item::separator(), delete(row, cx)]
    }
}
