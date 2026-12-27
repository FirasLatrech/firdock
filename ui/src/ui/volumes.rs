//! What's shown of a volume.
use super::*;

impl Root {
    /// Containers that mount a volume, by name.
    pub(super) fn volume_users(&self, volume: &str) -> Vec<String> {
        self.containers.iter().filter(|c| c.volumes.iter().any(|v| v == volume)).map(|c| c.label().to_string()).collect()
    }

    pub(super) fn render_volume(&mut self, v: Volume, window: &mut Window, cx: &mut Context<Self>) -> AnyElement {
        let (menu_of, root) = (v.name.clone(), cx.entity());
        let bar = top_bar()
            .child(pane_title(v.name.clone()))
            .child(self.tab_bar(cx))
            .child(div().flex_none().w(px(4.)))
            .child(menu::button(icon_button("vol-more", "more", 14., "More"), move |_, cx| root.update(cx, |t, cx| t.volume_items(&menu_of, cx))));
        let users: Vec<(String, String, bool)> = self.containers.iter().filter(|c| c.volumes.iter().any(|x| x == &v.name)).map(|c| (c.id.clone(), c.label().to_string(), c.running())).collect();
        let content = if self.tab == Tab::Info {
            let header = detail_header(avatar(&v.name, "drive", None, None, 44.), v.name.clone(), "Volume".to_string(), Some(if users.is_empty() { ("Unused", muted()) } else { ("In use", green()) }));
            let created = v.created.map(|c| format!("{} · {}", data::fmt_date(c), data::fmt_ago(c))).unwrap_or_else(|| "Unknown".to_string());
            let used = self.used_by_card(users, "No container uses this volume.", cx);
            let size = v.size.map(data::fmt_bytes).unwrap_or_else(|| if self.asleep { "Measured once the VM is awake" } else { "Measuring…" }.to_string());
            div()
                .id("volume-info")
                .flex()
                .flex_col()
                .flex_1()
                .overflow_y_scroll()
                .p_4()
                .child(header)
                .child(section_label("Details"))
                .child(info_card().child(info_row("Size", size)).child(info_row("Created", created)))
                .child(section_label("Used by"))
                .child(used)
                .into_any_element()
        } else {
            self.render_files(Target { kind: "volume", name: v.name.clone() }, true, window, cx)
        };
        div().flex().flex_col().flex_1().min_w_0().min_h_0().child(bar).child(content).into_any_element()
    }
}
