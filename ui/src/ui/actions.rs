//! Making, changing and tidying things: what those screens remember, and the list of everything that runs.
use super::kit::Ask;
use super::*;
use crate::work::{Ended, Job, Problem, Remedy, State, Work};
use futures::channel::oneshot;
use std::cell::RefCell;
use std::rc::Weak;

/// Kept apart from `Root`'s own fields, because it's only the business of the files named below.
pub(super) struct Actions {
    pub work: Entity<Work>,
    /// The list of running work is open.
    pub work_open: bool,
    pub pull_sheet: Option<pulling::PullSheet>,
    /// The pull in the detail pane.
    pub pull: Option<u64>,
    pub run: Option<running::RunSheet>,
    pub ask: Option<kit::Ask>,
    pub picked: picking::Picked,
    pub known: project::Known,
    /// The services in the files of the project on screen, while it's down.
    pub services: Option<(String, Vec<(String, String)>)>,
    /// Whether there's a Docker Compose on this Mac, once it was looked for.
    pub compose: Option<bool>,
    pub looking: bool,
    pub clean: tidying::CleanUp,
    pub details: Option<details::Details>,
    pub rename: Option<details::Rename>,
    pub image: Option<image_actions::ImagePage>,
    pub new_volume: Option<volume_actions::NewVolume>,
    /// Containers that were asked to stop, and when.
    pub stopping: HashMap<String, std::time::Instant>,
    /// The window is in front, so what's on screen is worth keeping fresh.
    pub active: bool,
    /// Selected as soon as it turns up in a list.
    pub expected: Option<About>,
    /// Who hears what's answered to the question before quitting.
    quitting: Weak<Askers>,
}

/// Those who asked for it from elsewhere. When this is dropped without a yes, they hear a no.
type Askers = RefCell<Vec<oneshot::Sender<bool>>>;

impl Actions {
    pub fn new(cx: &mut Context<Root>) -> Actions {
        let work = Work::shared(cx);
        cx.observe(&work, |_, _, cx| cx.notify()).detach();
        cx.subscribe(&work, |t, _, ended: &Ended, cx| t.job_ended(ended.0, cx)).detach();
        Actions { work, work_open: false, pull_sheet: None, pull: None, run: None, ask: None, picked: Default::default(), known: project::Known::load(), services: None, compose: None, looking: false, clean: Default::default(), details: None, rename: None, image: None, new_volume: None, stopping: HashMap::new(), active: true, expected: None, quitting: Weak::new() }
    }
}

impl Actions {
    /// Whether one of our sheets or questions is open.
    pub fn dialog(&self) -> bool {
        self.pull_sheet.is_some() || self.run.is_some() || self.ask.is_some() || self.rename.is_some() || self.new_volume.is_some()
    }

    /// Closes the one that is. A run that has begun goes on without its sheet.
    pub fn close_top(&mut self) -> bool {
        let work = std::mem::take(&mut self.work_open);
        self.ask.take().is_some() || self.pull_sheet.take().is_some() || self.run.take().is_some() || self.rename.take().is_some() || self.new_volume.take().is_some() || work
    }
}

/// Writes down what somebody needs who helps with a problem, and shows the file in the Finder. It's sent nowhere.
pub fn report_problem(cx: &mut App) {
    cx.spawn(async move |cx| {
        let done = cx.background_spawn(async { crate::setup::report() }).await;
        let _ = cx.update(|cx| match done {
            Ok(file) => crate::mac::reveal(&file),
            Err(e) => {
                crate::open_window(cx);
                if let Some(w) = cx.windows().first().and_then(|w| w.downcast::<Root>()) {
                    let _ = w.update(cx, |t, _, cx| t.show_error(e, cx));
                }
            }
        });
    })
    .detach();
}

/// Updating and rolling back replace the UI while the engine stays available.
pub(super) struct Relaunch;
impl Global for Relaunch {}

