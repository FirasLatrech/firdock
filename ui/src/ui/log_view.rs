//! The logs of a container: reading, filtering and drawing them.
use super::*;

impl Root {
    /// Streams the selected container's logs; a new selection replaces the stream.
    pub(super) fn sync_logs(&mut self, cx: &mut Context<Self>) {
        let want = self.selected.clone().filter(|_| self.engine == Engine::Running);
        if self.log_stream.as_ref().map(|(id, _)| id) == want.as_ref() {
            return;
        }
        self.stop_logs();
        let Some(id) = want else { return };
        let stop = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
        self.log_stream = Some((id.clone(), stop.clone()));
        let (tx, mut rx) = unbounded();
        let socket = data::docker_socket();
        std::thread::spawn(move || logs::stream(socket, id, stop, tx));
        cx.spawn(async move |this, cx| {
            while let Some(batch) = rx.next().await {
                if this.update(cx, |t, cx| t.push_logs(batch, cx)).is_err() {
                    return;
                }
            }
        })
        .detach();
    }

    pub(super) fn stop_logs(&mut self) {
        if let Some((_, stop)) = self.log_stream.take() {
            stop.store(true, std::sync::atomic::Ordering::SeqCst);
        }
        self.logs.clear();
        self.log_shown.clear();
        self.log_unseen = 0;
        self.log_list.reset(0);
    }

    pub(super) fn passes(&self, l: &logs::Line, filter: &str) -> bool {
        let level = match self.log_level {
            LevelFilter::All => true,
            LevelFilter::Warnings => matches!(l.level, Level::Warn | Level::Error),
            LevelFilter::Errors => l.level == Level::Error,
        };
        level && (filter.is_empty() || l.lower.contains(filter))
    }

    pub(super) fn push_logs(&mut self, batch: Vec<logs::Line>, cx: &mut Context<Self>) {
        let following = self.log_list.is_following();
        let start = self.logs.len();
        self.logs.extend(batch);
        if self.logs.len() > logs::KEEP {
            self.logs.drain(..logs::DROP);
            self.refilter_logs();
            cx.notify();
            return;
        }
        let filter = self.log_filter.to_lowercase();
        let before = self.log_shown.len();
        let new: Vec<usize> = (start..self.logs.len()).filter(|&i| self.passes(&self.logs[i], &filter)).collect();
        self.log_shown.extend(new);
        let added = self.log_shown.len() - before;
        if added > 0 {
            self.log_list.splice(before..before, added);
            if !following {
                self.log_unseen += added;
            }
            cx.notify();
        }
    }

    /// Rebuilds the visible lines after a filter changes, and follows the end again.
    pub(super) fn refilter_logs(&mut self) {
        let filter = self.log_filter.to_lowercase();
        self.log_shown = (0..self.logs.len()).filter(|&i| self.passes(&self.logs[i], &filter)).collect();
        self.log_list.reset(self.log_shown.len());
        self.log_unseen = 0;
    }

