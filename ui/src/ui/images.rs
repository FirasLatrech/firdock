//! What's shown of an image.
use super::*;

impl Root {
    pub(super) fn render_image(&mut self, i: Image, cx: &mut Context<Self>) -> AnyElement {
        let row = Row::Image(i.id.clone());
        let bar = top_bar().child(pane_title(i.name.clone())).child(icon_button("img-del", "delete", 14., tip_keys("Delete image", "⌘⌫")).on_click(cx.listener(move |t, _, _, cx| t.ask_delete(&row, cx))));
        let users: Vec<(String, String, bool)> = self.containers.iter().filter(|c| c.image_id == i.id).map(|c| (c.id.clone(), c.label().to_string(), c.running())).collect();
        let logo = self.logos.get(&i.name).copied().flatten();
        let (repo, _) = i.repo_tag();
        let header = detail_header(
            avatar(&image_base(&i.name), image_kind(&i.name), logo, None, 44.),
            repo,
            if i.untagged() { "Untagged image".to_string() } else { plural(i.tags.len(), "tag") },
            Some(if users.is_empty() { ("Unused", muted()) } else { ("In use", green()) }),
        );
        let mut tags = info_card();
        for (n, t) in i.tags.iter().enumerate() {
            tags = tags.child(self.copy_row(format!("tag-{n}"), t.clone(), cx));
        }
        let created = if i.created == 0 { "Unknown".to_string() } else { format!("{} · {}", data::fmt_date(i.created), data::fmt_ago(i.created)) };
        let used = self.used_by_card(users, "No container uses this image.", cx);
        let body = div()
            .id("image-info")
            .flex()
            .flex_col()
            .flex_1()
            .overflow_y_scroll()
            .p_4()
            .child(header)
            .child(section_label("Details"))
            .child(info_card().child(info_row("Size", data::fmt_bytes(i.size))).child(info_row("Created", created)).child(info_row("ID", i.id.trim_start_matches("sha256:").chars().take(12).collect())))
            .when(!i.untagged(), |d| d.child(section_label("Tags")).child(tags))
            .child(section_label("Used by"))
            .child(used);
        div().flex().flex_col().flex_1().min_w_0().min_h_0().child(bar).child(body).into_any_element()
    }
}
