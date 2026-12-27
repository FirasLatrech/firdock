//! What the keys and the menu bar do in the window, and where the keyboard goes: the sidebar, the filter, the
//! list, the tabs and the page are the stops of Tab, and a dialog keeps it to itself.
use super::*;
use crate::commands::*;

impl Root {
    /// Whether something lies over the window that has to be answered or closed first.
    pub(super) fn dialog(&self) -> bool {
        let mine = self.confirm.is_some() || self.sheet.is_some() || self.import.is_some() || self.details.is_some() || self.palette.is_some();
        mine || self.networks.asks() || self.welcome.is_some() || self.setup.question.is_some()
    }

    /// Gives a dialog the keyboard as it opens, and gives it back when it has closed.
    pub(super) fn follow_dialogs(&mut self, window: &mut Window, cx: &App) {
        let open = self.dialog();
        if open == self.dialog_open {
            return;
        }
        self.dialog_open = open;
        if open {
            self.before_dialog = window.focused(cx).filter(|f| *f != self.dialog_focus);
            // The other ones have a field that takes it.
            if self.confirm.is_some() || self.import.is_some() || self.networks.picks() || self.welcome.is_some() || self.setup.question.is_some() {
                window.focus(&self.dialog_focus);
            }
            if let Some(field) = self.setup.field(cx) {
                window.focus(&field);
            }
        } else {
            window.focus(self.before_dialog.take().as_ref().unwrap_or(&self.list_focus));
        }
    }

    /// Closes what lies on top. Escape does this, and on the bare window it goes back to the list.
    fn escape(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.palette.take().is_some() || self.details.take().is_some() || self.confirm.take().is_some() || self.sheet.take().is_some() || self.networks.close() || self.setup.question.take().is_some() {
        } else if self.welcome.is_some() {
            self.leave_welcome(cx);
        } else if self.import.as_ref().is_some_and(|i| !i.running) {
            self.import = None;
        } else if self.import.is_some() {
            return;
        } else if self.resources {
            self.resources = false;
        } else if self.toast.take().is_some() {
        } else if self.list_focus.is_focused(window) {
            // In the list it shows everything again.
            self.search_input.update(cx, |i, cx| i.clear(cx));
        } else {
            window.focus(&self.list_focus);
        }
        cx.notify();
    }

    /// Keys that nothing with the keyboard wanted.
    pub(super) fn key_down(&mut self, e: &KeyDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        let m = e.keystroke.modifiers;
        match e.keystroke.key.as_str() {
            "tab" if m.shift && !m.control => window.focus_prev(),
            "tab" if !m.modified() => window.focus_next(),
            "escape" => self.escape(window, cx),
            // With the keyboard nowhere in particular, the arrows mean the list. A folder may be on its way, though.
            "up" | "down" if !m.modified() && !self.dialog() && !self.tabs_focus.is_focused(window) && !self.files_focus.is_focused(window) => {
                window.focus(&self.list_focus);
                return self.list_key(e, window, cx);
            }
            _ => return,
        }
        cx.stop_propagation();
    }

    pub(super) fn go_to_section(&mut self, i: usize, window: &mut Window, cx: &mut Context<Self>) {
        let Some((section, ..)) = SECTIONS.get(i) else { return };
        self.open_section(*section, cx);
        window.focus(&self.list_focus);
    }

    pub(super) fn open_section(&mut self, section: Section, cx: &mut Context<Self>) {
        if self.section != section {
            self.section = section;
            self.setup.looked = false;
            self.search_input.update(cx, |i, cx| i.clear(cx));
            self.list_scroll = UniformListScrollHandle::new();
            self.keep_tab();
            self.show_current();
            // Sizes are only measured while they can be seen.
            if section == Section::Volumes {
                self.refresh.unbounded_send(()).ok();
            }
            self.remember(cx);
        }
        cx.notify();
    }

    fn nav_key(&mut self, e: &KeyDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        let at = SECTIONS.iter().position(|s| s.0 == self.section).unwrap_or(0);
        let to = match e.keystroke.key.as_str() {
            "up" => at.saturating_sub(1),
            "down" => (at + 1).min(SECTIONS.len() - 1),
            "home" => 0,
            "end" => SECTIONS.len() - 1,
            "enter" | "right" => return self.enter_list(window, cx),
            _ => return,
        };
        cx.stop_propagation();
        self.open_section(SECTIONS[to].0, cx);
    }

