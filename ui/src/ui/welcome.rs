//! The first sheet: everything a new Mac needs, in one go. Each step can be left out, is checked once it's done,
//! and can be changed later in the settings, which show the same steps.
use super::controls::*;
use super::*;
use crate::setup::{self, Step};

/// What each row does, in the order it's done. What asks for a password comes last, so the rest is ready by then.
const ROWS: [(&str, &[&str]); 5] = [("start", &[]), ("docker", &["context", "current"]), ("path", &["path"]), ("login", &["login"]), ("domains", &["domains", "https"])];
const LOOKED_AT: [&str; 6] = ["context", "current", "path", "domains", "https", "login"];

#[derive(Clone, PartialEq)]
enum Outcome {
    Working,
    Done(String),
    Failed(String),
}

/// An engine that has something to bring along.
#[derive(Clone)]
struct Found {
    source: usize,
    label: &'static str,
    holds: String,
}

pub(super) struct Welcome {
    focus: FocusHandle,
    left_out: HashSet<&'static str>,
    /// Whether plain `docker` should go to Firdock, if the user has said so.
    take_over: Option<bool>,
    outcomes: HashMap<&'static str, Outcome>,
    working: bool,
    finished: bool,
    found: Option<Found>,
}

fn holds(items: &[ImportItem]) -> Option<String> {
    let count = |kind: &str, one: &str| Some(items.iter().filter(|i| i.kind == kind).count()).filter(|n| *n > 0).map(|n| if n == 1 { format!("1 {one}") } else { format!("{n} {one}s") });
    let all: Vec<String> = [count("Containers", "container"), count("Volumes", "volume"), count("Images", "image")].into_iter().flatten().collect();
    let (last, rest) = all.split_last()?;
    Some(if rest.is_empty() { last.clone() } else { format!("{} and {last}", rest.join(", ")) })
}

impl Root {
    pub(super) fn open_welcome(&mut self, cx: &mut Context<Self>) {
        self.welcome = Some(Welcome { focus: cx.focus_handle(), left_out: HashSet::new(), take_over: None, outcomes: HashMap::new(), working: false, finished: false, found: None });
        self.look_at_steps(&LOOKED_AT, cx);
        cx.spawn(async move |this, cx| {
            let found = cx
                .background_spawn(async {
                    if cfg!(test) {
                        return None;
                    }
                    data::import_sources().into_iter().enumerate().find_map(|(source, s)| {
                        let holds = holds(&data::import_inventory(&s.socket).ok()?)?;
                        Some(Found { source, label: s.label, holds })
                    })
                })
                .await;
            let _ = this.update(cx, |t, cx| {
                if let Some(w) = t.welcome.as_mut() {
                    w.found = found;
                    cx.notify();
                }
            });
        })
        .detach();
        cx.notify();
    }

    fn close_welcome(&mut self, cx: &mut Context<Self>) {
        self.welcome = None;
        cx.background_spawn(async { setup::welcomed() }).detach();
        cx.notify();
    }

    fn step(&self, name: &str) -> Option<&Step> {
        self.setup.steps.get(name)
    }

    /// Whether plain docker goes to Firdock afterwards. By itself it only takes a place that's free.
    fn takes_over(&self) -> bool {
        let said = self.welcome.as_ref().and_then(|w| w.take_over);
        said.unwrap_or(self.step("current").is_some_and(|s| s.on || s.other.is_none()))
    }

    /// Whether there's nothing left to do for a row.
    fn is_set_up(&self, row: &str) -> bool {
        match row {
            "start" => self.engine == Engine::Running,
            "docker" => self.step("context").is_some_and(|s| s.on) && (!self.takes_over() || self.step("current").is_some_and(|s| s.on)),
            "domains" => ["domains", "https"].iter().all(|n| self.step(n).is_some_and(|s| s.on)),
            row => self.step(row).is_some_and(|s| s.on),
        }
    }

