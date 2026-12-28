//! ⌘K: a few letters find any container, image, volume or machine, and anything that can be done.
use super::*;
use crate::commands::*;

const SHOWN: usize = 60;
const TALL: f32 = 38.;
const ROWS: f32 = 9.;

pub(super) struct Palette {
    input: Entity<TextInput>,
    picked: usize,
    scroll: UniformListScrollHandle,
    _typed: Subscription,
}

type Run = Rc<dyn Fn(&mut Root, &mut Window, &mut Context<Root>)>;

struct Hit {
    icon: &'static str,
    logo: Option<(String, &'static str)>,
    title: String,
    sub: String,
    keys: Option<String>,
    run: Run,
}

/// How well a text answers what was typed: every word has to be in it, best at the beginning of a word. None when one isn't.
fn score(typed: &str, text: &str) -> Option<i32> {
    let text = text.to_lowercase();
    let mut sum = 0;
    for word in typed.to_lowercase().split_whitespace() {
        let starts = |i: usize| text[..i].chars().next_back().is_none_or(|c| !c.is_alphanumeric());
        let places: Vec<usize> = text.match_indices(word).map(|(i, _)| i).collect();
        sum += if places.first() == Some(&0) {
            100
        } else if places.iter().any(|i| starts(*i)) {
            80
        } else if !places.is_empty() {
            50
        } else if word.chars().count() > 1 {
            // The letters in this order, close together: "pgdt" finds "pg-data".
            let mut from = 0;
            let mut gaps = 0;
            for c in word.chars() {
                let i = text[from..].find(c)?;
                gaps += i;
                from += i + c.len_utf8();
            }
            if gaps > word.len() * 3 {
                return None;
            }
            30 - gaps.min(29) as i32
        } else {
            return None;
        };
    }
    // Of two that fit, the shorter one was more likely meant.
    Some(sum * 10 - text.chars().count().min(90) as i32 / 3)
}

/// The keyboard stays in the field, so the one the arrows are on is said.
fn told(a: Access, hit: &Hit, on: bool) -> Access {
    let words = if hit.sub.is_empty() { hit.title.clone() } else { format!("{}, {}", hit.title, hit.sub) };
    let a = a.role(AccessRole::Row).label(words).selected(on);
    if on { a.said(false) } else { a }
}

impl Root {
    pub(super) fn open_palette(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let input = cx.new(|cx| TextInput::new("Search, or type what to do", cx).leave_arrows());
        input.update(cx, |i, cx| i.enter(window, cx));
        let typed = cx.observe(&input, |t, _, cx| {
            if let Some(p) = t.palette.as_mut() {
                p.picked = 0;
                p.scroll.scroll_to_item(0, ScrollStrategy::Top);
            }
            cx.notify();
        });
        self.palette = Some(Palette { input, picked: 0, scroll: UniformListScrollHandle::new(), _typed: typed });
        cx.notify();
    }