    pub(super) fn render_logs(&mut self, cx: &mut Context<Self>) -> AnyElement {
        self.sync_logs(cx);
        let focus = self.filter_input.read(cx).focus.clone();
        let following = self.log_list.is_following();
        if following {
            self.log_unseen = 0;
        }
        let (shown, total) = (self.log_shown.len(), self.logs.len());
        let chip = |id: &'static str, label: &'static str, on: bool| {
            div()
                .id(id)
                .flex()
                .items_center()
                .px_2()
                .h(px(22.))
                .rounded_md()
                .text_xs()
                .when(on, |d| d.bg(white(0.1)).text_color(text()))
                .when(!on, |d| d.text_color(muted()).hover(|s| s.bg(white(0.05)).text_color(text())))
                .child(label)
        };
        let level = self.log_level;
        let levels = div()
            .flex()
            .flex_none()
            .p(px(2.))
            .gap(px(2.))
            .rounded_lg()
            .bg(white(0.04))
            .children([(LevelFilter::All, "lv-all", "All"), (LevelFilter::Warnings, "lv-warn", "Warnings"), (LevelFilter::Errors, "lv-err", "Errors")].map(|(lv, id, label)| {
                chip(id, label, level == lv).tooltip(tip(format!("Show {}", label.to_lowercase()))).on_click(cx.listener(move |t, _, _, cx| {
                    cx.stop_propagation();
                    if t.log_level != lv {
                        t.log_level = lv;
                        t.refilter_logs();
                        cx.notify();
                    }
                }))
            }));
        let toolbar = div()
            .id("log-toolbar")
            .flex()
            .flex_none()
            .items_center()
            .gap_2()
            .h(px(38.))
            .pl_3()
            .pr_2()
            .border_b_1()
            .border_color(border())
            .text_xs()
            .child(icon("search", 12.).text_color(faint()))
            .child(div().flex_1().min_w_0().child(self.filter_input.clone()))
            .child(levels)
            .child(chip("wrap", "Wrap", self.log_wrap).tooltip(tip("Wrap long lines")).on_click(cx.listener(|t, _, _, cx| {
                cx.stop_propagation();
                t.log_wrap = !t.log_wrap;
                t.log_list.reset(t.log_shown.len());
                cx.notify();
            })))
            .child(chip("time", "Time", self.log_time).tooltip(tip("Show the time of each line")).on_click(cx.listener(|t, _, _, cx| {
                cx.stop_propagation();
                t.log_time = !t.log_time;
                t.log_list.reset(t.log_shown.len());
                cx.notify();
            })))
            .child(div().flex_none().w(px(70.)).text_right().text_color(faint()).child(if shown == total { format!("{total} lines") } else { format!("{shown} of {total}") }))
            .child(icon_button("log-copy", "copy", 13., "Copy all lines").on_click(cx.listener(|t, _, _, cx| {
                cx.stop_propagation();
                let all: Vec<&str> = t.log_shown.iter().filter_map(|&i| t.logs.get(i)).map(|l| l.text.as_ref()).collect();
                let n = all.len();
                t.copy(all.join("\n"), cx);
                t.show_info(format!("Copied {n} lines"), cx);
            })))
            .child(icon_button("log-clear", "delete", 13., "Clear logs").on_click(cx.listener(|t, _, _, cx| {
                cx.stop_propagation();
                t.logs.clear();
                t.log_shown.clear();
                t.log_unseen = 0;
                t.log_list.reset(0);
                cx.notify();
            })))
            .on_click(cx.listener(move |_, _, window, _| window.focus(&focus)));
        let body: AnyElement = if shown == 0 {
            let msg = if self.log_stream.is_none() || total > 0 { "No lines match" } else { "No logs yet" };
            div().flex().flex_1().items_center().justify_center().text_xs().text_color(faint()).child(msg).into_any_element()
        } else {
            list(self.log_list.clone(), cx.processor(|t, ix, _, cx| t.render_log_row(ix, cx)))
                .flex_1()
                .py_1()
                .font_family(MONO)
                .text_size(px(11.5))
                .into_any_element()
        };
        let unseen = self.log_unseen;
        div()
            .relative()
            .flex()
            .flex_col()
            .flex_1()
            .min_h_0()
            .child(toolbar)
            .child(body)
            .when(!following && shown > 0, |d| {
                d.child(
                    div().absolute().bottom_4().left_0().right_0().flex().justify_center().child(
                        div()
                            .id("jump")
                            .flex()
                            .items_center()
                            .gap_2()
                            .px_3()
                            .h(px(28.))
                            .rounded_full()
                            .bg(card())
                            .border_1()
                            .border_color(white(0.12))
                            .shadow_lg()
                            .text_xs()
                            .text_color(text())
                            .hover(|s| s.bg(rgb(0x26262e)))
                            .child(icon("chevron_down", 12.).text_color(accent()))
                            .child(if unseen > 0 { format!("{unseen} new · Jump to latest") } else { "Jump to latest".to_string() })
                            .on_click(cx.listener(|t, _, _, cx| {
                                t.log_list.scroll_to_end();
                                t.log_unseen = 0;
                                cx.notify();
                            })),
                    ),
                )
            })
            .into_any_element()
    }

    pub(super) fn render_log_row(&mut self, ix: usize, cx: &mut Context<Self>) -> AnyElement {
        let Some(line) = self.log_shown.get(ix).and_then(|&i| self.logs.get(i)).cloned() else {
            return div().into_any_element();
        };
        let (tag, tag_color, text_color) = match line.level {
            Level::Error => (Some("ERR"), red(), rgb(0xf4b3b5)),
            Level::Warn => (Some("WARN"), rgb(0xf5c66d), rgb(0xf3dca8)),
            Level::Info => (Some("INFO"), rgb(0x7fb4e6), rgb(0xc8c8d0)),
            Level::Debug => (Some("DBG"), faint(), muted()),
            Level::Plain => (None, faint(), rgb(0xc8c8d0)),
        };
        // Matches of the filter, highlighted. Byte ranges only line up when lowercasing kept the lengths.
        let filter = self.log_filter.to_lowercase();
        let mut marks = Vec::new();
        if !filter.is_empty() && line.lower.len() == line.text.len() {
            let mut from = 0;
            while let Some(i) = line.lower[from..].find(&filter) {
                let start = from + i;
                marks.push((start..start + filter.len(), HighlightStyle { background_color: Some(Hsla::from(accent()).opacity(0.38)), color: Some(hsla(0., 0., 1., 1.)), ..Default::default() }));
                from = start + filter.len();
            }
        }
        let content = StyledText::new(line.text.clone()).with_highlights(marks);
        let copy = line.text.to_string();
        // List rows don't inherit the list's text style, so each row sets the log font itself.
        div()
            .id(("log", ix))
            .font_family(MONO)
            .text_size(px(11.5))
            .line_height(px(17.))
            .flex()
            .items_start()
            .gap_2()
            .pl_3()
            .pr_3()
            .py(px(1.5))
            .border_l_2()
            .border_color(if line.stderr && line.level == Level::Plain { Hsla::from(red()).opacity(0.5) } else { hsla(0., 0., 0., 0.) })
            .hover(|s| s.bg(white(0.035)))
            .cursor_pointer()
            .when(self.log_time, |d| d.child(div().flex_none().w(px(56.)).text_color(faint()).child(line.time.clone())))
            .child(
                div()
                    .flex_none()
                    .w(px(36.))
                    .pt(px(1.))
                    .children(tag.map(|t| div().text_size(px(9.5)).font_weight(FontWeight::SEMIBOLD).text_color(tag_color).child(t))),
            )
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .text_color(text_color)
                    .when(!self.log_wrap, |d| d.whitespace_nowrap().overflow_hidden().text_ellipsis())
                    .child(content),
            )
            .on_click(cx.listener(move |t, _, _, cx| {
                t.copy(copy.clone(), cx);
                t.show_info("Line copied".into(), cx);
            }))
            .into_any_element()
    }
}
