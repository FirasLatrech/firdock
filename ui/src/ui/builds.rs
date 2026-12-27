//! The builds BuildKit remembers and the ones that run: the list, and one of them with its steps, its log and
//! what went wrong.
use super::*;
use crate::builds::{self, fmt_clock, fmt_so_far, fmt_time, Build, News, Place, State, Step, Steps, Trouble};
use crate::grpc::Cord;
use std::sync::{Arc, Mutex};

/// Lines shown under a step. The log has all of them.
const PEEK: usize = 200;
/// Lines of the Dockerfile around the ones that failed.
const AROUND: usize = 3;
/// How often a running build is drawn at most.
const REDRAW: Duration = Duration::from_millis(150);
/// Of the names beside the log.
const TAG: u32 = 0x9a9aa5;

#[derive(Default)]
pub(super) struct Builds {
    /// Newest first.
    list: Vec<Build>,
    /// When the list was last known to be complete.
    seen: Option<builds::Time>,
    trouble: Option<Trouble>,
    /// The builds are followed for as long as this is held.
    cord: Option<Cord>,
    turn: u64,
    pub(super) selected: Option<String>,
    open: Option<Open>,
    /// What the build cache takes, and how much of it can go.
    cache: Option<(u64, u64)>,
    clearing: bool,
    ticking: bool,
}

/// The build on the right.
struct Open {
    id: String,
    /// Its steps are followed for as long as this is held.
    _cord: Cord,
    steps: Arc<Mutex<Steps>>,
    done: Option<Result<(), Trouble>>,
    place: Option<Place>,
    asked_place: bool,
    /// Steps that show what they wrote.
    unfolded: HashSet<usize>,
    log: Entity<Pane>,
    /// The log shows everything before this line.
    logged: u64,
}

fn look(state: State) -> (&'static str, Rgba, &'static str) {
    match state {
        State::Running => ("loading", accent(), "Running"),
        State::Done => ("check", green(), "Done"),
        State::Failed => ("x", red(), "Failed"),
        State::Canceled => ("stop", muted(), "Stopped"),
    }
}

fn badge(state: State, size: f32) -> Div {
    let (name, color, _) = look(state);
    div().flex().flex_none().items_center().justify_center().size(px(size)).rounded_full().bg(Hsla::from(color).opacity(0.14)).child(icon(name, size * 0.45).text_color(color))
}

impl Builds {
    pub(super) fn with(selected: Option<String>) -> Builds {
        Builds { selected, ..Default::default() }
    }

    pub(super) fn get(&self, id: &str) -> Option<&Build> {
        self.list.iter().find(|b| b.id == id)
    }

    fn put(&mut self, b: Build) {
        match self.list.iter_mut().find(|x| x.id == b.id) {
            Some(old) => *old = b,
            None => self.list.push(b),
        }
        self.list.sort_by(|a, b| b.started.total_cmp(&a.started));
    }
}

impl Root {
    /// Nothing is followed while something else is on screen.
    pub(super) fn leave_builds(&mut self) {
        if self.section == Section::Builds && self.engine == Engine::Running {
            return;
        }
        self.builds.cord = None;
        self.builds.open = None;
        if self.builds.trouble != Some(Trouble::Unsupported) {
            self.builds.trouble = None;
        }
    }

    /// Something happened in the VM. If it was asleep before, it can be asked now.
    pub(super) fn wake_builds(&mut self, cx: &mut Context<Self>) {
        if self.section == Section::Builds && matches!(self.builds.trouble, Some(Trouble::Asleep | Trouble::Lost)) {
            self.builds.trouble = None;
            cx.notify();
        }
    }

    /// Follows the builds while their list is on screen. Only with `wake` does this start the engine.
    fn follow_builds(&mut self, wake: bool, cx: &mut Context<Self>) {
        if self.builds.cord.is_some() || (!wake && (self.asleep || self.builds.trouble.is_some())) {
            return;
        }
        let cord = Cord::default();
        let tied = cord.tie();
        self.builds.cord = Some(cord);
        self.builds.trouble = None;
        self.builds.turn += 1;
        let turn = self.builds.turn;
        let (tx, mut rx) = unbounded();
        std::thread::spawn(move || {
            let end = builds::follow(wake, &tied, |n| tx.unbounded_send(Ok(n)).is_ok());
            let _ = tx.unbounded_send(Err(end));
        });
        cx.spawn(async move |this, cx| {
            while let Some(news) = rx.next().await {
                if !this.update(cx, |t, cx| t.builds.turn == turn && t.hear(news, cx)).unwrap_or(false) {
                    return;
                }
            }
        })
        .detach();
    }

