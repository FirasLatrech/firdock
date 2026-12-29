//! The log of a container, or of all of a Compose project: the stream, the bar above it and the lines.
use super::*;
use crate::lines::Lines;
use crate::logs::{self, From, Last, News, Stream};
use crate::menu::Item;
use crate::pane::{Gutter, Keep, Pane, Top};
use futures::channel::mpsc::UnboundedSender;

/// How many lines come first. Scrolling up to them asks for ten times as many, up to the most that are kept.
const TAIL: usize = 2_000;
const MOST: usize = 200_000;
/// While it only follows, a log that never stops needn't grow that far.
const FOLLOWED: usize = 50_000;
const MOST_BYTES: usize = 64_000_000;
/// For the containers of a project, on a dark background.
const NAME_COLORS: [u32; 8] = [0x7fb4e6, 0xf5c66d, 0x8fd18a, 0xd6a8ff, 0x6fd0d6, 0xf2a07a, 0xe59ac0, 0xb8c46a];

struct Source {
    id: String,
    name: SharedString,
    running: bool,
    stream: Option<Stream>,
    /// Where its stream ended. None while it's open.
    last: Option<Last>,
    refused: Option<String>,
    caught_up: bool,
}

pub(super) enum LogEvent {
    Info(String),
    Error(String),
    /// Something to read in full, and copy.
    Details(String, String),
}
impl EventEmitter<LogEvent> for LogView {}

pub(super) struct LogView {
    pub(super) pane: Entity<Pane>,
    pub(super) filter: Entity<TextInput>,
    keep: Keep,
    sources: Vec<Source>,
    tail: usize,
    /// Which opening the news belong to. Older ones are late.
    round: u64,
    tx: Option<UnboundedSender<(u8, News)>>,
    /// The first lines, until every container's have come and they can be put in order.
    first: Option<Vec<Lines>>,
    /// The first line there was before earlier ones were asked for, to go on reading there.
    reading: Option<(i64, String)>,
    slow: bool,
    paused: bool,
}

impl LogView {
    pub(super) fn new(cx: &mut Context<Self>) -> Self {
        let pane = cx.new(|cx| Pane::new(Gutter::Log, cx));
        let filter = cx.new(|cx| TextInput::search("Filter logs", cx));
        cx.observe(&pane, |_, _, cx| cx.notify()).detach();
        cx.subscribe(&pane, |t, _, _: &Top, cx| t.earlier(cx)).detach();
        cx.observe(&filter, |t, e, cx| {
            let text = e.read(cx).value.clone();
            t.pane.update(cx, |p, cx| p.filter(&text, t.keep, cx));
        })
        .detach();
        let this = cx.weak_entity();
        pane.update(cx, |p, _| p.extra_items(move |pane, line, _, _| extra_items(&this, pane, line)));
        LogView { pane, filter, keep: Keep::All, sources: Vec::new(), tail: TAIL, round: 0, tx: None, first: None, reading: None, slow: false, paused: false }
    }

    /// How the lines were shown last time.
    pub(super) fn recall(&mut self, m: &Memory, cx: &mut Context<Self>) {
        self.pane.update(cx, |p, cx| {
            p.set_wrap(m.wrap.unwrap_or(true), cx);
            p.set_clock(m.times, cx);
        });
    }

    /// Shows the log of these containers: ID, name, and whether it runs. Does nothing if it's what it shows.
    pub(super) fn show(&mut self, of: &[(String, SharedString, bool)], cx: &mut Context<Self>) {
        self.paused = false;
        if !self.is_of(of) {
            self.sources = of.iter().map(|(id, name, running)| Source { id: id.clone(), name: name.clone(), running: *running, stream: None, last: None, refused: None, caught_up: false }).collect();
            self.tail = TAIL;
            self.reading = None;
            let names = if of.len() > 1 { of.iter().enumerate().map(|(i, o)| (o.1.clone(), NAME_COLORS[i % NAME_COLORS.len()])).collect() } else { Vec::new() };
            self.pane.update(cx, |p, cx| {
                p.set_names(names);
                p.show(Lines::default(), true, cx);
            });
            self.filter.update(cx, |f, cx| if !f.value.is_empty() { f.clear(cx) });
            return self.open(cx);
        }
        for (i, o) in of.iter().enumerate() {
            let s = &mut self.sources[i];
            s.running = o.2;
            // It runs again, or the log is looked at again.
            if let Some(last) = s.last.filter(|_| s.stream.is_none() && (o.2 || !s.caught_up)) {
                self.resume(i, last);
            }
        }
    }

