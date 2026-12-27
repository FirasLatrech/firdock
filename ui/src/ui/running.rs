//! The sheet that runs an image. It fills itself in from what the image says, and shows the `docker run`
//! command that would do the same.
use super::kit::*;
use super::*;
use crate::pull::Reference;
use crate::run::{self, Defaults, Mount, Port, Spec};
use crate::work::{Problem, State};

const RESTART: [(&str, &str); 4] = [("no", "Never"), ("on-failure", "After a failure"), ("unless-stopped", "Unless stopped"), ("always", "Always")];
const PLATFORMS: [(Option<&str>, &str); 3] = [(None, "Best for this Mac"), (Some("linux/arm64"), "Apple Silicon"), (Some("linux/amd64"), "Intel")];
/// How long typing has to pause before the image is looked up.
const LOOK_UP: Duration = Duration::from_millis(350);

struct PortRow {
    mac: Entity<TextInput>,
    inside: Entity<TextInput>,
}

struct EnvRow {
    name: Entity<TextInput>,
    value: Entity<TextInput>,
    needed: bool,
}

struct MountRow {
    from: Entity<TextInput>,
    to: Entity<TextInput>,
    read_only: bool,
}

pub(super) struct RunSheet {
    image: Entity<TextInput>,
    name: Entity<TextInput>,
    command: Entity<TextInput>,
    ports: Vec<PortRow>,
    env: Vec<EnvRow>,
    mounts: Vec<MountRow>,
    restart: &'static str,
    platform: Option<&'static str>,
    /// What the image says, once it's known. `asked` is the image that was looked up last.
    defaults: Option<Defaults>,
    asked: String,
    /// It isn't on this Mac yet, so it's pulled first.
    missing: bool,
    /// The name this sheet chose itself, which a different image may replace.
    own_name: String,
    /// The rows are the user's already, whatever the image says.
    filled: bool,
    show_env: bool,
    /// "Run" was pressed, so empty fields that are needed count as wrong.
    tried: bool,
    /// Ports on the Mac that can't be had, and why.
    taken: HashMap<u16, String>,
    problem: Option<Problem>,
    job: Option<u64>,
}

#[derive(Clone, Copy, PartialEq)]
enum Field {
    Image,
    Name,
    Port(usize),
    Env(usize),
    Mount(usize),
    Command,
}

impl Root {
    fn run_input(&self, placeholder: &str, value: &str, cx: &mut Context<Self>) -> Entity<TextInput> {
        let input = cx.new(|cx| TextInput::new(placeholder, cx));
        set_text(&input, value, cx);
        cx.observe(&input, |t, _, cx| t.run_changed(cx)).detach();
        input
    }

    pub(super) fn open_run(&mut self, image: &str, window: &mut Window, cx: &mut Context<Self>) {
        let sheet = RunSheet {
            image: self.run_input("nginx, postgres:18, ghcr.io/owner/app", image, cx),
            name: self.run_input("Docker makes one up", "", cx),
            command: self.run_input("What the image does by itself", "", cx),
            ports: Vec::new(),
            env: Vec::new(),
            mounts: Vec::new(),
            restart: "no",
            platform: None,
            defaults: None,
            asked: String::new(),
            missing: false,
            own_name: String::new(),
            filled: false,
            show_env: false,
            tried: false,
            taken: HashMap::new(),
            problem: None,
            job: None,
        };
        let first = if image.is_empty() { &sheet.image } else { &sheet.name };
        window.focus(&first.read(cx).focus);
        self.actions.run = Some(sheet);
        self.look_up_image(cx);
        cx.notify();
    }