    fn hear(&mut self, news: Result<News, Trouble>, cx: &mut Context<Self>) -> bool {
        let b = &mut self.builds;
        if b.cord.is_none() {
            return false;
        }
        b.seen = Some(builds::now());
        match news {
            Ok(News::All(all)) => {
                b.list = all;
                b.list.sort_by(|a, b| b.started.total_cmp(&a.started));
                self.measure_cache(cx);
            }
            Ok(News::Build(new)) => {
                let old = b.list.iter().find(|x| x.id == new.id);
                if old == Some(&new) {
                    return true;
                }
                let ended = new.ended.is_some() && old.is_some_and(|o| o.ended.is_none());
                b.put(new);
                if ended {
                    self.measure_cache(cx);
                }
            }
            Ok(News::Gone(id)) => b.list.retain(|x| x.id != id),
            Err(why) => {
                b.trouble = Some(why);
                b.cord = None;
                cx.notify();
                return false;
            }
        }
        cx.notify();
        true
    }

    fn measure_cache(&mut self, cx: &mut Context<Self>) {
        cx.spawn(async move |this, cx| {
            let size = cx.background_spawn(async { builds::cache_size() }).await;
            let _ = this.update(cx, |t, cx| {
                if size.is_some() && t.builds.cache != size {
                    t.builds.cache = size;
                    cx.notify();
                }
            });
        })
        .detach();
    }

    pub(super) fn delete_build_cache(&mut self, cx: &mut Context<Self>) {
        self.builds.clearing = true;
        cx.notify();
        cx.spawn(async move |this, cx| {
            let r = cx.background_spawn(async { builds::clear_cache() }).await;
            let _ = this.update(cx, |t, cx| {
                t.builds.clearing = false;
                match r {
                    Ok(n) => t.show_info(format!("Freed {}", data::fmt_bytes(n)), cx),
                    Err(e) => t.show_error(e, cx),
                }
                t.measure_cache(cx);
            });
        })
        .detach();
    }

    pub(super) fn forget_build(&mut self, id: String, cx: &mut Context<Self>) {
        cx.spawn(async move |this, cx| {
            let gone = id.clone();
            let r = cx.background_spawn(async move { builds::forget(&gone) }).await;
            let _ = this.update(cx, |t, cx| {
                match r {
                    Ok(()) => t.builds.list.retain(|b| b.id != id),
                    Err(e) => t.show_error(e, cx),
                }
                cx.notify();
            });
        })
        .detach();
    }

    /// The one whose page is open.
    pub(super) fn build(&self) -> Option<Build> {
        self.builds.get(self.builds.selected.as_ref()?).cloned()
    }

    pub(super) fn build_rows(&self) -> Vec<Row> {
        let shown = |b: &&Build| self.matches(&b.name()) || b.images.iter().any(|i| self.matches(i)) || b.source().is_some_and(|s| self.matches(s));
        self.builds.list.iter().filter(shown).map(|b| Row::Build(b.id.clone())).collect()
    }