    fn hits(&self, typed: &str, window: &Window) -> Vec<Hit> {
        let mut all: Vec<(i32, Hit)> = Vec::new();
        let mut add = |bonus: i32, searched: &str, hit: Hit| {
            if let Some(s) = score(typed, searched) {
                all.push((s + bonus, hit));
            }
        };
        let hit = |icon, title: String, sub: &str, run: Run| Hit { icon, logo: None, title, sub: sub.to_string(), keys: None, run };
        let command = |icon, title: String, action: Box<dyn gpui::Action>| {
            let keys = commands::keys_for(action.as_ref(), window);
            Hit { keys, ..hit(icon, title, "", Rc::new(move |_, window, cx| window.dispatch_action(action.boxed_clone(), cx))) }
        };
        let on = self.engine == Engine::Running;
        let empty = typed.trim().is_empty();
        if on {
            // What can be done with what's open comes first.
            if let Some(row) = self.current() {
                let label = match &row {
                    Row::Container(id, _) => self.containers.iter().find(|c| c.id == *id).map_or(String::new(), |c| c.label().to_string()),
                    Row::Image(id) => self.images.iter().find(|i| i.id == *id).map_or(String::new(), |i| i.name.clone()),
                    Row::Network(_) => self.network().map_or(String::new(), |n| n.name),
                    Row::Build(_) => self.build().map_or(String::new(), |b| format!("the build of {}", b.name())),
                    Row::Kube(key) => key.rsplit('/').next().unwrap_or_default().to_string(),
                    other => other.key().to_string(),
                };
                let runs = self.current_runs();
                if let Some(r) = runs {
                    let verb = if r { "Stop" } else { "Start" };
                    add(400, &format!("{verb} {label}"), command(if r { "stop" } else { "play" }, format!("{verb} {label}"), Box::new(StartStop)));
                }
                if runs == Some(true) {
                    add(390, &format!("Restart {label}"), command("refresh", format!("Restart {label}"), Box::new(Restart)));
                    if matches!(row, Row::Container(..)) {
                        add(380, &format!("Open {label} in the browser"), command("globe", format!("Open {label} in the browser"), Box::new(OpenInBrowser)));
                    }
                    if self.tabs().iter().any(|t| t.0 == Tab::Terminal) {
                        add(370, &format!("Open a terminal in {label}"), command("shell", format!("Open a terminal in {label}"), Box::new(OpenShell)));
                    }
                }
                if self.cluster_door().is_some() {
                    add(380, &format!("Open {label} in the browser"), command("globe", format!("Open {label} in the browser"), Box::new(OpenInBrowser)));
                }
                if !matches!(&row, Row::Kube(key) if !self.is_pod(key)) {
                    add(300, &format!("Delete {label}"), command("delete", format!("Delete {label}…"), Box::new(Delete)));
                }
            }
            for c in &self.containers {
                let id = c.id.clone();
                let state = c.trouble().unwrap_or_else(|| if c.running() { "running".into() } else { "stopped".into() });
                let logo = self.logos.get(&c.image).copied().flatten().map(|l| (c.image.clone(), l));
                let pick = Row::Container(id.clone(), c.project.is_some());
                let sub = c.project.as_ref().map_or(state.clone(), |p| format!("{p} · {state}"));
                let open: Run = Rc::new(move |t, window, cx| t.go_to(Section::Containers, &pick, window, cx));
                add(if c.running() { 60 } else { 40 }, &format!("{} {} {}", c.label(), c.name, c.image), Hit { logo, ..hit("box", c.label().to_string(), &sub, open) });
                // "restart web" does it, wherever one is.
                if typed.trim().contains(' ') {
                    let verbs: &[(&'static str, &'static str, &'static str)] = if c.running() { &[("Stop", "stop", "stop"), ("Restart", "restart", "refresh")] } else { &[("Start", "start", "play")] };
                    for (verb, call, icon) in verbs {
                        let (id, call) = (id.clone(), *call);
                        add(20, &format!("{verb} {}", c.name), hit(icon, format!("{verb} {}", c.name), "", Rc::new(move |t, _, cx| t.run_container(&id, call, cx))));
                    }
                }
            }
            let mut projects: Vec<&String> = self.containers.iter().filter_map(|c| c.project.as_ref()).collect();
            projects.sort();
            projects.dedup();
            for p in projects {
                let pick = Row::Project(p.clone());
                add(50, p, hit("layers", p.clone(), "Compose project", Rc::new(move |t, window, cx| t.go_to(Section::Containers, &pick, window, cx))));
            }
            if !empty {
                for m in &self.machines {
                    let pick = Row::Machine(m.name.clone());
                    add(30, &format!("{} {}", m.name, m.distro), hit("monitor", m.name.clone(), "machine", Rc::new(move |t, window, cx| t.go_to(Section::Machines, &pick, window, cx))));
                }
                for i in &self.images {
                    let pick = Row::Image(i.id.clone());
                    let logo = self.logos.get(&i.name).copied().flatten().map(|l| (i.name.clone(), l));
                    add(10, &i.name, Hit { logo, ..hit("layers", i.name.clone(), &format!("image · {}", data::fmt_bytes(i.size)), Rc::new(move |t, window, cx| t.go_to(Section::Images, &pick, window, cx))) });
                }
                for (id, name) in self.networks.names() {
                    let pick = Row::Network(id);
                    add(10, &name, hit("network", name.clone(), "network", Rc::new(move |t, window, cx| t.go_to(Section::Networks, &pick, window, cx))));
                }
                for (key, name, what) in self.cluster.names() {
                    let pick = Row::Kube(key);
                    add(20, &name, hit("wheel", name.clone(), &what, Rc::new(move |t, window, cx| t.go_to(Section::Kubernetes, &pick, window, cx))));
                }
                for v in &self.volumes {
                    let pick = Row::Volume(v.name.clone());
                    add(10, &v.name, hit("drive", v.name.clone(), "volume", Rc::new(move |t, window, cx| t.go_to(Section::Volumes, &pick, window, cx))));
                }
            }
        }
        for (i, (_, icon, label)) in SECTIONS.iter().enumerate() {
            add(5, &format!("{label} go to show"), command(icon, format!("Go to {label}"), Box::new(ShowSection(i))));
        }
        if on {
            add(0, "New machine create linux", command("plus", "New machine…".into(), Box::new(NewMachine)));
            add(0, "Run an image new container", hit("play", "Run an image…".into(), "", Rc::new(|t, window, cx| t.open_run("", window, cx))));
            add(0, "Pull an image download", hit("download", "Pull an image…".into(), "", Rc::new(|t, window, cx| t.open_pull(window, cx))));
            add(0, "Open a Compose file project", hit("folder", "Open a Compose file…".into(), "", Rc::new(|t, _, cx| t.choose_compose_file(cx))));
            add(0, "New volume create", hit("drive", "New volume…".into(), "", Rc::new(|t, window, cx| t.open_empty_volume(window, cx))));
            add(0, "Import from OrbStack Docker Desktop", command("download", "Import from another app…".into(), Box::new(ImportWork)));
            let (run, what) = if self.cluster.is_on() { ("Stop", "stop") } else { ("Start", "start") };
            add(0, &format!("{run} Kubernetes cluster kubectl"), hit(if what == "stop" { "stop" } else { "play" }, format!("{run} Kubernetes"), "", Rc::new(move |t, _, cx| {
                t.open_section(Section::Kubernetes, cx);
                t.change_cluster(what, cx)
            })));
            add(0, "Refresh reload", command("refresh", "Refresh".into(), Box::new(Refresh)));
            add(0, "Show what uses the CPU top stats network disk", hit("activity", "Show what uses the CPU".into(), "", Rc::new(|t, _, cx| t.open_section(Section::Activity, cx))));
            add(0, "Show memory use RAM", hit("activity", "Show memory use".into(), "", Rc::new(|t, _, cx| if !t.resources { t.toggle_resources(cx) })));
            if self.shows_logs() {
                add(0, "Next error in the log", command("chevron_down", "Next error in the log".into(), Box::new(NextError)));
                add(0, "Previous error in the log", command("chevron_up", "Previous error in the log".into(), Box::new(PreviousError)));
                add(0, "Wrap long lines", command("note", "Wrap long lines".into(), Box::new(ToggleWrap)));
                add(0, "Show times in the log", command("note", "Show times in the log".into(), Box::new(ToggleTimes)));
            }
        }
        if matches!(self.engine, Engine::Running | Engine::Stopped) {
            let label = format!("{} the {} engine", if on { "Stop" } else { "Start" }, crate::channel::name());
            add(-5, &label, hit(if on { "stop" } else { "play" }, label.clone(), "", Rc::new(move |t, _, cx| t.set_engine(!on, cx))));
        }
        // Equal ones stay in the order they were added in.
        all.sort_by_key(|(s, _)| -s);
        all.truncate(SHOWN);
        all.into_iter().map(|(_, h)| h).collect()
    }

    /// Opens a section with this row selected, and gives the list the keyboard.
    pub(super) fn go_to(&mut self, section: Section, row: &Row, window: &mut Window, cx: &mut Context<Self>) {
        self.open_section(section, cx);
        if let Row::Container(id, true) = row {
            if let Some(p) = self.containers.iter().find(|c| c.id == *id).and_then(|c| c.project.clone()) {
                self.collapsed.remove(&p);
            }
        }
        self.pick(row, cx);
        self.show_current(cx);
        window.focus(&self.list_focus);
    }

    fn choose_hit(&mut self, run: Run, window: &mut Window, cx: &mut Context<Self>) {
        self.palette = None;
        // A command goes to what had the keyboard before, so that comes back first.
        self.follow_dialogs(window, cx);
        run(self, window, cx);
        cx.notify();
    }

    fn palette_key(&mut self, e: &KeyDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        let Some(typed) = self.palette.as_ref().map(|p| p.input.read(cx).value.clone()) else { return };
        let hits = self.hits(&typed, window);
        let Some(p) = self.palette.as_mut() else { return };
        let last = hits.len().saturating_sub(1);
        p.picked = match e.keystroke.key.as_str() {
            "down" => if p.picked >= last { 0 } else { p.picked + 1 },
            "up" => if p.picked == 0 { last } else { p.picked - 1 },
            "pagedown" => (p.picked + 8).min(last),
            "pageup" => p.picked.saturating_sub(8),
            "enter" => {
                cx.stop_propagation();
                if let Some(run) = hits.get(p.picked).map(|h| h.run.clone()) {
                    self.choose_hit(run, window, cx);
                }
                return;
            }
            _ => return,
        };
        p.scroll.scroll_to_item(p.picked, ScrollStrategy::Top);
        cx.stop_propagation();
        cx.notify();
    }

    pub(super) fn render_palette(&mut self, window: &Window, cx: &mut Context<Self>) -> Option<AnyElement> {
        let p = self.palette.as_ref()?;
        let (input, picked, scroll) = (p.input.clone(), p.picked, p.scroll.clone());
        let typed = input.read(cx).value.clone();
        let hits = Rc::new(self.hits(&typed, window));
        let count = hits.len();
        let list = uniform_list(
            "hits",
            count,
            cx.processor(move |_, range: Range<usize>, _, cx| {
                range
                    .filter_map(|i| Some((i, hits.get(i)?)))
                    .map(|(i, h)| {
                        let (on, run) = (i == picked, h.run.clone());
                        let face = match &h.logo {
                            Some((name, logo)) => avatar(&image_base(name), image_kind(name), Some(logo), None, 20.).into_any_element(),
                            None => div().flex_none().size(px(20.)).flex().items_center().justify_center().child(icon(h.icon, 15.).text_color(if on { text() } else { muted() })).into_any_element(),
                        };
                        div().h(px(TALL)).px_2().child(
                            div()
                                .id(("hit", i))
                                .access(|a| told(a, h, on))
                                .flex()
                                .items_center()
                                .gap_3()
                                .h_full()
                                .px_2()
                                .rounded_md()
                                .text_sm()
                                .when(on, |d| d.bg(white(0.09)))
                                .child(face)
                                .child(div().flex_shrink().min_w_0().truncate().text_color(text()).child(h.title.clone()))
                                .child(div().flex_1().min_w(px(20.)).truncate().text_xs().text_color(muted()).child(h.sub.clone()))
                                .children(h.keys.clone().map(|k| div().flex_none().text_xs().text_color(muted()).child(k)))
                                .on_hover(cx.listener(move |t, over: &bool, _, cx| {
                                    if let Some(p) = t.palette.as_mut().filter(|p| *over && p.picked != i) {
                                        p.picked = i;
                                        cx.notify();
                                    }
                                }))
                                .on_click(cx.listener(move |t, _, window, cx| t.choose_hit(run.clone(), window, cx))),
                        )
                    })
                    .collect::<Vec<_>>()
            }),
        )
        .h(px(TALL * (count as f32).min(ROWS)))
        .track_scroll(scroll.clone());
        let bar = scroll.0.borrow().base_handle.clone();
        Some(
            overlay()
                .items_start()
                .bg(hsla(0., 0., 0., 0.3))
                .on_mouse_down(MouseButton::Left, cx.listener(|t, _, _, cx| {
                    t.palette = None;
                    cx.notify();
                }))
                .child(
                    modal_card(560.)
                        .mt(px((f32::from(window.viewport_size().height) * 0.14).min(110.)))
                        .max_w(window.viewport_size().width - px(48.))
                        .p_0()
                        .access(|a| a.label("Search and commands"))
                        .occlude()
                        .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                        .on_key_down(cx.listener(Self::palette_key))
                        .child(div().flex().flex_none().items_center().gap_3().h(px(46.)).px_4().border_b_1().border_color(white(0.08)).child(icon("search", 15.).text_color(muted())).child(input))
                        .child(if count == 0 {
                            div().access(|a| a.role(AccessRole::Status).said(false)).h(px(64.)).flex().items_center().justify_center().text_sm().text_color(muted()).child("Nothing found").into_any_element()
                        } else {
                            div().id("results").access(|a| a.role(AccessRole::List).label("Results")).relative().py(px(6.)).child(list).child(scroll_bar("hits-bar", bar)).into_any_element()
                        }),
                )
                .into_any_element(),
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    // `use gpui::*` brings gpui's own `test` macro into scope, so name the standard one.
    #[::core::prelude::v1::test]
    fn the_likeliest_comes_first() {
        let best = |typed: &str, among: &[&str]| among.iter().filter_map(|t| Some((score(typed, t)?, *t))).max().map(|x| x.1.to_string());
        assert_eq!(best("web", &["shop-web-1", "web", "cobweb"]).as_deref(), Some("web"));
        assert_eq!(best("db", &["shop-db-1", "adblock"]).as_deref(), Some("shop-db-1"));
        assert_eq!(best("pgdt", &["pg-data", "postgres"]).as_deref(), Some("pg-data"));
        assert_eq!(best("rest web", &["Restart web", "Restart db"]).as_deref(), Some("Restart web"));
        assert_eq!(score("x", "web"), None);
        assert_eq!(score("webx", "web"), None);
        assert!(score("", "anything").is_some() && score("é", "café").is_some());
    }
}
