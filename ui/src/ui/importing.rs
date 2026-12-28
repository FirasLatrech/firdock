//! The sheet that copies work over from OrbStack or Docker Desktop.
use super::*;

impl Root {
    pub(super) fn open_import(&mut self, cx: &mut Context<Self>) {
        let sources = data::import_sources();
        self.import = Some(Import { sources, source: 0, items: Vec::new(), checked: HashSet::new(), free: data::free_disk(), start: false, loading: true, running: false, step: None, done: false, error: None });
        self.load_import(cx);
        cx.notify();
    }

    pub(super) fn load_import(&mut self, cx: &mut Context<Self>) {
        let Some(i) = self.import.as_mut() else { return };
        i.items.clear();
        i.checked.clear();
        i.error = None;
        i.loading = true;
        let Some(source) = i.sources.get(i.source).cloned() else {
            i.loading = false;
            return;
        };
        cx.spawn(async move |this, cx| {
            let socket = source.socket.clone();
            let r = cx.background_spawn(async move { data::import_inventory(&socket) }).await;
            let _ = this.update(cx, |t, cx| {
                let Some(i) = t.import.as_mut().filter(|i| i.sources.get(i.source) == Some(&source)) else { return };
                i.loading = false;
                match r {
                    Ok(items) => i.items = items,
                    Err(e) => i.error = Some(e),
                }
                cx.notify();
            });
            let socket = source.socket.clone();
            let sizes = cx.background_spawn(async move { data::import_sizes(&socket) }).await;
            let _ = this.update(cx, |t, cx| {
                let Some(i) = t.import.as_mut().filter(|i| i.sources.get(i.source) == Some(&source)) else { return };
                for (name, size) in sizes {
                    if let Some(item) = i.items.iter_mut().find(|x| x.kind == "Volumes" && x.name == name) {
                        item.size = size;
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    pub(super) fn start_import(&mut self, cx: &mut Context<Self>) {
        let Some(i) = self.import.as_mut() else { return };
        let Some(from) = i.sources.get(i.source).map(|s| s.from) else { return };
        let names: Vec<String> = i.checked.iter().cloned().collect();
        let start = i.start;
        i.running = true;
        i.error = None;
        i.step = Some("Starting".into());
        cx.notify();
        let (tx, mut rx) = unbounded::<String>();
        cx.spawn(async move |this, cx| {
            while let Some(step) = rx.next().await {
                let _ = this.update(cx, |t, cx| {
                    if let Some(i) = t.import.as_mut() {
                        i.step = Some(step);
                        cx.notify();
                    }
                });
            }
        })
        .detach();
        cx.spawn(async move |this, cx| {
            let r = cx.background_spawn(async move { data::run_import(from, &names, start, |s| { let _ = tx.unbounded_send(s); }) }).await;
            let _ = this.update(cx, |t, cx| {
                if let Some(i) = t.import.as_mut() {
                    i.running = false;
                    i.free = data::free_disk();
                    match r {
                        Ok(()) => i.done = true,
                        Err(e) => i.error = Some(e),
                    }
                    cx.notify();
                }
            });
        })
        .detach();
    }

    pub(super) fn render_import(&mut self, window: &Window, cx: &mut Context<Self>) -> Option<AnyElement> {
        let i = self.import.as_ref()?;
        let total: u64 = i.items.iter().filter(|x| i.checked.contains(&x.name)).map(|x| x.size).sum();
        let fits = total + IMPORT_MARGIN <= i.free;
        let mut tabs = div().flex().gap_1();
        for (n, s) in i.sources.iter().enumerate() {
            let on = n == i.source;
            let busy = i.running;
            tabs = tabs.child(
                div()
                    .id(SharedString::from(format!("src-{n}")))
                    .access(|a| a.role(AccessRole::Tab).selected(on))
                    .flex()
                    .items_center()
                    .h(px(26.))
                    .px_3()
                    .rounded_md()
                    .text_xs()
                    .text_color(if on { text() } else { muted() })
                    .when(on, |d| d.bg(white(0.1)))
                    .when(!on, |d| d.bg(white(0.03)).hover(|s| s.bg(white(0.06))))
                    .child(s.label)
                    .on_click(cx.listener(move |t, _, _, cx| {
                        if !busy {
                            if let Some(i) = t.import.as_mut() {
                                i.source = n;
                            }
                            t.load_import(cx);
                            cx.notify();
                        }
                    })),
            );
        }
        let body: AnyElement = if i.sources.is_empty() {
            empty_state("alert", "No other engine found", "Start OrbStack or Docker Desktop, then try again.").into_any_element()
        } else if i.done {
            empty_state("check", "Import finished", "Your source engine wasn't changed.").into_any_element()
        } else if i.running {
            div()
                .flex()
                .flex_col()
                .flex_1()
                .items_center()
                .justify_center()
                .gap_2()
                .child(icon("loading", 22.).text_color(accent()))
                .child(div().text_sm().text_color(text()).child(format!("{}…", i.step.clone().unwrap_or_default())))
                .child(div().text_xs().text_color(muted()).child("Your source engine isn't being changed."))
                .into_any_element()
        } else if i.loading {
            div().flex().flex_1().items_center().justify_center().text_xs().text_color(muted()).child("Reading what's there…").into_any_element()
        } else if i.items.is_empty() {
            empty_state("box", "Nothing to import", "This engine has no containers, volumes or images.").into_any_element()
        } else {
            let mut list = div().id("import-list").flex().flex_col().flex_1().min_h_0().overflow_y_scroll();
            for kind in ["Containers", "Volumes", "Images"] {
                let members: Vec<ImportItem> = i.items.iter().filter(|x| x.kind == kind).cloned().collect();
                if members.is_empty() {
                    continue;
                }
                list = list.child(section_label(kind));
                for item in members {
                    let on = i.checked.contains(&item.name);
                    let key = item.name.clone();
                    list = list.child(
                        div()
                            .id(SharedString::from(format!("imp-{kind}-{}", item.name)))
                            .focusable()
                            .tab_stop(true)
                            .border_1()
                            .border_color(white(0.))
                            .focus_visible(ring)
                            .flex()
                            .flex_none()
                            .items_center()
                            .gap_2()
                            .h(px(28.))
                            .px_2()
                            .rounded_md()
                            .hover(|s| s.bg(white(0.04)))
                            .child(check_box(on))
                            .child(div().flex_1().min_w_0().truncate().text_sm().text_color(text()).child(item.name.clone()))
                            .when(!item.detail.is_empty(), |d| d.child(div().flex_shrink().min_w_0().truncate().text_xs().text_color(muted()).child(item.detail.clone())))
                            .when(item.size > 0, |d| d.child(div().flex_none().text_xs().text_color(muted()).child(data::fmt_bytes(item.size))))
                            .on_click(cx.listener(move |t, _, _, cx| {
                                if let Some(i) = t.import.as_mut() {
                                    if !i.checked.remove(&key) {
                                        i.checked.insert(key.clone());
                                    }
                                }
                                cx.notify();
                            })),
                    );
                }
            }
            list.into_any_element()
        };
        let selected = i.checked.len();
        let can_import = selected > 0 && fits && !i.running && !i.done && !i.loading;
        let (running, done, start_new, error) = (i.running, i.done, i.start, i.error.clone());
        let summary = if done || running {
            String::new()
        } else if selected == 0 {
            format!("{} free on this Mac", data::fmt_bytes(i.free))
        } else {
            format!("{selected} selected · {} of {} free", data::fmt_bytes(total), data::fmt_bytes(i.free))
        };
        Some(
            overlay()
                .child(
                    modal_card(600.)
                        .h((window.viewport_size().height - px(40.)).min(px(520.)))
                        .track_focus(&self.dialog_focus)
                        .child(div().flex().flex_none().items_center().justify_between().mb_3().child(div().text_color(text()).child("Import")).child(tabs))
                        .child(body)
                        .children(error.map(|e| div().flex_none().mt_2().text_xs().text_color(red()).child(explain(&e).short)))
                        .when(!fits && selected > 0 && !done, |d| d.child(div().flex_none().mt_2().text_xs().text_color(red()).child("That won't fit. Choose less, keeping 5 GB free.")))
                        .child(
                            div()
                                .flex()
                                .flex_none()
                                .items_center()
                                .gap_2()
                                .mt_3()
                                .child(div().flex_1().min_w_0().truncate().text_xs().text_color(muted()).child(summary))
                                .when(!running && !done, |d| {
                                    d.child(
                                        div()
                                            .id("imp-start")
                                            .flex()
                                            .items_center()
                                            .text_xs()
                                            .text_color(if start_new { text() } else { muted() })
                                            .focusable()
                                            .tab_stop(true)
                                            .px_1()
                                            .rounded_md()
                                            .border_1()
                                            .border_color(white(0.))
                                            .focus_visible(ring)
                                            .gap_2()
                                            .child(check_box(start_new))
                                            .child("Start containers after")
                                            .on_click(cx.listener(|t, _, _, cx| {
                                                if let Some(i) = t.import.as_mut() {
                                                    i.start = !i.start;
                                                }
                                                cx.notify();
                                            })),
                                    )
                                })
                                .when(!running, |d| {
                                    d.child(button("imp-close", if done { "Done" } else { "Cancel" }, done).on_click(cx.listener(|t, _, _, cx| {
                                        t.import = None;
                                        cx.notify();
                                    })))
                                })
                                .when(!running && !done, |d| {
                                    d.child(button("imp-go", "Import", true).when(!can_import, |b| b.opacity(0.4).access(|a| a.disabled(true))).on_click(cx.listener(move |t, _, _, cx| {
                                        if can_import {
                                            t.start_import(cx);
                                        }
                                    })))
                                }),
                        ),
                )
                .into_any_element(),
        )
    }
}
