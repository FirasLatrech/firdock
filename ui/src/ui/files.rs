//! The Files tab of a container, a volume or a machine: folders to walk through and files to look at.
use super::*;

const TALL: f32 = 28.;
/// A wait that's shorter isn't shown.
const PATIENCE: Duration = Duration::from_millis(250);

impl Root {
    /// Opens a folder. What was there stays until the new one has come.
    pub(super) fn load_files(&mut self, target: Target, path: String, cx: &mut Context<Self>) {
        let old = self.files.take().filter(|f| f.target == target);
        let same = old.as_ref().is_some_and(|f| f.path == path && f.preview.is_none());
        let (entries, from, truncated, picked) = old.map_or((Vec::new(), path.clone(), false, None), |f| (f.entries, f.path, f.truncated, f.picked.filter(|_| same)));
        self.files = Some(Files { target: target.clone(), path: from, entries, truncated, opening: Some((path.clone(), std::time::Instant::now())), error: None, preview: None, picked });
        self.say_if_slow(cx);
        cx.notify();
        let (t2, p2) = (target.clone(), path.clone());
        cx.spawn(async move |this, cx| {
            let r = cx.background_spawn(async move { data::list_files(t2.kind, &t2.name, &p2) }).await;
            let _ = this.update(cx, |t, cx| {
                // Ignore the answer if the user has moved on since asking.
                let Some(f) = t.files.as_mut().filter(|f| f.target == target && f.opening.as_ref().is_some_and(|o| o.0 == path)) else { return };
                f.opening = None;
                let came_from = f.path.clone();
                match r {
                    Ok((entries, truncated)) => {
                        // Going up, the folder one comes from stays marked.
                        let below = came_from.strip_prefix(path.trim_end_matches('/')).and_then(|r| r.split('/').nth(1)).map(String::from);
                        f.picked = f.picked.or_else(|| entries.iter().position(|e| Some(&e.name) == below.as_ref()));
                        (f.entries, f.truncated) = (entries, truncated);
                        if came_from != path {
                            t.file_scroll = UniformListScrollHandle::new();
                            if let Some(i) = f.picked {
                                t.file_scroll.scroll_to_item(i, ScrollStrategy::Center);
                            }
                        }
                    }
                    Err(e) => {
                        f.error = Some(e);
                        f.entries.clear();
                    }
                }
                f.path = path;
                cx.notify();
            });
        })
        .detach();
    }

    fn say_if_slow(&self, cx: &mut Context<Self>) {
        cx.spawn(async move |this, cx| {
            cx.background_executor().timer(PATIENCE).await;
            let _ = this.update(cx, |t, cx| {
                if t.files.as_ref().is_some_and(|f| f.opening.is_some()) {
                    cx.notify();
                }
            });
        })
        .detach();
    }

    pub(super) fn open_file(&mut self, target: Target, path: String, name: String, cx: &mut Context<Self>) {
        if let Some(f) = self.files.as_mut() {
            f.opening = Some((path.clone(), std::time::Instant::now()));
        }
        self.say_if_slow(cx);
        cx.spawn(async move |this, cx| {
            let (p2, t2) = (path.clone(), target.clone());
            let r = cx.background_spawn(async move { data::read_file(t2.kind, &t2.name, &p2).map(|(text, size, cut)| (text.map(|t| Lines::from_text(&t)), size, cut)) }).await;
            let _ = this.update(cx, |t, cx| {
                let Some(f) = t.files.as_mut().filter(|f| f.target == target && f.opening.as_ref().is_some_and(|o| o.0 == path)) else { return };
                f.opening = None;
                match r {
                    Ok((lines, size, truncated)) => {
                        let pane = lines.map(|l| {
                            cx.new(|cx| {
                                let mut p = Pane::new(Gutter::Numbers, cx);
                                p.set_wrap(false, cx);
                                p.show(l, false, cx);
                                p
                            })
                        });
                        f.preview = Some(Preview { name, path, size, pane, truncated });
                    }
                    Err(e) => t.show_error(e, cx),
                }
                cx.notify();
            });
        })
        .detach();
    }

    pub(super) fn save_file(&mut self, target: Target, path: String, cx: &mut Context<Self>) {
        cx.spawn(async move |this, cx| {
            let r = cx.background_spawn(async move { data::save_file(target.kind, &target.name, &path) }).await;
            let _ = this.update(cx, |t, cx| match r {
                Ok(p) => t.show_info(format!("Saved to Downloads as {}", p.rsplit('/').next().unwrap_or(&p)), cx),
                Err(e) => t.show_error(e, cx),
            });
        })
        .detach();
    }