pub fn watch_close(cx: &mut App) {
    cx.on_window_closed(|cx| {
        if cx.windows().is_empty() {
            cx.spawn(async |cx| {
                // Let pulls, builds and other app jobs finish. Reopening cancels a pending stop.
                idle(cx).await;
                if cx.update(|cx| cx.windows().is_empty() && !cx.has_global::<Relaunch>()).unwrap_or(false) {
                    if let Err(error) = cx.background_spawn(async { crate::setup::engine(&["__app_closed"]) }).await {
                        eprintln!("Firdock could not stop on close: {error}");
                    }
                }
            })
            .detach();
        }
    })
    .detach();
    cx.on_app_quit(|cx| {
        // GPUI gives quit handlers only 100 ms. The bundled CLI must outlive the UI.
        if !cx.has_global::<Relaunch>() && !cfg!(test) {
            use std::process::{Command, Stdio};
            if let Err(error) = Command::new(data::cli()).arg("__app_closed").stdin(Stdio::null()).stdout(Stdio::null()).spawn() {
                eprintln!("Firdock could not stop on quit: {error}");
            }
        }
        async {}
    })
    .detach();
}

/// Quits the app, or asks first while something is running, which that would cut off. Every way to quit leads here,
/// except for those of `asked_to_quit`.
pub fn quit(cx: &mut App) {
    if Work::shared(cx).read(cx).running().next().is_none() {
        return cx.quit();
    }
    ask_first(None, cx);
}

/// The Dock wants the app to end, or macOS does before a log out, a restart or a shutdown. With nothing running there's
/// nothing to ask, so they aren't held up.
pub fn asked_to_quit(cx: &mut App) -> Option<oneshot::Receiver<bool>> {
    Work::shared(cx).read(cx).running().next()?;
    let (asker, answer) = oneshot::channel();
    ask_first(Some(asker), cx);
    Some(answer)
}

fn ask_first(asker: Option<oneshot::Sender<bool>>, cx: &mut App) {
    crate::open_window(cx);
    if let Some(w) = cx.windows().first().and_then(|w| w.downcast::<Root>()) {
        let _ = w.update(cx, |t, _, cx| t.ask_quit(asker, cx));
    }
}

/// Waits until nothing is running.
pub(super) async fn idle(cx: &mut AsyncApp) {
    while cx.update(|cx| Work::shared(cx).read(cx).running().next().is_some()).unwrap_or(false) {
        cx.background_executor().timer(std::time::Duration::from_millis(200)).await;
    }
}

impl Root {
    /// The button over the list that makes something new.
    pub(super) fn new_button(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        type Items = fn(&mut Root, &mut Context<Root>) -> Vec<menu::Item>;
        let items: Items = match self.section {
            Section::Containers => Root::new_items,
            Section::Images => Root::new_image_items,
            Section::Volumes => Root::new_volume_items,
            Section::Kubernetes => return self.cluster_button(cx),
            _ => return None,
        };
        let root = cx.entity();
        Some(menu::button(icon_button("new-thing", "plus", 14., "New"), move |_, cx| root.update(cx, items)).into_any_element())
    }

    /// Whether nothing is being done with this. If something is, says so: what someone has confirmed may not just
    /// not happen.
    pub(super) fn free_for(&mut self, about: &About, cx: &mut Context<Self>) -> bool {
        let title = self.actions.work.read(cx).doing(about).map(|j| j.title.clone());
        if let Some(t) = &title {
            self.say_busy(t, cx);
        }
        title.is_none()
    }

    pub(super) fn say_busy(&mut self, doing: &str, cx: &mut Context<Self>) {
        self.show_problem(Problem::new("Nothing was changed", format!("This isn't finished yet: {doing}. Try again after that.")), cx);
    }

    /// Who hears the answer, while the question is open.
    fn askers(&self) -> Option<Rc<Askers>> {
        self.actions.quitting.upgrade().filter(|_| self.actions.ask.is_some())
    }

