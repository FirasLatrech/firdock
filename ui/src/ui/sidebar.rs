//! The sidebar and the filter field.
use super::*;

/// Between two sections.
const GAP: f32 = 2.;

impl Root {
    /// One section. In a narrow window it's an icon with a small name under it.
    #[allow(clippy::too_many_arguments)]
    pub(super) fn nav_row(&self, section: Section, icon_name: &str, label: &str, count: usize, narrow: bool, tall: f32, cx: &mut Context<Self>) -> impl IntoElement {
        let selected = self.section == section;
        let place = SECTIONS.iter().position(|s| s.0 == section).map_or(0, |i| i + 1);
        // There are more sections than digits, and the settings have a key on every Mac.
        let key = if section == Section::Settings { "⌘,".to_string() } else { format!("⌘{place}") };
        let what = if section == Section::Kubernetes { label.to_string() } else { label.to_lowercase() };
        let color = if selected { text() } else { muted() };
        div()
            .id(SharedString::from(format!("nav-{label}")))
            .access(|a| {
                let a = a.role(AccessRole::Tab).selected(selected);
                // The number stands for those that run, which only who sees the list can tell.
                if count > 0 && matches!(section, Section::Containers | Section::Machines) { a.label(format!("{label}, {} running", data::fmt_count(count))) } else { a }
            })
            .flex()
            .items_center()
            .rounded_lg()
            .when(selected, |d| d.bg(white(0.07)))
            .when(!selected, |d| d.hover(|s| s.bg(white(0.035))).active(|s| s.bg(white(0.07))))
            .when(narrow, |d| {
                d.flex_col().justify_center().h(px(tall)).gap(px(2.)).child(icon(icon_name, 17.).text_color(color)).child(div().text_size(px(10.)).line_height(px(13.)).text_color(color).child(label.to_string()))
            })
            .when(!narrow, |d| {
                d.gap(px(10.))
                    .px_3()
                    .h(px(tall))
                    .child(icon(icon_name, 16.).text_color(color))
                    .child(div().flex_1().text_sm().text_color(color).child(label.to_string()))
                    .when(count > 0, |d| d.child(div().text_xs().text_color(muted()).child(data::fmt_count(count))))
            })
            .tooltip(tip(tip_keys(&format!("Show {what}"), &key)))
            .on_click(cx.listener(move |t, _, window, cx| {
                cx.stop_propagation();
                t.open_section(section, cx);
                window.focus(&t.list_focus);
            }))
    }

    pub(super) fn render_sidebar(&mut self, window: &Window, cx: &mut Context<Self>) -> impl IntoElement {
        let narrow = is_narrow(window);
        let running = self.containers.iter().filter(|c| c.running()).count();
        let machines_on = self.machines.iter().filter(|m| m.running()).count();
        let on = self.engine == Engine::Running;
        let count = |s: Section| match s {
            Section::Containers => running,
            Section::Images => self.images.len(),
            Section::Volumes => self.volumes.len(),
            Section::Networks => self.networks.own(),
            Section::Builds | Section::Activity | Section::Kubernetes => 0,
            Section::Machines => machines_on,
            Section::Settings => 0,
            Section::CleanUp => 0,
        };
        // In a low window they move closer together, so that all of them can be seen. The rest is for what's above and below.
        let (rest, least, most) = if narrow { (90., 32., 48.) } else { (184., 24., 34.) };
        let tall = ((f32::from(window.viewport_size().height) - rest) / SECTIONS.len() as f32 - GAP).clamp(least, most);
        let rows: Vec<AnyElement> = SECTIONS.iter().map(|(s, icon, label)| self.nav_row(*s, icon, label, count(*s), narrow, tall, cx).into_any_element()).collect();
        div()
            .flex()
            .flex_col()
            .flex_none()
            .w(px(sidebar_width(window)))
            .h_full()
            .bg(surface(GLASS))
            .border_r_1()
            .border_color(white(0.06))
            .child(div().h(px(if narrow { 48. } else { 44. })).flex_none())
            .when(!narrow, |d| {
                d.child(
                    div()
                        .flex()
                        .flex_none()
                        .items_center()
                        .gap_2()
                        .px_5()
                        .pb_2()
                        .child(icon("logo", 16.).text_color(rgb(0xd8203f)))
                        .child(div().text_sm().text_color(text()).child(crate::channel::name())),
                )
            })
            .child(self.nav(cx).flex().flex_col().min_h_0().overflow_y_scroll().gap(px(GAP)).mx(px(if narrow { 6. } else { 7. })).children(rows))
            .child(div().flex_1())
            .children(self.work_line(narrow, cx))
            .when(on && !narrow, |d| {
                d.child(
                    div().flex_none().px_2().pb_1().child(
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
                            .hover(|s| s.bg(white(0.035)).text_color(text()))
                            .active(|s| s.bg(white(0.07)))
                            .child(icon("download", 14.).text_color(muted()))
                            .child("Import…")
                            .tooltip(tip("Copy your work from OrbStack or Docker Desktop"))
                            .on_click(cx.listener(|t, _, _, cx| t.open_import(cx))),
                    ),
                )
            })
            .children(self.version_row(narrow, cx))
            .child(self.status_row(narrow, running + machines_on, cx))
    }

