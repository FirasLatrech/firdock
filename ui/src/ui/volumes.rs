//! The list of volumes and what's shown of one.
use super::*;

impl Root {
    pub(super) fn render_volumes(&mut self, cx: &mut Context<Self>) -> AnyElement {
        if self.volumes.is_empty() {
            return empty_state("drive", "No volumes yet", "Named volumes keep data outside containers.").into_any_element();
        }
        let shown: Vec<Volume> = self.volumes.iter().filter(|v| self.matches(&v.name)).cloned().collect();
        if shown.is_empty() {
            return div().flex().flex_col().flex_1().min_h_0().child(self.search_box(cx)).child(no_matches()).into_any_element();
        }
        let mut list = div().id("volumes").flex().flex_col().flex_1().gap(px(1.)).overflow_y_scroll().px_2().pb_2();
        for v in shown {
            let group = SharedString::from(format!("v-{}", v.name));
            let name = v.name.clone();
            let pick = v.name.clone();
            let selected = self.selected_volume.as_deref() == Some(&v.name);
            let users = self.volume_users(&v.name);
            let sub = [v.size.map(data::fmt_bytes), Some(if users.is_empty() { "unused".to_string() } else { format!("used by {}", users.join(", ")) })].into_iter().flatten().collect::<Vec<_>>().join(" · ");
            list = list.child(
                div()
                    .id(SharedString::from(format!("vol-{}", v.name)))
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
                    .on_click(cx.listener(move |t, _, _, cx| {
                        t.selected_volume = Some(pick.clone());
                        if !matches!(t.tab, Tab::Files | Tab::Info) {
                            t.tab = Tab::Files;
                        }
                        cx.notify();
                    }))
                    .child(avatar(&v.name, "drive", None, (!users.is_empty()).then(green), 30.))
                    .child(
                        div()
                            .flex()
                            .flex_col()
                            .flex_1()
                            .min_w_0()
                            .child(div().truncate().text_sm().text_color(text()).child(v.name.clone()))
                            .child(div().truncate().text_xs().text_color(muted()).child(sub)),
                    )
                    .child(row_action(format!("del-{}", v.name), "delete", "Delete volume", &group).on_click(cx.listener(move |t, _, _, cx| {
                        cx.stop_propagation();
                        t.confirm = Some(Confirm { title: format!("Delete {name}?"), body: "This permanently deletes the volume's data.".into(), action: Action::DeleteVolume(name.clone()) });
                        cx.notify();
                    }))),
            );
        }
        div().flex().flex_col().flex_1().min_h_0().child(self.search_box(cx)).child(list).into_any_element()
    }

    /// Containers that mount a volume, by name.
    pub(super) fn volume_users(&self, volume: &str) -> Vec<String> {
        self.containers.iter().filter(|c| c.volumes.iter().any(|v| v == volume)).map(|c| c.label().to_string()).collect()
    }

    pub(super) fn render_volume(&mut self, v: Volume, cx: &mut Context<Self>) -> AnyElement {
        let name = v.name.clone();
        let bar = top_bar()
            .child(pane_title(v.name.clone()))
            .child(self.tab_button(Tab::Files, "Files", cx))
            .child(self.tab_button(Tab::Info, "Info", cx))
            .child(div().w(px(6.)))
            .child(icon_button("vol-del", "delete", 14., "Delete volume").on_click(cx.listener(move |t, _, _, cx| {
                t.confirm = Some(Confirm { title: format!("Delete {name}?"), body: "This permanently deletes the volume's data.".into(), action: Action::DeleteVolume(name.clone()) });
                cx.notify();
            })));
        let users: Vec<(String, String, bool)> = self.containers.iter().filter(|c| c.volumes.iter().any(|x| x == &v.name)).map(|c| (c.id.clone(), c.label().to_string(), c.running())).collect();
        let content = if self.tab == Tab::Info {
            let header = detail_header(avatar(&v.name, "drive", None, None, 44.), v.name.clone(), "Volume".to_string(), Some(if users.is_empty() { ("Unused", muted()) } else { ("In use", green()) }));
            let created = v.created.map(|c| format!("{} · {}", data::fmt_date(c), data::fmt_ago(c))).unwrap_or_else(|| "Unknown".to_string());
            let used = self.used_by_card(users, "No container uses this volume.", cx);
            div()
                .id("volume-info")
                .flex()
                .flex_col()
                .flex_1()
                .overflow_y_scroll()
                .p_4()
                .child(header)
                .child(section_label("Details"))
                .child(info_card().child(info_row("Size", v.size.map(data::fmt_bytes).unwrap_or_else(|| "Measuring…".to_string()))).child(info_row("Created", created)))
                .child(section_label("Used by"))
                .child(used)
                .into_any_element()
        } else {
            self.render_files(Target { kind: "volume", name: v.name.clone() }, true, cx)
        };
        div().flex().flex_col().flex_1().min_w_0().min_h_0().child(bar).child(content).into_any_element()
    }
}