    fn open_entry(&mut self, i: usize, cx: &mut Context<Self>) {
        let Some(f) = self.files.as_mut() else { return };
        let Some(e) = f.entries.get(i).cloned() else { return };
        f.picked = Some(i);
        let (target, path) = (f.target.clone(), join_path(&f.path, &e.name));
        match e.kind.as_str() {
            "dir" => self.load_files(target, path, cx),
            "file" | "link" => self.open_file(target, path, e.name, cx),
            _ => self.show_info("That's a device or a socket. There's nothing in it to show.".into(), cx),
        }
        cx.notify();
    }

    fn go_up(&mut self, cx: &mut Context<Self>) {
        let Some(f) = self.files.as_ref() else { return };
        // Pressed twice, it goes up twice, even if the first folder hasn't come yet.
        let from = f.opening.as_ref().map_or(&f.path, |o| &o.0);
        if let Some((up, _)) = from.clone().rsplit_once('/').filter(|(_, last)| !last.is_empty()) {
            let target = f.target.clone();
            self.load_files(target, if up.is_empty() { "/".into() } else { up.into() }, cx);
        }
    }

    fn files_key(&mut self, e: &KeyDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        let m = e.keystroke.modifiers;
        let Some(f) = self.files.as_mut() else { return };
        // A file is open: its text has keys of its own, and these go back to the folder.
        if f.preview.is_some() {
            if matches!(e.keystroke.key.as_str(), "escape" | "left" | "backspace") && !m.modified() || e.keystroke.key == "up" && m.platform {
                f.preview = None;
                window.focus(&self.files_focus);
                cx.stop_propagation();
                cx.notify();
            }
            return;
        }
        let last = f.entries.len().saturating_sub(1);
        let page = ((f32::from(self.file_scroll.0.borrow().base_handle.bounds().size.height) / TALL) as usize).max(2) - 1;
        let at = f.picked;
        let to = match e.keystroke.key.as_str() {
            "up" if m.platform => {
                cx.stop_propagation();
                return self.go_up(cx);
            }
            "down" if m.platform => None,
            "up" => Some(at.map_or(last, |i| i.saturating_sub(1))),
            "down" => Some(at.map_or(0, |i| (i + 1).min(last))),
            "home" => Some(0),
            "end" => Some(last),
            "pageup" => Some(at.map_or(0, |i| i.saturating_sub(page))),
            "pagedown" => Some(at.map_or(last, |i| (i + page).min(last))),
            "enter" | "right" => None,
            "left" | "backspace" if !m.platform => {
                cx.stop_propagation();
                return self.go_up(cx);
            }
            // A letter goes to the next name that begins with it.
            c if c.chars().count() == 1 && !m.modified() => {
                let n = f.entries.len();
                let from = at.map_or(0, |i| i + 1);
                let Some(i) = (from..from + n).map(|i| i % n.max(1)).find(|i| f.entries[*i].name.to_lowercase().trim_start_matches('.').starts_with(c)) else { return };
                Some(i)
            }
            _ => return,
        };
        cx.stop_propagation();
        match to {
            Some(i) => {
                f.picked = Some(i);
                self.file_scroll.scroll_to_item(i, ScrollStrategy::Top);
            }
            None => {
                if let Some(i) = at {
                    self.open_entry(i, cx);
                }
            }
        }
        cx.notify();
    }