    fn ask_quit(&mut self, asker: Option<oneshot::Sender<bool>>, cx: &mut Context<Self>) {
        if let Some(askers) = self.askers() {
            return askers.borrow_mut().extend(asker);
        }
        let askers = Rc::new(RefCell::new(Vec::from_iter(asker)));
        self.actions.quitting = Rc::downgrade(&askers);
        let running = self.actions.work.read(cx).running().map(|j| j.title.to_string()).collect();
        self.ask(
            Ask {
                title: format!("Quit {} now?", crate::channel::name()),
                words: "This is still running. Quitting cancels this work. If Stop on close is on, the VM and its containers will also stop.".into(),
                lists: vec![(String::new(), running, false)],
                extra: None,
                go: "Stop and quit".into(),
                go_extra: None,
                act: Rc::new(move |t, _, _, cx| t.stop_and_quit(askers.take(), cx)),
            },
            cx,
        );
        // Once it has finished by itself there's nothing left to ask, and a log out may be waiting.
        cx.spawn(async move |this, cx| {
            idle(cx).await;
            let _ = this.update(cx, |t, cx| {
                if let Some(askers) = t.askers() {
                    t.actions.ask = None;
                    t.stop_and_quit(askers.take(), cx);
                }
            });
        })
        .detach();
    }

    /// Every job gets to tidy up: a half copied volume is deleted, and a container that was being updated is back.
    fn stop_and_quit(&mut self, askers: Vec<oneshot::Sender<bool>>, cx: &mut Context<Self>) {
        self.actions.work.clone().update(cx, |w, cx| {
            let running: Vec<u64> = w.running().map(|j| j.id).collect();
            running.into_iter().for_each(|id| w.cancel(id, cx));
        });
        cx.spawn(async move |_, cx| {
            idle(cx).await;
            // With a yes, macOS goes on with the log out and ends the app itself.
            if askers.into_iter().filter_map(|a| a.send(true).ok()).count() == 0 {
                let _ = cx.update(|cx| cx.quit());
            }
        })
        .detach();
    }

    pub(super) fn show_problem(&mut self, p: Problem, cx: &mut Context<Self>) {
        let text = if p.hint.is_empty() { p.title } else { format!("{}. {}", p.title, p.hint) };
        self.show_toast(Toast { text: text.into(), details: None, info: false }, cx);
    }

    /// Everything of ours that lies over the window.
    pub(super) fn render_actions(&mut self, window: &mut Window, cx: &mut Context<Self>) -> Vec<AnyElement> {
        if self.section != Section::Containers || self.selected.is_some() {
            self.actions.services = None;
        }
        self.actions.clean.shown &= self.section == Section::CleanUp;
        let active = window.is_window_active();
        if !std::mem::replace(&mut self.actions.active, active) && active {
            self.load_details(cx);
            if self.unmeasured && self.section == Section::Volumes {
                self.refresh.unbounded_send(()).ok();
            }
        }
        [self.render_work(cx), self.render_pull_sheet(window, cx), self.render_run_sheet(window, cx), self.render_rename(window, cx), self.render_new_volume(window, cx), self.render_ask(window, cx)].into_iter().flatten().collect()
    }

    /// Called when the lists have changed. Without news that's only how long ago something was.
    pub(super) fn lists_changed(&mut self, news: bool, cx: &mut Context<Self>) {
        if news {
            self.clean_up_changed(cx);
        }
        self.show_expected(cx);
    }

