//! The list of containers and what's shown of one.
use super::*;

impl Root {
    pub(super) fn container_row(&self, c: &Container, indent: bool, cx: &mut Context<Self>) -> impl IntoElement {
        let selected = self.selected.as_deref() == Some(&c.id);
        let (id, id2, id3) = (c.id.clone(), c.id.clone(), c.id.clone());
        let running = c.running();
        let (domain, name) = (c.domain(), c.name.clone());
        // Databases publish ports too, but there's no page to open.
        let web = running && !c.ports.is_empty() && image_kind(&c.image) != "drive";
        let group = SharedString::from(format!("row-{}", c.id));
        let state = if running { green() } else if c.state == "paused" { muted() } else { faint() };
        div()
            .id(SharedString::from(format!("c-{}", c.id)))
            .group(group.clone())
            .flex()
            .flex_none()
            .items_center()
            .gap(px(10.))
            .pl(px(if indent { 30. } else { 10. }))
            .pr_1()
            .h(px(48.))
            .rounded_lg()
            .when(selected, |d| d.bg(white(0.06)))
            .when(!selected, |d| d.hover(|s| s.bg(white(0.035))))
            .child(container_avatar(&c.image, self.logos.get(&c.image).copied().flatten(), state))
            .child(
                div()
                    .flex()
                    .flex_col()
                    .flex_1()
                    .min_w_0()
                    .child(div().truncate().text_sm().text_color(text()).child(c.label().to_string()))
                    .child(div().truncate().text_xs().text_color(muted()).child(c.image.clone())),
            )
            .when(web, |d| {
                d.child(row_action(format!("web-{}", c.id), "globe", "Open in browser", &group).on_click(cx.listener(move |_, _, _, cx| {
                    cx.stop_propagation();
                    data::open_url(&format!("https://{domain}"));
                })))
            })
            .child(row_action(format!("toggle-{}", c.id), if running { "stop" } else { "play" }, if running { "Stop" } else { "Start" }, &group).on_click(cx.listener(move |t, _, _, cx| {
                cx.stop_propagation();
                t.docker_call("POST", format!("/containers/{id2}/{}", if running { "stop" } else { "start" }), cx);
            })))
            .child(row_action(format!("del-{}", c.id), "delete", "Delete", &group).on_click(cx.listener(move |t, _, _, cx| {
                cx.stop_propagation();
                t.confirm = Some(Confirm { title: format!("Delete {name}?"), body: "Its own files are removed. Volumes and images stay.".into(), action: Action::DeleteContainer(id3.clone()) });
                cx.notify();
            })))
            .on_click(cx.listener(move |t, _, _, cx| {
                t.selected = Some(id.clone());
                t.filter_input.update(cx, |i, cx| i.clear(cx));
                cx.notify();
            }))
    }