    pub(super) fn render_files(&mut self, target: Target, running: bool, window: &mut Window, cx: &mut Context<Self>) -> AnyElement {
        if !running {
            return empty_state("folder", "Not running", "Start it to browse its files.").into_any_element();
        }
        if self.files.as_ref().is_none_or(|f| f.target != target) {
            if self.walking {
                return div().into_any_element();
            }
            self.load_files(target.clone(), "/".into(), cx);
        }
        let Some(f) = self.files.as_ref() else { return div().into_any_element() };
        let slow = f.opening.as_ref().is_some_and(|o| o.1.elapsed() >= PATIENCE);
        let foot = |s: &str| div().flex_none().px_3().py_1().border_t_1().border_color(border()).text_xs().text_color(muted()).child(s.to_string());
        if let Some(p) = &f.preview {
            // Opened with the keyboard, the text goes on with it.
            if let Some(pane) = p.pane.as_ref().filter(|_| self.files_focus.is_focused(window)) {
                window.focus(&pane.read(cx).focus);
            }
            let (t, path) = (target.clone(), p.path.clone());
            let bar = div()
                .flex()
                .flex_none()
                .items_center()
                .gap_1()
                .h(px(34.))
                .pl_1()
                .pr_2()
                .border_b_1()
                .border_color(border())
                .text_xs()
                .child(icon_button("back", "arrow_left", 12., tip_keys("Back to the folder", "esc")).on_click(cx.listener(|t, _, window, cx| {
                    if let Some(f) = t.files.as_mut() {
                        f.preview = None;
                    }
                    window.focus(&t.files_focus);
                    cx.notify();
                })))
                .child(name("file-name", &p.name).flex_1().text_color(text()))
                .child(div().flex_none().mr_2().text_color(muted()).child(data::fmt_bytes(p.size)))
                .child(button("save", "Save to Downloads", false).h(px(24.)).px_2().rounded_md().text_xs().on_click(cx.listener(move |r, _, _, cx| r.save_out(t.clone(), path.clone(), cx))));
            let body: AnyElement = match &p.pane {
                None => empty_state("note", "Not a text file", "It can't be shown here, but you can save it.").into_any_element(),
                Some(pane) if pane.read(cx).count() == 0 => empty_state("note", "Empty file", "There's nothing in it.").into_any_element(),
                Some(pane) => div().flex_1().min_h_0().child(pane.clone()).into_any_element(),
            };
            return div()
                .flex()
                .flex_col()
                .flex_1()
                .min_h_0()
                .track_focus(&self.files_focus)
                .on_key_down(cx.listener(Self::files_key))
                .child(bar)
                .child(body)
                .when(p.truncated, |d| d.child(foot("This is the beginning of the file, 256 KB. Save it to see all of it.")))
                .into_any_element();
        }

        // Each part of the path goes back there.
        let mut crumbs = div().flex().flex_1().min_w_0().items_center().gap(px(2.)).overflow_hidden();
        let crumb = |id: SharedString, label: String, last: bool| div().id(id).flex_none().px_1().py(px(2.)).rounded_sm().text_color(if last { text() } else { muted() }).hover(|s| s.bg(white(0.08)).text_color(text())).child(label);
        let t = target.clone();
        crumbs = crumbs.child(crumb("crumb-root".into(), "/".into(), f.path == "/").on_click(cx.listener(move |r, _, _, cx| r.load_files(t.clone(), "/".into(), cx))));
        let mut so_far = String::new();
        let parts: Vec<String> = f.path.split('/').filter(|p| !p.is_empty()).map(String::from).collect();
        // A deep path shows where one is, not where it begins.
        let skip = parts.len().saturating_sub(4);
        for (i, part) in parts.iter().enumerate() {
            so_far = join_path(if so_far.is_empty() { "/" } else { &so_far }, part);
            if i < skip {
                continue;
            }
            let (t, dest) = (target.clone(), so_far.clone());
            crumbs = crumbs
                .when(i == skip && skip > 0, |d| d.child(div().flex_none().text_color(faint()).child("… /")))
                .when(i > skip, |d| d.child(div().flex_none().text_color(faint()).child("/")))
                .child(crumb(format!("crumb-{i}").into(), part.clone(), i + 1 == parts.len()).on_click(cx.listener(move |r, _, _, cx| r.load_files(t.clone(), dest.clone(), cx))));
        }
        let (t, path_now) = (target.clone(), f.path.clone());
        let bar = div()
            .flex()
            .flex_none()
            .items_center()
            .gap_1()
            .h(px(34.))
            .pl_2()
            .pr_1()
            .border_b_1()
            .border_color(border())
            .text_xs()
            .child(crumbs)
            .when(slow, |d| d.child(div().flex_none().text_color(muted()).child("Loading…")))
            .when(target.kind != "machine", |d| {
                let t = target.clone();
                d.child(icon_button("files-in", "upload", 12., "Copy files in").on_click(cx.listener(move |r, _, _, cx| r.choose_files_in(t.clone(), cx))))
            })
            .child(icon_button("files-refresh", "refresh", 12., tip_keys("Refresh", "⌘R")).on_click(cx.listener(move |r, _, _, cx| r.load_files(t.clone(), path_now.clone(), cx))));
        let count = f.entries.len();
        let body: AnyElement = if let Some(e) = f.error.clone() {
            let (t, path) = (target.clone(), f.path.clone());
            let said = explain(&e);
            self.trouble("Couldn't open this folder", &said.short, said.details, move |r, cx| r.load_files(t.clone(), path.clone(), cx), cx)
        } else if count == 0 && f.opening.is_some() {
            div().flex().flex_1().items_center().justify_center().text_xs().text_color(muted()).when(slow, |d| d.child("Loading…")).into_any_element()
        } else if count == 0 {
            empty_state("folder", "Empty folder", "There's nothing in it.").into_any_element()
        } else {
            let focused = self.files_focus.is_focused(window);
            let list = uniform_list("files", count, cx.processor(move |t, range: Range<usize>, _, cx| range.filter_map(|i| t.file_row(i, focused, cx)).collect::<Vec<_>>())).size_full().track_scroll(self.file_scroll.clone());
            div()
                .id("files-list")
                .access(|a| a.role(AccessRole::List).label("Files"))
                .relative()
                .flex_1()
                .min_h_0()
                .border_1()
                .border_color(white(0.))
                .track_focus(&self.files_focus)
                .focus_visible(ring)
                .on_key_down(cx.listener(Self::files_key))
                .child(list)
                .child(scroll_bar("files-bar", self.file_scroll.0.borrow().base_handle.clone()))
                .into_any_element()
        };
        let cut = self.files.as_ref().is_some_and(|f| f.truncated);
        let t = target.clone();
        div()
            .id("files-page")
            .flex()
            .flex_col()
            .flex_1()
            .min_h_0()
            .drag_over::<ExternalPaths>(|s, _, _, _| s.bg(Hsla::from(accent()).opacity(0.08)))
            .on_drop(cx.listener(move |r, dropped: &ExternalPaths, _, cx| r.copy_files_in(t.clone(), dropped.paths().to_vec(), cx)))
            .child(bar).child(body).when(cut, |d| d.child(foot("These are the first 5,000 items."))).into_any_element()
    }

