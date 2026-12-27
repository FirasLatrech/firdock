//! The logs of several containers as one, in the order they were written, each service in a color of its own.
use super::*;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;

/// Colors that can be told apart and read on the window's background.
const COLORS: [u32; 8] = [0x7fb4e6, 0x8fd18a, 0xf5c66d, 0xc79bf2, 0x6fd0d6, 0xf29ac0, 0xe8a07a, 0xb9c77a];

pub(super) fn service_color(i: usize) -> Rgba {
    rgb(COLORS[i % COLORS.len()])
}

struct Source {
    container: String,
    /// What's written before each line, like "db".
    label: SharedString,
    color: Rgba,
    stop: Arc<AtomicBool>,
    /// The container stopped. Its logs go on from `last` once it runs again.
    ended: bool,
    last: Option<i128>,
}

/// A container whose logs are wanted.
pub(super) struct Wanted {
    pub container: String,
    pub label: String,
    pub color: Rgba,
    pub running: bool,
}

struct Entry {
    source: usize,
    line: logs::Line,
}

pub(super) struct MergedLogs {
    /// Never shrinks while the page is open, so that lines of a container that's gone keep their name.
    sources: Vec<Source>,
    hidden: HashSet<SharedString>,
    lines: Vec<Entry>,
    shown: Vec<usize>,
    list: ListState,
    filter: Entity<TextInput>,
    wrap: bool,
    time: bool,
}

impl Drop for MergedLogs {
    fn drop(&mut self) {
        self.sources.iter().for_each(|s| s.stop.store(true, Ordering::SeqCst));
    }
}

impl MergedLogs {
    pub fn new(cx: &mut Context<Self>) -> Self {
        let filter = cx.new(|cx| TextInput::new("Filter logs", cx));
        cx.observe(&filter, |t, _, cx| {
            t.show_all_that_pass(&t.needle(cx));
            cx.notify();
        })
        .detach();
        MergedLogs { sources: Vec::new(), hidden: HashSet::new(), lines: Vec::new(), shown: Vec::new(), list: ListState::new(0, ListAlignment::Bottom, px(600.)).glide(), filter, wrap: true, time: false }
    }

    /// Follows these containers. Those that are followed already go on.
    pub fn follow(&mut self, wanted: &[Wanted], cx: &mut Context<Self>) {
        for s in self.sources.iter().filter(|s| !wanted.iter().any(|w| w.container == s.container)) {
            s.stop.store(true, Ordering::SeqCst);
        }
        for w in wanted {
            match self.sources.iter().position(|s| s.container == w.container) {
                Some(i) if self.sources[i].ended && w.running => self.stream(i, cx),
                Some(_) => {}
                None => {
                    self.sources.push(Source { container: w.container.clone(), label: w.label.clone().into(), color: w.color, stop: Default::default(), ended: false, last: None });
                    self.stream(self.sources.len() - 1, cx);
                }
            }
        }
    }

    fn stream(&mut self, source: usize, cx: &mut Context<Self>) {
        let s = &mut self.sources[source];
        s.ended = false;
        let (tx, mut rx) = unbounded();
        let (socket, id, stop, mut last) = (data::docker_socket(), s.container.clone(), s.stop.clone(), s.last);
        std::thread::spawn(move || logs::stream_once(&socket, &id, &stop, &tx, &mut last));
        cx.spawn(async move |this, cx| {
            while let Some(batch) = rx.next().await {
                if this.update(cx, |t, cx| t.push(source, batch, cx)).is_err() {
                    return;
                }
            }
            let _ = this.update(cx, |t, _| t.sources[source].ended = true);
        })
        .detach();
    }

    fn passes(&self, e: &Entry, filter: &str) -> bool {
        !self.hidden.contains(&self.sources[e.source].label) && (filter.is_empty() || e.line.lower.contains(filter))
    }

    fn needle(&self, cx: &App) -> String {
        self.filter.read(cx).value.trim().to_lowercase()
    }

    fn push(&mut self, source: usize, batch: Vec<logs::Line>, cx: &mut Context<Self>) {
        let start = self.lines.len();
        self.sources[source].last = batch.last().map(|l| l.at).filter(|at| *at > 0).or(self.sources[source].last);
        let late = self.lines.last().is_some_and(|l| batch.first().is_some_and(|b| b.at < l.line.at));
        self.lines.extend(batch.into_iter().map(|line| Entry { source, line }));
        if late || self.lines.len() > logs::KEEP {
            // Each container's own lines are in order already, so this is mostly a merge.
            self.lines.sort_by_key(|e| e.line.at);
            let extra = self.lines.len().saturating_sub(logs::KEEP);
            if extra > 0 {
                self.lines.drain(..(extra + logs::DROP).min(self.lines.len()));
            }
            self.show_all_that_pass(&self.needle(cx));
            return cx.notify();
        }
        let filter = self.needle(cx);
        let new: Vec<usize> = (start..self.lines.len()).filter(|&i| self.passes(&self.lines[i], &filter)).collect();
        if !new.is_empty() {
            let before = self.shown.len();
            self.list.splice(before..before, new.len());
            self.shown.extend(new);
            cx.notify();
        }
    }

    fn show_all_that_pass(&mut self, filter: &str) {
        self.shown = (0..self.lines.len()).filter(|&i| self.passes(&self.lines[i], filter)).collect();
        self.list.reset(self.shown.len());
    }

    fn toggle(&mut self, label: SharedString, cx: &mut Context<Self>) {
        if !self.hidden.remove(&label) {
            self.hidden.insert(label);
        }
        self.show_all_that_pass(&self.needle(cx));
        cx.notify();
    }

