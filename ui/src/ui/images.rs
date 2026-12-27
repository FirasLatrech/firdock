//! The list of images and what's shown of one.
use super::*;

impl Root {
    pub(super) fn render_images(&mut self, cx: &mut Context<Self>) -> AnyElement {
        let pulls = self.pull_rows(cx);
        if self.images.is_empty() && pulls.is_empty() {
            return empty_state("layers", "No images yet", "Images appear here once you pull or build one.")
                .child(div().mt_3().child(button("pull-empty", "Pull an image", true).on_click(cx.listener(|t, _, window, cx| t.open_pull(window, cx)))))
                .into_any_element();
        }
        let shown: Vec<Image> = self.images.iter().filter(|i| self.matches(&i.name)).cloned().collect();
        if shown.is_empty() && pulls.is_empty() {
            return div().flex().flex_col().flex_1().min_h_0().child(self.search_box(cx)).child(no_matches()).into_any_element();
        }
        let mut list = div().id("images").flex().flex_col().flex_1().gap(px(1.)).overflow_y_scroll().px_2().pb_2().children(pulls);
        for i in shown {
            let group = SharedString::from(format!("i-{}", i.id));
            let (id, id2, name, run) = (i.id.clone(), i.id.clone(), i.name.clone(), i.name.clone());
            let selected = self.selected_image.as_deref() == Some(&i.id);
            let (repo, tag) = i.repo_tag();
            let logo = self.logos.get(&i.name).copied().flatten();
            let sub = [(!tag.is_empty()).then_some(tag), Some(data::fmt_bytes(i.size)), i.in_use.then(|| "in use".to_string())].into_iter().flatten().collect::<Vec<_>>().join(" · ");
            list = list.child(
                div()
                    .id(SharedString::from(format!("img-{}", i.id)))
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
                    .child(avatar(&image_base(&i.name), image_kind(&i.name), logo, i.in_use.then(green), 30.))
                    .child(
                        div()
                            .flex()
                            .flex_col()
                            .flex_1()
                            .min_w_0()
                            .child(div().truncate().text_sm().text_color(text()).child(repo))
                            .child(div().truncate().text_xs().text_color(muted()).child(sub)),
                    )
                    .child(row_action(format!("run-{}", i.id), "play", "Run", &group).on_click(cx.listener(move |t, _, window, cx| {
                        cx.stop_propagation();
                        t.open_run(&run, window, cx);
                    })))
                    .child(row_action(format!("del-{}", i.id), "delete", "Delete image", &group).on_click(cx.listener(move |t, _, _, cx| {
                        cx.stop_propagation();
                        t.confirm = Some(Confirm { title: format!("Delete {name}?"), body: "You can pull it again later.".into(), action: Action::DeleteImage(id.clone()) });
                        cx.notify();
                    })))
                    .on_click(cx.listener(move |t, _, _, cx| {
                        t.selected_image = Some(id2.clone());
                        cx.notify();
                    })),
            );
        }
        div().flex().flex_col().flex_1().min_h_0().child(self.search_box(cx)).child(list).into_any_element()
    }

    pub(super) fn render_image(&mut self, i: Image, cx: &mut Context<Self>) -> AnyElement {
        let (id, name, run) = (i.id.clone(), i.name.clone(), i.name.clone());
        let bar = top_bar().child(pane_title(i.name.clone())).child(button("img-run", "Run", true).h(px(26.)).text_xs().cursor_pointer().on_click(cx.listener(move |t, _, window, cx| t.open_run(&run, window, cx)))).child(icon_button("img-del", "delete", 14., "Delete image").on_click(cx.listener(move |t, _, _, cx| {
            t.confirm = Some(Confirm { title: format!("Delete {name}?"), body: "You can pull it again later.".into(), action: Action::DeleteImage(id.clone()) });
            cx.notify();
        })));
        let users: Vec<(String, String, bool)> = self.containers.iter().filter(|c| c.image_id == i.id).map(|c| (c.id.clone(), c.label().to_string(), c.running())).collect();
        let logo = self.logos.get(&i.name).copied().flatten();
        let (repo, _) = i.repo_tag();
        let header = detail_header(
            avatar(&image_base(&i.name), image_kind(&i.name), logo, None, 44.),
            repo,
            if i.untagged() { "Untagged image".to_string() } else { format!("{} tag{}", i.tags.len(), if i.tags.len() == 1 { "" } else { "s" }) },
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