    pub(super) fn is_of(&self, of: &[(String, SharedString, bool)]) -> bool {
        self.sources.len() == of.len() && self.sources.iter().zip(of).all(|(s, o)| s.id == o.0)
    }

    /// The view is hidden or Docker is asleep. Keep the lines but don't reconnect or fetch more.
    pub(super) fn pause(&mut self) {
        self.paused = true;
        for s in self.sources.iter_mut().filter(|s| s.stream.is_some()) {
            s.stream = None;
            s.caught_up = false;
        }
    }

    pub(super) fn close(&mut self, cx: &mut Context<Self>) {
        if !self.sources.is_empty() {
            self.sources.clear();
            self.tx = None;
            self.pane.update(cx, |p, cx| p.show(Lines::default(), true, cx));
        }
    }

    fn open(&mut self, cx: &mut Context<Self>) {
        self.round += 1;
        let round = self.round;
        let (tx, mut rx) = unbounded();
        self.first = Some(Vec::new());
        self.slow = false;
        for (i, s) in self.sources.iter_mut().enumerate() {
            (s.last, s.refused, s.caught_up) = (None, None, false);
            s.stream = Some(logs::open(data::docker_socket(), &s.id, i as u8, From::Tail(self.tail), tx.clone()));
        }
        self.tx = Some(tx);
        cx.spawn(async move |this, cx| {
            while let Some((source, news)) = rx.next().await {
                if !this.update(cx, |t, cx| t.round == round && { t.news(source as usize, news, cx); true }).unwrap_or(false) {
                    return;
                }
            }
        })
        .detach();
        // Only a wait that's noticed says "Loading".
        cx.spawn(async move |this, cx| {
            cx.background_executor().timer(Duration::from_millis(300)).await;
            let _ = this.update(cx, |t, cx| {
                if t.round == round && t.first.is_some() {
                    t.slow = true;
                    cx.notify();
                }
            });
        })
        .detach();
    }

    fn resume(&mut self, i: usize, last: Last) {
        let Some(tx) = self.tx.clone() else { return };
        let s = &mut self.sources[i];
        s.last = None;
        s.stream = Some(logs::open(data::docker_socket(), &s.id, i as u8, From::Last(last), tx));
    }

    fn news(&mut self, source: usize, news: News, cx: &mut Context<Self>) {
        let Some(s) = self.sources.get_mut(source) else { return };
        match news {
            News::Lines(l) => match self.first.as_mut() {
                Some(first) => first.push(l),
                None => {
                    let keep = if self.pane.read(cx).is_following() { FOLLOWED.max(self.tail) } else { MOST };
                    self.pane.update(cx, |p, cx| p.append(&l, keep, MOST_BYTES, cx));
                }
            },
            News::CaughtUp => s.caught_up = true,
            News::Refused(why) => {
                (s.refused, s.stream, s.caught_up) = (Some(why), None, true);
                cx.notify();
            }
            News::Ended(last) => {
                s.stream = None;
                // It runs, but the line to Docker is gone. A moment later there may be a new one.
                let again = s.running && s.caught_up;
                if !again {
                    s.last = Some(last);
                } else {
                    let round = self.round;
                    cx.spawn(async move |this, cx| {
                        cx.background_executor().timer(Duration::from_secs(1)).await;
                        let _ = this.update(cx, |t, _| {
                            if t.round == round {
                                let Some(s) = t.sources.get_mut(source) else { return };
                                if !t.paused && s.running {
                                    t.resume(source, last);
                                } else {
                                    s.last = Some(last);
                                }
                            }
                        });
                    })
                    .detach();
                }
            }
        }
        if self.first.is_some() && self.sources.iter().all(|s| s.caught_up) {
            self.first_lines(cx);
        }
    }

