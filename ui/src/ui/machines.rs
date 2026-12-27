//! Linux machines: the list, one of them, and the sheet that makes one.
use super::*;

impl Root {
    pub(super) fn machine_call(&mut self, op: &'static str, name: String, cx: &mut Context<Self>) {
        cx.spawn(async move |this, cx| {
            let r = cx.background_spawn(async move { data::agent(json!({"op": op, "name": name}), |_| {}) }).await;
            let list = cx.background_spawn(async { data::machines() }).await;
            let _ = this.update(cx, |t, cx| {
                if let Some(l) = list {
                    t.machines = l;
                }
                if let Err(e) = r {
                    t.show_error(e, cx);
                }
                cx.notify();
            });
        })
        .detach();
    }

    pub(super) fn create_machine(&mut self, cx: &mut Context<Self>) {
        let Some(sheet) = self.sheet.take() else { return };
        let distro = DISTROS[sheet.distro].to_string();
        let name = if sheet.name.is_empty() { distro.clone() } else { sheet.name };
        let arch = if sheet.x86 { "amd64" } else { "arm64" };
        let user = std::env::var("USER").unwrap_or_else(|_| "user".into()).to_lowercase();
        let uid = unsafe { libc::getuid() };
        self.creating = Some("Starting".into());
        cx.notify();
        let (tx, mut rx) = unbounded::<String>();
        cx.spawn(async move |this, cx| {
            while let Some(step) = rx.next().await {
                let _ = this.update(cx, |t, cx| {
                    t.creating = Some(step);
                    cx.notify();
                });
            }
        })
        .detach();
        cx.spawn(async move |this, cx| {
            let req = json!({"op": "create", "image": distro, "name": name, "arch": arch, "user": user, "uid": uid});
            let r = cx.background_spawn(async move { data::agent(req, |s| { let _ = tx.unbounded_send(s); }) }).await;
            let list = cx.background_spawn(async { data::machines() }).await;
            let _ = this.update(cx, |t, cx| {
                t.creating = None;
                if let Some(l) = list {
                    t.machines = l;
                }
                if let Err(e) = r {
                    t.show_error(e, cx);
                }
                cx.notify();
            });
        })
        .detach();
    }

    pub(super) fn open_sheet(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.name_input.update(cx, |i, cx| i.clear(cx));
        self.sheet = Some(Sheet::default());
        window.focus(&self.name_input.read(cx).focus);
        cx.notify();
    }

    pub(super) fn render_machines(&mut self, cx: &mut Context<Self>) -> AnyElement {
        if self.machines.is_empty() && self.creating.is_none() {
            return empty_state("monitor", "No machines yet", "A machine is a full Linux distro that shares your Mac folders.")
                .child(div().mt_3().child(button("new-empty", "Create machine", true).on_click(cx.listener(|t, _, window, cx| {
                    t.open_sheet(window, cx);
                }))))
                .into_any_element();
        }
        let mut list = div().id("machines").flex().flex_col().flex_1().gap(px(1.)).overflow_y_scroll().px_2().pb_2();
        if let Some(step) = &self.creating {
            list = list.child(
                div()
                    .flex()
                    .flex_none()
                    .items_center()
                    .gap(px(10.))
                    .px_3()
                    .h(px(48.))
                    .text_sm()
                    .text_color(muted())
                    .child(icon("loading", 14.).text_color(accent()))
                    .child(format!("{step}…")),
            );
        }
        let shown: Vec<Machine> = self.machines.iter().filter(|m| self.matches(&m.name) || self.matches(&m.distro)).cloned().collect();
        if shown.is_empty() && self.creating.is_none() {
            return div().flex().flex_col().flex_1().min_h_0().child(self.search_box(cx)).child(no_matches()).into_any_element();
        }
        for m in shown {
            let selected = self.selected_machine.as_deref() == Some(&m.name);
            let group = SharedString::from(format!("m-{}", m.name));
            let running = m.running();
            let (n1, n2, n3) = (m.name.clone(), m.name.clone(), m.name.clone());
            list = list.child(
                div()
                    .id(SharedString::from(format!("mach-{}", m.name)))
                    .group(group.clone())
                    .flex()
                    .flex_none()
                    .items_center()
                    .gap(px(10.))
                    .pl(px(10.))
                    .pr_1()
                    .h(px(48.))
                    .rounded_lg()
                    .when(selected, |d| d.bg(white(0.06)))
                    .when(!selected, |d| d.hover(|s| s.bg(white(0.035))))
                    .child(avatar(&m.distro, "monitor", data::distro_logo(&m.distro), Some(if running { green() } else { faint() }), 30.))
                    .child(
                        div()
                            .flex()
                            .flex_col()
                            .flex_1()
                            .min_w_0()
                            .child(div().truncate().text_sm().text_color(text()).child(m.name.clone()))
                            .child(div().truncate().text_xs().text_color(muted()).child(format!("{} {}{}", m.distro, m.release, if m.arch == "amd64" { " · x86" } else { "" }))),
                    )
                    .when(running, |d| {
                        d.child(row_action(format!("sh-{}", m.name), "shell", "Open shell", &group).on_click(cx.listener(move |_, _, _, cx| {
                            cx.stop_propagation();
                            data::machine_shell(&n1);
                        })))
                    })
                    .child(row_action(format!("mt-{}", m.name), if running { "stop" } else { "play" }, if running { "Stop" } else { "Start" }, &group).on_click(cx.listener(move |t, _, _, cx| {
                        cx.stop_propagation();
                        t.machine_call(if running { "stop" } else { "start" }, n2.clone(), cx);
                    })))
                    .on_click(cx.listener(move |t, _, _, cx| {
                        t.selected_machine = Some(n3.clone());
                        cx.notify();
                    })),
            );
        }
        div().flex().flex_col().flex_1().min_h_0().child(self.search_box(cx)).child(list).into_any_element()
    }