    /// Opens the sheet once more, for a run that goes on in the background or that failed.
    pub(super) fn reopen_run(&mut self, spec: Spec, job: Option<u64>, problem: Option<Problem>, window: &mut Window, cx: &mut Context<Self>) {
        self.open_run(&spec.image, window, cx);
        let ports = spec.ports.iter().map(|p| PortRow { mac: self.run_input("Port", &p.mac.to_string(), cx), inside: self.run_input("Port", &format!("{}{}", p.inside, if p.udp { "/udp" } else { "" }), cx) }).collect();
        let env = spec.env.iter().map(|(k, v)| EnvRow { name: self.run_input("NAME", k, cx), value: self.run_input("Value", v, cx), needed: false }).collect();
        let mounts = spec.mounts.iter().map(|m| MountRow { from: self.run_input("Volume or folder", &m.from, cx), to: self.run_input("Path in the container", &m.to, cx), read_only: m.read_only }).collect();
        let Some(s) = self.actions.run.as_mut() else { return };
        (s.ports, s.env, s.mounts, s.restart, s.platform) = (ports, env, mounts, spec.restart, spec.platform);
        // Nothing of the image's own is filled in over it.
        s.filled = true;
        let (name, command) = (s.name.clone(), s.command.clone());
        set_text(&name, &spec.name, cx);
        set_text(&command, &spec.command.iter().map(|w| run::quote(w)).collect::<Vec<_>>().join(" "), cx);
        // Changing a field clears these, and it was the sheet itself that did just now.
        cx.defer_in(window, move |t, _, cx| {
            if let Some(s) = t.actions.run.as_mut() {
                (s.job, s.problem) = (job, problem);
                cx.notify();
            }
        });
    }

    fn run_changed(&mut self, cx: &mut Context<Self>) {
        self.check_ports(cx);
        self.look_up_image(cx);
        if let Some(s) = self.actions.run.as_mut() {
            s.problem = None;
        }
        cx.notify();
    }

    /// Finds out which of the ports typed can't be had.
    fn check_ports(&mut self, cx: &mut Context<Self>) {
        let Some(s) = self.actions.run.as_ref() else { return };
        let wanted: Vec<u16> = s.ports.iter().filter_map(|p| text_of(&p.mac, cx).parse().ok()).collect();
        let taken = wanted.iter().filter_map(|p| Some((*p, self.port_user(*p)?))).collect();
        if let Some(s) = self.actions.run.as_mut() {
            s.taken = taken;
        }
    }

    /// What uses a port of the Mac, in words, if anything does.
    fn port_user(&self, port: u16) -> Option<String> {
        let mine = self.containers.iter().filter(|c| c.running()).find(|c| c.ports.iter().any(|p| p.split_once(" → ").is_some_and(|(mac, _)| mac == port.to_string())));
        match mine {
            Some(c) => Some(format!("{} already uses port {port}.", c.name)),
            None => (!run::port_is_free(port)).then(|| format!("Something else on this Mac already uses port {port}.")),
        }
    }

    /// Asks Docker what the image says about itself, once typing pauses.
    fn look_up_image(&mut self, cx: &mut Context<Self>) {
        let Some(s) = self.actions.run.as_mut() else { return };
        let typed = text_of(&s.image, cx);
        let Some(image) = Reference::parse(&typed).ok().map(|r| r.name()).filter(|_| typed != s.asked) else { return };
        let wait = if s.asked.is_empty() { Duration::ZERO } else { LOOK_UP };
        s.asked = typed.clone();
        cx.spawn(async move |this, cx| {
            cx.background_executor().timer(wait).await;
            let still = |t: &Root| t.actions.run.as_ref().is_some_and(|s| s.asked == typed);
            if !this.read_with(cx, |t, _| still(t)).unwrap_or(false) {
                return;
            }
            let found = cx.background_spawn(async move { crate::docker::call("GET", &format!("/images/{}/json", crate::docker::enc(&image)), None) }).await;
            let _ = this.update(cx, |t, cx| {
                if still(t) {
                    t.fill_run(found.ok().map(|i| run::defaults(&i)), cx);
                }
            });
        })
        .detach();
    }