    /// Follows the steps of a build, or reads them if it's over.
    fn open_build(&mut self, id: &str, cx: &mut Context<Self>) {
        // Passing by with an arrow key doesn't ask for every build on the way.
        if self.builds.open.as_ref().is_some_and(|o| o.id == id) || self.builds.cord.is_none() || self.walking {
            return;
        }
        let id = id.to_string();
        let wrap = self.memory.wrap.unwrap_or(true);
        let log = cx.new(|cx| {
            let mut p = Pane::new(Gutter::Log, cx);
            p.set_wrap(wrap, cx);
            p.follow(cx);
            p
        });
        cx.observe(&log, |_, _, cx| cx.notify()).detach();
        let cord = Cord::default();
        let tied = cord.tie();
        let steps = Arc::new(Mutex::new(Steps::default()));
        self.builds.open = Some(Open { id: id.clone(), _cord: cord, steps: steps.clone(), done: None, place: None, asked_place: false, unfolded: HashSet::new(), log, logged: 0 });
        let (tx, mut rx) = unbounded();
        let build = id.clone();
        std::thread::spawn(move || {
            let mut r = Err(Trouble::Lost);
            // The connection may break, as when Docker starts again.
            for again in [true, true, false] {
                r = builds::follow_steps(&build, &tied, &steps, || tx.unbounded_send(None).is_ok());
                if r != Err(Trouble::Lost) || !again || tx.is_closed() {
                    break;
                }
                std::thread::sleep(Duration::from_secs(1));
                *steps.lock().unwrap() = Steps::default();
            }
            let _ = tx.unbounded_send(Some(r));
        });
        cx.spawn(async move |this, cx| {
            while let Some(mut news) = rx.next().await {
                // A build says a lot in a moment, and nobody can read that fast.
                while news.is_none() {
                    match futures::FutureExt::now_or_never(rx.next()) {
                        Some(Some(next)) => news = next,
                        _ => break,
                    }
                }
                let go_on = this.update(cx, |t, cx| {
                    let Some(o) = t.builds.open.as_mut().filter(|o| o.id == id) else { return false };
                    let ended = news.is_some();
                    if ended {
                        o.done = news;
                    }
                    cx.notify();
                    !ended
                });
                if !go_on.unwrap_or(false) {
                    return;
                }
                cx.background_executor().timer(REDRAW).await;
            }
        })
        .detach();
    }

    /// Asks where in the Dockerfile the open build failed, once that's known to have happened.
    fn find_place(&mut self, b: &Build, cx: &mut Context<Self>) {
        let Some(o) = self.builds.open.as_mut().filter(|o| o.id == b.id && !o.asked_place && b.state() == State::Failed) else { return };
        o.asked_place = true;
        let b = b.clone();
        cx.spawn(async move |this, cx| {
            let id = b.id.clone();
            let place = cx.background_spawn(async move { builds::place(&b, &Cord::default().tie()) }).await;
            let _ = this.update(cx, |t, cx| {
                if let Some(o) = t.builds.open.as_mut().filter(|o| o.id == id) {
                    o.place = place;
                    cx.notify();
                }
            });
        })
        .detach();
    }

    /// The time goes on while a build runs, so it's drawn once a second. That ends when it isn't drawn.
    fn tick_builds(&mut self, cx: &mut Context<Self>) {
        if self.builds.ticking || self.builds.cord.is_none() || self.builds.list.iter().all(|b| b.state() != State::Running) {
            return;
        }
        self.builds.ticking = true;
        cx.spawn(async move |this, cx| {
            cx.background_executor().timer(Duration::from_secs(1)).await;
            let _ = this.update(cx, |t, cx| {
                t.builds.ticking = false;
                cx.notify();
            });
        })
        .detach();
    }

    fn wake_and_follow(&mut self, cx: &mut Context<Self>) {
        self.builds.trouble = None;
        self.follow_builds(true, cx);
        cx.notify();
    }

