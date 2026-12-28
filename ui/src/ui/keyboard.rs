//! What the keys and the menu bar do in the window, and where the keyboard goes: the sidebar, the filter, the
//! list, the tabs and the page are the stops of Tab, and a dialog keeps it to itself.
use super::*;
use crate::commands::*;

/// Whether the keyboard is in a text field or a terminal.
fn types(window: &Window) -> bool {
    window.context_stack().iter().any(|c| c.contains("TextInput") || c.contains("Terminal"))
}

impl Root {
    /// Whether something lies over the window that has to be answered or closed first.
    pub(super) fn dialog(&self) -> bool {
        let mine = self.confirm.is_some() || self.sheet.is_some() || self.import.is_some() || self.details.is_some() || self.palette.is_some();
        mine || self.networks.asks() || self.welcome.is_some() || self.setup.question.is_some() || self.actions.dialog()
    }

    /// Gives a dialog the keyboard as it opens, and gives it back when it has closed.
    pub(super) fn follow_dialogs(&mut self, window: &mut Window, cx: &App) {
        let open = self.dialog();
        if open == self.dialog_open {
            return;
        }
        self.dialog_open = open;
        if open {
            self.before_dialog = window.focused(cx).filter(|f| *f != self.dialog_focus).map(|f| (f, window.is_focus_visible()));
            // In a question, a ring says which button Tab has chosen. None is yet, but VoiceOver says which one has
            // the keyboard, and that's the one Return has to press then.
            if self.confirm.is_some() || self.actions.ask.is_some() || self.setup.question.is_some() {
                window.set_focus_visible(voice_over_runs());
            }
            // The other ones have a field that takes it.
            if self.confirm.is_some() || self.import.is_some() || self.networks.picks() || self.welcome.is_some() || self.setup.question.is_some() || self.actions.ask.is_some() {
                window.focus(&self.dialog_focus);
            }
            if let Some(field) = self.setup.field(cx) {
                window.focus(&field);
            }
        } else {
            let (focus, ring) = self.before_dialog.take().unwrap_or_else(|| (self.list_focus.clone(), false));
            window.focus(&focus);
            window.set_focus_visible(ring || window.is_focus_visible());
        }
    }

    /// The keys of a question before something that can't be undone. The keyboard starts on Cancel. Until Tab has
    /// chosen a button, Return says yes and a stray space does nothing. After that, both press what has the ring.
    pub(super) fn question(card: Stateful<Div>, yes: impl Fn(&mut Root, &mut Window, &mut Context<Root>) + 'static, cx: &mut Context<Self>) -> Stateful<Div> {
        card.capture_key_down(cx.listener(move |t, e: &KeyDownEvent, window, cx| {
            let key = e.keystroke.key.as_str();
            if window.is_focus_visible() || e.keystroke.modifiers.modified() || !matches!(key, "enter" | "space") {
                return;
            }
            cx.stop_propagation();
            if key == "enter" && !e.is_held {
                yes(t, window, cx);
            }
        }))
    }