    /// Fills in what the image says, leaving alone what the user has changed.
    fn fill_run(&mut self, defaults: Option<Defaults>, cx: &mut Context<Self>) {
        let Some(s) = self.actions.run.as_mut() else { return };
        if std::mem::take(&mut s.filled) {
            (s.missing, s.defaults) = (defaults.is_none(), defaults);
            return cx.notify();
        }
        let image = text_of(&s.image, cx);
        let typed_name = text_of(&s.name, cx);
        let name = if typed_name.is_empty() || typed_name == s.own_name {
            let base: String = image_base(&image).chars().filter(|c| c.is_ascii_alphanumeric() || "_.-".contains(*c)).collect();
            run::free_name(if run::valid_name(&base) { &base } else { "container" }, &self.containers.iter().map(|c| c.name.clone()).collect())
        } else {
            typed_name
        };
        let mut offered: Vec<u16> = Vec::new();
        let mut ports = Vec::new();
        for (inside, udp) in defaults.iter().flat_map(|d| &d.ports) {
            let mac = run::suggest_port(*inside, |p| !offered.contains(&p) && self.port_user(p).is_none());
            offered.extend(mac);
            ports.push(PortRow { mac: self.run_input("Port", &mac.map(|p| p.to_string()).unwrap_or_default(), cx), inside: self.run_input("Port", &format!("{inside}{}", if *udp { "/udp" } else { "" }), cx) });
        }
        let mut volumes: HashSet<String> = self.volumes.iter().map(|v| v.name.clone()).collect();
        let mut mounts = Vec::new();
        let several = defaults.as_ref().is_some_and(|d| d.volumes.len() > 1);
        for path in defaults.iter().flat_map(|d| &d.volumes) {
            let last = path.rsplit('/').find(|p| !p.is_empty()).unwrap_or("data");
            let from = run::free_name(&if several { format!("{name}-{last}") } else { format!("{name}-data") }, &volumes);
            volumes.insert(from.clone());
            mounts.push(MountRow { from: self.run_input("Volume or folder", &from, cx), to: self.run_input("Path in the container", path, cx), read_only: false });
        }
        let env = run::needed_env(&image).iter().map(|n| EnvRow { name: self.run_input("NAME", n, cx), value: self.run_input("Needed", "", cx), needed: true }).collect();
        let Some(s) = self.actions.run.as_mut() else { return };
        s.missing = defaults.is_none();
        (s.ports, s.mounts, s.env, s.defaults) = (ports, mounts, env, defaults);
        s.own_name = name.clone();
        let input = s.name.clone();
        set_text(&input, &name, cx);
        self.check_ports(cx);
        cx.notify();
    }