    /// Selects what a job has just made, once it's in a list.
    pub(super) fn show_expected(&mut self, cx: &mut Context<Self>) {
        let found = match &self.actions.expected {
            Some(About::Pull { image, .. } | About::Image(image)) => self.images.iter().find(|i| i.tags.contains(image)).map(|i| i.id.clone()).map(|id| {
                if self.section == Section::Images && self.selected_image.is_none() {
                    self.selected_image = Some(id);
                }
            }),
            Some(About::Container(id)) => self.containers.iter().find(|c| c.id == *id).map(|c| c.id.clone()).map(|id| {
                // An updated container took the place of the one that was selected.
                let gone = self.selected.as_ref().is_none_or(|s| !self.containers.iter().any(|c| c.id == *s));
                if self.section == Section::Containers && gone {
                    self.selected = Some(id);
                }
            }),
            Some(About::Volume(name)) => self.volumes.iter().find(|v| v.name == *name).map(|v| v.name.clone()).map(|name| {
                if self.section == Section::Volumes {
                    self.selected_volume = Some(name);
                    self.keep_tab();
                }
            }),
            _ => None,
        };
        if found.is_some() {
            self.actions.expected = None;
            cx.notify();
        }
    }

    /// Whether what a job is about is on screen, so its end needn't be announced.
    fn watching(&self, job: &Job) -> bool {
        match &job.about {
            About::Pull { .. } => self.section == Section::Images && self.selected_image.is_none() && self.actions.pull == Some(job.id),
            About::Project(name) => self.section == Section::Containers && self.selected.is_none() && self.selected_project.as_ref() == Some(name),
            About::CleanUp => self.section == Section::CleanUp,
            About::Container(id) => self.section == Section::Containers && self.selected.as_ref() == Some(id),
            About::Run(_) | About::Image(_) | About::Volume(_) | About::Files(_) => false,
        }
    }

    fn job_ended(&mut self, id: u64, cx: &mut Context<Self>) {
        let work = self.actions.work.clone();
        let Some((about, state, watching)) = work.read(cx).job(id).map(|j| (j.about.clone(), j.state.clone(), self.watching(j) || self.actions.work_open)) else { return };
        let about_clean = about == About::CleanUp;
        let into = if let About::Files(name) = &about { Some(name.clone()) } else { None };
        if let About::Run(_) = about {
            if self.run_ended(id, &state, cx) {
                return cx.notify();
            }
        }
        match state {
            State::Done(done) => {
                if watching && matches!(about, About::Project(_) | About::Container(_)) {
                    self.show_info(done.words.clone(), cx);
                }
                if watching {
                    self.actions.expected = Some(done.made.unwrap_or(about));
                    self.show_expected(cx);
                } else {
                    // What was just made is shown, if that's the list on screen.
                    if let Some(made) = done.made.filter(|_| matches!(about, About::Volume(_) | About::Image(_))) {
                        self.actions.expected = Some(made);
                        self.show_expected(cx);
                    }
                    self.show_info(done.words, cx);
                }
            }
            State::Failed(p) if !watching => self.show_problem(p, cx),
            _ => {}
        }
        if about_clean {
            self.clean_up_changed(cx);
        }
        if let Some(name) = into {
            self.files_changed(&name, cx);
        }
        cx.notify();
    }

    /// Goes to what a job is about.
    pub(super) fn show_job(&mut self, id: u64, window: &mut Window, cx: &mut Context<Self>) {
        let Some((about, state)) = self.actions.work.read(cx).job(id).map(|j| (j.about.clone(), j.state.clone())) else { return };
        self.actions.work_open = false;
        let about = match &state {
            State::Done(done) => done.made.clone().unwrap_or(about),
            _ => about,
        };
        match about {
            About::Pull { image, .. } => {
                let here = self.images.iter().find(|i| i.tags.contains(&image)).map(|i| i.id.clone()).filter(|_| state != State::Running);
                self.go_to(Section::Images, &here.map_or(Row::Pull(id.to_string()), Row::Image), window, cx);
            }
            About::Run(spec) => {
                let running = state == State::Running;
                self.reopen_run(*spec, running.then_some(id), if let State::Failed(p) = state { Some(p) } else { None }, window, cx);
            }
            About::Container(id) => self.go_to(Section::Containers, &Row::Container(id, true), window, cx),
            About::Project(name) => self.go_to(Section::Containers, &Row::Project(name), window, cx),
            About::CleanUp => self.open_section(Section::CleanUp, cx),
            About::Image(name) => {
                if let Some(i) = self.images.iter().find(|i| i.id == name || i.tags.contains(&name)).map(|i| i.id.clone()) {
                    self.go_to(Section::Images, &Row::Image(i), window, cx);
                }
            }
            About::Volume(name) => self.go_to(Section::Volumes, &Row::Volume(name), window, cx),
            About::Files(name) => {
                self.tab = Tab::Files;
                if self.volumes.iter().any(|v| v.name == name) {
                    self.go_to(Section::Volumes, &Row::Volume(name), window, cx);
                } else {
                    self.go_to(Section::Containers, &Row::Container(name, true), window, cx);
                }
            }
        }
        cx.notify();
    }

