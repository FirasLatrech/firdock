//! The Files tab of a container or a machine.
use super::*;

impl Root {
    pub(super) fn load_files(&mut self, target: Target, path: String, cx: &mut Context<Self>) {
        self.files = Some(Files { target: target.clone(), path: path.clone(), entries: Vec::new(), truncated: false, loading: true, error: None, preview: None });
        self.file_scroll = UniformListScrollHandle::new();
        cx.notify();
        let (t2, p2) = (target.clone(), path.clone());
        cx.spawn(async move |this, cx| {
            let r = cx.background_spawn(async move { data::list_files(t2.kind, &t2.name, &p2) }).await;
            let _ = this.update(cx, |t, cx| {
                // Ignore the answer if the user has moved on since asking.
                if let Some(f) = t.files.as_mut().filter(|f| f.target == target && f.path == path) {
                    f.loading = false;
                    match r {
                        Ok((entries, truncated)) => {
                            f.entries = entries;
                            f.truncated = truncated;
                        }
                        Err(e) => f.error = Some(e),
                    }
                    cx.notify();
                }
            });
        })
        .detach();
    }

    pub(super) fn open_file(&mut self, target: Target, path: String, name: String, cx: &mut Context<Self>) {
        cx.spawn(async move |this, cx| {
            let p2 = path.clone();
            let t2 = target.clone();
            let r = cx.background_spawn(async move { data::read_file(t2.kind, &t2.name, &p2) }).await;
            let _ = this.update(cx, |t, cx| match r {
                Ok((text, size, truncated)) => {
                    if let Some(f) = t.files.as_mut().filter(|f| f.target == target) {
                        let lines = text.map(|x| x.lines().map(|l| SharedString::from(l.to_string())).collect());
                        f.preview = Some(Preview { name, path, size, lines, truncated });
                        cx.notify();
                    }
                }
                Err(e) => t.show_error(e, cx),
            });
        })
        .detach();
    }

    pub(super) fn save_file(&mut self, target: Target, path: String, cx: &mut Context<Self>) {
        cx.spawn(async move |this, cx| {
            let r = cx.background_spawn(async move { data::save_file(target.kind, &target.name, &path) }).await;
            let _ = this.update(cx, |t, cx| match r {
                Ok(p) => t.show_info(format!("Saved to {p}"), cx),
                Err(e) => t.show_error(format!("Couldn't save: {e}"), cx),
            });
        })
        .detach();
    }