    pub(super) fn render_builds(&mut self, window: &Window, cx: &mut Context<Self>) -> AnyElement {
        self.follow_builds(false, cx);
        self.tick_builds(cx);
        let quiet = self.asleep || self.builds.trouble == Some(Trouble::Asleep);
        if self.builds.trouble == Some(Trouble::Unsupported) {
            return empty_state("hammer", "Not with this engine", "Its Docker is too old to tell what was built. Update the engine to see your builds here.").into_any_element();
        }
        if self.builds.list.is_empty() {
            return match (&self.builds.trouble, self.builds.seen) {
                _ if quiet && self.builds.cord.is_none() => {
                    let wake = button("builds-wake", "Wake it up", false).on_click(cx.listener(|t, _, _, cx| t.wake_and_follow(cx)));
                    empty_state("hammer", "Asleep", "The VM is off because nothing runs, and your builds are in it.").child(div().mt_3().child(wake)).into_any_element()
                }
                (Some(_), _) => self.trouble("Couldn't load the builds", "Docker hung up before it told all of them.", None, |t, cx| t.wake_and_follow(cx), cx),
                (None, None) => empty_state("hammer", "Loading…", "").into_any_element(),
                _ => empty_state("hammer", "No builds yet", "What you build with docker build or Compose shows up here, with each step and the log.").into_any_element(),
            };
        }
        let note = quiet.then(|| {
            let seen: String = self.builds.seen.map(fmt_clock).unwrap_or_default().chars().take(5).collect();
            div()
                .flex()
                .flex_none()
                .items_center()
                .gap_2()
                .mx_2()
                .mb_2()
                .pl_3()
                .pr_1()
                .py_1()
                .rounded_md()
                .bg(white(0.04))
                .text_xs()
                .text_color(muted())
                .child(div().flex_1().min_w_0().child(format!("Asleep. This is the list from {seen}.")))
                .child(button("builds-wake", "Wake it up", false).h(px(24.)).px_2().text_xs().on_click(cx.listener(|t, _, _, cx| t.wake_and_follow(cx))))
        });
        let foot = self.builds.cache.map(|(size, free)| {
            let can = size > 0 && !quiet;
            div()
                .flex()
                .flex_none()
                .items_center()
                .gap_2()
                .h(px(38.))
                .pl_4()
                .pr_2()
                .border_t_1()
                .border_color(border())
                .text_xs()
                .child(icon("drive", 13.).text_color(muted()))
                .child(div().flex_1().min_w_0().truncate().text_color(muted()).child(format!("Build cache {}", data::fmt_bytes(size))))
                .when(self.builds.clearing, |d| d.child(div().flex_none().px_2().text_color(muted()).child("Deleting…")))
                .when(can && !self.builds.clearing, |d| {
                    d.child(button("delete-cache", "Delete…", false).h(px(24.)).px_2().text_xs().on_click(cx.listener(move |t, _, _, cx| {
                        let freed = if free > 0 { format!("This frees about {}.", data::fmt_bytes(free)) } else { "This frees next to nothing, because images still use most of it.".into() };
                        t.confirm = Some(Confirm { title: "Delete the build cache?".into(), body: format!("{freed} What images need stays. The next builds take longer."), action: Action::DeleteBuildCache });
                        cx.notify();
                    })))
                })
        });
        div().flex().flex_col().flex_1().min_h_0().children(note).child(self.render_rows(window, cx)).children(foot).into_any_element()
    }

    pub(super) fn build_face(&mut self, id: &str, group: &SharedString, cx: &mut Context<Self>) -> Option<rows::Face> {
        let b = self.builds.get(id)?.clone();
        let state = b.state();
        let ago = data::fmt_ago(b.started as u64);
        let sub = match state {
            State::Running => format!("running · {}", fmt_so_far(b.took())),
            State::Done if b.cached > 0 => format!("{ago} · {} · {}% cached", fmt_time(b.took()), b.cached * 100 / b.steps.max(1)),
            State::Done => format!("{ago} · {}", fmt_time(b.took())),
            _ => format!("{ago} · {} after {}", look(state).2.to_lowercase(), fmt_time(b.took())),
        };
        let gone = state != State::Running && !self.asleep;
        Some(rows::Face { badge: badge(state, 30.).into_any_element(), title: b.name(), sub, tint: None, actions: if gone { vec![self.delete_action(&Row::Build(id.to_string()), "Delete from the history", group, cx)] } else { Vec::new() } })
    }

    pub(super) fn render_build(&mut self, b: Build, cx: &mut Context<Self>) -> AnyElement {
        self.open_build(&b.id, cx);
        self.find_place(&b, cx);
        let row = Row::Build(b.id.clone());
        let bar = top_bar()
            .child(pane_title(b.name()))
            .child(self.tab_bar(cx))
            .when(b.ended.is_some() && !self.asleep, |d| d.child(div().flex_none().w(px(4.))).child(icon_button("build-delete", "delete", 14., tip_keys("Delete from the history", "⌘⌫")).on_click(cx.listener(move |t, _, _, cx| t.ask_delete(&row, cx)))));
        let known = self.builds.open.as_ref().is_some_and(|o| o.id == b.id);
        let body = match self.tab {
            Tab::Info => self.build_info(&b, cx),
            _ if !known && self.walking => div().into_any_element(),
            _ if !known => empty_state("hammer", "Asleep", "The steps and the log are in the VM, which is off. Wake it up to see them.").into_any_element(),
            Tab::Logs => self.build_log(cx),
            _ => self.build_steps(&b, cx),
        };
        div().flex().flex_col().flex_1().min_w_0().min_h_0().child(bar).child(body).into_any_element()
    }