    fn file_row(&self, i: usize, focused: bool, cx: &mut Context<Self>) -> Option<AnyElement> {
        let f = self.files.as_ref()?;
        let e = f.entries.get(i)?;
        let (dir, on) = (e.kind == "dir", f.picked == Some(i));
        // Of a machine only files can be saved, and that's offered where they're shown.
        let out = (f.target.kind != "machine" && matches!(e.kind.as_str(), "file" | "dir")).then(|| (f.target.clone(), join_path(&f.path, &e.name)));
        let group = SharedString::from(format!("file-{i}"));
        Some(
            div()
                .id(("file", i))
                .access(|a| a.role(AccessRole::Row).selected(on).help(if dir { "Folder" } else { "" }))
                .group(group.clone())
                .w_full()
                .flex()
                .items_center()
                .gap_2()
                .h(px(TALL))
                .px_3()
                .text_sm()
                .when(on, |d| d.bg(white(if focused { 0.1 } else { 0.05 })))
                .when(!on, |d| d.hover(|s| s.bg(white(0.035))))
                .active(|s| s.bg(white(0.07)))
                .child(icon(if dir { "folder" } else { "note" }, 13.).text_color(if dir { accent() } else { faint() }))
                .child(name(format!("fn-{i}"), &e.name).flex_1().text_color(text()))
                .children(e.target.as_ref().map(|t| div().flex_shrink().min_w_0().truncate().text_xs().text_color(muted()).child(format!("→ {t}"))))
                .when(e.kind == "file", |d| d.child(div().flex_none().text_xs().text_color(muted()).child(data::fmt_bytes(e.size))))
                .children(out.map(|(t, path)| {
                    icon_button(format!("file-out-{i}"), "download", 11., "Save to Downloads").opacity(0.).group_hover(group, |s| s.opacity(1.)).on_click(cx.listener(move |r, _, _, cx| {
                        cx.stop_propagation();
                        r.save_out(t.clone(), path.clone(), cx)
                    }))
                }))
                .on_click(cx.listener(move |t, _, window, cx| {
                    window.focus(&t.files_focus);
                    t.open_entry(i, cx);
                }))
                .into_any_element(),
        )
    }
}