    /// The line in the sidebar that says something is running, or has failed. It opens the list.
    pub(super) fn work_line(&self, narrow: bool, cx: &mut Context<Self>) -> Option<AnyElement> {
        let work = self.actions.work.read(cx);
        let running: Vec<&Job> = work.running().collect();
        let failed = work.jobs.iter().filter(|j| matches!(j.state, State::Failed(_))).count();
        let (mark, color, label) = match running[..] {
            [] if failed == 0 => return None,
            [] => ("alert", red(), format!("{failed} failed")),
            [one] => ("loading", accent(), one.title.to_string()),
            ref many => ("loading", accent(), format!("{} things running", many.len())),
        };
        let fractions: Vec<f32> = running.iter().filter_map(|j| j.progress.fraction).collect();
        let fraction = (!fractions.is_empty() && fractions.len() == running.len()).then(|| fractions.iter().sum::<f32>() / fractions.len() as f32);
        Some(
            div()
                .flex_none()
                .px_2()
                .pb_1()
                .child(
                    div()
                        .id("work")
                        .access(|a| {
                            let a = a.label(label.clone());
                            match fraction {
                                Some(f) => a.value(format!("{:.0}%", f * 100.)),
                                // How it goes on changes all the time, that it failed is news.
                                None if running.is_empty() => a.said(false),
                                None => a,
                            }
                        })
                        .flex()
                        .flex_col()
                        .justify_center()
                        .gap(px(5.))
                        .h(px(38.))
                        .px(px(if narrow { 6. } else { 12. }))
                        .rounded_lg()
                        .cursor_pointer()
                        .tooltip(tip(label.clone()))
                        .when(self.actions.work_open, |d| d.bg(white(0.06)))
                        .hover(|s| s.bg(white(0.035)))
                        .child(
                            div()
                                .flex()
                                .items_center()
                                .gap(px(if narrow { 5. } else { 10. }))
                                .when(narrow, |d| d.justify_center())
                                .child(icon(mark, 14.).text_color(color))
                                .when(!narrow, |d| d.child(div().flex_1().min_w_0().truncate().text_xs().text_color(text()).child(label)))
                                .children(fraction.map(|f| div().flex_none().text_xs().text_color(muted()).child(format!("{:.0}%", f * 100.)))),
                        )
                        .when(!running.is_empty(), |d| d.child(kit::bar(fraction, accent(), 2.)))
                        .on_click(cx.listener(|t, _, _, cx| {
                            t.actions.work_open = !t.actions.work_open;
                            cx.notify();
                        })),
                )
                .into_any_element(),
        )
    }

