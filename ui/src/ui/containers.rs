//! What's shown of a container, and of a Compose project.
use super::*;

/// Compose is told which container is meant by its service; the ID stays the same until it's made again.
fn log_name(c: &Container) -> SharedString {
    c.label().to_string().into()
}

impl Root {
    pub(super) fn render_container(&mut self, c: Container, window: &mut Window, cx: &mut Context<Self>) -> AnyElement {
        let running = c.running();
        let on = running || c.state == "paused";
        let busy = self.busy.get(&c.id).copied();
        let (id, id2, domain) = (c.id.clone(), c.id.clone(), c.domain());
        let row = Row::Container(c.id.clone(), c.project.is_some());
        let roomy = self.page_width >= ROOMY;
        let bar = top_bar()
            .child(pane_title(c.label().to_string()))
            .child(self.tab_bar(cx))
            .child(div().flex_none().w(px(4.)))
            .when(running && roomy, |d| {
                d.child(icon_button("web", "globe", 14., tip_keys("Open in browser", "⌘O")).on_click(move |_, _, _| data::open_url(&format!("https://{domain}"))))
                    .child(icon_button("restart", "refresh", 14., tip_keys("Restart", "⇧⌘R")).on_click(cx.listener(move |t, _, _, cx| t.run_container(&id2, "restart", cx))))
            })
            .child(match busy {
                Some(b) => div().id("busy").flex().flex_none().items_center().justify_center().size(px(26.)).child(icon("loading", 14.).text_color(accent())).tooltip(tip(format!("{b}…"))),
                None => icon_button("runstop", if on { "stop" } else { "play" }, 14., tip_keys(if on { "Stop" } else { "Start" }, "⌘.")).on_click(cx.listener(move |t, _, _, cx| t.run_container(&id, if on { "stop" } else { "start" }, cx))),
            })
            .map(|d| {
                if roomy {
                    return d.child(icon_button("delete", "delete", 14., tip_keys("Delete container", "⌘⌫")).on_click(cx.listener(move |t, _, _, cx| t.ask_delete(&row, cx))));
                }
                let (root, id) = (cx.entity(), c.id.clone());
                d.child(menu::button(icon_button("page-more", "more", 14., "More"), move |_, cx| root.update(cx, |t, cx| t.picked_menu(Section::Containers, &id, cx))))
            });
        let body = match self.tab {
            Tab::Logs => self.render_logs(&[&c], cx),
            Tab::Terminal => self.render_terminal(format!("container:{}", c.id), data::container_shell_argv(&c.id), running, window, cx),
            Tab::Files => self.render_files(Target { kind: "container", name: c.id.clone() }, running, window, cx),
            Tab::Info | Tab::Steps => self.render_info(&c, cx),
        };
        let end = self.render_end(&c, cx);
        div().flex().flex_col().flex_1().min_w_0().min_h_0().child(bar).child(body).children(end).into_any_element()
    }

    /// Something went wrong with it: what, and what to do. Below its log, where the last lines say more.
    fn render_end(&mut self, c: &Container, cx: &mut Context<Self>) -> Option<AnyElement> {
        let killed = !c.running() && c.exit_code() == Some(137);
        if !matches!(self.tab, Tab::Logs | Tab::Info) || c.trouble().is_none() && !killed || self.busy.contains_key(&c.id) {
            return None;
        }
        // Asked once for each time it ends.
        let key = format!("{}{}", c.id, c.exit_code().unwrap_or(0));
        if !c.running() && !self.ends.contains_key(&key) {
            self.ends.insert(key.clone(), String::new());
            let (id, key) = (c.id.clone(), key.clone());
            cx.spawn(async move |this, cx| {
                let why = cx.background_spawn(async move { data::why_ended(&id) }).await;
                let _ = this.update(cx, |t, cx| {
                    if let Some(why) = why {
                        t.ends.insert(key, why);
                        cx.notify();
                    }
                });
            })
            .detach();
        }
        let why = self.ends.get(&key).cloned().unwrap_or_default();
        if killed && why.is_empty() {
            return None;
        }
        let ago = c.status.split_once(") ").map(|(_, ago)| ago.trim_end_matches(" ago").to_string()).filter(|_| !c.running());
        let title = if c.running() { c.trouble().unwrap_or_default() } else { format!("Stopped with an error{}", ago.map_or(String::new(), |a| format!(" {a} ago"))) };
        let (id, color) = (c.id.clone(), if c.running() { amber() } else { red() });
        let hint = if c.running() { "Its log may say why.".to_string() } else { why };
        Some(
            div()
                .id("ended")
                .flex()
                .flex_none()
                .items_center()
                .gap_3()
                .m_2()
                .pl_3()
                .pr_2()
                .py_2()
                .rounded_lg()
                .bg(Hsla::from(color).opacity(0.1))
                .border_1()
                .border_color(Hsla::from(color).opacity(0.3))
                .child(icon("alert", 16.).text_color(color))
                .child(div().flex_1().min_w_0().child(div().text_sm().text_color(text()).child(title)).when(!hint.is_empty(), |d| d.child(div().text_xs().text_color(muted()).child(hint))))
                .child(button("start-again", if c.running() { "Restart" } else { "Start again" }, false).h(px(26.)).text_xs().on_click(cx.listener(move |t, _, _, cx| t.run_container(&id, "restart", cx))))
                .into_any_element(),
        )
    }