    pub(super) fn render_machine(&mut self, m: Machine, window: &mut Window, cx: &mut Context<Self>) -> AnyElement {
        let running = m.running();
        let (n2, n3) = (m.name.clone(), m.name.clone());
        let domain = format!("{}.firdock.local", m.name);
        let bar = top_bar()
            .child(pane_title(m.name.clone()))
            .child(self.tab_button(Tab::Terminal, "Terminal", cx))
            .child(self.tab_button(Tab::Files, "Files", cx))
            .child(self.tab_button(Tab::Info, "Info", cx))
            .child(div().w(px(6.)))
            .child(icon_button("m-run", if running { "stop" } else { "play" }, 14., if running { "Stop machine" } else { "Start machine" }).on_click(cx.listener(move |t, _, _, cx| t.machine_call(if running { "stop" } else { "start" }, n2.clone(), cx))))
            .child(icon_button("m-del", "delete", 14., "Delete machine").on_click(cx.listener(move |t, _, _, cx| {
                t.confirm = Some(Confirm {
                    title: format!("Delete {n3}?"),
                    body: "This deletes the machine and everything in it. Files in your Mac folders stay.".into(),
                    action: Action::DeleteMachine(n3.clone()),
                });
                cx.notify();
            })));
        let body = div()
            .id("m-info")
            .flex()
            .flex_col()
            .flex_1()
            .overflow_y_scroll()
            .p_4()
            .child(detail_header(
                avatar(&m.distro, "monitor", data::distro_logo(&m.distro), None, 44.),
                m.name.clone(),
                format!("{} {}{}", m.distro, m.release, if m.arch == "amd64" { " · x86" } else { "" }),
                Some(if running { ("Running", green()) } else { ("Stopped", muted()) }),
            ))
            .when(running && self.tab == Tab::Info, |d| d.child(self.usage_card(crate::usage::Who::Machine(m.name.clone()), cx).into_any_element()))
            .child(section_label("Details"))
            .child(
                info_card()
                    .child(info_row("Status", if running { "Running".into() } else { "Stopped".into() }))
                    .child(info_row("Distribution", format!("{} {}", m.distro, m.release)))
                    .child(info_row("Architecture", if m.arch == "amd64" { "x86 through Rosetta".into() } else { "Apple Silicon".into() }))
                    .child(info_row("Address", m.ip.clone())),
            )
            .child(section_label("Domain"))
            .child(info_card().child(self.copy_row("m-dom".into(), domain, cx)));
        let content = match self.tab {
            Tab::Terminal => self.render_terminal(format!("machine:{}", m.name), data::machine_shell_argv(&m.name), running, window, cx),
            Tab::Files => self.render_files(Target { kind: "machine", name: m.name.clone() }, running, cx),
            _ => body.into_any_element(),
        };
        div().flex().flex_col().flex_1().min_w_0().min_h_0().child(bar).child(content).into_any_element()
    }