    /// Closes what lies on top. Escape does this, and on the bare window it goes back to the list.
    fn escape(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.palette.take().is_some() || self.details.take().is_some() || self.confirm.take().is_some() || self.sheet.take().is_some() || self.actions.close_top() || self.networks.close() || self.setup.question.take().is_some() {
        } else if self.welcome.is_some() {
            self.leave_welcome(cx);
        } else if self.import.as_ref().is_some_and(|i| !i.running) {
            self.import = None;
        } else if self.import.is_some() {
            return;
        } else if self.resources {
            self.resources = false;
        } else if self.toast.take().is_some() || self.drop_picked(cx) {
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
            // With the keyboard nowhere in particular, the arrows mean the list. A folder may be on its way, though,
            // and whoever is typing doesn't want to open something else.
            "up" | "down" if !m.modified() && !self.dialog() && !types(window) && !self.tabs_focus.is_focused(window) && !self.files_focus.is_focused(window) => {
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
            // The steps say why a build failed. Its log, where one may come from, doesn't.
            if section == Section::Builds {
                self.tab = Tab::Steps;
            }
            self.show_current(cx);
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
        div().id("nav").access(|a| a.role(AccessRole::TabGroup).label("Sections")).rounded_lg().border_1().border_color(white(0.)).track_focus(&self.nav_focus).focus_visible(ring).on_key_down(cx.listener(Self::nav_key))
    }

    /// The tabs of the page that's open.
    pub(super) fn tabs(&self) -> &'static [(Tab, &'static str)] {
        match (self.section, self.current()) {
            (_, None) => &[],
            (Section::Containers, Some(Row::Project(_))) => &[(Tab::Logs, "Logs"), (Tab::Info, "Services")],
            (Section::Containers, _) => &[(Tab::Logs, "Logs"), (Tab::Terminal, "Terminal"), (Tab::Files, "Files"), (Tab::Info, "Info")],
            (Section::Volumes, _) => &[(Tab::Files, "Files"), (Tab::Info, "Info")],
            (Section::Machines, _) => &[(Tab::Terminal, "Terminal"), (Tab::Files, "Files"), (Tab::Info, "Info")],
            (Section::Builds, _) => &[(Tab::Steps, "Steps"), (Tab::Logs, "Log"), (Tab::Info, "Info")],
            (Section::Kubernetes, Some(Row::Kube(key))) if self.is_pod(&key) => &[(Tab::Logs, "Logs"), (Tab::Info, "Info")],
            (Section::Kubernetes | Section::Images | Section::Networks | Section::Activity | Section::Settings | Section::CleanUp, _) => &[],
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
        div().id("tabs").access(|a| a.role(AccessRole::TabGroup).label("Views")).flex().flex_none().gap(px(2.)).rounded_lg().border_1().border_color(white(0.)).track_focus(&self.tabs_focus).focus_visible(ring).on_key_down(cx.listener(Self::tabs_key)).children(tabs)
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
        let with_log = match self.current() {
            Some(Row::Kube(key)) => self.is_pod(&key),
            row => self.section == Section::Containers && row.is_some(),
        };
        self.engine == Engine::Running && self.tab == Tab::Logs && with_log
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
            crate::mac::open(&details::front_door(c));
        } else if let Some(door) = self.cluster_door() {
            crate::mac::open(&door);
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
            .when(on, |d| {
                d.on_action(cx.listener(|t, _: &SelectAll, window, cx| {
                    if t.list_focus.is_focused(window) {
                        t.pick_all(cx);
                    }
                }))
            })
            .when(!self.tabs().is_empty(), |d| d.on_action(cx.listener(|t, _: &NextTab, window, cx| t.step_tab(false, window, cx))).on_action(cx.listener(|t, _: &PreviousTab, window, cx| t.step_tab(true, window, cx))))
            .when(runs.is_some(), |d| d.on_action(cx.listener(Self::start_stop)))
            .when(runs == Some(true), |d| d.on_action(cx.listener(Self::restart)))
            .when(shell, |d| d.on_action(cx.listener(|t, _: &OpenShell, window, cx| t.show_tab(Tab::Terminal, window, cx))))
            .when(runs == Some(true) && self.current_container().is_some() || on && self.cluster_door().is_some(), |d| d.on_action(cx.listener(Self::open_in_browser)))
            .when(logs, |d| {
                d.on_action(cx.listener(|t, _: &ToggleWrap, _, cx| t.logs.update(cx, |l, cx| l.toggle_wrap(cx))))
                    .on_action(cx.listener(|t, _: &ToggleTimes, _, cx| t.logs.update(cx, |l, cx| l.toggle_clock(cx))))
                    .on_action(cx.listener(|t, _: &PreviousError, _, cx| t.logs.update(cx, |l, cx| l.jump(true, cx))))
                    .on_action(cx.listener(|t, _: &NextError, _, cx| t.logs.update(cx, |l, cx| l.jump(false, cx))))
            })
    }

    fn delete_current(&mut self, cx: &mut Context<Self>) {
        if let Some(row) = self.current().filter(|_| !self.delete_picked(cx)) {
            self.ask_delete(&row, cx);
        }
    }

    /// Names what would be deleted, and asks.
    pub(super) fn ask_delete(&mut self, row: &Row, cx: &mut Context<Self>) {
        match row {
            Row::Container(id, _) => self.ask_delete_containers(vec![id.clone()], cx),
            Row::Project(p) => self.ask_down(p, cx),
            Row::Image(id) => self.ask_delete_images(vec![id.clone()], cx),
            Row::Volume(v) => self.ask_delete_volumes(vec![v.clone()], cx),
            Row::Machine(m) => {
                self.confirm = Some(Confirm { title: format!("Delete the machine {m}?"), body: "Everything in it is deleted for good. Files in your Mac folders stay.".into(), action: Action::DeleteMachine(m.clone()) });
            }
            Row::Network(id) => return self.ask_to_delete_network(id, cx),
            Row::Kube(key) => return self.ask_delete_pod(key, cx),
            Row::Build(id) => {
                if let Some(b) = self.builds.get(id).filter(|b| b.ended.is_some()) {
                    self.confirm = Some(Confirm { title: format!("Delete the build of {} from the history?", b.name()), body: "Its steps and its log are deleted. What it made stays.".into(), action: Action::DeleteBuild(id.clone()) });
                }
            }
            Row::Making | Row::Pull(_) => {}
        }
        cx.notify();
    }
}