    pub(super) fn render_containers(&mut self, cx: &mut Context<Self>) -> AnyElement {
        if self.containers.is_empty() {
            return empty_state("box", "No containers yet", "Run one with: docker --context firdock run nginx").into_any_element();
        }
        let shown: Vec<Container> = self.containers.iter().filter(|c| self.matches(&c.name) || self.matches(&c.image)).cloned().collect();
        let mut projects: Vec<String> = shown.iter().filter_map(|c| c.project.clone()).collect();
        projects.sort();
        projects.dedup();
        if shown.is_empty() {
            return div().flex().flex_col().flex_1().min_h_0().child(self.search_box(cx)).child(no_matches()).into_any_element();
        }
        let mut list = div().id("containers").flex().flex_col().flex_1().gap(px(1.)).overflow_y_scroll().px_2().pb_2();
        for p in projects {
            let members: Vec<&Container> = shown.iter().filter(|c| c.project.as_deref() == Some(&p)).collect();
            let collapsed = self.collapsed.contains(&p);
            let on = members.iter().filter(|c| c.running()).count();
            let key = p.clone();
            let any_on = on > 0;
            let ids: Vec<String> = members.iter().map(|c| c.id.clone()).collect();
            let (ids2, ids3, name) = (ids.clone(), ids.clone(), p.clone());
            let group = SharedString::from(format!("proj-{p}"));
            list = list.child(
                div()
                    .id(SharedString::from(format!("p-{p}")))
                    .group(group.clone())
                    .flex()
                    .flex_none()
                    .items_center()
                    .gap(px(10.))
                    .pl_1()
                    .pr_1()
                    .h(px(44.))
                    .mt_1()
                    .rounded_lg()
                    .hover(|s| s.bg(white(0.035)))
                    .child(icon(if collapsed { "chevron_right" } else { "chevron_down" }, 12.).text_color(faint()))
                    .child(div().flex_none().when(!any_on, |d| d.opacity(0.45)).child(stack_icon()))
                    .child(
                        div()
                            .flex()
                            .flex_col()
                            .flex_1()
                            .min_w_0()
                            .child(div().truncate().text_sm().text_color(text()).child(p.clone()))
                            .child(div().text_xs().text_color(muted()).child(format!("{on} of {} running", members.len()))),
                    )
                    .child(row_action(format!("ptoggle-{p}"), if any_on { "stop" } else { "play" }, if any_on { "Stop all" } else { "Start all" }, &group).on_click(cx.listener(move |t, _, _, cx| {
                        cx.stop_propagation();
                        for id in &ids2 {
                            t.docker_call("POST", format!("/containers/{id}/{}", if any_on { "stop" } else { "start" }), cx);
                        }
                    })))
                    .child(row_action(format!("pdel-{p}"), "delete", "Delete project", &group).on_click(cx.listener(move |t, _, _, cx| {
                        cx.stop_propagation();
                        t.confirm = Some(Confirm {
                            title: format!("Delete {name}?"),
                            body: format!("Its {} containers are removed. Volumes and images stay.", ids3.len()),
                            action: Action::DeleteProject(ids3.clone()),
                        });
                        cx.notify();
                    })))
                    .on_click(cx.listener(move |t, _, _, cx| {
                        if !t.collapsed.remove(&key) {
                            t.collapsed.insert(key.clone());
                        }
                        cx.notify();
                    })),
            );
            if !collapsed {
                for c in members {
                    list = list.child(self.container_row(c, true, cx));
                }
            }
        }
        for c in shown.iter().filter(|c| c.project.is_none()) {
            list = list.child(self.container_row(c, false, cx));
        }
        div().flex().flex_col().flex_1().min_h_0().child(self.search_box(cx)).child(list).into_any_element()
    }

    pub(super) fn render_container(&mut self, c: Container, window: &mut Window, cx: &mut Context<Self>) -> AnyElement {
        let running = c.running();
        let (id2, id3, id4) = (c.id.clone(), c.id.clone(), c.id.clone());
        let (domain, name) = (c.domain(), c.name.clone());
        let bar = top_bar()
            .child(pane_title(c.label().to_string()))
            .child(self.tab_button(Tab::Logs, "Logs", cx))
            .child(self.tab_button(Tab::Terminal, "Terminal", cx))
            .child(self.tab_button(Tab::Files, "Files", cx))
            .child(self.tab_button(Tab::Info, "Info", cx))
            .child(div().w(px(6.)))
            .when(running, |d| {
                d.child(icon_button("web", "globe", 14., "Open in browser").on_click(cx.listener(move |_, _, _, _| data::open_url(&format!("https://{domain}")))))
                    .child(icon_button("restart", "refresh", 14., "Restart").on_click(cx.listener(move |t, _, _, cx| t.docker_call("POST", format!("/containers/{id2}/restart"), cx))))
            })
            .child(icon_button("runstop", if running { "stop" } else { "play" }, 14., if running { "Stop" } else { "Start" }).on_click(cx.listener(move |t, _, _, cx| {
                t.docker_call("POST", format!("/containers/{id3}/{}", if running { "stop" } else { "start" }), cx)
            })))
            .child(icon_button("delete", "delete", 14., "Delete container").on_click(cx.listener(move |t, _, _, cx| {
                t.confirm = Some(Confirm {
                    title: format!("Delete {name}?"),
                    body: "Its own files are removed. Volumes and images stay.".into(),
                    action: Action::DeleteContainer(id4.clone()),
                });
                cx.notify();
            })));
        let body = match self.tab {
            Tab::Logs => self.render_logs(cx),
            Tab::Terminal => self.render_terminal(format!("container:{}", c.id), data::container_shell_argv(&c.id), running, window, cx),
            Tab::Files => self.render_files(Target { kind: "container", name: c.id.clone() }, running, cx),
            Tab::Info => self.render_info(&c, cx),
        };
        div().flex().flex_col().flex_1().min_w_0().min_h_0().child(bar).child(body).into_any_element()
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
                    .child(info_row("ID", c.id.chars().take(12).collect())),
            )
            .child(section_label("Domains"))
            .child(domains)
            .when(!c.ports.is_empty(), |d| d.child(section_label("Ports")).child(ports))
            .into_any_element()
    }
}
