//! Settings: how Firdock and the Mac work together, what the VM may use, Docker's own settings, updates, and
//! starting over. Everything shown is read from the Mac when the page opens and after each change (`setup.rs`).
use super::controls::*;
use super::*;
use crate::setup::{self, Config, Mistake, Step};
use serde_json::Value;

const LOOK_AGAIN: Duration = Duration::from_secs(2);
/// What has to be typed before everything is deleted.
const RESET_WORD: &str = "delete";
const STEPS: [&str; 8] = ["context", "current", "path", "ssh", "socket", "domains", "https", "login"];

#[derive(Clone, Copy, PartialEq)]
pub(super) enum Page {
    General,
    Resources,
    Docker,
    Updates,
    Reset,
}

const PAGES: [(Page, &str); 5] = [(Page::General, "General"), (Page::Resources, "Resources"), (Page::Docker, "Docker engine"), (Page::Updates, "Updates"), (Page::Reset, "Reset")];

/// What the user is asked before it's done.
#[derive(Clone, Copy, PartialEq)]
pub(super) enum Question {
    Restart,
    ApplyDocker,
    BuiltInDocker,
    Defaults,
    Undo,
    Reset,
}

pub(super) struct State {
    page: Page,
    pub steps: HashMap<String, Step>,
    /// Steps that are being looked at for the first time, or changed.
    pub busy: HashSet<String>,
    pub errors: HashMap<String, String>,
    config: Option<Config>,
    error: Option<String>,
    /// A slider that's being moved, and where it is.
    moving: Option<(&'static str, u64)>,
    /// The VM's processors in use, as of the last two looks.
    cpu: Option<f32>,
    looking: bool,
    /// The window is in front, so somebody may be looking.
    pub active: bool,
    pub question: Option<Question>,
    /// What's shown is known, or on its way.
    pub looked: bool,
    /// What's going on that keeps everything else on the page waiting.
    working: Option<&'static str>,
    mistake: Option<Mistake>,
    applied: bool,
    word: Entity<TextInput>,
    editor: Entity<CodeField>,
}

impl State {
    pub(super) fn new(cx: &mut Context<Root>) -> State {
        let word = cx.new(|cx| TextInput::new(RESET_WORD, cx));
        let editor = cx.new(CodeField::new);
        cx.observe(&word, |_, _, cx| cx.notify()).detach();
        cx.observe(&editor, |t, e, cx| {
            // Said while it's written, so nothing broken gets as far as Docker.
            let text = e.read(cx).text().to_string();
            t.setup.mistake = crate::json_text::object(&text).err().map(|m| Mistake { says: m.says, place: Some((m.line, m.column)) });
            t.setup.applied &= t.setup.config.as_ref().is_some_and(|c| c.docker == text);
            cx.notify();
        })
        .detach();
        State {
            page: Page::General,
            steps: HashMap::new(),
            busy: HashSet::new(),
            errors: HashMap::new(),
            config: None,
            error: None,
            moving: None,
            cpu: None,
            looking: false,
            active: true,
            question: None,
            looked: false,
            working: None,
            mistake: None,
            applied: false,
            word,
            editor,
        }
    }
}

impl State {
    /// The field that a question begins with.
    pub(super) fn field(&self, cx: &App) -> Option<FocusHandle> {
        (self.question == Some(Question::Reset)).then(|| self.word.read(cx).focus.clone())
    }
}

impl Root {
    pub fn open_settings(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let at = SECTIONS.iter().position(|s| s.0 == Section::Settings);
        self.go_to_section(at.unwrap_or(0), window, cx);
    }

    /// Finds out how everything is, in the background.
    fn look(&mut self, cx: &mut Context<Self>) {
        self.setup.looked = true;
        self.look_at_steps(&STEPS, cx);
        self.load_config(cx);
        self.look_at_use(cx);
    }

    /// Someone comes back from a terminal or from System Settings, where they may have changed something.
    pub(super) fn window_activated(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.setup.active = window.is_window_active();
        if self.setup.active && self.section == Section::Settings && self.setup.working.is_none() {
            self.look(cx);
        }
    }

    /// Finds out how these steps are, in the background.
    pub(super) fn look_at_steps(&mut self, names: &'static [&'static str], cx: &mut Context<Self>) {
        self.setup.busy.extend(names.iter().filter(|n| !self.setup.steps.contains_key(**n)).map(|n| n.to_string()));
        let (tx, mut rx) = unbounded();
        cx.background_spawn(async move {
            setup::look(names, |name, state| {
                let _ = tx.unbounded_send((name, state));
            })
        })
        .detach();
        cx.spawn(async move |this, cx| {
            while let Some((name, state)) = rx.next().await {
                let _ = this.update(cx, |t, cx| {
                    t.setup.busy.remove(&name);
                    match state {
                        Ok(s) => {
                            t.setup.steps.insert(name, s);
                        }
                        Err(e) => {
                            t.setup.errors.insert(name, e);
                        }
                    }
                    cx.notify();
                });
            }
        })
        .detach();
    }