    /// The sheet as a container to make, and what's wrong with it, field by field.
    fn read_run(&self, s: &RunSheet, cx: &App) -> (Spec, Vec<(Field, String)>) {
        let mut wrong: Vec<(Field, String)> = Vec::new();
        let image = text_of(&s.image, cx);
        if let Err(why) = Reference::parse(&image) {
            if s.tried || !image.is_empty() {
                wrong.push((Field::Image, why.into()));
            }
        }
        let name = text_of(&s.name, cx);
        if !name.is_empty() && !run::valid_name(&name) {
            wrong.push((Field::Name, "A name has two or more letters, digits, dots, dashes or underscores.".into()));
        } else if self.containers.iter().any(|c| c.name == name) {
            wrong.push((Field::Name, format!("There's already a container called {name}.")));
        }
        let mut ports: Vec<Port> = Vec::new();
        for (i, row) in s.ports.iter().enumerate() {
            let (mac, inside) = (text_of(&row.mac, cx), text_of(&row.inside, cx));
            if mac.is_empty() && (inside.is_empty() || !s.tried) || mac.is_empty() && s.defaults.as_ref().is_some_and(|d| d.ports.iter().any(|(p, _)| p.to_string() == inside)) {
                // A port the image has, but that isn't wanted on the Mac.
                continue;
            }
            match (mac.parse::<u16>().ok().filter(|p| *p > 0), run::parse_inside(&inside)) {
                (Some(mac), Some((inside, udp))) => {
                    if let Some(why) = s.taken.get(&mac) {
                        wrong.push((Field::Port(i), why.clone()));
                    } else if ports.iter().any(|p| p.mac == mac && p.udp == udp) {
                        wrong.push((Field::Port(i), format!("Port {mac} is in this list twice.")));
                    }
                    ports.push(Port { mac, inside, udp });
                }
                (Some(_), None) if inside.is_empty() && !s.tried => {}
                _ => wrong.push((Field::Port(i), "A port is a number from 1 to 65535. Add /udp for UDP.".into())),
            }
        }
        let mut env = Vec::new();
        for (i, row) in s.env.iter().enumerate() {
            let (name, value) = (text_of(&row.name, cx), row.value.read(cx).value.clone());
            if name.is_empty() && value.is_empty() {
                continue;
            }
            if name.is_empty() || name.contains(['=', ' ']) {
                if s.tried || !name.is_empty() {
                    wrong.push((Field::Env(i), "A variable needs a name, without spaces or an equals sign.".into()));
                }
                continue;
            }
            if row.needed && value.is_empty() {
                if s.tried {
                    wrong.push((Field::Env(i), format!("The image doesn't start without {name}.")));
                }
                continue;
            }
            env.push((name, value));
        }
        let home = std::env::var("HOME").unwrap_or_default();
        let mut mounts: Vec<Mount> = Vec::new();
        for (i, row) in s.mounts.iter().enumerate() {
            let (from, to) = (text_of(&row.from, cx), text_of(&row.to, cx));
            if from.is_empty() && to.is_empty() || !s.tried && (from.is_empty() || to.is_empty()) {
                continue;
            }
            match run::parse_source(&from, &home) {
                _ if from.is_empty() => wrong.push((Field::Mount(i), "Say which volume or folder of the Mac it is.".into())),
                Err(why) => wrong.push((Field::Mount(i), why.into())),
                Ok(_) if !to.starts_with('/') || to == "/" || to.contains(':') => wrong.push((Field::Mount(i), "The path in the container starts with /, like /data.".into())),
                Ok(_) if mounts.iter().any(|m| m.to == to) => wrong.push((Field::Mount(i), format!("Two things can't both be at {to}."))),
                Ok(from) => mounts.push(Mount { from, to, read_only: row.read_only }),
            }
        }
        let typed = text_of(&s.command, cx);
        let command = run::split(&typed).unwrap_or_else(|| {
            wrong.push((Field::Command, "A quote is left open.".into()));
            Vec::new()
        });
        let own = s.defaults.as_ref();
        let runs = if command.is_empty() { own.map(|d| [d.entrypoint.clone(), d.cmd.clone()].concat()).unwrap_or_default() } else { command.clone() };
        let terminal = run::is_shell(&runs) && own.is_none_or(|d| d.entrypoint.is_empty() || command.is_empty());
        (Spec { image, name, ports, env, mounts, restart: s.restart, platform: s.platform, command, terminal }, wrong)
    }

    fn submit_run(&mut self, cx: &mut Context<Self>) {
        self.check_ports(cx);
        let Some(s) = self.actions.run.as_mut() else { return };
        if s.job.is_some() {
            return;
        }
        s.tried = true;
        s.problem = None;
        let Some(s) = self.actions.run.as_ref() else { return };
        let (spec, wrong) = self.read_run(s, cx);
        if wrong.is_empty() {
            let spec = Spec { image: Reference::parse(&spec.image).map(|r| r.name()).unwrap_or(spec.image), ..spec };
            let title = if spec.name.is_empty() { format!("Starting {}", spec.image) } else { format!("Starting {}", spec.name) };
            let about = About::Run(Box::new(spec.clone()));
            let id = self.actions.work.clone().update(cx, |w, cx| w.start(about, title, cx, move |report| spec.run(report)));
            if let Some(s) = self.actions.run.as_mut() {
                s.job = Some(id);
            }
        }
        cx.notify();
    }

    /// Whether the sheet is open and waits for this job. Then it says itself how the job ended.
    pub(super) fn run_ended(&mut self, id: u64, state: &State, cx: &mut Context<Self>) -> bool {
        let Some(s) = self.actions.run.as_mut().filter(|s| s.job == Some(id)) else { return false };
        s.job = None;
        match state {
            State::Done(done) => {
                self.actions.run = None;
                self.section = Section::Containers;
                self.selected = None;
                self.tab = Tab::Logs;
                self.actions.expected = done.made.clone();
                self.lists_changed(cx);
            }
            State::Failed(p) => {
                s.problem = Some(p.clone());
                // It's said here, so it needn't be in the list as well.
                self.actions.work.clone().update(cx, |w, cx| w.forget(id, cx));
            }
            _ => self.actions.work.clone().update(cx, |w, cx| w.forget(id, cx)),
        }
        true
    }