    /// The log of these containers. While the list is walked through nothing is asked of Docker.
    pub(super) fn render_logs(&mut self, of: &[&Container], cx: &mut Context<Self>) -> AnyElement {
        let of: Vec<(String, SharedString, bool)> = of.iter().map(|c| (c.id.clone(), log_name(c), c.running())).collect();
        if !self.walking {
            self.logs.update(cx, |l, cx| l.show(&of, cx));
        } else if !self.logs.read(cx).is_of(&of) {
            return div().flex_1().into_any_element();
        }
        div().flex_1().min_h_0().child(self.logs.clone()).into_any_element()
    }

    /// A Compose project: the logs of all its containers as one.
    pub(super) fn render_project(&mut self, project: String, cx: &mut Context<Self>) -> AnyElement {
        let members: Vec<Container> = self.containers.iter().filter(|c| c.project.as_ref() == Some(&project)).cloned().collect();
        let on = members.iter().any(Container::running);
        let (p, p2, row) = (project.clone(), project.clone(), Row::Project(project.clone()));
        let bar = top_bar()
            .child(pane_title(project))
            .child(self.tab_bar(cx))
            .child(div().flex_none().w(px(4.)))
            .when(on, |d| d.child(icon_button("p-restart", "refresh", 14., tip_keys("Restart all", "⇧⌘R")).on_click(cx.listener(move |t, _, _, cx| t.run_project(&p2, "restart", cx)))))
            .child(icon_button("p-run", if on { "stop" } else { "play" }, 14., tip_keys(if on { "Stop all" } else { "Start all" }, "⌘.")).on_click(cx.listener(move |t, _, _, cx| t.run_project(&p, if on { "stop" } else { "start" }, cx))))
            .child(icon_button("p-delete", "delete", 14., tip_keys("Delete project", "⌘⌫")).on_click(cx.listener(move |t, _, _, cx| t.ask_delete(&row, cx))));
        let logs = self.render_logs(&members.iter().collect::<Vec<_>>(), cx);
        div().flex().flex_col().flex_1().min_w_0().min_h_0().child(bar).child(logs).into_any_element()
    }

    pub(super) fn render_info(&mut self, c: &Container, cx: &mut Context<Self>) -> AnyElement {
        let mut domains = info_card();
        for (i, d) in std::iter::once(c.domain()).chain(c.domains.iter().cloned()).enumerate() {
            domains = domains.child(self.copy_row(format!("dom-{i}"), d, cx));
        }
        let mut ports = info_card();
        for (i, p) in c.ports.iter().enumerate() {
            ports = ports.child(self.copy_row(format!("port-{i}"), p.clone(), cx));
        }
        div()
            .id("info")
            .flex()
            .flex_col()
            .flex_1()
            .overflow_y_scroll()
            .p_4()
            .when(c.running(), |d| d.child(self.usage_card(crate::usage::Who::Container(c.id.clone()), cx)))
            .child(
                info_card()
                    .child(info_row("Status", c.status.clone()))
                    .child(info_row("Image", c.image.clone()))
                    .child(info_row("Name", c.name.clone()))
                    .when(!c.volumes.is_empty(), |d| d.child(info_row(if c.volumes.len() == 1 { "Volume" } else { "Volumes" }, c.volumes.join(", "))))
                    .child(info_row("ID", c.id.chars().take(12).collect())),
            )
            .child(section_label("Address"))
            .child(domains)
            .when(!c.ports.is_empty(), |d| d.child(section_label("Ports")).child(ports))
            .into_any_element()
    }
}