    pub(super) fn change_step(&mut self, name: &'static str, on: bool, cx: &mut Context<Self>) {
        if !self.setup.busy.insert(name.into()) {
            return;
        }
        self.setup.errors.remove(name);
        cx.notify();
        cx.spawn(async move |this, cx| {
            let (state, done) = cx.background_spawn(async move { setup::change(name, on) }).await;
            let _ = this.update(cx, |t, cx| {
                t.setup.busy.remove(name);
                t.step_done(name, state, done);
                // One leads to another: docker can't use a context that isn't there.
                match name {
                    "context" => t.look_at_steps(&["current"], cx),
                    "current" => t.look_at_steps(&["context"], cx),
                    _ => {}
                }
                cx.notify();
            });
        })
        .detach();
    }

    pub(super) fn step_done(&mut self, name: &str, state: Option<Step>, done: Result<(), String>) {
        if let Some(s) = state {
            self.setup.steps.insert(name.into(), s);
        }
        match done {
            Ok(()) => self.setup.errors.remove(name),
            Err(e) => self.setup.errors.insert(name.into(), e),
        };
    }

    fn load_config(&mut self, cx: &mut Context<Self>) {
        self.with_config(None, cx, |_| setup::config());
    }

    /// Does something that ends in how the settings are then.
    fn with_config(&mut self, working: Option<&'static str>, cx: &mut Context<Self>, f: impl FnOnce(()) -> Result<Config, String> + Send + 'static) {
        self.setup.working = working.or(self.setup.working);
        cx.notify();
        cx.spawn(async move |this, cx| {
            let r = cx.background_spawn(async move { f(()) }).await;
            let _ = this.update(cx, |t, cx| {
                if working.is_some() {
                    t.setup.working = None;
                }
                t.setup.moving = None;
                match r {
                    Ok(c) => t.show_config(c, cx),
                    Err(e) => t.setup.error = Some(e),
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn show_config(&mut self, c: Config, cx: &mut Context<Self>) {
        // What someone is writing isn't replaced under their hands.
        let untouched = self.setup.config.as_ref().is_none_or(|old| old.docker == self.setup.editor.read(cx).text());
        if untouched && c.docker != self.setup.editor.read(cx).text() {
            self.setup.editor.update(cx, |e, cx| e.set(&c.docker, cx));
        }
        self.setup.error = None;
        self.setup.config = Some(c);
    }

    fn save_setting(&mut self, name: &'static str, value: String, cx: &mut Context<Self>) {
        self.with_config(None, cx, move |_| setup::set(name, Some(&value)));
    }

    /// Follows what the VM uses for as long as someone looks at it.
    fn look_at_use(&mut self, cx: &mut Context<Self>) {
        if std::mem::replace(&mut self.setup.looking, true) {
            return;
        }
        cx.spawn(async move |this, cx| {
            let mut last = None;
            loop {
                let vm = cx.background_spawn(async move { data::overview().and_then(|o| Some((data::cpu_time(o.vm_pid?)?, data::footprint(o.vm_pid?)?))) }).await;
                let (now, memory) = (vm.map(|v| (std::time::Instant::now(), v.0)), vm.map(|v| v.1));
                let used = last.zip(now).map(|((then, before), (at, after)): ((std::time::Instant, Duration), (std::time::Instant, Duration))| after.saturating_sub(before).as_secs_f32() / (at - then).as_secs_f32().max(0.1));
                last = now;
                let go_on = this.update(cx, |t, cx| {
                    // Only a change on screen is worth a redraw.
                    let shown = |c: Option<f32>, m: Option<u64>| (c.map(|c| (c * 10.).round() as i32), m.map(data::fmt_bytes));
                    if shown(t.setup.cpu, t.vm_memory) != shown(used, memory) {
                        (t.setup.cpu, t.vm_memory) = (used, memory);
                        cx.notify();
                    }
                    t.setup.looking = t.setup.active && t.section == Section::Settings && t.setup.page == Page::Resources;
                    t.setup.looking
                });
                if !go_on.unwrap_or(false) {
                    return;
                }
                cx.background_executor().timer(LOOK_AGAIN).await;
            }
        })
        .detach();
    }

    pub(super) fn render_settings(&mut self, cx: &mut Context<Self>) -> AnyElement {
        if !self.setup.looked {
            self.look(cx);
        }
        let page = self.setup.page;
        let mut bar = top_bar().child(pane_title("Settings".into()));
        for (p, label) in PAGES {
            bar = bar.child(choice(format!("page-{label}"), label, p == page).access(|a| a.role(AccessRole::Tab)).on_click(cx.listener(move |t, _, window, cx| {
                t.setup.page = p;
                t.setup.applied = false;
                if p == Page::Resources {
                    t.look_at_use(cx);
                }
                if p == Page::Docker {
                    window.focus(&t.setup.editor.read(cx).focus);
                }
                cx.notify();
            })));
        }
        let content = match page {
            Page::General => self.general(cx),
            Page::Resources => self.vm_resources(cx),
            Page::Docker => self.docker_settings(cx),
            Page::Updates => self.updates(cx),
            Page::Reset => self.reset_page(cx),
        };
        let error = self.setup.error.clone();
        div()
            .flex()
            .flex_col()
            .flex_1()
            .min_w_0()
            .h_full()
            .child(bar)
            .child(
                div().id("settings").flex().flex_col().flex_1().min_h_0().overflow_y_scroll().px_4().pt_1().pb_6().child(
                    div()
                        .flex()
                        .flex_col()
                        .flex_none()
                        .w_full()
                        .when(page == Page::Docker, |d| d.h_full())
                        .max_w(px(680.))
                        .children(error.map(|e| div().mt_3().child(line(Line::Error(e)))))
                        .child(content),
                ),
            )
            .into_any_element()
    }

    /// The row of a step, with its switch. `hint` says what turning it on does.
    fn setup_row(&mut self, name: &'static str, title: &str, hint: &str, cx: &mut Context<Self>) -> AnyElement {
        let step = self.setup.steps.get(name).cloned();
        let (busy, on) = (self.setup.busy.contains(name), step.as_ref().is_some_and(|s| s.on));
        let says = match &step {
            None => "Looking…".into(),
            Some(_) if busy && matches!(name, "socket" | "domains" | "https") => "macOS asks for a password in its own window…".into(),
            Some(_) if busy => "One moment…".into(),
            Some(s) if s.on || hint.is_empty() => s.says.clone(),
            Some(s) => format!("{} {hint}", s.says),
        };
        let mut lines = vec![Line::Says(says)];
        lines.extend(step.as_ref().and_then(|s| s.problem.clone()).map(Line::Problem));
        lines.extend(self.setup.errors.get(name).cloned().map(Line::Error));
        let toggle = switch(format!("set-{name}"), on, busy).on_click(cx.listener(move |t, _, _, cx| t.change_step(name, !on, cx)));
        setting_row(title, lines, toggle).into_any_element()
    }

    fn general(&mut self, cx: &mut Context<Self>) -> Div {
        let (name, context) = (crate::channel::name(), crate::channel::context());
        let terminal = vec![
            self.setup_row("current", &format!("Use {name} for docker"), &format!("Turned on, it goes to {name}, in every terminal window."), cx),
            self.setup_row("context", "Docker context", "It leaves the one you use now alone.", cx),
            self.setup_row("path", "Commands in the terminal", &format!("This adds {context} to its PATH, with one line in your shell's startup file."), cx),
            self.setup_row("ssh", "ssh into Linux machines", "This adds one line to ~/.ssh/config. Editors and rsync use it too.", cx),
            self.setup_row("socket", "Docker's usual socket", "Testcontainers and some editors only look there. macOS asks for an administrator's password.", cx),
        ];
        let browser = vec![
            self.setup_row("domains", "Domains for containers", "This adds a file in /etc/resolver, and macOS asks for an administrator's password.", cx),
            self.setup_row("https", "Trusted HTTPS", "macOS asks for your password, and then trusts Firdock's certificate, for these names only.", cx),
        ];
        let stop = self.setup.config.as_ref().is_some_and(|c| c.is("stop_on_close", &json!(true)));
        let close = setting_row(
            "Stop on close",
            vec![Line::Says("Closing the last window or quitting stops the VM and all containers. Minimize the window to keep them running.".into())],
            switch("set-stop-on-close", stop, self.setup.config.is_none() || self.setup.working.is_some()).on_click(cx.listener(move |t, _, _, cx| {
                t.with_config(Some("Saving…"), cx, move |_| setup::set("stop_on_close", Some(if stop { "off" } else { "on" })));
            })),
        );
        let login = vec![
            self.setup_row("login", "Start on login", "Turned on, it waits in the menu bar without opening a window.", cx),
            close.into_any_element(),
        ];
        let import = setting_row(
            "Copy from another engine",
            vec![Line::Says("Containers, images and volumes from OrbStack or Docker Desktop. Nothing changes there.".into())],
            button("set-import", "Import…", false).on_click(cx.listener(|t, _, _, cx| t.open_import(cx))),
        );
        let again = setting_row(
            "First steps",
            vec![Line::Says("The sheet from the first day, with all of this in one go.".into())],
            button("set-welcome", "Open", false).on_click(cx.listener(|t, _, _, cx| t.open_welcome(cx))),
        );
        div()
            .flex()
            .flex_col()
            .child(section_label("Terminal"))
            .child(rows(terminal))
            .child(section_label("Browser"))
            .child(rows(browser))
            .child(section_label("Start and stop"))
            .child(rows(login))
            .child(section_label("More"))
            .child(rows(vec![import.into_any_element(), again.into_any_element()]))
    }

    fn vm_resources(&mut self, cx: &mut Context<Self>) -> Div {
        let Some(c) = self.setup.config.clone() else { return div().mt_4().text_xs().text_color(muted()).child("Looking…") };
        let on = self.engine == Engine::Running && !self.asleep;
        let gb = 1u64 << 30;
        let memory = self.vm_memory.filter(|_| on);
        let cpu = self.setup.cpu.filter(|_| on);
        let used = |now: Option<String>| now.unwrap_or(if on { "Measuring…" } else { "Nothing is used while the VM is off." }.into());
        let limits = vec![
            self.limit_row(&c, "memory_gib", "Memory limit", memory.map(|m| m as f32 / gb as f32), |v| format!("{v} GB"), used(memory.map(|m| format!("{} used now.", data::fmt_bytes(m)))), cx),
            self.limit_row(&c, "cpus", "CPU limit", cpu, |v| if v == 1 { "1 core".into() } else { format!("{v} cores") }, used(cpu.map(|u| if u < 0.05 { "Next to nothing used now.".into() } else { format!("{u:.1} in use now.") })), cx),
        ];
        let sleep = c.number("idle_secs");
        let source = c.get("idle_secs").and_then(|s| s.source.as_deref());
        let mut times = vec![(Value::Null, "Auto".to_string())];
        let fixed = [90, 300, 900, 3600, 0];
        if !fixed.contains(&sleep) {
            times.push((json!(sleep), in_time(sleep)));
        }
        times.extend(fixed.map(|s| (json!(s), in_time(s))));
        let picked = |now: &Value, all: Vec<(Value, String)>, name: &'static str, cx: &mut Context<Self>| {
            let mut group = div().flex().flex_wrap().justify_end().gap(px(2.)).p(px(2.)).rounded_lg().bg(white(0.04));
            for (value, label) in all {
                let word = setup_word(&value);
                group = group.child(choice(format!("{name}-{word}"), &label, *now == value).on_click(cx.listener(move |t, _, _, cx| {
                    if value.is_null() {
                        t.with_config(None, cx, move |_| setup::set(name, None));
                    } else {
                        t.save_setting(name, word.clone(), cx);
                    }
                })));
            }
            group
        };
        let mut delay = vec![Line::Says(match source {
            None => "At 1 GiB or more, the VM sleeps after 10 idle seconds. Otherwise it waits 90 seconds.".into(),
            Some(_) if sleep == 0 => "The VM stays on and keeps its memory.".into(),
            Some(_) => format!("The VM releases its memory after {} with nothing running.", in_time(sleep)),
        })];
        if let Some(var) = source.filter(|v| v.starts_with("FIRDOCK_")) {
            delay.push(Line::Problem(format!("{var} overrides this setting.")));
        }
        let sleeping = setting_row("Sleep when nothing runs", delay, picked(&json!(source.map(|_| sleep)), times, "idle_secs", cx));
        let sync = c.get("disk_sync").map(|s| s.value.clone()).unwrap_or_default();
        let writes = setting_row(
            "Writing to the disk",
            vec![Line::Says(if sync == "fsync" { "Faster for databases. If the power goes, the last writes may be lost.".into() } else { "Whatever Docker has confirmed survives a power cut.".into() })],
            picked(&sync, vec![(json!("full"), "Safe".into()), (json!("fsync"), "Fast".into())], "disk_sync", cx),
        );
        let disk = match c.disk {
            Some((limit, used)) => setting_row(
                "Disk",
                vec![Line::Says(format!("{} used on your Mac. It grows up to {} GB when it's needed.", data::fmt_bytes(used), limit / gb))],
                div().w(px(180.)).child(meter(used as f32 / limit as f32)),
            ),
            None => setting_row("Disk", vec![Line::Says(format!("Made when {} starts for the first time. It may grow up to {} GB.", crate::channel::name(), c.number("disk_gib")))], div()),
        };
        div()
            .flex()
            .flex_col()
            .children(self.restart_bar(&c, cx))
            .children((!c.problems.is_empty()).then(|| div().mt_3().flex().flex_col().gap_1().children(c.problems.iter().cloned().map(|p| line(Line::Problem(p))))))
            .child(section_label("Virtual machine"))
            .child(rows(limits.into_iter().chain([sleeping.into_any_element()]).collect()))
            .child(section_label("Storage"))
            .child(rows(vec![disk.into_any_element(), writes.into_any_element()]))
    }

    #[allow(clippy::too_many_arguments)]
    fn limit_row(&mut self, c: &Config, name: &'static str, title: &str, used: Option<f32>, word: impl Fn(u64) -> String, says: String, cx: &mut Context<Self>) -> AnyElement {
        let Some(s) = c.get(name) else { return div().into_any_element() };
        let moving = self.setup.moving.filter(|(n, _)| *n == name).map(|(_, v)| v);
        let value = moving.unwrap_or(s.value.as_u64().unwrap_or(s.least));
        let range = Reach { least: s.least, most: s.most, value, used: used.unwrap_or(0.) };
        let root = cx.entity().downgrade();
        let control = slider(name, range, moving.is_some(), move |v, last, _, cx| {
            let _ = root.update(cx, |t, cx| {
                t.setup.moving = Some((name, v));
                if last {
                    t.save_setting(name, v.to_string(), cx);
                }
                cx.notify();
            });
        });
        let mut lines = vec![Line::Says(says)];
        // The VM only takes what it needs, but a program gone wild needs everything.
        lines.extend((name == "memory_gib" && value * 4 > s.most * 3).then(|| Line::Problem("That leaves little for macOS itself.".into())));
        lines.extend(s.source.as_ref().filter(|f| f.starts_with("FIRDOCK_")).map(|f| Line::Problem(format!("The variable {f} is set, and wins over this."))));
        setting_row(title, lines, div().flex().items_center().gap_3().child(control.access(|a| a.value(word(value)))).child(div().w(px(56.)).text_sm().text_color(text()).child(word(value)))).into_any_element()
    }

    /// Says that something counts only after a restart, and offers one.
    fn restart_bar(&mut self, c: &Config, cx: &mut Context<Self>) -> Option<AnyElement> {
        let waiting = c.waiting();
        if waiting.is_empty() && self.setup.working != Some("restart") {
            return None;
        }
        let working = self.setup.working == Some("restart");
        let says = if working { "Restarting…".to_string() } else { waits(&waiting) };
        Some(
            div()
                .mt_4()
                .flex()
                .items_center()
                .gap_3()
                .px_3()
                .py_2()
                .rounded_lg()
                .bg(Hsla::from(accent()).opacity(0.1))
                .border_1()
                .border_color(Hsla::from(accent()).opacity(0.3))
                .child(div().flex_1().min_w_0().text_sm().text_color(text()).child(says))
                .child(button("set-restart", "Restart now", true).when(working, |b| b.opacity(0.4).access(|a| a.disabled(true))).on_click(cx.listener(move |t, _, _, cx| {
                    if !working {
                        t.ask_or_do(Question::Restart, cx);
                    }
                })))
                .into_any_element(),
        )
    }

    fn docker_settings(&mut self, cx: &mut Context<Self>) -> Div {
        let Some(c) = self.setup.config.clone() else { return div().mt_4().text_xs().text_color(muted()).child("Looking…") };
        let working = self.setup.working == Some("docker");
        let changed = self.setup.editor.read(cx).text() != c.docker;
        let can_apply = changed && !working && !self.setup.mistake.as_ref().is_some_and(|m| m.place.is_some());
        let place = self.setup.mistake.as_ref().and_then(|m| m.place);
        self.setup.editor.update(cx, |e, _| e.mark(place.map(|(l, _)| l)));
        let says = match &self.setup.mistake {
            Some(Mistake { says, place: Some((l, _)) }) => line(Line::Error(format!("Line {l}: {says}"))),
            Some(m) => line(Line::Error(m.says.clone())),
            None if working => line(Line::Says("Docker looks at them, and restarts…".into())),
            None if self.setup.applied => line(Line::Says("Docker runs with these settings.".into())),
            None if c.docker_refused => line(Line::Problem("Docker didn't start with these settings, so it runs without them. Correct them, then apply them again.".into())),
            None if changed => line(Line::Says("Docker checks them before they count. If it doesn't start with them, the old ones come back.".into())),
            None if c.docker_own => line(Line::Says("Your own settings, from config/daemon.json in Firdock's folder.".into())),
            None => line(Line::Says("These are the ones Firdock comes with.".into())),
        };
        div()
            .flex()
            .flex_col()
            .flex_1()
            .min_h(px(260.))
            .child(section_label("daemon.json"))
            .child(div().flex_1().min_h_0().rounded_lg().bg(white(0.03)).border_1().border_color(if place.is_some() { Hsla::from(red()).opacity(0.6) } else { border().into() }).overflow_hidden().child(self.setup.editor.clone()))
            .child(
                div()
                    .flex()
                    .flex_none()
                    .items_center()
                    .gap_2()
                    .mt_3()
                    .child(div().flex_1().min_w_0().child(says))
                    .when(changed, |d| d.child(button("docker-back", "Discard", false).on_click(cx.listener(|t, _, _, cx| {
                        let text = t.setup.config.as_ref().map(|c| c.docker.clone()).unwrap_or_default();
                        t.setup.editor.update(cx, |e, cx| e.set(&text, cx));
                    }))))
                    .when(!changed && c.docker_own && !working, |d| d.child(button("docker-built-in", "Use Firdock's own", false).on_click(cx.listener(|t, _, _, cx| t.ask_or_do(Question::BuiltInDocker, cx)))))
                    .child(button("docker-apply", "Apply", true).when(!can_apply, |b| b.opacity(0.4).access(|a| a.disabled(true))).on_click(cx.listener(move |t, _, _, cx| {
                        if can_apply {
                            t.ask_or_do(Question::ApplyDocker, cx);
                        }
                    }))),
            )
    }

    fn apply_docker(&mut self, text: Option<String>, cx: &mut Context<Self>) {
        self.setup.working = Some("docker");
        self.setup.mistake = None;
        cx.notify();
        cx.spawn(async move |this, cx| {
            let r = cx.background_spawn(async move { setup::set_docker(text.as_deref()) }).await;
            let _ = this.update(cx, |t, cx| {
                t.setup.working = None;
                match r {
                    Ok(c) => {
                        t.setup.editor.update(cx, |e, cx| e.set(&c.docker, cx));
                        t.show_config(c, cx);
                        t.setup.applied = true;
                    }
                    Err(m) => t.setup.mistake = Some(m),
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn updates(&mut self, cx: &mut Context<Self>) -> Div {
        let app = update::running_app().is_some();
        let by_itself = self.setup.config.as_ref().is_none_or(|c| c.is("check_updates", &json!(true)));
        let now = match &self.update.status {
            _ if !app && crate::channel::stable() => "A local build, which doesn't update itself.".to_string(),
            _ if !app => "The one for testing. It doesn't update itself: build it again.".into(),
            UpdateStatus::Checking => "Looking for a newer one…".into(),
            UpdateStatus::Installing => "Installing the update…".into(),
            UpdateStatus::UpToDate => "This is the latest version.".into(),
            UpdateStatus::Available(r) => format!("{} is ready to install. {}", r.version, r.notes),
            UpdateStatus::Failed(e) => e.clone(),
            UpdateStatus::Idle => "Your containers keep running through an update.".into(),
        };
        let available = matches!(self.update.status, UpdateStatus::Available(_));
        let action = button("upd-now", if available { "Install and reopen" } else { "Look now" }, available).on_click(cx.listener(move |t, _, _, cx| if available { t.install_update(cx) } else { t.check_updates(true, cx) }));
        let version = setting_row(&format!("{} {}", crate::channel::name(), update::current()), vec![Line::Says(now)], div().when(app, |d| d.child(action)));
        let auto = setting_row(
            "Look for updates by itself",
            vec![Line::Says(if by_itself { "Every six hours while the window is open. You decide when one is installed.".into() } else { "Only when you ask.".into() })],
            switch("upd-auto", by_itself, false).on_click(cx.listener(move |t, _, _, cx| t.save_setting("check_updates", if by_itself { "off" } else { "on" }.into(), cx))),
        );
        let mut all = vec![version.into_any_element()];
        if app {
            all.push(auto.into_any_element());
        }
        if let Some((_, old)) = update::previous().filter(|_| app) {
            all.push(setting_row(&format!("Go back to {old}"), vec![Line::Says("The version you had before the last update.".into())], button("upd-old", "Go back", false).on_click(cx.listener(|t, _, _, cx| t.roll_back_update(cx)))).into_any_element());
        }
        div().flex().flex_col().child(section_label("Version")).child(rows(all))
    }

    fn reset_page(&mut self, cx: &mut Context<Self>) -> Div {
        let name = crate::channel::name();
        let busy = self.setup.working;
        let row = |title: &str, says: String, id: &'static str, label: &str, q: Question, working: &'static str, cx: &mut Context<Self>| {
            let doing = busy == Some(working);
            setting_row(title, vec![Line::Says(if doing { "One moment…".into() } else { says })], button(id, label, false).when(q == Question::Reset, |b| b.text_color(red())).when(busy.is_some(), |b| b.opacity(0.4).access(|a| a.disabled(true))).on_click(cx.listener(move |t, _, _, cx| if t.setup.working.is_none() { t.ask_or_do(q, cx) }))).into_any_element()
        };
        let all = vec![
            row("Settings", "Puts everything under Resources and Updates back to how it was on the first day.".into(), "reset-settings", "Use defaults", Question::Defaults, "defaults", cx),
            row("Setup", format!("Takes back what {name} has changed on your Mac: the docker context, the lines for your terminal and for ssh, the domains, the certificate and starting on login."), "reset-setup", "Undo setup…", Question::Undo, "undo", cx),
            row("Containers, images, volumes and machines", format!("Deletes {}, and starts {name} again without them.", self.contents().unwrap_or("everything in Firdock".into())), "reset-all", "Delete everything…", Question::Reset, "reset", cx),
        ];
        div()
            .flex()
            .flex_col()
            .child(section_label("Start over"))
            .child(rows(all))
            .children(self.setup.errors.get("reset").cloned().map(|e| div().mt_3().child(line(Line::Error(e)))))
            .child(div().mt_4().px_1().text_xs().text_color(muted()).child(format!("To remove {name} from this Mac, undo the setup, delete everything, quit, and move the app to the Trash. What's left is in {}.", crate::channel::home())))
    }

    /// "9 containers, 6 images and 1 machine".
    fn contents(&self) -> Option<String> {
        let count = |n: usize, one: &str| (n > 0).then(|| plural(n, one));
        let all: Vec<String> = [count(self.containers.len(), "container"), count(self.images.len(), "image"), count(self.volumes.len(), "volume"), count(self.machines.len(), "machine")].into_iter().flatten().collect();
        let (last, rest) = all.split_last()?;
        Some(if rest.is_empty() { last.clone() } else { format!("{} and {last}", rest.join(", ")) })
    }

    /// Asks first, unless there's nothing that could be lost.
    fn ask_or_do(&mut self, q: Question, cx: &mut Context<Self>) {
        let running = self.containers.iter().any(|c| c.running()) || self.machines.iter().any(|m| m.running());
        if !running && matches!(q, Question::Restart | Question::ApplyDocker) {
            return self.do_it(q, cx);
        }
        self.setup.word.update(cx, |w, cx| w.clear(cx));
        self.setup.question = Some(q);
        cx.notify();
    }

    fn do_it(&mut self, q: Question, cx: &mut Context<Self>) {
        self.setup.question = None;
        self.setup.errors.remove("reset");
        match q {
            Question::Restart => self.with_engine("restart", &["restart"], cx),
            Question::ApplyDocker => {
                let text = self.setup.editor.read(cx).text().to_string();
                self.apply_docker(Some(text), cx)
            }
            Question::BuiltInDocker => self.apply_docker(None, cx),
            Question::Defaults => self.with_config(Some("defaults"), cx, |_| setup::reset_settings()),
            Question::Reset => {
                (self.selected, self.selected_image, self.selected_volume, self.selected_machine) = (None, None, None, None);
                self.with_engine("reset", &["reset", "--yes"], cx)
            }
            Question::Undo => {
                self.setup.working = Some("undo");
                cx.spawn(async move |this, cx| {
                    let r = cx.background_spawn(async { setup::undo_all() }).await;
                    let _ = this.update(cx, |t, cx| {
                        t.setup.working = None;
                        if let Err(e) = r {
                            t.setup.errors.insert("reset".into(), e);
                        }
                        t.look_at_steps(&STEPS, cx);
                        cx.notify();
                    });
                })
                .detach();
            }
        }
        cx.notify();
    }

    fn with_engine(&mut self, working: &'static str, args: &'static [&'static str], cx: &mut Context<Self>) {
        self.setup.working = Some(working);
        self.engine = Engine::Starting;
        cx.notify();
        cx.spawn(async move |this, cx| {
            let r = cx.background_spawn(async move { setup::engine(args) }).await;
            let _ = this.update(cx, |t, cx| {
                t.setup.working = None;
                t.engine = Engine::Checking;
                if let Err(e) = r {
                    t.setup.errors.insert("reset".into(), e.clone());
                    t.show_error(e, cx);
                }
                t.load_config(cx);
                // A reset comes with a new certificate.
                t.look_at_steps(&["https"], cx);
                cx.notify();
            });
        })
        .detach();
    }

    pub(super) fn settings_question(&mut self, window: &mut Window, cx: &mut Context<Self>) -> Option<AnyElement> {
        let q = self.setup.question?;
        let name = crate::channel::name();
        let n = self.containers.iter().filter(|c| c.running()).count();
        let (stop, again) = match n {
            0 => ("Running machines stop.".to_string(), ""),
            1 => ("The running container stops".into(), "starts again afterwards"),
            n => (format!("{n} running containers stop"), "start again afterwards"),
        };
        let (title, body, label): (String, String, &str) = match q {
            Question::Restart => (format!("Restart {name}?"), if n == 0 { stop } else { format!("{stop}, and so do machines. What has a restart policy starts again by itself.") }, "Restart"),
            Question::ApplyDocker => ("Restart Docker with these settings?".into(), if n == 0 { "Machines keep running.".into() } else { format!("{stop}, and {again}. Machines keep running.") }, "Restart Docker"),
            Question::BuiltInDocker => ("Go back to Firdock's own settings for Docker?".into(), if n == 0 { "Yours are deleted.".into() } else { format!("Yours are deleted. {stop}, and {again}.") }, "Go back"),
            Question::Defaults => ("Use the defaults?".into(), "Memory, CPU, sleep, writing to the disk and updates go back to how they were on the first day. Your containers stay.".into(), "Use defaults"),
            Question::Undo => ("Undo the setup?".into(), "docker goes to where it went before, and your terminal, ssh, the domains, the certificate and login are as if Firdock had never been there. macOS may ask for your password. Your containers stay.".into(), "Undo setup"),
            Question::Reset => (
                "Delete everything in Firdock?".into(),
                format!("{} are deleted for good, with all the data in them. There's no way back. Files in your Mac's own folders stay.", self.contents().unwrap_or("All containers, images, volumes and machines".into())),
                "Delete everything",
            ),
        };
        let typed = self.setup.word.read(cx).value.trim().eq_ignore_ascii_case(RESET_WORD);
        let ready = q != Question::Reset || typed;
        let word = self.setup.word.clone();
        let card = modal_card(420.)
            .child(div().text_color(text()).child(title))
            .child(div().mt_1().text_sm().text_color(muted()).child(body))
            .when(q == Question::Reset, |d| {
                // Return in the field goes on once the word is right.
                let field = div().child(field(&word, None, window, cx)).on_key_down(cx.listener(move |t, e: &KeyDownEvent, _, cx| {
                    if ready && e.keystroke.key == "enter" {
                        cx.stop_propagation();
                        t.do_it(q, cx);
                    }
                }));
                d.child(div().mt_4().mb_1().text_xs().text_color(muted()).child(format!("Type {RESET_WORD} to go on:"))).child(field)
            })
            .child(
                div()
                    .flex()
                    .justify_end()
                    .gap_2()
                    .mt_4()
                    .child(button("q-cancel", "Cancel", false).track_focus(&self.dialog_focus).on_click(cx.listener(|t, _, _, cx| {
                        t.setup.question = None;
                        cx.notify();
                    })))
                    .child(button("q-go", label, true).when(q == Question::Reset, |b| b.bg(red())).when(!ready, |b| b.opacity(0.4).access(|a| a.disabled(true))).on_click(cx.listener(move |t, _, _, cx| {
                        if ready {
                            t.do_it(q, cx);
                        }
                    }))),
            );
        let yes = move |t: &mut Root, _: &mut Window, cx: &mut Context<Root>| {
            if ready {
                t.do_it(q, cx);
            }
        };
        Some(overlay().child(Self::question(card, yes, cx)).into_any_element())
    }
}

/// "The new memory limit counts from the next restart."
fn waits(what: &[&str]) -> String {
    match what {
        ["memory_gib"] => "The new memory limit counts from the next restart.",
        ["cpus"] => "The new CPU limit counts from the next restart.",
        ["disk_sync"] => "The new way of writing to the disk counts from the next restart.",
        _ => "What you changed counts from the next restart.",
    }
    .into()
}

/// "90 s", "5 min", "1 hour", "Never".
fn in_time(secs: u64) -> String {
    match secs {
        0 => "Never".into(),
        s if s % 3600 == 0 => if s == 3600 { "1 hour".into() } else { format!("{} hours", s / 3600) },
        s if s % 60 == 0 => format!("{} min", s / 60),
        s => format!("{s} s"),
    }
}

/// A value as the command line tool takes it.
fn setup_word(v: &Value) -> String {
    v.as_str().map_or(v.to_string(), String::from)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn asked(q: Question, f: impl FnOnce(&Entity<Root>, &mut VisualTestContext)) {
        let mut app = TestAppContext::single();
        let (root, cx) = app.add_window_view(|window, cx| Root::new(window, cx));
        cx.run_until_parked();
        root.update(cx, |r, cx| {
            (r.section, r.setup.page) = (Section::Settings, Page::Reset);
            r.setup.question = Some(q);
            cx.notify();
        });
        cx.run_until_parked();
        f(&root, cx);
    }

    #[::core::prelude::v1::test]
    fn everything_is_deleted_only_after_the_word() {
        asked(Question::Reset, |root, cx| {
            let open = |cx: &mut VisualTestContext| root.read_with(cx, |r, _| r.setup.question.is_some());
            cx.simulate_keystrokes("enter");
            cx.run_until_parked();
            assert!(open(cx), "Return alone does nothing");
            cx.simulate_input("delet");
            cx.simulate_keystrokes("enter");
            assert!(open(cx), "nor does half the word");
            cx.simulate_input("e");
            cx.simulate_keystrokes("enter");
            cx.run_until_parked();
            // It was tried: a test can't do it, and that's said.
            assert!(!open(cx) && root.read_with(cx, |r, _| r.setup.errors.contains_key("reset")));
        });
    }

    #[::core::prelude::v1::test]
    fn a_question_can_be_left() {
        asked(Question::Undo, |root, cx| {
            cx.simulate_keystrokes("space");
            cx.run_until_parked();
            assert!(root.read_with(cx, |r, _| r.setup.question.is_some()), "a stray space says neither yes nor no");
            // On the button to cancel, Return means just that.
            cx.simulate_keystrokes("tab shift-tab enter");
            cx.run_until_parked();
            assert!(root.read_with(cx, |r, _| r.setup.question.is_none() && r.setup.working.is_none() && !r.setup.errors.contains_key("reset")));
        });
        // One further it's the other button, and a test can't undo anything, which is said.
        asked(Question::Undo, |root, cx| {
            cx.simulate_keystrokes("tab enter");
            cx.run_until_parked();
            assert!(root.read_with(cx, |r, _| r.setup.question.is_none() && r.setup.errors.contains_key("reset")));
        });
        asked(Question::Undo, |root, cx| {
            cx.simulate_keystrokes("escape");
            assert!(root.read_with(cx, |r, _| r.setup.question.is_none() && r.setup.working.is_none()));
        });
    }

    #[::core::prelude::v1::test]
    fn times_are_short() {
        assert_eq!([0, 45, 90, 300, 3600, 7200].map(in_time), ["Never", "45 s", "90 s", "5 min", "1 hour", "2 hours"]);
    }
}