    fn run_fields(&self, cx: &App) -> Vec<FocusHandle> {
        let Some(s) = self.actions.run.as_ref() else { return Vec::new() };
        let mut all = vec![&s.image, &s.name];
        all.extend(s.ports.iter().flat_map(|p| [&p.mac, &p.inside]));
        all.extend(s.env.iter().flat_map(|e| [&e.name, &e.value]));
        all.extend(s.mounts.iter().flat_map(|m| [&m.from, &m.to]));
        all.push(&s.command);
        all.into_iter().map(|i| i.read(cx).focus.clone()).collect()
    }

    fn change_run(&mut self, cx: &mut Context<Self>, change: impl FnOnce(&mut RunSheet)) {
        if let Some(s) = self.actions.run.as_mut() {
            change(s);
        }
        self.run_changed(cx);
    }

    fn add_run_mount(&mut self, from: &str, window: &mut Window, cx: &mut Context<Self>) {
        let row = MountRow { from: self.run_input("Volume", from, cx), to: self.run_input("Path in the container", "", cx), read_only: false };
        window.focus(&if from.is_empty() { &row.from } else { &row.to }.read(cx).focus);
        self.change_run(cx, |s| s.mounts.push(row));
    }

    /// Asks for a folder of the Mac, for a new row or one that's there.
    fn choose_run_folder(&mut self, row: Option<usize>, window: &mut Window, cx: &mut Context<Self>) {
        let picked = crate::mac::choose(PathPromptOptions { files: true, directories: true, multiple: false, prompt: Some("Use".into()) }, cx);
        cx.spawn_in(window, async move |this, cx| {
            let Some(path) = picked.await.and_then(|p| p.into_iter().next()) else { return };
            let path = path.display().to_string();
            let _ = this.update_in(cx, |t, window, cx| match row {
                Some(i) => {
                    if let Some(input) = t.actions.run.as_ref().and_then(|s| s.mounts.get(i)).map(|m| m.from.clone()) {
                        set_text(&input, &path, cx);
                    }
                }
                None => t.add_run_mount(&path, window, cx),
            });
        })
        .detach();
    }