    /// Puts the first lines of all containers in the order they were written in.
    fn first_lines(&mut self, cx: &mut Context<Self>) {
        let mut parts = self.first.take().unwrap_or_default();
        let all = if parts.len() == 1 {
            parts.remove(0)
        } else {
            let mut order: Vec<(i64, usize, usize)> = parts.iter().enumerate().flat_map(|(p, l)| (0..l.len()).map(move |i| (l.line(i).about.nanos, p, i))).collect();
            if self.sources.len() > 1 {
                order.sort_by_key(|o| o.0);
            }
            let mut all = Lines::default();
            for (_, p, i) in order {
                let l = parts[p].line(i);
                all.push(l.text, l.spans, l.about);
            }
            all
        };
        let place = self.reading.take().and_then(|(nanos, text)| (0..all.len()).find(|i| all.line(*i).about.nanos == nanos && all.line(*i).text == text));
        self.pane.update(cx, |p, cx| {
            p.show(all, true, cx);
            if let Some(line) = place {
                p.keep_place(line, cx);
            }
        });
        cx.notify();
    }

    /// The first line is in view: asks for the ones before it, if there are any.
    fn earlier(&mut self, cx: &mut Context<Self>) {
        if self.paused {
            return;
        }
        let lines = self.pane.read(cx).lines();
        if self.first.is_some() || self.tail >= MOST || lines.dropped == 0 && lines.len() < self.tail * self.sources.len() / 2 || lines.len() == 0 {
            return;
        }
        let l = lines.line(0);
        self.reading = Some((l.about.nanos, l.text.to_string()));
        self.tail = (self.tail * 10).min(MOST);
        self.open(cx);
        cx.notify();
    }

    fn set_keep(&mut self, keep: Keep, cx: &mut Context<Self>) {
        self.keep = keep;
        let text = self.filter.read(cx).value.clone();
        self.pane.update(cx, |p, cx| p.filter(&text, keep, cx));
        cx.notify();
    }

    pub(super) fn jump(&mut self, back: bool, cx: &mut Context<Self>) {
        if !self.pane.update(cx, |p, cx| p.jump(back, cx)) {
            cx.emit(LogEvent::Info("There are no errors in these lines".into()));
        }
    }

    pub(super) fn toggle_wrap(&mut self, cx: &mut Context<Self>) {
        self.pane.update(cx, |p, cx| p.set_wrap(!p.wraps(), cx));
    }

    pub(super) fn toggle_clock(&mut self, cx: &mut Context<Self>) {
        self.pane.update(cx, |p, cx| p.set_clock(!p.has_clock(), cx));
    }

    pub(super) fn follow(&mut self, cx: &mut Context<Self>) {
        self.pane.update(cx, |p, cx| p.follow(cx));
    }

    pub(super) fn clear(&mut self, cx: &mut Context<Self>) {
        self.pane.update(cx, |p, cx| p.show(Lines::default(), true, cx));
    }

    fn copy_all(&mut self, cx: &mut Context<Self>) {
        let (text, n) = self.pane.read_with(cx, |p, _| (p.all_text(), p.count()));
        cx.write_to_clipboard(ClipboardItem::new_string(text));
        cx.emit(LogEvent::Info(format!("Copied {}", lines_of(n))));
    }

    /// The whole log, not only the lines that are here.
    fn save(&mut self, cx: &mut Context<Self>) {
        let [s] = &self.sources[..] else { return };
        let (id, name) = (s.id.clone(), s.name.to_string());
        let file = crate::mac::choose_new(&format!("{name}.log"), cx);
        cx.spawn(async move |this, cx| {
            let Some(file) = file.await else { return };
            let to = file.clone();
            let r = cx.background_spawn(async move { logs::save(&data::docker_socket(), &id, &to) }).await;
            let _ = this.update(cx, |_, cx| {
                cx.emit(match r {
                    Ok(n) => LogEvent::Info(format!("Saved {} to {}", data::fmt_bytes(n), file.file_name().unwrap_or_default().to_string_lossy())),
                    Err(e) => LogEvent::Error(e),
                })
            });
        })
        .detach();
    }