    /// The list of what runs and what became of the last ones.
    fn render_work(&mut self, cx: &mut Context<Self>) -> Option<AnyElement> {
        if !self.actions.work_open {
            return None;
        }
        let work = self.actions.work.read(cx);
        let finished = work.jobs.iter().any(|j| !j.running());
        let mut rows: Vec<(u64, SharedString, String, State, Option<f32>)> = work.jobs.iter().map(|j| (j.id, j.title.clone(), j.progress.note.clone(), j.state.clone(), j.progress.fraction)).collect();
        // What runs comes first, then the newest.
        rows.sort_by_key(|r| (r.3 != State::Running, std::cmp::Reverse(r.0)));
        let mut list = div().id("work-list").flex().flex_col().gap(px(2.)).max_h(px(320.)).overflow_y_scroll();
        for (id, title, note, state, fraction) in rows {
            let running = state == State::Running;
            let (mark, title, note): (Svg, SharedString, String) = match state {
                State::Running => (icon("loading", 14.).text_color(accent()), title, note),
                State::Done(done) => (icon("check", 14.).text_color(green()), done.words.into(), String::new()),
                State::Failed(p) => (icon("alert", 14.).text_color(red()), p.title.into(), p.hint),
                State::Canceled => (icon("x", 14.).text_color(muted()), title, "Canceled".into()),
            };
            list = list.child(
                div()
                    .id(("job", id))
                    .flex()
                    .items_start()
                    .gap(px(10.))
                    .pl_2()
                    .pr_1()
                    .py(px(6.))
                    .rounded_lg()
                    .cursor_pointer()
                    .hover(|s| s.bg(white(0.04)))
                    .child(div().pt(px(3.)).child(mark))
                    .child(
                        div()
                            .flex()
                            .flex_col()
                            .flex_1()
                            .min_w_0()
                            .child(div().truncate().text_sm().text_color(text()).child(title))
                            .when(!note.is_empty(), |d| d.child(div().text_xs().text_color(muted()).child(note)))
                            .when(running, |d| d.child(div().mt(px(6.)).child(kit::bar(fraction, accent(), 3.)))),
                    )
                    .child(icon_button(format!("job-x-{id}"), "x", 11., if running { "Cancel" } else { "Take off the list" }).on_click(cx.listener(move |t, _, _, cx| {
                        cx.stop_propagation();
                        t.actions.work.clone().update(cx, |w, cx| if running { w.cancel(id, cx) } else { w.forget(id, cx) });
                    })))
                    .on_click(cx.listener(move |t, _, window, cx| t.show_job(id, window, cx))),
            );
        }
        let empty = self.actions.work.read(cx).jobs.is_empty();
        let backdrop = div().id("work-backdrop").absolute().inset_0().occlude().on_click(cx.listener(|t, _, _, cx| {
            t.actions.work_open = false;
            cx.notify();
        }));
        let popover = div()
            .id("work-popover")
            .access(|a| a.role(AccessRole::Dialog).label("Running work"))
            .absolute()
            .left(px(10.))
            .bottom(px(46.))
            .w(px(320.))
            .flex()
            .flex_col()
            .gap_1()
            .p_2()
            .rounded_xl()
            .bg(card())
            .border_1()
            .border_color(white(0.1))
            .shadow_lg()
            .occlude()
            .child(
                div().flex().items_center().h(px(24.)).pl_2().child(div().flex_1().text_xs().text_color(muted()).child("Running work")).when(finished, |d| {
                    d.child(div().id("work-clear").px_2().py(px(2.)).rounded_md().text_xs().text_color(muted()).cursor_pointer().hover(|s| s.bg(white(0.06)).text_color(text())).child("Clear finished").on_click(cx.listener(|t, _, _, cx| {
                        t.actions.work.clone().update(cx, |w, cx| w.forget_finished(cx));
                    })))
                }),
            )
            .when(empty, |d| d.child(div().px_2().pb_2().text_sm().text_color(muted()).child("Nothing is running.")))
            .child(list);
        Some(div().absolute().inset_0().child(backdrop).child(popover).into_any_element())
    }

    /// The buttons that help against a problem.
    pub(super) fn remedy_button(&self, id: &'static str, p: &Problem, cx: &mut Context<Self>) -> Option<AnyElement> {
        let copied = |command: &str| self.copied.as_ref().is_some_and(|c| c.as_ref() == command);
        let button = match p.remedy.clone()? {
            Remedy::Copy(command) => {
                let label = if copied(&command) { "Copied".to_string() } else { format!("Copy “{command}”") };
                button(id, &label, false).on_click(cx.listener(move |t, _, _, cx| t.copy(command.clone(), cx)))
            }
            Remedy::Open(page) => button(id, "See its tags", false).on_click(move |_, _, _| crate::mac::open(&page)),
            Remedy::Intel => button(id, "Pull for Intel", true).on_click(cx.listener(|t, _, _, cx| t.pull_again(Some(Some("linux/amd64")), cx))),
            Remedy::CleanUp => button(id, "Clean up", true).on_click(cx.listener(|t, _, _, cx| t.open_clean_up(cx))),
        };
        Some(button.cursor_pointer().into_any_element())
    }
}