    pub(super) fn render_run_sheet(&mut self, window: &mut Window, cx: &mut Context<Self>) -> Option<AnyElement> {
        let s = self.actions.run.as_ref()?;
        let (spec, wrong) = self.read_run(s, cx);
        let why = |f: Field| wrong.iter().find(|(w, _)| *w == f).map(|(_, why)| why.clone());
        let line = || div().flex().items_center().gap_2().mb(px(6.));
        let arrow = |c: &'static str| div().flex_none().w(px(12.)).text_center().text_sm().text_color(muted()).child(c);
        let remove = |id: String, cx: &mut Context<Self>, act: fn(&mut RunSheet, usize), i: usize| icon_button(id, "x", 11., "Remove").on_click(cx.listener(move |t, _, _, cx| t.change_run(cx, |s| act(s, i))));
        let add = |id: &'static str, label: &'static str| {
            div().id(id).flex().items_center().gap(px(6.)).h(px(24.)).px_2().rounded_md().text_xs().text_color(muted()).cursor_pointer().hover(|s| s.bg(white(0.05)).text_color(text())).child(icon("plus", 12.).text_color(muted())).child(label)
        };
        let label = |words: &str| section_label(words).mt_3();
        let error = |f: Field| why(f).map(|w| hint(w, true).mt_0().mb(px(6.)));

        let mut body = div().flex().flex_col().pb_2().children(s.problem.as_ref().map(|p| div().mt_2().child(notice("alert", red(), p.title.clone(), p.hint.clone()))));

        body = body.child(label("Image")).child(field("run-image", &s.image, why(Field::Image).is_some(), window, cx)).children(why(Field::Image).map(|w| hint(w, true)));
        if text_of(&s.image, cx).is_empty() {
            let mut newest: Vec<&Image> = self.images.iter().filter(|i| !i.untagged()).collect();
            newest.sort_by_key(|i| std::cmp::Reverse(i.created));
            body = body.child(div().flex().flex_wrap().gap_1().mt_2().children(newest.into_iter().take(8).map(|i| {
                let name = i.name.clone();
                div().id(SharedString::from(format!("run-pick-{name}"))).flex().items_center().h(px(24.)).px_2().rounded_md().bg(white(0.04)).text_xs().text_color(muted()).cursor_pointer().hover(|s| s.bg(white(0.08)).text_color(text())).child(name.clone()).on_click(cx.listener(move |t, _, _, cx| {
                    if let Some(input) = t.actions.run.as_ref().map(|s| s.image.clone()) {
                        set_text(&input, &name, cx);
                    }
                }))
            })));
        } else if s.missing && why(Field::Image).is_none() {
            body = body.child(hint("It isn't on this Mac yet, so it's pulled first. Its ports and folders aren't known until then.", false));
        }

        let domain = (!spec.name.is_empty() && why(Field::Name).is_none()).then(|| format!("Its address will be {}.firdock.local.", spec.name.to_lowercase()));
        body = body.child(label("Name")).child(field("run-name", &s.name, why(Field::Name).is_some(), window, cx)).children(why(Field::Name).map(|w| hint(w, true)).or(domain.map(|d| hint(d, false))));

        body = body.child(label("Ports, on this Mac → in the container"));
        for (i, p) in s.ports.iter().enumerate() {
            let bad = why(Field::Port(i)).is_some();
            body = body
                .child(
                    line()
                        .child(field(format!("run-mac-{i}"), &p.mac, bad, window, cx).w(px(120.)).flex_none())
                        .child(arrow("→"))
                        .child(field(format!("run-in-{i}"), &p.inside, bad, window, cx).flex_1())
                        .child(remove(format!("run-port-x-{i}"), cx, |s, i| drop(s.ports.remove(i)), i)),
                )
                .children(error(Field::Port(i)));
        }
        body = body.child(div().flex().child(add("run-add-port", "Add a port").on_click(cx.listener(|t, _, window, cx| {
            let row = PortRow { mac: t.run_input("Port", "", cx), inside: t.run_input("Port", "", cx) };
            window.focus(&row.mac.read(cx).focus);
            t.change_run(cx, |s| s.ports.push(row));
        }))));

        body = body.child(label("Variables"));
        for (i, e) in s.env.iter().enumerate() {
            let bad = why(Field::Env(i)).is_some();
            body = body
                .child(
                    line()
                        .child(field(format!("run-env-{i}"), &e.name, bad, window, cx).flex_1().flex_basis(px(0.)))
                        .child(arrow("="))
                        .child(field(format!("run-val-{i}"), &e.value, bad, window, cx).flex_1().flex_basis(px(0.)))
                        .child(remove(format!("run-env-x-{i}"), cx, |s, i| drop(s.env.remove(i)), i)),
                )
                .children(error(Field::Env(i)));
        }
        let own: Vec<(String, String)> = s.defaults.iter().flat_map(|d| d.env.clone()).filter(|(k, _)| !spec.env.iter().any(|(n, _)| n == k)).collect();
        body = body.child(
            div()
                .flex()
                .items_center()
                .child(add("run-add-env", "Add a variable").on_click(cx.listener(|t, _, window, cx| {
                    let row = EnvRow { name: t.run_input("NAME", "", cx), value: t.run_input("Value", "", cx), needed: false };
                    window.focus(&row.name.read(cx).focus);
                    t.change_run(cx, |s| s.env.push(row));
                })))
                .when(!own.is_empty(), |d| {
                    let words = if s.show_env { "Hide what the image sets".to_string() } else { format!("The image sets {} itself", own.len()) };
                    d.child(div().id("run-own-env").flex().items_center().h(px(24.)).px_2().rounded_md().text_xs().text_color(muted()).cursor_pointer().hover(|s| s.bg(white(0.05)).text_color(text())).child(words).on_click(cx.listener(|t, _, _, cx| t.change_run(cx, |s| s.show_env = !s.show_env))))
                }),
        );
        if s.show_env {
            let mut card = info_card().mt_1();
            for (i, (k, v)) in own.into_iter().enumerate() {
                card = card.child(
                    div()
                        .id(("own-env", i))
                        .flex()
                        .gap_3()
                        .px_3()
                        .py(px(4.))
                        .text_xs()
                        .cursor_pointer()
                        .hover(|s| s.bg(white(0.04)))
                        .tooltip(tip("Change it for this container"))
                        .child(div().flex_none().w(px(170.)).truncate().text_color(muted()).child(k.clone()))
                        .child(div().flex_1().min_w_0().truncate().text_color(text()).child(v.clone()))
                        .on_click(cx.listener(move |t, _, window, cx| {
                            let row = EnvRow { name: t.run_input("NAME", &k, cx), value: t.run_input("Value", &v, cx), needed: false };
                            window.focus(&row.value.read(cx).focus);
                            t.change_run(cx, |s| s.env.push(row));
                        })),
                );
            }
            body = body.child(card);
        }

        body = body.child(label("Volumes and folders of the Mac → in the container"));
        for (i, m) in s.mounts.iter().enumerate() {
            let bad = why(Field::Mount(i)).is_some();
            let ro = m.read_only;
            body = body
                .child(
                    line()
                        .child(field(format!("run-from-{i}"), &m.from, bad, window, cx).flex_1().flex_basis(px(0.)).pr_0().child(icon_button(format!("run-choose-{i}"), "folder", 12., "Choose a folder of the Mac").on_click(cx.listener(move |t, _, window, cx| {
                            cx.stop_propagation();
                            t.choose_run_folder(Some(i), window, cx)
                        }))))
                        .child(arrow("→"))
                        .child(field(format!("run-to-{i}"), &m.to, bad, window, cx).flex_1().flex_basis(px(0.)))
                        .child(
                            div()
                                .id(("run-ro", i))
                                .flex()
                                .flex_none()
                                .items_center()
                                .gap(px(6.))
                                .h(px(30.))
                                .px_1()
                                .text_xs()
                                .text_color(if ro { text() } else { muted() })
                                .cursor_pointer()
                                .child(check_box(Some(ro)))
                                .child("Read only")
                                .on_click(cx.listener(move |t, _, _, cx| t.change_run(cx, |s| s.mounts[i].read_only = !ro))),
                        )
                        .child(remove(format!("run-mount-x-{i}"), cx, |s, i| drop(s.mounts.remove(i)), i)),
                )
                .children(error(Field::Mount(i)));
            // Two databases on one volume ruin it, so say when a name leads to data that's there already.
            let from = text_of(&m.from, cx);
            if !bad && self.volumes.iter().any(|v| v.name == from) {
                let users = self.volume_users(&from);
                let words = if users.is_empty() { format!("{from} exists already. The container gets what's in it.") } else { format!("{from} is used by {} too.", users.join(", ")) };
                body = body.child(div().mt_0().mb(px(6.)).px_1().text_xs().text_color(amber()).child(words));
            }
        }
        body = body.child(
            div()
                .flex()
                .child(add("run-add-volume", "Add a volume").on_click(cx.listener(|t, _, window, cx| t.add_run_mount("", window, cx))))
                .child(add("run-add-folder", "Add a folder of the Mac").on_click(cx.listener(|t, _, window, cx| t.choose_run_folder(None, window, cx)))),
        );

        let own_command = s.defaults.as_ref().map(|d| d.command.clone()).filter(|c| !c.is_empty()).filter(|_| spec.command.is_empty());
        body = body
            .child(label("Command"))
            .child(field("run-command", &s.command, why(Field::Command).is_some(), window, cx))
            .children(why(Field::Command).map(|w| hint(w, true)).or(own_command.map(|c| hint(format!("By itself it runs: {c}"), false))))
            .when(spec.terminal, |d| d.child(hint("That's a shell, so it gets a terminal and keeps running.", false)));

        let root = cx.entity();
        let set = move |change: fn(&mut RunSheet, usize)| {
            let root = root.clone();
            move |i: usize, _: &mut Window, cx: &mut App| root.update(cx, |t, cx| t.change_run(cx, |s| change(s, i)))
        };
        let numbered = |labels: Vec<&'static str>| labels.into_iter().enumerate().collect::<Vec<(usize, &'static str)>>();
        let restart = RESTART.iter().position(|(r, _)| *r == s.restart).unwrap_or(0);
        let platform = PLATFORMS.iter().position(|(p, _)| *p == s.platform).unwrap_or(0);
        body = body
            .child(label("Start again"))
            .child(div().flex().child(segments("run-restart", &numbered(RESTART.map(|r| r.1).to_vec()), restart, set(|s, i| s.restart = RESTART[i].0))))
            .child(label("Processor"))
            .child(div().flex().child(segments("run-platform", &numbered(PLATFORMS.map(|p| p.1).to_vec()), platform, set(|s, i| s.platform = PLATFORMS[i].0))));

