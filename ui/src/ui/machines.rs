//! Linux machines: the list, one of them, and the sheet that makes one.
use super::*;

impl Root {
    pub(super) fn machine_call(&mut self, op: &'static str, name: String, cx: &mut Context<Self>) {
        let key = format!("machine:{name}");
        let doing = match op {
            "start" => "Starting",
            "stop" => "Stopping",
            "delete" => "Deleting",
            _ => "Restarting",
        };
        match self.busy.get(&key).copied() {
            Some(now) if now == doing => return,
            Some(now) => return self.say_busy(&format!("{now} {name}"), cx),
            None => self.busy.insert(key.clone(), doing),
        };
        cx.notify();
        cx.spawn(async move |this, cx| {
            let r = cx.background_spawn(async move { data::agent(json!({"op": op, "name": name}), |_| {}) }).await;
            let list = cx.background_spawn(async { data::machines() }).await;
            let _ = this.update(cx, |t, cx| {
                t.busy.remove(&key);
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
        self.name_input.update(cx, |i, cx| {
            i.clear(cx);
            i.enter(window, cx);
        });
        self.sheet = Some(Sheet::default());
        cx.notify();
    }

    pub(super) fn render_machine(&mut self, m: Machine, window: &mut Window, cx: &mut Context<Self>) -> AnyElement {
        let running = m.running();
        let (n2, row) = (m.name.clone(), Row::Machine(m.name.clone()));
        let busy = self.busy.get(&format!("machine:{}", m.name)).copied();
        let domain = format!("{}.firdock.local", m.name);
        let bar = top_bar()
            .child(pane_title(m.name.clone()))
            .child(self.tab_bar(cx))
            .child(div().flex_none().w(px(4.)))
            .child(match busy {
                Some(b) => div().id("m-busy").flex().flex_none().items_center().justify_center().size(px(26.)).child(icon("loading", 14.).text_color(accent())).tooltip(tip(format!("{b}…"))),
                None => icon_button("m-run", if running { "stop" } else { "play" }, 14., tip_keys(if running { "Stop machine" } else { "Start machine" }, "⌘.")).on_click(cx.listener(move |t, _, _, cx| t.machine_call(if running { "stop" } else { "start" }, n2.clone(), cx))),
            })
            .child(icon_button("m-del", "delete", 14., tip_keys("Delete machine", "⌘⌫")).on_click(cx.listener(move |t, _, _, cx| t.ask_delete(&row, cx))));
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
            .child(section_label("Address"))
            .child(info_card().child(self.copy_row("m-dom".into(), domain, cx)));
        let content = match self.tab {
            Tab::Terminal => self.render_terminal(format!("machine:{}", m.name), data::machine_shell_argv(&m.name), running, window, cx),
            Tab::Files => self.render_files(Target { kind: "machine", name: m.name.clone() }, running, window, cx),
            _ => body.into_any_element(),
        };
        div().flex().flex_col().flex_1().min_w_0().min_h_0().child(bar).child(content).into_any_element()
    }

    pub(super) fn render_sheet(&mut self, window: &Window, cx: &mut Context<Self>) -> Option<AnyElement> {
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
                    .access(|a| a.role(AccessRole::Radio).selected(on))
                    .focusable()
                    .tab_stop(true)
                    .border_1()
                    .border_color(white(0.))
                    .focus_visible(ring)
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
        let x86 = s.x86;
        let can_create = valid && !taken;
        let wrong = if !valid {
            Some("Use lowercase letters, digits, dashes and dots.")
        } else if taken {
            Some("A machine with this name already exists.")
        } else {
            None
        };
        Some(
            overlay()
                .child(
                    modal_card(440.)
                        .child(div().text_color(text()).child("New machine"))
                        .child(section_label("Distribution"))
                        .child(chips)
                        .child(section_label("Name"))
                        .child(field(&self.name_input, wrong, window, cx).on_key_down(cx.listener(move |t, e: &KeyDownEvent, _, cx| {
                            if e.keystroke.key == "enter" && can_create {
                                cx.stop_propagation();
                                t.create_machine(cx);
                            }
                        })))
                        .child(
                            div()
                                .id("x86")
                                .focusable()
                                .tab_stop(true)
                                .mt_3()
                                .ml(px(-4.))
                                .px(px(4.))
                                .py(px(3.))
                                .rounded_md()
                                .border_1()
                                .border_color(white(0.))
                                .focus_visible(ring)
                                .flex()
                                .items_center()
                                .gap_2()
                                .text_sm()
                                .text_color(if x86 { text() } else { muted() })
                                .child(check_box(x86))
                                .child("For Intel programs (x86, through Rosetta)")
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
                                .child(button("s-create", "Create", true).when(!can_create, |d| d.opacity(0.4).access(|a| a.disabled(true))).on_click(cx.listener(move |t, _, _, cx| {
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