    pub(super) fn enter_build_log(&self, window: &mut Window, cx: &App) {
        if let Some(o) = &self.builds.open {
            window.focus(&o.log.read(cx).focus);
        }
    }

    /// How it went, in a line.
    fn build_summary(&self, b: &Build) -> impl IntoElement {
        let (_, color, word) = look(b.state());
        let part = |s: String| div().flex_none().text_color(muted()).child(s);
        div()
            .flex()
            .flex_none()
            .flex_wrap()
            .items_center()
            .gap_x_3()
            .gap_y_1()
            .text_xs()
            .child(div().flex_none().px_2().py(px(2.)).rounded_full().bg(Hsla::from(color).opacity(0.14)).text_color(color).child(word))
            .child(part(if b.ended.is_some() { fmt_time(b.took()) } else { fmt_so_far(b.took()) }))
            .child(part(match (b.ended, b.cached) {
                // The history counts them when it's over.
                (None, _) => {
                    let (done, all) = self.builds.open.as_ref().map_or((0, 0), |o| o.steps.lock().unwrap().progress());
                    format!("{done} of {all} steps")
                }
                (_, 0) => format!("{} steps", b.steps),
                (_, n) => format!("{n} of {} steps cached", b.steps),
            }))
            .when(b.warnings > 0, |d| d.child(part(if b.warnings == 1 { "1 warning".into() } else { format!("{} warnings", b.warnings) })))
            .child(part(data::fmt_ago(b.started as u64)))
    }

    fn build_steps(&mut self, b: &Build, cx: &mut Context<Self>) -> AnyElement {
        let Some(o) = self.builds.open.as_ref() else { return div().into_any_element() };
        // It takes a look at the steps itself, so it can't wait until they're in use here.
        let summary = self.build_summary(b).into_any_element();
        let steps = o.steps.clone();
        let steps = steps.lock().unwrap();
        let order = steps.in_order();
        let failure = (b.state() == State::Failed || b.state() == State::Canceled).then(|| self.build_failure(b, &steps, cx));
        let mut rows = div().flex().flex_col().mt_3();
        if order.is_empty() {
            let text = match &o.done {
                None => "Loading…",
                Some(Err(Trouble::Forgotten)) => "BuildKit has already forgotten the steps of this build.",
                Some(Err(_)) => "The steps couldn't be read. Open the build again to try once more.",
                Some(Ok(())) => "It ended before its first step.",
            };
            rows = rows.child(div().py_6().text_center().text_xs().text_color(muted()).child(text));
        }
        // Each bar shows when a step ran, within the time of the whole build.
        let end = b.ended.unwrap_or_else(builds::now);
        let begin = b.started.min(end - 0.001);
        let bars = self.page_width >= 440.;
        let unfolded = o.unfolded.clone();
        for (at, s) in &order {
            rows = rows.child(self.step_row(*at, s, &steps, (begin, end), bars, unfolded.contains(at), b.ended.is_some(), cx));
        }
        div().id("build-steps").flex().flex_col().flex_1().min_h_0().overflow_y_scroll().p_4().child(summary).children(failure).child(rows).into_any_element()
    }