        let command = run::as_text(&spec.docker_run());
        let copied = self.copied.as_ref().is_some_and(|c| c.as_ref() == command.as_str());
        body = body.child(label("The same in a terminal")).child(
            div()
                .relative()
                .p_3()
                .pr_10()
                .rounded_lg()
                .bg(rgb(0x141418))
                .border_1()
                .border_color(border())
                .font_family(MONO)
                .text_size(px(11.))
                .line_height(px(17.))
                .text_color(rgb(0xc8c8d0))
                .child(command.clone())
                .child(div().absolute().top(px(6.)).right(px(6.)).child(icon_button("run-copy", if copied { "check" } else { "copy" }, 13., if copied { "Copied" } else { "Copy" }).on_click(cx.listener(move |t, _, _, cx| t.copy(command.clone(), cx))))),
        );

        let job = s.job.and_then(|id| self.actions.work.read(cx).job(id)).map(|j| (j.id, j.progress.clone()));
        let foot = match job {
            Some((id, progress)) => {
                let pulling = !progress.parts.is_empty();
                let words = if progress.note.is_empty() { "Starting".to_string() } else { progress.note };
                let left = div().flex().flex_col().gap(px(5.)).pr_2().child(div().truncate().text_xs().text_color(muted()).child(words)).when(pulling, |d| d.child(bar(progress.fraction, accent(), 3.))).into_any_element();
                sheet_foot(Some(left))
                    .child(button("run-stop", "Cancel", false).cursor_pointer().on_click(cx.listener(move |t, _, _, cx| t.actions.work.clone().update(cx, |w, cx| w.cancel(id, cx)))))
                    .child(button("run-hide", "Hide", true).cursor_pointer().on_click(cx.listener(|t, _, _, cx| {
                        t.actions.run = None;
                        cx.notify();
                    })))
            }
            None => {
                let blocked = !wrong.is_empty() || text_of(&s.image, cx).is_empty();
                sheet_foot(None)
                    .child(button("run-cancel", "Cancel", false).cursor_pointer().on_click(cx.listener(|t, _, _, cx| {
                        t.actions.run = None;
                        cx.notify();
                    })))
                    .child(unless(blocked, button("run-go", if s.missing { "Pull and run" } else { "Run" }, true)).on_click(cx.listener(|t, _, _, cx| t.submit_run(cx))))
            }
        };
        Some(
            sheet(600., "Run an image", body, foot, window)
                .capture_key_down(cx.listener(|t, e: &KeyDownEvent, window, cx| {
                    match e.keystroke.key.as_str() {
                        "escape" => t.actions.run = None,
                        "enter" => t.submit_run(cx),
                        "tab" => cycle(&t.run_fields(cx), e.keystroke.modifiers.shift, window),
                        _ => return,
                    }
                    cx.stop_propagation();
                    cx.notify();
                }))
                .into_any_element(),
        )
    }
}