    pub(super) fn render_files(&mut self, target: Target, running: bool, cx: &mut Context<Self>) -> AnyElement {
        if !running {
            return empty_state("folder", "Not running", "Start it to browse its files.").into_any_element();
        }
        if self.files.as_ref().is_none_or(|f| f.target != target) {
            self.load_files(target.clone(), "/".into(), cx);
        }
        let Some(f) = self.files.as_ref() else { return div().into_any_element() };
        if let Some(p) = &f.preview {
            let (t, path) = (target.clone(), p.path.clone());
            let bar = div()
                .flex()
                .flex_none()
                .items_center()
                .gap_1()
                .h(px(32.))
                .pl_1()
                .pr_2()
                .border_b_1()
                .border_color(border())
                .text_xs()
                .child(icon_button("back", "arrow_left", 12., "Back").on_click(cx.listener(|t, _, _, cx| {
                    if let Some(f) = t.files.as_mut() {
                        f.preview = None;
                    }
                    cx.notify();
                })))
                .child(div().flex_1().min_w_0().truncate().text_color(text()).child(p.name.clone()))
                .child(div().flex_none().mr_2().text_color(faint()).child(data::fmt_bytes(p.size)))
                .child(div().id("save").flex_none().px_2().h(px(22.)).flex().items_center().rounded_md().bg(white(0.06)).text_color(text()).hover(|s| s.bg(white(0.1))).child("Save to Downloads").on_click(cx.listener(move |r, _, _, cx| r.save_file(t.clone(), path.clone(), cx))));
            let body: AnyElement = match &p.lines {
                None => empty_state("note", "Binary file", "It can't be previewed, but you can save it.").into_any_element(),
                Some(lines) if lines.is_empty() => empty_state("note", "Empty file", "").into_any_element(),
                Some(lines) => {
                    let lines = lines.clone();
                    uniform_list("preview", lines.len(), move |range, _, _| {
                        lines[range.clone()]
                            .iter()
                            .zip(range)
                            .map(|(l, i)| {
                                div()
                                    .flex()
                                    .h(px(18.))
                                    .px_3()
                                    .gap_3()
                                    .whitespace_nowrap()
                                    .overflow_hidden()
                                    .child(div().flex_none().w(px(36.)).text_right().text_color(faint()).child((i + 1).to_string()))
                                    .child(div().text_color(rgb(0xc8c8d0)).child(l.clone()))
                            })
                            .collect()
                    })
                    .flex_1()
                    .font_family(MONO)
                    .text_size(px(11.5))
                    .into_any_element()
                }
            };
            return div()
                .flex()
                .flex_col()
                .flex_1()
                .min_h_0()
                .child(bar)
                .child(body)
                .when(p.truncated, |d| d.child(div().flex_none().px_3().py_1().border_t_1().border_color(border()).text_xs().text_color(faint()).child("Showing the first 256 KB. Save the file to see all of it.")))
                .into_any_element();
        }

        // Breadcrumbs: each part of the path jumps back there.
        let mut crumbs = div().flex().flex_1().min_w_0().items_center().gap_1().overflow_hidden();
        let t = target.clone();
        crumbs = crumbs.child(div().id("crumb-root").flex_none().px_1().rounded_sm().text_color(muted()).hover(|s| s.bg(white(0.08))).child("/").on_click(cx.listener(move |r, _, _, cx| r.load_files(t.clone(), "/".into(), cx))));
        let mut so_far = String::new();
        let parts: Vec<String> = f.path.split('/').filter(|p| !p.is_empty()).map(String::from).collect();
        for (i, part) in parts.iter().enumerate() {
            so_far = join_path(if so_far.is_empty() { "/" } else { &so_far }, part);
            let (t, dest) = (target.clone(), so_far.clone());
            let last = i + 1 == parts.len();
            crumbs = crumbs
                .when(i > 0, |d| d.child(div().flex_none().text_color(faint()).child("/")))
                .child(div().id(SharedString::from(format!("crumb-{i}"))).flex_none().px_1().rounded_sm().text_color(if last { text() } else { muted() }).hover(|s| s.bg(white(0.08))).child(part.clone()).on_click(cx.listener(move |r, _, _, cx| r.load_files(t.clone(), dest.clone(), cx))));
        }
        let t = target.clone();
        let path_now = f.path.clone();
        let bar = div()
            .flex()
            .flex_none()
            .items_center()
            .gap_1()
            .h(px(32.))
            .pl_2()
            .pr_1()
            .border_b_1()
            .border_color(border())
            .text_xs()
            .child(crumbs)
            .child(icon_button("files-refresh", "refresh", 12., "Refresh").on_click(cx.listener(move |r, _, _, cx| r.load_files(t.clone(), path_now.clone(), cx))));
        let body: AnyElement = if let Some(e) = &f.error {
            empty_state("alert", "Couldn't open this folder", e).into_any_element()
        } else if f.loading {
            div().flex().flex_1().items_center().justify_center().text_xs().text_color(faint()).child("Loading…").into_any_element()
        } else if f.entries.is_empty() {
            empty_state("folder", "Empty folder", "").into_any_element()
        } else {
            let entries = f.entries.clone();
            let dir = f.path.clone();
            let root = cx.entity();
            let t = target.clone();
            uniform_list("files", entries.len(), move |range, _, _| {
                entries[range.clone()]
                    .iter()
                    .zip(range)
                    .map(|(e, i)| {
                        let is_dir = e.kind == "dir";
                        let opens = is_dir || e.kind == "file" || e.kind == "link";
                        let (root, t, dest, name, kind) = (root.clone(), t.clone(), join_path(&dir, &e.name), e.name.clone(), e.kind.clone());
                        div()
                            .id(i)
                            .w_full()
                            .flex()
                            .items_center()
                            .gap_2()
                            .h(px(28.))
                            .px_3()
                            .text_sm()
                            .hover(|s| s.bg(white(0.035)))
                            .child(icon(if is_dir { "folder" } else { "note" }, 13.).text_color(if is_dir { accent() } else { faint() }))
                            .child(div().flex_1().min_w_0().truncate().text_color(text()).child(e.name.clone()))
                            .children(e.target.as_ref().map(|t| div().flex_shrink().min_w_0().truncate().text_xs().text_color(faint()).child(format!("→ {t}"))))
                            .when(e.kind == "file", |d| d.child(div().flex_none().text_xs().text_color(muted()).child(data::fmt_bytes(e.size))))
                            .on_click(move |_, _, cx| {
                                if !opens {
                                    return;
                                }
                                let (t, dest, name) = (t.clone(), dest.clone(), name.clone());
                                let is_folder = kind == "dir";
                                root.update(cx, |r, cx| {
                                    if is_folder {
                                        r.load_files(t, dest, cx);
                                    } else {
                                        r.open_file(t, dest, name, cx);
                                    }
                                });
                            })
                    })
                    .collect()
            })
            .flex_1()
            .track_scroll(self.file_scroll.clone())
            .into_any_element()
        };
        div()
            .flex()
            .flex_col()
            .flex_1()
            .min_h_0()
            .child(bar)
            .child(body)
            .when(f.truncated, |d| d.child(div().flex_none().px_3().py_1().border_t_1().border_color(border()).text_xs().text_color(faint()).child("Showing the first 5,000 items.")))
            .into_any_element()
    }
}