    #[allow(clippy::too_many_arguments)]
    fn step_row(&self, at: usize, s: &Step, all: &Steps, (begin, end): (f64, f64), bars: bool, unfolded: bool, over: bool, cx: &mut Context<Self>) -> AnyElement {
        let (tag, what) = s.name();
        let running = s.running() && !over;
        let state = match (s.error.is_some(), running, s.started()) {
            (true, ..) => icon("x", 12.).text_color(red()),
            (_, true, _) => icon("loading", 12.).text_color(accent()),
            (_, _, None) => icon("chevron_right", 12.).text_color(faint()),
            _ => icon("check", 12.).text_color(if s.cached { muted() } else { green() }),
        };
        let time = match (s.cached, s.started()) {
            (true, _) => "cached".to_string(),
            (_, None) if over => "not run".into(),
            (_, None) => String::new(),
            _ => match s.moved().filter(|_| running) {
                Some((now, all)) => format!("{} of {}", data::fmt_bytes(now), data::fmt_bytes(all)),
                None if running => fmt_so_far(s.took()),
                None => fmt_time(s.took()),
            },
        };
        let bar = s.started().filter(|_| bars && !s.cached).map(|from| {
            let part = |t: f64| (((t - begin) / (end - begin)).clamp(0., 1.)) as f32;
            let (a, z) = (part(from), part(s.ended().unwrap_or(end)));
            let color = if s.error.is_some() { Hsla::from(red()) } else if s.internal() { white(0.22) } else { Hsla::from(accent()) };
            div().relative().w_full().h(px(4.)).rounded_full().bg(white(0.05)).child(div().absolute().top_0().bottom_0().left(relative(a.min(0.985))).w(relative((z - a).max(0.015))).rounded_full().bg(color))
        });
        let quiet = s.internal() || s.started().is_none();
        let has_output = s.lines > 0;
        let row = div()
            .id(("step", at))
            .flex()
            .items_center()
            .gap_2()
            .min_h(px(30.))
            .px_2()
            .rounded_md()
            .text_sm()
            .when(has_output, |d| {
                d.hover(|s| s.bg(white(0.035))).active(|s| s.bg(white(0.07))).on_click(cx.listener(move |t, _, _, cx| {
                    if let Some(o) = t.builds.open.as_mut() {
                        if !o.unfolded.remove(&at) {
                            o.unfolded.insert(at);
                        }
                    }
                    cx.notify();
                }))
            })
            .child(state)
            .child(name(format!("step-name-{at}"), &what).flex_1().text_color(if quiet { muted() } else { text() }))
            // Its output is under it.
            .when(has_output, |d| d.child(icon(if unfolded { "chevron_up" } else { "chevron_down" }, 10.).text_color(faint())))
            .when(!tag.is_empty() && !s.internal() && bars, |d| d.child(div().flex_none().text_xs().text_color(muted()).child(tag.to_string())))
            .when(bars, |d| d.child(div().flex_none().w(px(110.)).children(bar)))
            .child(div().flex_none().min_w(px(52.)).text_xs().text_right().text_color(muted()).child(time));
        div().flex().flex_col().flex_none().child(row).when(unfolded && has_output, |d| d.child(self.step_output(at, all))).into_any_element()
    }

    /// The end of what a step wrote.
    fn step_output(&self, at: usize, all: &Steps) -> Div {
        let count = all.list[at].lines;
        output_box().when(count > PEEK, |d| d.child(div().text_color(muted()).child(format!("The log has {} more lines above this.", count - PEEK)))).children(all.output_of(at).skip(count.saturating_sub(PEEK)).map(|l| div().min_h(px(17.)).child(l.to_string())))
    }