    /// Everything that can be done with the log, for the button at the end of the bar.
    fn items(&self, cx: &mut Context<Self>) -> Vec<Item> {
        let (some, errors, wrap, clock) = self.pane.read_with(cx, |p, _| (p.count() > 0, p.lines().errors > 0, p.wraps(), p.has_clock()));
        let keep = |label: &'static str, k: Keep, cx: &mut Context<Self>| Item::new(label).checked(self.keep == k).on_click(cx.listener(move |t, _, _, cx| t.set_keep(k, cx)));
        vec![
            keep("All lines", Keep::All, cx),
            keep("Warnings and errors", Keep::Warnings, cx),
            keep("Only errors", Keep::Errors, cx),
            Item::separator(),
            Item::new("Wrap long lines").checked(wrap).keys_of(commands::ToggleWrap).on_click(cx.listener(|t, _, _, cx| t.toggle_wrap(cx))),
            Item::new("Show the time").checked(clock).keys_of(commands::ToggleTimes).on_click(cx.listener(|t, _, _, cx| t.toggle_clock(cx))),
            Item::separator(),
            Item::new("Previous error").keys_of(commands::PreviousError).enabled(errors).on_click(cx.listener(|t, _, _, cx| t.jump(true, cx))),
            Item::new("Next error").keys_of(commands::NextError).enabled(errors).on_click(cx.listener(|t, _, _, cx| t.jump(false, cx))),
            Item::separator(),
            Item::new("Copy these lines").icon("copy").on_click(cx.listener(|t, _, _, cx| t.copy_all(cx))).enabled(some),
            Item::new("Save the whole log…").icon("download").on_click(cx.listener(|t, _, _, cx| t.save(cx))).enabled(self.sources.len() == 1),
            Item::new("Clear").icon("delete").on_click(cx.listener(|t, _, _, cx| t.clear(cx))).enabled(some),
        ]
    }

    fn render_bar(&self, width: f32, cx: &mut Context<Self>) -> impl IntoElement {
        let p = self.pane.read(cx);
        let (shown, total, errors) = (p.count(), p.lines().len(), p.lines().errors);
        let (wrap, clock) = (p.wraps(), p.has_clock());
        let (wide, medium) = (width >= 620., width >= 400.);
        let focus = self.filter.read(cx).focus.clone();
        let this = cx.entity();
        let level = self.keep;
        let segments = [(Keep::All, "All"), (Keep::Warnings, "Warnings"), (Keep::Errors, "Errors")];
        div()
            .id("log-bar")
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
            .child(div().flex_1().min_w(px(60.)).child(self.filter.clone()))
            .when(medium, |d| {
                d.child(div().flex().flex_none().p(px(2.)).gap(px(2.)).rounded_lg().bg(white(0.04)).children(segments.into_iter().map(|(k, label)| {
                    let alarm = k == Keep::Errors && errors > 0 && level != k;
                    let many = (k == Keep::Errors && errors > 0).then(|| div().ml(px(4.)).child(data::fmt_count(errors)));
                    chip(("level", k as usize), label, level == k).access(|a| a.role(AccessRole::Radio).selected(level == k)).children(many).when(alarm, |d| d.text_color(red())).on_click(cx.listener(move |t, _, _, cx| t.set_keep(k, cx)))
                })))
            })
            .when(errors > 0, |d| {
                d.child(
                    div()
                        .flex()
                        .flex_none()
                        .child(icon_button("error-up", "chevron_up", 12., tip_keys("Previous error", "⌥⌘↑")).on_click(cx.listener(|t, _, _, cx| t.jump(true, cx))))
                        .child(icon_button("error-down", "chevron_down", 12., tip_keys("Next error", "⌥⌘↓")).on_click(cx.listener(|t, _, _, cx| t.jump(false, cx)))),
                )
            })
            .when(wide, |d| {
                d.child(chip("wrap", "Wrap", wrap).tooltip(tip("Wrap long lines")).on_click(cx.listener(|t, _, _, cx| t.toggle_wrap(cx))))
                    .child(chip("time", "Time", clock).tooltip(tip("Show the time of each line")).on_click(cx.listener(|t, _, _, cx| t.toggle_clock(cx))))
            })
            .when(width >= 500., |d| {
                let (many, unit) = if shown == total { (data::fmt_count(total), if total == 1 { "line".to_string() } else { "lines".to_string() }) } else { (data::fmt_count(shown), format!("of {}", data::fmt_count(total))) };
                d.child(div().flex().flex_none().justify_end().gap(px(3.)).min_w(px(58.)).text_color(muted()).child(many).child(unit))
            })
            .child(crate::menu::button(icon_button("log-more", "more", 14., "More"), move |_, cx| this.update(cx, |t, cx| t.items(cx))))
            .on_click(move |_, window, _| window.focus(&focus))
    }
}