    /// The column of sections, as one stop of Tab.
    pub(super) fn nav(&self, cx: &mut Context<Self>) -> Stateful<Div> {
        div().id("nav").rounded_lg().border_1().border_color(white(0.)).track_focus(&self.nav_focus).focus_visible(ring).on_key_down(cx.listener(Self::nav_key))
    }

    /// The tabs of the page that's open.
    pub(super) fn tabs(&self) -> &'static [(Tab, &'static str)] {
        match (self.section, self.current()) {
            (_, None) => &[],
            (Section::Containers, Some(Row::Project(_))) => &[(Tab::Logs, "Logs")],
            (Section::Containers, _) => &[(Tab::Logs, "Logs"), (Tab::Terminal, "Terminal"), (Tab::Files, "Files"), (Tab::Info, "Info")],
            (Section::Volumes, _) => &[(Tab::Files, "Files"), (Tab::Info, "Info")],
            (Section::Machines, _) => &[(Tab::Terminal, "Terminal"), (Tab::Files, "Files"), (Tab::Info, "Info")],
            (Section::Builds, _) => &[(Tab::Steps, "Steps"), (Tab::Logs, "Log"), (Tab::Info, "Info")],
            (Section::Images | Section::Networks | Section::Activity | Section::Settings, _) => &[],
        }
    }

    /// Another kind of page may not have the tab that was open.
    pub(super) fn keep_tab(&mut self) {
        let tabs = self.tabs();
        if !tabs.is_empty() && !tabs.iter().any(|t| t.0 == self.tab) {
            self.tab = if self.section == Section::Builds { Tab::Steps } else if tabs.iter().any(|t| t.0 == Tab::Files) && self.section == Section::Volumes { Tab::Files } else { tabs.last().map_or(Tab::Info, |t| t.0) };
        }
    }

    pub(super) fn show_tab(&mut self, tab: Tab, window: &mut Window, cx: &mut Context<Self>) {
        if self.tabs().iter().any(|t| t.0 == tab) {
            self.tab = tab;
            self.remember(cx);
            self.enter_page(window, cx);
        }
    }

    fn step_tab(&mut self, back: bool, window: &mut Window, cx: &mut Context<Self>) {
        let tabs = self.tabs();
        let Some(at) = tabs.iter().position(|t| t.0 == self.tab) else { return };
        self.tab = tabs[(at + if back { tabs.len() - 1 } else { 1 }) % tabs.len()].0;
        self.remember(cx);
        // The keyboard stays with the list or the tabs. From inside a page it goes to the next page.
        if !self.list_focus.is_focused(window) && !self.tabs_focus.is_focused(window) {
            self.enter_page(window, cx);
        }
        cx.notify();
    }

    fn tabs_key(&mut self, e: &KeyDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        match e.keystroke.key.as_str() {
            "left" => self.step_tab(true, window, cx),
            "right" => self.step_tab(false, window, cx),
            "enter" | "down" => self.enter_page(window, cx),
            _ => return,
        }
        cx.stop_propagation();
    }

    pub(super) fn tab_bar(&self, cx: &mut Context<Self>) -> Stateful<Div> {
        let tabs = self.tabs().iter().map(|(tab, label)| self.tab_button(*tab, label, cx).into_any_element()).collect::<Vec<_>>();
        div().id("tabs").flex().flex_none().gap(px(2.)).rounded_lg().border_1().border_color(white(0.)).track_focus(&self.tabs_focus).focus_visible(ring).on_key_down(cx.listener(Self::tabs_key)).children(tabs)
    }

    /// Gives the keyboard to what the page shows.
    pub(super) fn enter_page(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        cx.notify();
        if self.section == Section::Activity {
            if let Some(row) = self.current() {
                self.open_from_activity(&row, window, cx);
            }
        }
        if self.tabs().is_empty() {
            return;
        }
        match self.tab {
            Tab::Logs if self.section == Section::Builds => self.enter_build_log(window, cx),
            Tab::Logs => window.focus(&self.logs.read(cx).pane.read(cx).focus),
            // It may not be there yet, so it takes the keyboard when it is.
            Tab::Terminal => self.enter_terminal = true,
            Tab::Files => window.focus(&self.files_focus),
            Tab::Info | Tab::Steps => window.focus(&self.tabs_focus),
        }
    }

    fn find(&mut self, _: &Find, window: &mut Window, cx: &mut Context<Self>) {
        let logs = self.logs.read(cx).filter.clone();
        let in_logs = self.shows_logs();
        // In the page of a log it's the log that's filtered. A second time it's the other field's turn.
        let in_page = self.logs.read(cx).pane.read(cx).focus.is_focused(window) || self.tabs_focus.is_focused(window);
        let to_logs = in_logs && !logs.read(cx).focus.is_focused(window) && (in_page || self.search_input.read(cx).focus.is_focused(window));
        let field = if to_logs { logs } else { self.search_input.clone() };
        field.update(cx, |f, cx| f.enter(window, cx));
    }

    pub(super) fn shows_logs(&self) -> bool {
        self.engine == Engine::Running && self.section == Section::Containers && self.tab == Tab::Logs && self.current().is_some()
    }

    fn refresh_all(&mut self, _: &Refresh, _: &mut Window, cx: &mut Context<Self>) {
        self.refresh.unbounded_send(()).ok();
        if let Some(f) = self.files.as_ref().filter(|_| self.tab == Tab::Files) {
            let (target, path) = (f.target.clone(), f.path.clone());
            self.load_files(target, path, cx);
        }
    }

    fn start_stop(&mut self, _: &StartStop, _: &mut Window, cx: &mut Context<Self>) {
        match self.current() {
            Some(Row::Container(id, _)) => {
                let on = self.containers.iter().any(|c| c.id == id && (c.running() || c.state == "paused"));
                self.run_container(&id, if on { "stop" } else { "start" }, cx);
            }
            Some(Row::Project(p)) => {
                let on = self.containers.iter().any(|c| c.project.as_ref() == Some(&p) && c.running());
                self.run_project(&p, if on { "stop" } else { "start" }, cx);
            }
            Some(Row::Machine(m)) => {
                let on = self.machines.iter().any(|x| x.name == m && x.running());
                self.machine_call(if on { "stop" } else { "start" }, m, cx);
            }
            _ => {}
        }
    }

    fn restart(&mut self, _: &Restart, _: &mut Window, cx: &mut Context<Self>) {
        match self.current() {
            Some(Row::Container(id, _)) => self.run_container(&id, "restart", cx),
            Some(Row::Project(p)) => self.run_project(&p, "restart", cx),
            Some(Row::Machine(m)) => self.machine_call("restart", m, cx),
            _ => {}
        }
    }

    fn open_in_browser(&mut self, _: &OpenInBrowser, _: &mut Window, _: &mut Context<Self>) {
        if let Some(c) = self.current_container() {
            data::open_url(&format!("https://{}", c.domain()));
        }
    }

    pub(super) fn current_container(&self) -> Option<&Container> {
        self.containers.iter().find(|c| Some(&c.id) == self.selected.as_ref()).filter(|_| self.section == Section::Containers)
    }

    /// Whether what's open runs. None when it isn't something that could.
    pub(super) fn current_runs(&self) -> Option<bool> {
        match self.current()? {
            Row::Container(id, _) => self.containers.iter().find(|c| c.id == id).map(Container::running),
            Row::Project(p) => Some(self.containers.iter().any(|c| c.project.as_ref() == Some(&p) && c.running())),
            Row::Machine(m) => self.machines.iter().find(|x| x.name == m).map(Machine::running),
            _ => None,
        }
    }

    /// Everything the menu bar and the keys can do right now. What isn't here is grey in the menus.
    pub(super) fn commands(&self, window: Div, cx: &mut Context<Self>) -> Div {
        if self.dialog() {
            return window;
        }
        let on = self.engine == Engine::Running;
        let has_list = self.section != Section::Settings;
        let runs = self.current_runs().filter(|_| on);
        let shell = runs == Some(true) && self.tabs().iter().any(|t| t.0 == Tab::Terminal);
        let logs = self.shows_logs();
        window
            .on_action(cx.listener(|t, s: &ShowSection, window, cx| t.go_to_section(s.0, window, cx)))
            .on_action(cx.listener(|t, _: &Palette, window, cx| t.open_palette(window, cx)))
            .when(update::running_app().is_some(), |d| d.on_action(cx.listener(|t, _: &CheckForUpdates, _, cx| t.check_updates(true, cx))))
            .when(on && has_list, |d| d.on_action(cx.listener(Self::find)))
            .when(on, |d| {
                d.on_action(cx.listener(Self::refresh_all)).on_action(cx.listener(|t, _: &ImportWork, _, cx| t.open_import(cx))).on_action(cx.listener(|t, _: &NewMachine, window, cx| {
                    t.open_section(Section::Machines, cx);
                    if t.creating.is_none() {
                        t.open_sheet(window, cx);
                    }
                }))
            })
            .when(on && self.current().is_some(), |d| d.on_action(cx.listener(|t, _: &Delete, _, cx| t.delete_current(cx))))
            .when(!self.tabs().is_empty(), |d| d.on_action(cx.listener(|t, _: &NextTab, window, cx| t.step_tab(false, window, cx))).on_action(cx.listener(|t, _: &PreviousTab, window, cx| t.step_tab(true, window, cx))))
            .when(runs.is_some(), |d| d.on_action(cx.listener(Self::start_stop)))
            .when(runs == Some(true), |d| d.on_action(cx.listener(Self::restart)))
            .when(shell, |d| d.on_action(cx.listener(|t, _: &OpenShell, window, cx| t.show_tab(Tab::Terminal, window, cx))))
            .when(runs == Some(true) && self.current_container().is_some(), |d| d.on_action(cx.listener(Self::open_in_browser)))
            .when(logs, |d| {
                d.on_action(cx.listener(|t, _: &ToggleWrap, _, cx| t.logs.update(cx, |l, cx| l.toggle_wrap(cx))))
                    .on_action(cx.listener(|t, _: &ToggleTimes, _, cx| t.logs.update(cx, |l, cx| l.toggle_clock(cx))))
                    .on_action(cx.listener(|t, _: &PreviousError, _, cx| t.logs.update(cx, |l, cx| l.jump(true, cx))))
                    .on_action(cx.listener(|t, _: &NextError, _, cx| t.logs.update(cx, |l, cx| l.jump(false, cx))))
            })
    }

    fn delete_current(&mut self, cx: &mut Context<Self>) {
        if let Some(row) = self.current() {
            self.ask_delete(&row, cx);
        }
    }

    /// Names what would be deleted, and asks.
    pub(super) fn ask_delete(&mut self, row: &Row, cx: &mut Context<Self>) {
        let confirm = |title: String, body: String, action: Action| Some(Confirm { title, body, action });
        self.confirm = match row {
            Row::Container(id, _) => self.containers.iter().find(|c| c.id == *id).and_then(|c| {
                let runs = if c.running() { "It's running and gets stopped first. " } else { "" };
                confirm(format!("Delete the container {}?", c.name), format!("{runs}What it wrote outside of volumes is deleted with it. Volumes and images stay."), Action::DeleteContainer(id.clone()))
            }),
            Row::Project(p) => {
                let members: Vec<&Container> = self.containers.iter().filter(|c| c.project.as_ref() == Some(p)).collect();
                let names = members.iter().map(|c| c.label()).collect::<Vec<_>>().join(", ");
                confirm(format!("Delete the project {p}?"), format!("This deletes its {}: {names}. Volumes and images stay.", plural(members.len(), "container")), Action::DeleteProject(members.iter().map(|c| c.id.clone()).collect()))
            }
            Row::Image(id) => self.images.iter().find(|i| i.id == *id).and_then(|i| confirm(format!("Delete the image {}?", i.name), format!("This frees up to {}. You can pull or build it again later.", data::fmt_bytes(i.size)), Action::DeleteImage(id.clone()))),
            Row::Volume(v) => {
                let users = self.volume_users(v);
                let body = if users.is_empty() { "Its data is deleted for good.".to_string() } else { format!("{} still uses it, so Docker will refuse. Delete that container first.", users.join(", ")) };
                confirm(format!("Delete the volume {v}?"), body, Action::DeleteVolume(v.clone()))
            }
            Row::Machine(m) => confirm(format!("Delete the machine {m}?"),  "Everything in it is deleted for good. Files in your Mac folders stay.".into(), Action::DeleteMachine(m.clone())),
            Row::Network(id) => return self.ask_to_delete_network(id, cx),
            Row::Build(id) => self.builds.get(id).filter(|b| b.ended.is_some()).and_then(|b| confirm(format!("Delete the build of {} from the history?", b.name()), "Its steps and its log are deleted. What it made stays.".into(), Action::DeleteBuild(id.clone()))),
            Row::Making => None,
        };
        cx.notify();
    }
}
