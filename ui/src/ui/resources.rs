//! The popover that says where the memory goes.
use super::*;

impl Root {
    /// Opens or closes the memory popover. While it's open, each container's memory is refreshed.
    pub(super) fn toggle_resources(&mut self, cx: &mut Context<Self>) {
        self.resources = !self.resources;
        self.resources_gen += 1;
        cx.notify();
        if !self.resources {
            return;
        }
        let generation = self.resources_gen;
        cx.spawn(async move |this, cx| loop {
            let Ok(ids) = this.read_with(cx, |t, _| {
                (t.resources && t.resources_gen == generation).then(|| t.containers.iter().filter(|c| c.running()).map(|c| (c.id.clone(), c.label().to_string())).collect::<Vec<_>>())
            }) else {
                return;
            };
            let Some(ids) = ids else { return };
            let (mem, vm) = cx.background_spawn(async move { (data::container_memory(&ids), data::overview().and_then(|o| data::footprint(o.vm_pid?))) }).await;
            let open = this.update(cx, |t, cx| {
                if t.resources && t.resources_gen == generation {
                    (t.container_mem, t.vm_memory) = (mem, vm);
                    t.container_mem.sort_by(|a, b| b.1.cmp(&a.1).then(a.0.cmp(&b.0)));
                    cx.notify();
                }
            });
            if open.is_err() {
                return;
            }
            cx.background_executor().timer(Duration::from_secs(3)).await;
        })
        .detach();
    }

    /// The memory popover: the VM's total, split into each container and the engine underneath them.
    pub(super) fn render_resources(&mut self, window: &Window, cx: &mut Context<Self>) -> Option<AnyElement> {
        if !self.resources || self.engine != Engine::Running {
            return None;
        }
        let total = self.vm_memory;
        let used: u64 = self.container_mem.iter().map(|(_, b)| *b).sum();
        let rest = total.map(|t| t.saturating_sub(used));
        let top = self.container_mem.iter().map(|(_, b)| *b).chain(rest).max().unwrap_or(1).max(1);
        let row = |label: String, bytes: u64, dim: bool| {
            div()
                .flex()
                .flex_col()
                .gap(px(4.))
                .child(
                    div()
                        .flex()
                        .items_center()
                        .gap_2()
                        .text_xs()
                        .child(div().flex_1().min_w_0().truncate().text_color(if dim { muted() } else { text() }).child(label))
                        .child(div().flex_none().text_color(muted()).child(data::fmt_bytes(bytes))),
                )
                .child(
                    div().h(px(3.)).w_full().rounded_full().bg(white(0.06)).child(
                        div().h_full().w(relative((bytes as f32 / top as f32).clamp(0.02, 1.))).rounded_full().bg(if dim { Hsla::from(faint()) } else { Hsla::from(accent()) }),
                    ),
                )
        };
        let mut body = div().flex().flex_col().gap(px(10.));
        if self.container_mem.is_empty() && self.containers.iter().any(|c| c.running()) {
            body = body.child(div().text_xs().text_color(muted()).child("Measuring…"));
        }
        for (name, bytes) in &self.container_mem {
            body = body.child(row(name.clone(), *bytes, false));
        }
        if let Some(rest) = rest {
            body = body.child(row("Docker engine and Linux".into(), rest, true));
        }
        let backdrop = div().id("resources-backdrop").absolute().inset_0().occlude().on_click(cx.listener(|t, _, _, cx| {
            t.resources = false;
            cx.notify();
        }));
        let popover = div()
            .id("resources")
            .access(|a| a.role(AccessRole::Dialog).label("Memory use"))
            .absolute()
            .left(px(10.))
            .bottom(px(46.))
            .w(px(288.))
            // Many containers scroll within the window.
            .max_h(window.viewport_size().height - px(70.))
            .overflow_y_scroll()
            .flex()
            .flex_col()
            .gap_3()
            .p_3()
            .rounded_xl()
            .bg(card())
            .border_1()
            .border_color(white(0.1))
            .shadow_lg()
            .occlude()
            .child(
                div()
                    .flex()
                    .items_end()
                    .justify_between()
                    .child(div().flex().flex_col().child(div().text_xs().text_color(muted()).child("Memory used")).child(div().text_size(px(22.)).text_color(text()).child(total.map(data::fmt_bytes).unwrap_or(if self.asleep { "None" } else { "…" }.into())))),
            )
            .child(div().h(px(1.)).w_full().bg(white(0.06)))
            .child(body)
            .child(div().text_xs().text_color(muted()).child("The VM releases its memory when it sleeps. You can change the delay in Settings."));
        // Absolute children are placed against their direct parent, so the wrapper must cover the window.
        Some(div().absolute().inset_0().child(backdrop).child(popover).into_any_element())
    }
}