    fn set_up(&mut self, cx: &mut Context<Self>) {
        let take_over = self.takes_over();
        let todo: Vec<(&'static str, Vec<&'static str>)> = ROWS
            .iter()
            .filter(|(row, _)| !self.is_set_up(row) && self.welcome.as_ref().is_some_and(|w| !w.left_out.contains(row)))
            .map(|(row, steps)| (*row, steps.iter().copied().filter(|s| (*s != "current" || take_over) && !self.step(s).is_some_and(|x| x.on)).collect()))
            .collect();
        let Some(w) = self.welcome.as_mut() else { return };
        w.working = true;
        w.finished = false;
        w.outcomes.clear();
        cx.notify();
        cx.spawn(async move |this, cx| {
            for (row, steps) in todo {
                let go_on = this.update(cx, |t, cx| {
                    if row == "start" {
                        t.engine = Engine::Starting;
                    }
                    cx.notify();
                    t.welcome.as_mut().map(|w| w.outcomes.insert(row, Outcome::Working)).is_some()
                });
                if !go_on.unwrap_or(false) {
                    return;
                }
                let outcome = if row == "start" {
                    let r = cx.background_spawn(async { setup::engine(&["start"]).map(|_| setup::docker_version()) }).await;
                    let _ = this.update(cx, |t, _| t.engine = Engine::Checking);
                    match r {
                        Ok(Some(v)) => Outcome::Done(format!("Docker {v} is running.")),
                        Ok(None) => Outcome::Failed("The VM runs, but Docker doesn't answer in it.".into()),
                        Err(e) => Outcome::Failed(e),
                    }
                } else {
                    let (mut said, mut failed) = (Vec::new(), None);
                    for name in steps {
                        let (state, done) = cx.background_spawn(async move { setup::change(name, true) }).await;
                        said.extend(state.as_ref().map(|s| s.says.clone()));
                        failed = failed.or(done.as_ref().err().cloned());
                        let _ = this.update(cx, |t, cx| {
                            t.step_done(name, state, done);
                            cx.notify();
                        });
                    }
                    match failed {
                        Some(e) => Outcome::Failed(e),
                        None => Outcome::Done(said.pop().unwrap_or_default()),
                    }
                };
                let _ = this.update(cx, |t, cx| {
                    if let Some(w) = t.welcome.as_mut() {
                        w.outcomes.insert(row, outcome);
                    }
                    cx.notify();
                });
            }
            let _ = this.update(cx, |t, cx| {
                if let Some(w) = t.welcome.as_mut() {
                    (w.working, w.finished) = (false, true);
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn welcome_row(&mut self, row: &'static str, title: &str, says: String, extra: Option<AnyElement>, cx: &mut Context<Self>) -> AnyElement {
        let set_up = self.is_set_up(row);
        let Some(w) = self.welcome.as_ref() else { return div().into_any_element() };
        let (outcome, working) = (w.outcomes.get(row).cloned(), w.working);
        let wanted = !w.left_out.contains(row);
        let step = match row { "docker" => "current", "domains" => "https", r => r };
        let now = self.step(step).filter(|_| set_up).map(|s| s.says.clone());
        let (text, control) = match &outcome {
            Some(Outcome::Working) => (Line::Says(says), spinner(16.).into_any_element()),
            Some(Outcome::Done(t)) => (Line::Says(t.clone()), icon("check", 16.).text_color(green()).into_any_element()),
            Some(Outcome::Failed(e)) => (Line::Error(e.clone()), switch(format!("w-{row}"), wanted, working).on_click(cx.listener(move |t, _, _, cx| t.toggle_row(row, cx))).into_any_element()),
            None if set_up => (Line::Says(now.unwrap_or("Docker is running.".into())), icon("check", 16.).text_color(green()).into_any_element()),
            None => (Line::Says(says), switch(format!("w-{row}"), wanted, working).on_click(cx.listener(move |t, _, _, cx| t.toggle_row(row, cx))).into_any_element()),
        };
        let quiet = !wanted && outcome.is_none() && !set_up;
        div()
            .flex()
            .flex_col()
            .child(setting_row(title, vec![text], div().w(px(36.)).flex().justify_center().child(control)).when(quiet, |d| d.opacity(0.6)))
            .children(extra.filter(|_| wanted && outcome.is_none() && !set_up).map(|e| div().px_3().pb(px(10.)).child(e)))
            .into_any_element()
    }

    fn toggle_row(&mut self, row: &'static str, cx: &mut Context<Self>) {
        if let Some(w) = self.welcome.as_mut().filter(|w| !w.working) {
            if !w.left_out.remove(row) {
                w.left_out.insert(row);
            }
            cx.notify();
        }
    }

    pub(super) fn render_welcome(&mut self, window: &mut Window, cx: &mut Context<Self>) -> Option<AnyElement> {
        let w = self.welcome.as_ref()?;
        let (working, finished, found, focus) = (w.working, w.finished, w.found.clone(), w.focus.clone());
        keep_keyboard(&focus, window, cx);
        let failed = w.outcomes.values().any(|o| matches!(o, Outcome::Failed(_)));
        let (name, context) = (crate::channel::name(), crate::channel::context());
        let other = self.step("current").and_then(|s| s.other.clone());
        let take_over = self.takes_over();
        // Someone who has another engine decides what plain `docker` means.
        let who = other.as_ref().filter(|_| !self.step("current").is_some_and(|s| s.on)).map(|o| {
            let pick = |id: &'static str, label: String, on: bool, value: bool, cx: &mut Context<Self>| {
                choice(id, &label, on).on_click(cx.listener(move |t, _, _, cx| {
                    if let Some(w) = t.welcome.as_mut().filter(|w| !w.working) {
                        w.take_over = Some(value);
                    }
                    cx.notify();
                }))
            };
            div()
                .flex()
                .flex_wrap()
                .items_center()
                .gap_2()
                .child(div().text_xs().text_color(muted()).child("docker goes to"))
                .child(div().flex().gap(px(2.)).p(px(2.)).rounded_lg().bg(white(0.04)).child(pick("w-keep", format!("{o}, as now"), !take_over, false, cx)).child(pick("w-take", name.to_string(), take_over, true, cx)))
                .into_any_element()
        });
        let docker = match &other {
            Some(o) if !take_over => format!("docker stays with {o}. docker --context {context} goes to {name}."),
            _ => format!("Whatever you do with docker in a terminal happens in {name}."),
        };
        let rows_of = vec![
            self.welcome_row("start", "Docker", "Starts in about a second, and sleeps while nothing runs.".into(), None, cx),
            self.welcome_row("docker", "The docker command", docker, who, cx),
            self.welcome_row("path", "Commands in your terminal", format!("Adds one line to your shell's startup file, for {context} and, if you have none, docker."), None, cx),
            self.welcome_row("domains", "Domains with HTTPS", "Opens containers at https://web.firdock.local. macOS asks for your password twice: to lead these names here, and to trust their certificate.".into(), None, cx),
            self.welcome_row("login", "Start on login", format!("{name} waits in the menu bar, so docker always answers."), None, cx),
        ];
        let nothing_left = ROWS.iter().all(|(r, _)| self.is_set_up(r));
        let title = if finished && !failed { format!("{name} is ready") } else if finished { "Almost ready".into() } else { format!("Welcome to {name}") };
        let about = if finished && failed { "What didn't work can wait. It's in the settings too." } else if finished || nothing_left { "You can change all of this in the settings, with ⌘,." } else { "This gets your Mac ready in less than a minute. Leave out what you don't want: it's all in the settings later." };
        let import = found.filter(|_| !working).map(|f| {
            div()
                .mt_3()
                .flex()
                .items_center()
                .gap_3()
                .px_3()
                .py_2()
                .rounded_lg()
                .bg(white(0.03))
                .border_1()
                .border_color(border())
                .child(div().flex_1().min_w_0().text_xs().text_color(muted()).child(format!("{} has {}. You can copy them over, and nothing changes there.", f.label, f.holds)))
                .child(button("w-import", "Choose…", false).on_click(cx.listener(move |t, _, _, cx| {
                    t.close_welcome(cx);
                    t.open_import(cx);
                    if let Some(i) = t.import.as_mut().filter(|i| i.source != f.source && i.sources.len() > f.source) {
                        i.source = f.source;
                        t.load_import(cx);
                    }
                })))
        });
        // The list scrolls in a small window, and the buttons stay.
        let room = window.viewport_size().height - px(220.);
        Some(
            overlay()
                .track_focus(&focus)
                .child(
                    modal_card(540.)
                        .child(div().text_size(px(17.)).text_color(text()).child(title))
                        .child(div().mt(px(2.)).mb_3().text_sm().text_color(muted()).child(about))
                        .child(div().id("w-rows").flex().flex_col().max_h(room).overflow_y_scroll().child(rows(rows_of)).children(import))
                        .child(
                            div()
                                .flex()
                                .flex_none()
                                .justify_end()
                                .gap_2()
                                .mt_4()
                                .when(!finished && !nothing_left, |d| {
                                    d.child(button("w-later", "Not now", false).when(working, |b| b.opacity(0.4)).on_click(cx.listener(move |t, _, _, cx| {
                                        if !working {
                                            t.close_welcome(cx);
                                        }
                                    })))
                                })
                                .when(finished && failed, |d| d.child(button("w-again", "Try again", false).on_click(cx.listener(|t, _, _, cx| t.set_up(cx)))))
                                .child(if finished || nothing_left {
                                    button("w-done", "Done", true).on_click(cx.listener(|t, _, _, cx| t.close_welcome(cx)))
                                } else {
                                    button("w-go", if working { "Setting up…" } else { "Set up" }, true).when(working, |b| b.opacity(0.4)).on_click(cx.listener(move |t, _, _, cx| {
                                        if !working {
                                            t.set_up(cx);
                                        }
                                    }))
                                }),
                        ),
                )
                .on_key_down(cx.listener(move |t, e: &KeyDownEvent, window, cx| match e.keystroke.key.as_str() {
                    "escape" if !working => t.close_welcome(cx),
                    "enter" if working || !focus.is_focused(window) => {}
                    "enter" if !finished && !nothing_left => t.set_up(cx),
                    "enter" => t.close_welcome(cx),
                    _ => {}
                }))
                .into_any_element(),
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[::core::prelude::v1::test]
    fn the_sheet_works_from_the_keyboard() {
        let mut app = TestAppContext::single();
        let (root, cx) = app.add_window_view(|window, cx| Root::new(window, cx));
        cx.run_until_parked();
        root.update(cx, |r, cx| r.open_welcome(cx));
        cx.run_until_parked();
        let left_out = |cx: &mut VisualTestContext| root.read_with(cx, |r, _| r.welcome.as_ref().map(|w| w.left_out.clone()));
        assert!(left_out(cx).is_some_and(|l| l.is_empty()), "everything is on at first");
        // The first switch, and not the button that Return stands for.
        cx.simulate_keystrokes("tab space");
        cx.run_until_parked();
        assert_eq!(left_out(cx).unwrap(), HashSet::from(["start"]));
        assert!(root.read_with(cx, |r, _| !r.welcome.as_ref().unwrap().working));
        cx.simulate_keystrokes("escape");
        cx.run_until_parked();
        assert!(left_out(cx).is_none(), "Escape means not now");
    }

    #[::core::prelude::v1::test]
    fn it_never_takes_docker_from_another_engine_by_itself() {
        let mut app = TestAppContext::single();
        let (root, cx) = app.add_window_view(|window, cx| Root::new(window, cx));
        root.update(cx, |r, cx| {
            r.open_welcome(cx);
            let current = |on, other: Option<&str>| Step { on, other: other.map(String::from), ..Default::default() };
            assert!(!r.takes_over(), "not before it's known");
            r.setup.steps.insert("current".into(), current(false, Some("OrbStack")));
            assert!(!r.takes_over());
            r.welcome.as_mut().unwrap().take_over = Some(true);
            assert!(r.takes_over(), "but when it's told to");
            r.welcome.as_mut().unwrap().take_over = None;
            r.setup.steps.insert("current".into(), current(false, None));
            assert!(r.takes_over(), "and when nobody has it");
        });
    }

    #[::core::prelude::v1::test]
    fn what_another_engine_holds() {
        let item = |kind| ImportItem { kind, name: String::new(), detail: String::new(), size: 0 };
        assert_eq!(holds(&[item("Images"), item("Containers"), item("Images")]).unwrap(), "1 container and 2 images");
        assert_eq!(holds(&[item("Volumes")]).unwrap(), "1 volume");
        assert_eq!(holds(&[]), None);
    }
}