    /// Why it failed: the reason, the place in the Dockerfile, and what the step had to say.
    fn build_failure(&self, b: &Build, steps: &Steps, cx: &mut Context<Self>) -> Div {
        let reason = builds::reason(b).unwrap_or_default();
        let place = self.builds.open.as_ref().and_then(|o| o.place.clone());
        let failed = steps.in_order().into_iter().find(|(_, s)| s.error.is_some()).map(|(at, _)| at);
        let said: Vec<String> = failed.map(|at| steps.output_of(at).map(String::from).collect()).unwrap_or_default();
        let raw = b.raw_error().unwrap_or_default().to_string();
        let copy = [vec![reason.clone()], place.iter().map(|p| format!("{}:{}: {}", p.file, p.from, p.lines[p.from - 1].trim())).collect(), said.clone()].concat().join("\n");
        let color = if b.state() == State::Failed { red() } else { muted() };
        let copied = self.copied.as_ref().is_some_and(|c| c.as_ref() == copy.as_str());
        let mut card = div()
            .flex()
            .flex_col()
            .mt_3()
            .rounded_lg()
            .bg(Hsla::from(color).opacity(0.06))
            .border_1()
            .border_color(Hsla::from(color).opacity(0.25))
            .child(
                div()
                    .flex()
                    .items_start()
                    .gap_2()
                    .p_3()
                    .child(div().pt(px(3.)).child(icon("alert", 14.).text_color(color)))
                    .child(div().flex_1().min_w_0().text_sm().text_color(text()).child(reason))
                    .child(icon_button("copy-error", if copied { "check" } else { "copy" }, 12., if copied { "Copied" } else { "Copy the error" }).on_click(cx.listener({
                        let copy = copy.clone();
                        move |t, _, _, cx| t.copy(copy.clone(), cx)
                    })))
                    .child(button("error-details", "Details", false).h(px(24.)).px_2().text_xs().on_click(cx.listener(move |t, _, _, cx| t.show_details("What BuildKit said", &format!("{raw}\n\n{copy}"), cx)))),
            );
        if let Some(p) = place {
            let (from, to) = (p.from.saturating_sub(AROUND + 1), (p.to + AROUND).min(p.lines.len()));
            let mut code = output_box().mt_0().mx_2().mb_2().child(div().text_color(muted()).child(p.file.clone()));
            for (i, line) in p.lines.iter().enumerate().take(to).skip(from) {
                let bad = (p.from..=p.to).contains(&(i + 1));
                code = code.child(
                    div()
                        .flex()
                        .gap_3()
                        .rounded_sm()
                        .when(bad, |d| d.bg(Hsla::from(red()).opacity(0.16)))
                        .child(div().flex_none().w(px(26.)).text_right().text_color(if bad { red() } else { muted() }).child((i + 1).to_string()))
                        .child(div().flex_1().min_w_0().text_color(if bad { text() } else { muted() }).child(line.clone())),
                );
            }
            card = card.child(code);
        }
        if let Some(at) = failed.filter(|_| !said.is_empty()) {
            card = card.child(self.step_output(at, steps).mt_0().mx_2().mb_2());
        }
        card
    }

    fn build_log(&mut self, cx: &mut Context<Self>) -> AnyElement {
        let Some(o) = self.builds.open.as_mut() else { return div().into_any_element() };
        let (steps, log) = (o.steps.clone(), o.log.clone());
        let steps = steps.lock().unwrap();
        let end = steps.output.dropped + steps.output.len() as u64;
        if end > o.logged {
            let more = steps.output_from(o.logged);
            o.logged = end;
            // Beside each line stands which step wrote it.
            let names = steps.list.iter().take(u8::MAX as usize).map(|s| (s.name().0.to_string().into(), TAG)).collect();
            log.update(cx, |p, cx| {
                p.set_names(names);
                p.append(&more, builds::KEEP, builds::KEEP_BYTES, cx);
            });
        }
        if end == 0 {
            let text = match &o.done {
                None => "Nothing written yet",
                Some(Err(_)) => "BuildKit has already forgotten the log of this build",
                Some(Ok(())) => "No step wrote anything. Steps from the cache don't run again.",
            };
            return div().flex().flex_1().items_center().justify_center().px_6().text_center().text_xs().text_color(muted()).child(text).into_any_element();
        }
        let bar = div()
            .flex()
            .flex_none()
            .items_center()
            .gap_1()
            .h(px(32.))
            .pl_3()
            .pr_2()
            .border_b_1()
            .border_color(border())
            .text_xs()
            .child(div().flex_1().min_w_0().truncate().text_color(muted()).child(match steps.output.dropped {
                0 => plural(steps.output.len(), "line"),
                _ => format!("The last {} of {}", plural(steps.output.len(), "line"), data::fmt_count(end as usize)),
            }))
            .when(!log.read(cx).is_following(), |d| {
                d.child(icon_button("build-log-end", "chevron_down", 12., "Jump to the end").on_click(cx.listener(|t, _, _, cx| {
                    if let Some(o) = &t.builds.open {
                        o.log.update(cx, |p, cx| p.follow(cx));
                    }
                })))
            })
            .child(icon_button("build-log-copy", "copy", 12., "Copy the whole log").on_click(cx.listener(|t, _, _, cx| {
                let Some(o) = &t.builds.open else { return };
                let all = o.steps.lock().unwrap().text();
                t.copy(all, cx);
                t.show_info("Copied the log".into(), cx);
            })));
        div().flex().flex_col().flex_1().min_h_0().child(bar).child(div().flex_1().min_h_0().child(log)).into_any_element()
    }

