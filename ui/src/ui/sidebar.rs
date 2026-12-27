//! The sidebar and the filter field.
use super::*;

impl Root {
    pub(super) fn nav_row(&self, section: Section, name: &str, label: &str, count: usize, cx: &mut Context<Self>) -> impl IntoElement {
        let selected = self.section == section;
        div()
            .id(SharedString::from(format!("nav-{label}")))
            .flex()
            .items_center()
            .gap(px(10.))
            .pl_3()
            .pr_3()
            .h(px(34.))
            .rounded_lg()
            .when(selected, |d| d.bg(white(0.06)))
            .when(!selected, |d| d.hover(|s| s.bg(white(0.035))))
            .child(icon(name, 16.).text_color(if selected { text() } else { muted() }))
            .child(div().flex_1().text_sm().text_color(if selected { text() } else { muted() }).child(label.to_string()))
            .when(count > 0, |d| d.child(div().text_xs().text_color(faint()).child(count.to_string())))
            .on_click(cx.listener(move |t, _, _, cx| {
                t.section = section;
                t.search_input.update(cx, |i, cx| i.clear(cx));
                cx.notify();
            }))
    }

    pub(super) fn render_sidebar(&mut self, cx: &mut Context<Self>) -> impl IntoElement {
        let running = self.containers.iter().filter(|c| c.running()).count();
        let machines_on = self.machines.iter().filter(|m| m.running()).count();
        let on = self.engine == Engine::Running;
        let status_tip = match self.engine {
            Engine::Running if self.asleep => "Nothing is running, so the VM is off and uses no memory. It starts by itself when it's needed.".to_string(),
            Engine::Running => "Show memory use".to_string(),
            Engine::Starting => "The engine is starting".to_string(),
            Engine::Stopping => "The engine is stopping".to_string(),
            Engine::Checking => "Connecting to the engine".to_string(),
            Engine::Stopped => format!("The {} engine is stopped", crate::channel::name()),
        };
        let status = match self.engine {
            Engine::Checking => "checking…".to_string(),
            Engine::Starting => "starting…".to_string(),
            Engine::Stopping => "stopping…".to_string(),
            Engine::Stopped => "stopped".to_string(),
            Engine::Running if self.asleep => "asleep".to_string(),
            Engine::Running => format!("{} running", running + machines_on),
        };
        div()
            .flex()
            .flex_col()
            .flex_none()
            .w(px(224.))
            .h_full()
            .bg(surface(GLASS))
            .border_r_1()
            .border_color(white(0.06))
            .child(div().h(px(44.)).flex_none())
            .child(
                div()
                    .flex()
                    .flex_none()
                    .items_center()
                    .gap_2()
                    .px_5()
                    .pb_2()
                    .child(icon("logo", 16.).text_color(rgb(0xb70326)))
                    .child(div().text_sm().text_color(text()).child(crate::channel::name())),
            )
            .child(
                div()
                    .flex()
                    .flex_col()
                    .flex_1()
                    .gap(px(2.))
                    .px_2()
                    .child(self.nav_row(Section::Containers, "box", "Containers", running, cx))
                    .child(self.nav_row(Section::Images, "layers", "Images", self.images.len(), cx))
                    .child(self.nav_row(Section::Volumes, "drive", "Volumes", self.volumes.len(), cx))
                    .child(self.nav_row(Section::Networks, "network", "Networks", self.networks.own(), cx))
                    .child(self.nav_row(Section::Builds, "hammer", "Builds", 0, cx))
                    .child(self.nav_row(Section::Machines, "monitor", "Machines", machines_on, cx))
                    .child(self.nav_row(Section::Activity, "activity", "Activity", 0, cx)),
            )
            .when(on, |d| {
                d.child(
                    div().flex_none().px_2().pb_2().child(
                        div()
                            .id("import")
                            .flex()
                            .items_center()
                            .gap(px(10.))
                            .pl_3()
                            .h(px(30.))
                            .rounded_lg()
                            .text_sm()
                            .text_color(muted())
                            .hover(|s| s.bg(white(0.035)))
                            .child(icon("plus", 14.).text_color(muted()))
                            .child("Import…")
                            .on_click(cx.listener(|t, _, _, cx| t.open_import(cx))),
                    ),
                )
            })
            .child({
                let (label, color) = match &self.update.status {
                    UpdateStatus::Available(r) => (format!("Update to {}", r.version), accent()),
                    UpdateStatus::Checking => ("Checking for updates…".to_string(), faint()),
                    UpdateStatus::Installing => ("Installing update…".to_string(), accent()),
                    _ => (format!("{} {}", crate::channel::name(), update::current()), faint()),
                };
                let available = matches!(self.update.status, UpdateStatus::Available(_));
                if update::running_app().is_none() {
                    // Firdock Dev and `cargo run`: nothing to check, so just say what this is.
                    let label = if crate::channel::stable() { format!("Firdock {} · local build", update::current()) } else { format!("Firdock Dev {} · rebuild to update", update::current()) };
                    div().flex_none().px_2().pb_1().child(div().id("version").flex().items_center().pl_3().h(px(26.)).text_xs().text_color(faint()).truncate().child(label)).into_any_element()
                } else {
                div().flex_none().px_2().pb_1().child(
                    div()
                        .id("version")
                        .tooltip(tip(if available { "Show the update" } else { "Check for updates" }))
                        .flex()
                        .items_center()
                        .gap(px(10.))
                        .pl_3()
                        .h(px(26.))
                        .rounded_lg()
                        .text_xs()
                        .text_color(color)
                        .hover(|s| s.bg(white(0.035)))
                        .child(icon("refresh", 12.).text_color(color))
                        .child(label)
                        .on_click(cx.listener(move |t, _, _, cx| {
                            if available {
                                t.update.dismissed = None;
                                cx.notify();
                            } else {
                                t.check_updates(true, cx);
                            }
                        })),
                )
                .into_any_element()
                }
            })
            .child(
                div()
                    .id("engine-status")
                    .tooltip(tip(status_tip))
                    .when(on, |d| d.cursor_pointer().hover(|s| s.bg(white(0.035))))
                    .on_click(cx.listener(move |t, _, _, cx| {
                        if on {
                            t.toggle_resources(cx);
                        }
                    }))
                    .flex()
                    .flex_none()
                    .items_center()
                    .gap_2()
                    .pl_5()
                    .pr_2()
                    .h(px(38.))
                    .border_t_1()
                    .border_color(white(0.06))
                    .text_xs()
                    .text_color(faint())
                    .child(icon("plug", 13.).text_color(if on { green() } else { faint() }))
                    .child(div().flex_1().min_w_0().truncate().child(status))
                    .when(matches!(self.engine, Engine::Running | Engine::Stopped), |d| {
                        d.child(icon_button("engine", if on { "stop" } else { "play" }, 13., if on { "Stop engine" } else { "Start engine" }).on_click(cx.listener(move |t, _, _, cx| {
                            cx.stop_propagation();
                            t.set_engine(!on, cx)
                        })))
                    }),
            )
    }

    pub(super) fn search_box(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let focus = self.search_input.read(cx).focus.clone();
        div()
            .id("search")
            .flex()
            .flex_none()
            .items_center()
            .gap_2()
            .mx_2()
            .mb_2()
            .h(px(28.))
            .px_2()
            .rounded_md()
            .bg(white(0.04))
            .text_xs()
            .child(icon("search", 12.).text_color(faint()))
            .child(self.search_input.clone())
            .on_click(cx.listener(move |_, _, window, _| window.focus(&focus)))
    }
}
