//! Making, changing and tidying things: what those screens remember, and the list of everything that runs.
use super::*;
use crate::work::{Ended, Job, Problem, Remedy, State, Work};

/// Kept apart from `Root`'s own fields, because it's only the business of the files named below.
pub(super) struct Actions {
    pub work: Entity<Work>,
    /// The list of running work is open.
    pub work_open: bool,
    pub menu: Option<kit::OpenMenu>,
    pub pull_sheet: Option<pulling::PullSheet>,
    /// The pull in the detail pane.
    pub pull: Option<u64>,
    pub run: Option<running::RunSheet>,
    /// Selected as soon as it turns up in a list.
    pub expected: Option<About>,
}

impl Actions {
    pub fn new(cx: &mut Context<Root>) -> Actions {
        let work = Work::shared(cx);
        cx.observe(&work, |_, _, cx| cx.notify()).detach();
        cx.subscribe(&work, |t, _, ended: &Ended, cx| t.job_ended(ended.0, cx)).detach();
        Actions { work, work_open: false, menu: None, pull_sheet: None, pull: None, run: None, expected: None }
    }
}

impl Root {
    /// Everything of ours that lies over the window.
    pub(super) fn render_actions(&mut self, window: &mut Window, cx: &mut Context<Self>) -> Vec<AnyElement> {
        [self.render_work(cx), self.render_pull_sheet(window, cx), self.render_run_sheet(window, cx), self.render_menu(cx)].into_iter().flatten().collect()
    }

    /// Called when the lists have changed.
    pub(super) fn lists_changed(&mut self, cx: &mut Context<Self>) {
        let found = match &self.actions.expected {
            Some(About::Pull { image, .. } | About::Image(image)) => self.images.iter().find(|i| i.tags.contains(image)).map(|i| i.id.clone()).map(|id| {
                if self.section == Section::Images && self.selected_image.is_none() {
                    self.selected_image = Some(id);
                }
            }),
            Some(About::Container(id)) => self.containers.iter().find(|c| c.id == *id).map(|c| c.id.clone()).map(|id| {
                if self.section == Section::Containers && self.selected.is_none() {
                    self.selected = Some(id);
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
            _ => false,
        }
    }

    fn job_ended(&mut self, id: u64, cx: &mut Context<Self>) {
        let work = self.actions.work.clone();
        let Some((about, state, watching)) = work.read(cx).job(id).map(|j| (j.about.clone(), j.state.clone(), self.watching(j) || self.actions.work_open)) else { return };
        if let About::Run(_) = about {
            if self.run_ended(id, &state, cx) {
                return cx.notify();
            }
        }
        match state {
            State::Done(done) => {
                if watching {
                    self.actions.expected = Some(done.made.unwrap_or(about));
                    self.lists_changed(cx);
                } else {
                    self.show_info(done.words, cx);
                }
            }
            State::Failed(p) if !watching => self.show_error(if p.hint.is_empty() { p.title } else { format!("{}. {}", p.title, p.hint) }, cx),
            _ => {}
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
                self.section = Section::Images;
                self.actions.pull = Some(id);
                self.selected_image = self.images.iter().find(|i| i.tags.contains(&image)).map(|i| i.id.clone()).filter(|_| !self.is_running(id, cx));
            }
            About::Run(spec) => {
                let running = state == State::Running;
                self.reopen_run(*spec, running.then_some(id), if let State::Failed(p) = state { Some(p) } else { None }, window, cx);
            }
            About::Container(id) => {
                self.section = Section::Containers;
                self.selected = Some(id);
            }
            _ => {}
        }
        cx.notify();
    }

    pub(super) fn is_running(&self, id: u64, cx: &App) -> bool {
        self.actions.work.read(cx).job(id).is_some_and(Job::running)
    }

    /// The line in the sidebar that says something is running, or has failed. It opens the list.
    pub(super) fn work_line(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        let work = self.actions.work.read(cx);
        let running: Vec<&Job> = work.running().collect();
        let failed = work.jobs.iter().filter(|j| matches!(j.state, State::Failed(_))).count();
        let (name, color, label) = match running[..] {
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
                        .flex()
                        .flex_col()
                        .justify_center()
                        .gap(px(5.))
                        .h(px(38.))
                        .pl_3()
                        .pr_3()
                        .rounded_lg()
                        .cursor_pointer()
                        .when(self.actions.work_open, |d| d.bg(white(0.06)))
                        .hover(|s| s.bg(white(0.035)))
                        .child(
                            div()
                                .flex()
                                .items_center()
                                .gap(px(10.))
                                .child(icon(name, 14.).text_color(color))
                                .child(div().flex_1().min_w_0().truncate().text_xs().text_color(text()).child(label))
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
            Remedy::CleanUp => return None,
        };
        Some(button.cursor_pointer().into_any_element())
    }
}