/// "1 line", "12,345 lines".
fn lines_of(n: usize) -> String {
    format!("{} line{}", data::fmt_count(n), if n == 1 { "" } else { "s" })
}

fn extra_items(this: &WeakEntity<LogView>, pane: &Pane, line: usize) -> Vec<Item> {
    let mut items = Vec::new();
    let word = pane.selection().filter(|w| !w.contains('\n') && !w.trim().is_empty() && w.len() <= 60);
    if let Some(word) = word {
        let (this, label) = (this.clone(), word.chars().take(24).collect::<String>());
        items.push(Item::separator());
        items.push(Item::new(format!("Only lines with “{label}”")).icon("filter").on_click(move |_, _, cx| {
            let _ = this.update(cx, |t, cx| t.filter.update(cx, |f, cx| f.set(&word, cx)));
        }));
    }
    let text = pane.lines().line(line).text;
    if let Some(v) = text.find('{').and_then(|i| serde_json::from_str::<serde_json::Value>(text[i..].trim()).ok()) {
        let (this, pretty) = (this.clone(), serde_json::to_string_pretty(&v).unwrap_or_default());
        items.push(Item::new("Show as formatted JSON").icon("note").on_click(move |_, _, cx| {
            let _ = this.update(cx, |_, cx| cx.emit(LogEvent::Details("Log line".into(), pretty.clone())));
        }));
    }
    items
}

impl Render for LogView {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let p = self.pane.read(cx);
        let (count, total, following, unseen, width) = (p.count(), p.lines().len(), p.is_following(), p.unseen, p.width());
        let refused = self.sources.iter().find_map(|s| s.refused.clone());
        let loading = self.first.is_some();
        let quiet = |text: &str| div().flex().flex_1().items_center().justify_center().text_xs().text_color(muted()).child(text.to_string()).into_any_element();
        let body = if count > 0 {
            div().flex_1().min_h_0().child(self.pane.clone()).into_any_element()
        } else if let Some(why) = refused {
            let said = explain(&why);
            empty_state("alert", "The log can't be read", &said.short).into_any_element()
        } else if loading {
            quiet(if self.slow { "Loading…" } else { "" })
        } else if total > 0 {
            quiet("No lines match the filter")
        } else if self.sources.iter().any(|s| s.running) {
            quiet("Nothing written yet. New lines show up here.")
        } else {
            quiet("It didn't write anything")
        };
        let pill = |label: String| {
            div()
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
                .child(label)
        };
        div()
            .relative()
            .flex()
            .flex_col()
            .size_full()
            .child(self.render_bar(width, cx))
            .child(body)
            .when(self.reading.is_some(), |d| d.child(div().absolute().top(px(46.)).left_0().right_0().flex().justify_center().child(pill("Loading earlier lines…".into()))))
            .when(!following && count > 0, |d| {
                let label = if unseen > 0 { format!("{} new · Jump to the latest", data::fmt_count(unseen)) } else { "Jump to the latest".to_string() };
                d.child(
                    div().absolute().bottom_4().left_0().right_0().flex().justify_center().child(
                        pill(label).id("jump").hover(|s| s.bg(rgb(0x26262e))).active(|s| s.bg(rgb(0x2e2e37))).child(icon("chevron_down", 12.).text_color(accent())).on_click(cx.listener(|t, _, _, cx| t.follow(cx))),
                    ),
                )
            })
    }
}