    pub(super) fn render_sheet(&mut self, cx: &mut Context<Self>) -> Option<AnyElement> {
        let s = self.sheet.as_ref()?;
        let name = s.name.clone();
        let default = DISTROS[s.distro];
        let final_name = if name.is_empty() { default } else { &name };
        let valid = final_name.chars().all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-' || c == '.')
            && final_name.starts_with(|c: char| c.is_ascii_lowercase() || c.is_ascii_digit())
            && !final_name.ends_with('.')
            && !final_name.contains("..");
        let taken = self.machines.iter().any(|m| m.name == final_name);
        let mut chips = div().flex().flex_wrap().gap_1();
        for (i, d) in DISTROS.iter().enumerate() {
            let on = s.distro == i;
            chips = chips.child(
                div()
                    .id(SharedString::from(format!("d-{d}")))
                    .px_2()
                    .h(px(26.))
                    .flex()
                    .items_center()
                    .rounded_md()
                    .text_xs()
                    .text_color(if on { text() } else { muted() })
                    .when(on, |x| x.bg(white(0.1)))
                    .when(!on, |x| x.bg(white(0.03)).hover(|s| s.bg(white(0.06))))
                    .child(d.to_string())
                    .on_click(cx.listener(move |t, _, _, cx| {
                        if let Some(s) = t.sheet.as_mut() {
                            s.distro = i;
                        }
                        cx.notify();
                    })),
            );
        }
        let focus = self.name_input.read(cx).focus.clone();
        let x86 = s.x86;
        let can_create = valid && !taken;
        Some(
            overlay()
                .child(
                    modal_card(440.)
                        .child(div().text_color(text()).child("New machine"))
                        .child(section_label("Distribution"))
                        .child(chips)
                        .child(section_label("Name"))
                        .child(
                            div()
                                .id("m-name")
                                .flex()
                                .items_center()
                                .h(px(30.))
                                .px_2()
                                .rounded_md()
                                .bg(white(0.04))
                                .border_1()
                                .border_color(white(0.08))
                                .text_sm()
                                .child(self.name_input.clone())
                                .on_click(cx.listener(move |_, _, window, _| window.focus(&focus)))
                                .on_key_down(cx.listener(move |t, e: &KeyDownEvent, _, cx| {
                                    if e.keystroke.key == "escape" {
                                        t.sheet = None;
                                    } else if e.keystroke.key == "enter" && can_create {
                                        t.create_machine(cx);
                                    }
                                    cx.notify();
                                })),
                        )
                        .when(!valid, |d| d.child(div().mt_1().text_xs().text_color(red()).child("Use lowercase letters, digits, dashes and dots.")))
                        .when(taken, |d| d.child(div().mt_1().text_xs().text_color(red()).child("A machine with this name already exists.")))
                        .child(
                            div()
                                .id("x86")
                                .mt_3()
                                .flex()
                                .items_center()
                                .gap_2()
                                .text_sm()
                                .text_color(if x86 { text() } else { muted() })
                                .child(icon("check", 13.).text_color(if x86 { accent() } else { faint() }))
                                .child("Intel (x86) through Rosetta")
                                .on_click(cx.listener(|t, _, _, cx| {
                                    if let Some(s) = t.sheet.as_mut() {
                                        s.x86 = !s.x86;
                                    }
                                    cx.notify();
                                })),
                        )
                        .child(
                            div()
                                .flex()
                                .justify_end()
                                .gap_2()
                                .mt_4()
                                .child(button("s-cancel", "Cancel", false).on_click(cx.listener(|t, _, _, cx| {
                                    t.sheet = None;
                                    cx.notify();
                                })))
                                .child(button("s-create", "Create", true).when(!can_create, |d| d.opacity(0.4)).on_click(cx.listener(move |t, _, _, cx| {
                                    if can_create {
                                        t.create_machine(cx);
                                    }
                                }))),
                        ),
                )
                .into_any_element(),
        )
    }
}