    fn row(&mut self, ix: usize, cx: &mut Context<Self>) -> AnyElement {
        let Some(e) = self.shown.get(ix).and_then(|&i| self.lines.get(i)) else { return div().into_any_element() };
        let s = &self.sources[e.source];
        let (label, color, line) = (s.label.clone(), s.color, e.line.clone());
        let filter = self.needle(cx);
        let mut marks = Vec::new();
        // Lowercasing can change how long a line is, and then the places wouldn't fit.
        if !filter.is_empty() && line.lower.len() == line.text.len() {
            marks.extend(line.lower.match_indices(&filter).map(|(i, m)| (i..i + m.len(), HighlightStyle { background_color: Some(Hsla::from(accent()).opacity(0.38)), color: Some(hsla(0., 0., 1., 1.)), ..Default::default() })));
        }
        let words = match line.level {
            Level::Error => rgb(0xf4b3b5),
            Level::Warn => rgb(0xf3dca8),
            _ => rgb(0xc8c8d0),
        };
        let copy = line.text.to_string();
        div()
            .id(("merged", ix))
            .font_family(MONO)
            .text_size(px(11.5))
            .line_height(px(17.))
            .flex()
            .items_start()
            .gap_2()
            .pl_3()
            .pr_3()
            .py(px(1.5))
            .hover(|s| s.bg(white(0.035)))
            .when(self.time, |d| d.child(div().flex_none().w(px(56.)).text_color(muted()).child(line.time.clone())))
            .child(div().flex_none().w(px(84.)).truncate().text_color(color).child(label))
            .child(div().flex_1().min_w_0().text_color(words).when(!self.wrap, |d| d.whitespace_nowrap().overflow_hidden().text_ellipsis()).child(StyledText::new(line.text.clone()).with_highlights(marks)))
            .on_click(move |_, _, cx| cx.write_to_clipboard(ClipboardItem::new_string(copy.clone())))
            .tooltip(tip("Click to copy the line"))
            .into_any_element()
    }
}

impl Render for MergedLogs {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let focus = self.filter.read(cx).focus.clone();
        let chip = |id: SharedString, on: bool| {
            div().id(id).flex().flex_none().items_center().gap(px(6.)).h(px(22.)).px_2().rounded_md().text_xs().cursor_pointer().when(on, |d| d.bg(white(0.08)).text_color(text())).when(!on, |d| d.text_color(muted()).hover(|s| s.bg(white(0.05))))
        };
        // Several containers of one service share its label.
        let mut labels: Vec<(SharedString, Rgba)> = Vec::new();
        for s in &self.sources {
            if !labels.iter().any(|(l, _)| *l == s.label) {
                labels.push((s.label.clone(), s.color));
            }
        }
        labels.sort_by(|a, b| a.0.cmp(&b.0));
        let toolbar = div()
            .id("merged-toolbar")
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
            .child(div().flex().flex_1().min_w(px(60.)).h(px(24.)).child(self.filter.clone()))
            .on_click(move |_, window, _| window.focus(&focus))
            .child(chip("merged-wrap".into(), self.wrap).child("Wrap").on_click(cx.listener(|t, _, _, cx| {
                cx.stop_propagation();
                t.wrap = !t.wrap;
                t.list.reset(t.shown.len());
                cx.notify();
            })))
            .child(chip("merged-time".into(), self.time).child("Time").on_click(cx.listener(|t, _, _, cx| {
                cx.stop_propagation();
                t.time = !t.time;
                t.list.reset(t.shown.len());
                cx.notify();
            })))
            .child(icon_button("merged-copy", "copy", 13., "Copy all lines").on_click(cx.listener(|t, _, _, cx| {
                cx.stop_propagation();
                let all: Vec<String> = t.shown.iter().filter_map(|&i| t.lines.get(i)).map(|e| format!("{} | {}", t.sources[e.source].label, e.line.text)).collect();
                cx.write_to_clipboard(ClipboardItem::new_string(all.join("\n")));
            })));
        let services = div().id("merged-services").flex().flex_none().flex_wrap().gap_1().px_2().py(px(6.)).border_b_1().border_color(border()).children(labels.into_iter().map(|(label, color)| {
            let on = !self.hidden.contains(&label);
            let key = label.clone();
            chip(format!("merged-{label}").into(), on)
                .child(div().flex_none().size(px(7.)).rounded_full().bg(color).when(!on, |d| d.opacity(0.35)))
                .child(label.clone())
                .tooltip(tip(if on { format!("Hide {label}") } else { format!("Show {label}") }))
                .on_click(cx.listener(move |t, _, _, cx| t.toggle(key.clone(), cx)))
        }));
        let following = self.list.is_following();
        let body: AnyElement = if self.shown.is_empty() {
            let words = if self.lines.is_empty() { "No logs yet" } else { "No lines match" };
            div().flex().flex_1().items_center().justify_center().text_xs().text_color(muted()).child(words).into_any_element()
        } else {
            list(self.list.clone(), cx.processor(|t, ix, _, cx| t.row(ix, cx))).flex_1().py_1().into_any_element()
        };
        div().relative().flex().flex_col().flex_1().min_h_0().min_w_0().size_full().child(toolbar).when(self.sources.len() > 1, |d| d.child(services)).child(body).when(!following && !self.shown.is_empty(), |d| {
            d.child(
                div().absolute().bottom_4().left_0().right_0().flex().justify_center().child(
                    div()
                        .id("merged-jump")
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
                        .cursor_pointer()
                        .hover(|s| s.bg(rgb(0x26262e)))
                        .child(icon("chevron_down", 12.).text_color(accent()))
                        .child("Jump to latest")
                        .on_click(cx.listener(|t, _, _, cx| {
                            t.list.scroll_to_end();
                            cx.notify();
                        })),
                ),
            )
        })
    }
}
