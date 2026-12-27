//! What's shown of an image.
use super::*;

impl Root {
    pub(super) fn render_image(&mut self, i: Image, cx: &mut Context<Self>) -> AnyElement {
        let (id, run, root) = (i.id.clone(), i.name.clone(), cx.entity());
        let bar = top_bar()
            .child(pane_title(i.name.clone()))
            .when(!i.untagged(), |d| d.child(button("img-run", "Run", true).h(px(26.)).text_xs().on_click(cx.listener(move |t, _, window, cx| t.open_run(&run, window, cx)))))
            .child(menu::button(icon_button("img-more", "more", 14., "More"), move |_, cx| root.update(cx, |t, cx| t.image_items(&id, cx))));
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
            tags = tags.child(self.tag_row(n, &i.id, t, i.tags.len() > 1, cx));
        }
        let created = if i.created == 0 { "Unknown".to_string() } else { format!("{} · {}", data::fmt_date(i.created), data::fmt_ago(i.created)) };
        let used = self.used_by_card(users, "No container uses this image.", cx);
        let insides = self.image_insides(&i, cx);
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
            .child(used)
            .children(insides);
        div().flex().flex_col().flex_1().min_w_0().min_h_0().child(bar).child(body).into_any_element()
    }
}