    fn build_info(&mut self, b: &Build, cx: &mut Context<Self>) -> AnyElement {
        let mut made = info_card();
        for (i, name) in b.images.iter().enumerate() {
            // The list of images writes every tag out.
            let tag = if name.rsplit('/').next().unwrap_or(name).contains(':') { name.clone() } else { format!("{name}:latest") };
            let image = self.images.iter().find(|i| i.tags.contains(&tag)).map(|i| i.id.clone());
            made = made.child(
                div()
                    .id(("made", i))
                    .flex()
                    .items_center()
                    .gap_2()
                    .h(px(32.))
                    .px_3()
                    .text_sm()
                    .child(div().flex_1().min_w_0().truncate().text_color(text()).child(tag))
                    .map(|d| match image {
                        Some(id) => d.hover(|s| s.bg(white(0.04))).active(|s| s.bg(white(0.08))).child(icon("chevron_right", 12.).text_color(muted())).on_click(cx.listener(move |t, _, window, cx| t.go_to(Section::Images, &Row::Image(id.clone()), window, cx))),
                        None => d.child(div().flex_none().text_xs().text_color(muted()).child(match b.state() {
                            State::Running => "not yet",
                            State::Done => "not there any more",
                            _ => "not made",
                        })),
                    }),
            );
        }
        let mut asked = info_card();
        if let Some(from) = b.source() {
            asked = asked.child(self.fact("build-from".into(), "Built from", from.to_string(), cx));
        }
        asked = asked.child(info_row("Dockerfile", b.file().to_string()));
        for (what, label) in [("target", "Target"), ("platform", "Platform"), ("vcs:revision", "Commit")] {
            if let Some(v) = b.asked(what) {
                asked = asked.child(info_row(label, v.to_string()));
            }
        }
        for (name, value) in b.args() {
            asked = asked.child(info_row(name, value.to_string()));
        }
        let when = info_card()
            .child(info_row("Started", format!("{} at {}", data::fmt_date(b.started as u64), fmt_clock(b.started))))
            .when(b.ended.is_some(), |d| d.child(info_row("Took", fmt_time(b.took()))))
            .when(b.ended.is_some(), |d| d.child(info_row("Steps", format!("{}, {} of them cached", b.steps, b.cached))))
            .child(self.fact("build-id".into(), "ID", b.id.clone(), cx));
        let warnings: Vec<_> = self.builds.open.iter().flat_map(|o| o.steps.lock().unwrap().warnings.clone()).collect();
        div()
            .id("build-info")
            .flex()
            .flex_col()
            .flex_1()
            .overflow_y_scroll()
            .p_4()
            .child(self.build_summary(b))
            .when(!b.images.is_empty(), |d| d.child(section_label(if b.images.len() == 1 { "Image" } else { "Images" })).child(made))
            .child(section_label("Asked for"))
            .child(asked)
            .child(section_label("Details"))
            .child(when)
            .when(!warnings.is_empty(), |d| {
                let card = info_card().children(warnings.into_iter().enumerate().map(|(i, w)| {
                    let url = w.url.clone();
                    div()
                        .id(("warning", i))
                        .px_3()
                        .py_2()
                        .text_sm()
                        .text_color(text())
                        .child(match w.line {
                            Some(l) if !w.text.contains("(line ") => format!("Line {l}: {}", w.text),
                            _ => w.text,
                        })
                        .when(!url.is_empty(), |d| d.cursor_pointer().hover(|s| s.bg(white(0.04))).tooltip(tip("Read more in the browser")).on_click(move |_, _, _| data::open_url(&url)))
                }));
                d.child(section_label("Warnings")).child(card)
            })
            .into_any_element()
    }
}

/// Where a program's own words are shown.
fn output_box() -> Div {
    div().flex().flex_col().mt_1().mb_2().p_2().rounded_md().bg(hsla(0., 0., 0., 0.25)).font_family("Menlo").text_size(px(11.5)).line_height(px(17.)).text_color(rgb(0xc8c8d0))
}