    fn version_row(&self, narrow: bool, cx: &mut Context<Self>) -> Option<AnyElement> {
        let available = matches!(self.update.status, UpdateStatus::Available(_));
        // Without room for it only news is worth showing.
        if narrow && !available {
            return None;
        }
        let row = div().id("version").flex().items_center().gap(px(10.)).px_3().h(px(26.)).rounded_lg().text_xs();
        if update::running_app().is_none() {
            // Firdock Dev and `cargo run`: nothing to check, so just say what this is.
            let label = if crate::channel::stable() { format!("{} · local build", update::current()) } else { format!("{} · rebuild to update", update::current()) };
            return Some(div().flex_none().px_2().pb_1().child(row.text_color(muted()).child(name("version-label", &label))).into_any_element());
        }
        let (label, color) = match &self.update.status {
            UpdateStatus::Available(r) => (format!("Update to {}", r.version), accent()),
            UpdateStatus::Checking => ("Checking for updates…".to_string(), muted()),
            UpdateStatus::Installing => ("Installing update…".to_string(), accent()),
            _ => (format!("{} {}", crate::channel::name(), update::current()), muted()),
        };
        Some(
            div()
                .flex_none()
                .px_2()
                .pb_1()
                .child(
                    row.when(narrow, |d| d.justify_center().px_0())
                        .access(|a| a.label(label.clone()))
                        .tooltip(tip(if available { "Show the update" } else { "Check for updates" }))
                        .text_color(color)
                        .hover(|s| s.bg(white(0.035)))
                        .active(|s| s.bg(white(0.07)))
                        .child(icon("refresh", 12.).text_color(color))
                        .when(!narrow, |d| d.child(label))
                        .on_click(cx.listener(move |t, _, _, cx| {
                            if available {
                                t.update.dismissed = None;
                                cx.notify();
                            } else {
                                t.check_updates(true, cx);
                            }
                        })),
                )
                .into_any_element(),
        )
    }

    /// The engine: what it does, and a click for where the memory goes.
    fn status_row(&self, narrow: bool, running: usize, cx: &mut Context<Self>) -> impl IntoElement {
        let on = self.engine == Engine::Running;
        let (status, hint) = match self.engine {
            Engine::Checking => ("Connecting…".to_string(), "Connecting to the engine".to_string()),
            Engine::Starting => ("Starting…".to_string(), "The engine is starting".to_string()),
            Engine::Stopping => ("Stopping…".to_string(), "The engine is stopping".to_string()),
            Engine::Stopped => ("Stopped".to_string(), format!("The {} engine is stopped", crate::channel::name())),
            Engine::Running if self.asleep => ("Asleep".to_string(), "Nothing is running, so the VM is off and uses no memory. It starts by itself when it's needed.".to_string()),
            Engine::Running => (format!("{} running", data::fmt_count(running)), "Show memory use".to_string()),
        };
        let color = match self.engine {
            Engine::Running if self.asleep => muted(),
            Engine::Running => green(),
            Engine::Stopped => faint(),
            _ => amber(),
        };
        div()
            .id("engine-status")
            .access(|a| a.label(status.clone()).help(hint.clone()).disabled(!on).expanded(self.resources))
            .when(!self.resources, |d| d.tooltip(tip(hint)))
            .when(on, |d| d.hover(|s| s.bg(white(0.035))).active(|s| s.bg(white(0.06))))
            .when(self.resources, |d| d.bg(white(0.05)))
            .on_click(cx.listener(move |t, _, _, cx| {
                if on {
                    t.toggle_resources(cx);
                }
            }))
            .flex()
            .flex_none()
            .items_center()
            .gap_2()
            .h(px(38.))
            .border_t_1()
            .border_color(white(0.06))
            .text_xs()
            .text_color(muted())
            .when(narrow, |d| d.justify_center())
            .when(!narrow, |d| d.pl_5().pr_2())
            .child(icon("plug", 13.).text_color(color))
            .when(!narrow, |d| {
                d.child(div().flex_1().min_w_0().truncate().child(status)).when(matches!(self.engine, Engine::Running | Engine::Stopped), |d| {
                    d.child(icon_button("engine", if on { "stop" } else { "play" }, 13., if on { "Stop the engine and everything in it" } else { "Start the engine" }).on_click(cx.listener(move |t, _, _, cx| {
                        cx.stop_propagation();
                        t.set_engine(!on, cx)
                    })))
                })
            })
    }

    pub(super) fn search_box(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let focus = self.search_input.read(cx).focus.clone();
        let some = !self.search.is_empty();
        div()
            .id("search")
            .flex()
            .flex_none()
            .items_center()
            .gap_2()
            .mx_2()
            .mb_2()
            .h(px(28.))
            .pl_2()
            .pr_1()
            .rounded_md()
            .bg(white(0.04))
            .border_1()
            .border_color(white(0.))
            .text_xs()
            .child(icon("search", 12.).text_color(faint()))
            .child(self.search_input.clone())
            .when(some, |d| {
                d.child(icon_button("search-clear", "x", 8., "Clear").on_click(cx.listener(|t, _, window, cx| {
                    cx.stop_propagation();
                    t.search_input.update(cx, |i, cx| i.clear(cx));
                    window.focus(&t.list_focus);
                })))
            })
            // Down or Return goes on in the list, and so does Escape once the field is empty.
            .on_key_down(cx.listener(|t, e: &KeyDownEvent, window, cx| {
                if matches!(e.keystroke.key.as_str(), "down" | "enter" | "escape") && !e.keystroke.modifiers.modified() {
                    cx.stop_propagation();
                    t.enter_list(window, cx);
                }
            }))
            .on_click(cx.listener(move |_, _, window, _| window.focus(&focus)))
    }
}