#[cfg(test)]
pub(super) mod tests {
    use super::*;
    use crate::work::{Outcome, Report};

    /// A job that only ends when it's canceled.
    pub fn endless(r: &Report) -> Outcome {
        while !r.cancel.canceled() {
            std::thread::sleep(Duration::from_millis(5));
        }
        Err(Problem::new("Canceled", ""))
    }

    #[::core::prelude::v1::test]
    fn quitting_asks_first_while_something_runs() {
        let mut app = TestAppContext::single();
        app.executor().allow_parking();
        let (root, cx) = app.add_window_view(|window, cx| Root::new(window, cx));
        cx.run_until_parked();
        cx.update(|_, cx| cx.defer(quit));
        cx.run_until_parked();
        root.update(cx, |t, cx| {
            assert!(t.actions.ask.is_none(), "with nothing running there's nothing to ask");
            t.actions.work.clone().update(cx, |w, cx| w.start(About::Volume("a".into()), "Cloning a", cx, endless));
        });
        cx.update(|_, cx| cx.defer(quit));
        cx.run_until_parked();
        root.update(cx, |t, cx| {
            assert_eq!(t.actions.ask.take().expect("a question").lists[0].1, ["Cloning a"]);
            assert_eq!(t.actions.work.read(cx).running().count(), 1, "asking stops nothing");
            t.stop_and_quit(Vec::new(), cx);
        });
        let busy = |cx: &mut VisualTestContext| {
            cx.run_until_parked();
            cx.executor().advance_clock(Duration::from_millis(200));
            root.read_with(cx, |t, cx| t.actions.work.read(cx).running().count() > 0)
        };
        for _ in 0..200 {
            if !busy(cx) {
                return;
            }
            std::thread::sleep(Duration::from_millis(5));
        }
        panic!("the job still runs");
    }

    /// The Dock and macOS ask from outside, and may be waiting.
    #[::core::prelude::v1::test]
    fn whoever_waits_for_the_end_hears_a_yes_or_a_no() {
        let mut app = TestAppContext::single();
        app.executor().allow_parking();
        let (root, cx) = app.add_window_view(|window, cx| Root::new(window, cx));
        cx.run_until_parked();
        assert!(cx.cx.update(asked_to_quit).is_none(), "nothing runs, so nobody has to wait");
        root.update(cx, |t, cx| t.actions.work.clone().update(cx, |w, cx| w.start(About::Volume("a".into()), "Cloning a", cx, endless)));
        let mut asked = cx.cx.update(asked_to_quit).expect("something runs");
        let mut again = cx.cx.update(asked_to_quit).expect("and still does");
        cx.run_until_parked();
        assert_eq!((asked.try_recv(), again.try_recv()), (Ok(None), Ok(None)), "nobody has answered yet");
        cx.simulate_keystrokes("escape");
        cx.run_until_parked();
        assert!(asked.try_recv().is_err() && again.try_recv().is_err(), "a question that's gone is a no");
        let mut asked = cx.cx.update(asked_to_quit).expect("it wasn't stopped");
        cx.run_until_parked();
        cx.simulate_keystrokes("enter");
        for _ in 0..200 {
            cx.run_until_parked();
            cx.executor().advance_clock(Duration::from_millis(200));
            if asked.try_recv() == Ok(Some(true)) {
                return;
            }
            std::thread::sleep(Duration::from_millis(5));
        }
        panic!("nobody heard the yes");
    }
}
