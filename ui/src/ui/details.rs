//! The Info tab of a container: everything Docker knows about it, to search through, and what else can be done
//! with a container than starting and stopping it.
use super::kit::*;
use super::*;
use crate::inspect::{self, Kind, Row as Fact, Section as Group};
use crate::menu::Item;
use crate::work::State;
use serde_json::Value;

/// Stopping normally takes a moment. After this long it's worth saying that it hangs.
pub(super) const HANGS: Duration = Duration::from_secs(3);
/// How long Docker waits before it kills a container that doesn't stop.
const PATIENCE: u64 = 10;

pub(super) struct Details {
    id: String,
    /// How the container stood when Docker was asked, to ask again once that changes.
    status: (String, String),
    inspect: Option<Value>,
    sections: Vec<Group>,
    error: Option<String>,
    search: Entity<TextInput>,
    /// Shows Docker's own answer, line by line.
    raw: bool,
    lines: Vec<SharedString>,
    hits: Vec<usize>,
    hit: usize,
    scroll: UniformListScrollHandle,
    secrets: bool,
}

pub(super) struct Rename {
    id: String,
    old: String,
    name: Entity<TextInput>,
    error: Option<String>,
}

/// The address to open for a container: its domain where the Mac knows those, else the first port it has here.
pub(super) fn front_door(c: &Container) -> String {
    let port = c.ports.iter().find_map(|p| p.split_once(" → ")).filter(|(_, inside)| inside.ends_with("/tcp"));
    match port {
        Some((mac, _)) if !std::path::Path::new("/etc/resolver/firdock.local").exists() => format!("http://localhost:{mac}"),
        _ => format!("https://{}", c.domain()),
    }
}

/// Databases have no page to open.
pub(super) fn has_page(c: &Container) -> bool {
    image_kind(&c.image) != "drive"
}

impl Root {
    /// Opens a container's page, or copies the address of one that has none.
    pub(super) fn go_to_door(&mut self, c: &Container, cx: &mut Context<Self>) {
        match c.address(self.own_addresses).filter(|_| !has_page(c)) {
            Some(address) => {
                self.show_info(format!("Copied {address}"), cx);
                self.copy(address, cx);
            }
            None => crate::mac::open(&front_door(c)),
        }
    }

    fn container(&self, id: &str) -> Option<&Container> {
        self.containers.iter().find(|c| c.id == id)
    }

    /// The name of the image a container was made from, if its details are known.
    pub(super) fn made_from(&self, id: &str) -> Option<String> {
        let d = self.actions.details.as_ref().filter(|d| d.id == id)?;
        d.inspect.as_ref()?["Config"]["Image"].as_str().map(String::from)
    }

    /// Asks Docker about the container on screen, if that isn't known yet or has changed since.
    fn sync_details(&mut self, c: &Container, cx: &mut Context<Self>) {
        let status = (c.state.clone(), c.name.clone());
        if self.actions.details.as_ref().is_some_and(|d| d.id == c.id && d.status == status) {
            return;
        }
        match self.actions.details.as_mut().filter(|d| d.id == c.id) {
            Some(d) => d.status = status,
            None => {
                let search = cx.new(|cx| TextInput::search("Search", cx));
                cx.observe(&search, |t, _, cx| t.find_in_details(cx)).detach();
                self.actions.details = Some(Details { id: c.id.clone(), status, inspect: None, sections: Vec::new(), error: None, search, raw: false, lines: Vec::new(), hits: Vec::new(), hit: 0, scroll: UniformListScrollHandle::new(), secrets: false });
            }
        }
        self.load_details(cx);
    }

    /// Whether the details of this container are what the user looks at.
    fn sees_details(&self, id: &str) -> bool {
        !self.asleep && self.section == Section::Containers && self.tab == Tab::Info && self.selected.as_deref() == Some(id)
    }

    pub(super) fn load_details(&mut self, cx: &mut Context<Self>) {
        let Some(id) = self.actions.details.as_ref().map(|d| d.id.clone()) else { return };
        // Window activation also comes through here, even after switching to another page.
        if !self.sees_details(&id) {
            return;
        }
        let ask = id.clone();
        cx.spawn(async move |this, cx| {
            let answer = cx.background_spawn(async move { crate::docker::call("GET", &format!("/containers/{ask}/json"), None) }).await;
            let _ = this.update(cx, |t, cx| t.details_came(&id, answer, cx));
        })
        .detach();
    }

    fn details_came(&mut self, id: &str, answer: Result<Value, crate::docker::Fault>, cx: &mut Context<Self>) {
        let address = self.container(id).filter(|c| self.own_addresses && !has_page(c)).and_then(|c| c.address(true));
        let domains: Vec<String> = self.container(id).filter(|c| has_page(c)).map(|c| std::iter::once(c.domain()).chain(c.domains.iter().cloned()).collect()).unwrap_or_default();
        let Some(d) = self.actions.details.as_mut().filter(|d| d.id == id) else { return };
        let mut again = None;
        match answer {
            Ok(v) if d.inspect.as_ref() == Some(&v) => again = next_check(&v),
            Ok(v) => {
                d.error = None;
                d.sections = inspect::sections(&v, &domains, address.as_deref());
                d.lines = serde_json::to_string_pretty(&v).unwrap_or_default().lines().map(|l| l.to_string().into()).collect();
                again = next_check(&v);
                d.inspect = Some(v);
                self.find_in_details(cx);
                cx.notify();
            }
            Err(e) => {
                d.error = Some(e.to_string());
                cx.notify();
            }
        }
        // Docker tells when a container turns healthy or not, but not what each check said.
        if let Some(wait) = again {
            let id = id.to_string();
            cx.spawn(async move |this, cx| {
                cx.background_executor().timer(wait).await;
                let _ = this.update(cx, |t, cx| {
                    if t.actions.active && t.sees_details(&id) && t.actions.details.as_ref().is_some_and(|d| d.id == id) {
                        t.load_details(cx);
                    }
                });
            })
            .detach();
        }
    }

    fn find_in_details(&mut self, cx: &mut Context<Self>) {
        let Some(d) = self.actions.details.as_mut() else { return };
        let words = d.search.read(cx).value.trim().to_lowercase();
        d.hits = if words.is_empty() { Vec::new() } else { d.lines.iter().enumerate().filter(|(_, l)| l.to_lowercase().contains(&words)).map(|(i, _)| i).collect() };
        d.hit = 0;
        if let Some(&line) = d.hits.first() {
            d.scroll.scroll_to_item(line, ScrollStrategy::Center);
        }
        cx.notify();
    }

    fn next_hit(&mut self, back: bool, cx: &mut Context<Self>) {
        let Some(d) = self.actions.details.as_mut().filter(|d| !d.hits.is_empty()) else { return };
        let n = d.hits.len();
        d.hit = if back { (d.hit + n - 1) % n } else { (d.hit + 1) % n };
        d.scroll.scroll_to_item(d.hits[d.hit], ScrollStrategy::Center);
        cx.notify();
    }

    pub(super) fn render_info(&mut self, c: &Container, cx: &mut Context<Self>) -> AnyElement {
        if self.asleep {
            if !self.actions.details.as_ref().is_some_and(|d| d.id == c.id && d.status.0 == c.state && d.status.1 == c.name && d.inspect.is_some()) {
                return self.sleeping_docker("Wake Docker to see details", cx);
            }
        } else {
            self.sync_details(c, cx);
        }
        let Some(d) = self.actions.details.as_ref() else { return div().into_any_element() };
        let raw = d.raw;
        let root = cx.entity();
        let words = d.search.read(cx).value.trim().to_string();
        let count = (raw && !words.is_empty()).then(|| if d.hits.is_empty() { "None".to_string() } else { format!("{} of {}", d.hit + 1, d.hits.len()) });
        let focus = d.search.read(cx).focus.clone();
        let toolbar = div()
            .id("details-toolbar")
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
            .child(div().flex().flex_1().min_w_0().h(px(24.)).child(d.search.clone()))
            .children(count.map(|c| div().flex_none().text_color(muted()).child(c)))
            .child(segments("details-kind", &[(false, "Details"), (true, "JSON")], raw, move |v, _, cx| {
                root.update(cx, |t, cx| {
                    if let Some(d) = t.actions.details.as_mut() {
                        d.raw = v;
                    }
                    cx.notify();
                })
            }).access(|a| a.label("Show as")))
            .when(raw, |t| {
                t.child(icon_button("json-copy", "copy", 13., "Copy it all").on_click(cx.listener(|t, _, _, cx| {
                    if let Some(all) = t.actions.details.as_ref().map(|d| d.lines.join("\n")) {
                        t.copy(all, cx);
                        t.show_info("Copied what Docker says about it".into(), cx);
                    }
                })))
            })
            .on_click(move |_, window, _| window.focus(&focus))
            .on_key_down(cx.listener(|t, e: &KeyDownEvent, _, cx| {
                if e.keystroke.key == "enter" {
                    t.next_hit(e.keystroke.modifiers.shift, cx);
                    cx.stop_propagation();
                }
            }));
        let body = match (&d.inspect, &d.error) {
            (None, Some(e)) => {
                let e = e.clone();
                self.trouble("Couldn't read its details", &explain(&e).short, Some(e), |t, cx| t.load_details(cx), cx)
            }
            (None, None) => div().flex_1().into_any_element(),
            (Some(_), _) if raw => self.render_json(&words, cx),
            (Some(_), _) => self.render_sections(c, &words, cx),
        };
        div().flex().flex_col().flex_1().min_h_0().child(toolbar).child(body).into_any_element()
    }

    fn render_json(&self, words: &str, _: &mut Context<Self>) -> AnyElement {
        let Some(d) = self.actions.details.as_ref() else { return div().into_any_element() };
        let (lines, words, now) = (d.lines.clone(), words.to_lowercase(), d.hits.get(d.hit).copied());
        uniform_list("json", lines.len(), move |range, _, _| {
            range
                .map(|i| {
                    let line = lines[i].clone();
                    let mut marks = Vec::new();
                    // `"Name": ` in grey, what it is in white.
                    if let Some(end) = line.find("\": ") {
                        marks.push((0..end + 2, HighlightStyle { color: Some(muted().into()), ..Default::default() }));
                    }
                    let low = line.to_lowercase();
                    if !words.is_empty() && low.len() == line.len() {
                        let found: Vec<_> = low.match_indices(&words).map(|(at, m)| (at..at + m.len(), HighlightStyle { background_color: Some(Hsla::from(accent()).opacity(if now == Some(i) { 0.6 } else { 0.3 })), color: Some(hsla(0., 0., 1., 1.)), ..Default::default() })).collect();
                        if !found.is_empty() {
                            // Marks may not overlap.
                            marks = found;
                        }
                    }
                    div().h(px(17.)).px_3().whitespace_nowrap().text_color(rgb(0xc8c8d0)).child(StyledText::new(line).with_highlights(marks))
                })
                .collect()
        })
        .flex_1()
        .py_2()
        .font_family(MONO)
        .text_size(px(11.5))
        .line_height(px(17.))
        .track_scroll(d.scroll.clone())
        .into_any_element()
    }

    fn render_sections(&mut self, c: &Container, words: &str, cx: &mut Context<Self>) -> AnyElement {
        let usage = (c.running() && words.is_empty()).then(|| self.usage_card(crate::usage::Who::Container(c.id.clone()), cx));
        let Some(d) = self.actions.details.as_ref() else { return div().into_any_element() };
        let (sections, secrets) = (inspect::search(&d.sections, words), d.secrets);
        let logo = self.logos.get(&c.image).copied().flatten();
        let pill = match c.state.as_str() {
            "running" => ("Running", green()),
            "paused" => ("Paused", amber()),
            "restarting" => ("Restarting", amber()),
            _ => ("Stopped", muted()),
        };
        let mut body = div().id("info").flex().flex_col().flex_1().overflow_y_scroll().p_4();
        if words.is_empty() {
            body = body.child(detail_header(avatar(&image_base(&c.image), image_kind(&c.image), logo, None, 44.), c.name.clone(), c.image.clone(), Some(pill)));
            if self.has_newer_image(c) && self.busy_with(&c.id, cx).is_none() {
                let id = c.id.clone();
                body = body.child(div().mt_2().child(notice("layers", amber(), "There's a newer version of its image on this Mac", "Make the container again to use it. Its settings and volumes stay.").items_center().child(button("newer", "Update…", false).cursor_pointer().on_click(cx.listener(move |t, _, _, cx| t.ask_update(&id, cx))))));
            }
        }
        if sections.is_empty() {
            return body.child(no_matches()).into_any_element();
        }
        body = body.child(div().mt_2().children(usage));
        let narrow = self.page_width < 420.;
        for (n, s) in sections.iter().enumerate() {
            let hidden = s.rows.iter().any(|r| r.kind == Kind::Secret);
            let head = div().flex().items_center().justify_between().child(section_label(s.title)).when(hidden, |h| {
                h.child(div().id("secrets").mt_4().mb_1().px_1().text_xs().text_color(muted()).cursor_pointer().hover(|s| s.text_color(text())).child(if secrets { "Hide passwords" } else { "Show passwords" }).on_click(cx.listener(|t, _, _, cx| {
                    if let Some(d) = t.actions.details.as_mut() {
                        d.secrets = !d.secrets;
                    }
                    cx.notify();
                })))
            });
            let mut card = info_card();
            for (i, r) in s.rows.iter().enumerate() {
                card = card.child(self.detail_row(n * 1000 + i, r, i > 0, secrets, narrow, cx));
            }
            body = body.child(head).child(card);
        }
        body.into_any_element()
    }

    fn detail_row(&self, id: usize, r: &Fact, line: bool, secrets: bool, narrow: bool, cx: &mut Context<Self>) -> Stateful<Div> {
        let group = SharedString::from(format!("detail-{id}"));
        if r.kind == Kind::Note {
            return div().id(("detail", id)).px_3().pb_2().text_xs().text_color(muted()).child(r.value.clone());
        }
        let color = match r.kind {
            Kind::Good => green(),
            Kind::Bad => red(),
            _ => text(),
        };
        let shown = if r.kind == Kind::Secret && !secrets { "••••••••".to_string() } else { r.value.clone() };
        // An address is what's on the left. Everything else has what's worth copying on the right.
        let copy = if matches!(r.kind, Kind::Link(_)) { r.name.clone() } else { r.value.clone() };
        let copied = self.copied.as_ref().is_some_and(|c| c.as_ref() == copy.as_str());
        let go = match r.kind.clone() {
            Kind::Link(url) => Some(icon_button(format!("go-{id}"), "globe", 13., "Open in browser").on_click(move |_, _, _| crate::mac::open(&url))),
            Kind::Folder(path) => Some(icon_button(format!("go-{id}"), "folder", 13., "Show in Finder").on_click(move |_, _, _| crate::mac::reveal(std::path::Path::new(&path)))),
            Kind::Volume(name) => Some(icon_button(format!("go-{id}"), "drive", 13., "Go to the volume").on_click(cx.listener(move |t, _, window, cx| {
                t.tab = Tab::Files;
                t.go_to(Section::Volumes, &Row::Volume(name.clone()), window, cx);
            }))),
            _ => None,
        };
        div()
            .id(("detail", id))
            .group(group.clone())
            .flex()
            .items_start()
            .gap_3()
            .min_h(px(32.))
            .pl_3()
            .pr_1()
            .py(px(4.))
            .text_sm()
            .when(line, |d| d.border_t_1().border_color(white(0.04)))
            .child(
                div()
                    .flex()
                    .flex_1()
                    .min_w_0()
                    .when(narrow, |d| d.flex_col())
                    .when(!narrow, |d| d.gap_3())
                    .py(px(2.))
                    .child(div().text_color(muted()).when(narrow, |d| d.text_xs()).when(!narrow, |d| d.flex_none().w(px(170.))).child(r.name.clone()))
                    .child(div().flex_1().min_w_0().text_color(color).child(shown)),
            )
            .child(
                div()
                    .flex()
                    .flex_none()
                    .opacity(0.)
                    .group_hover(group, |s| s.opacity(1.))
                    .when(copied, |d| d.opacity(1.))
                    .children(go)
                    .child(icon_button(format!("copy-{id}"), if copied { "check" } else { "copy" }, 13., if copied { "Copied" } else { "Copy" }).on_click(cx.listener(move |t, _, _, cx| t.copy(copy.clone(), cx)))),
            )
    }

    /// The job that is changing this container, if one is.
    pub(super) fn busy_with(&self, id: &str, cx: &App) -> Option<u64> {
        self.actions.work.read(cx).doing(&About::Container(id.to_string())).map(|j| j.id)
    }

    /// Notes that a container was asked to stop, and says so on its page if that hangs.
    pub(super) fn watch_stopping(&mut self, id: &str, cx: &mut Context<Self>) {
        self.actions.stopping.insert(id.to_string(), std::time::Instant::now());
        cx.spawn(async move |this, cx| {
            cx.background_executor().timer(HANGS).await;
            let _ = this.update(cx, |t, cx| if !t.actions.stopping.is_empty() { cx.notify() });
        })
        .detach();
    }

    /// A line over a container's page while something is being done to it, or when that failed.
    pub(super) fn container_banner(&self, c: &Container, cx: &mut Context<Self>) -> Option<AnyElement> {
        let strip = || div().flex().flex_none().items_center().gap_3().h(px(38.)).pl_3().pr_2().border_b_1().border_color(border());
        let words = |w: String| div().flex_1().min_w_0().truncate().text_xs().text_color(text()).child(w);
        let id = c.id.clone();
        if self.actions.stopping.get(&c.id).is_some_and(|t| t.elapsed() >= HANGS) {
            return Some(
                strip()
                    .child(icon("alert", 13.).text_color(amber()))
                    .child(words(format!("{} isn't stopping. After {PATIENCE} seconds Docker kills it.", c.label())))
                    .child(button("kill-now", "Kill now", false).h(px(24.)).text_xs().cursor_pointer().on_click(cx.listener(move |t, _, _, cx| t.docker_call("POST", format!("/containers/{id}/kill"), cx))))
                    .into_any_element(),
            );
        }
        let work = self.actions.work.read(cx);
        let job = work.jobs.iter().rev().find(|j| j.about == About::Container(c.id.clone()))?;
        let number = job.id;
        match &job.state {
            State::Running => {
                let note = if job.progress.note.is_empty() { job.title.to_string() } else { job.progress.note.clone() };
                let pulling = !job.progress.parts.is_empty();
                Some(strip().child(icon("loading", 13.).text_color(accent())).child(words(note)).when(pulling, |d| d.child(div().flex_none().w(px(90.)).child(bar(job.progress.fraction, accent(), 3.)))).into_any_element())
            }
            State::Failed(p) => Some(
                div()
                    .flex_none()
                    .p_3()
                    .border_b_1()
                    .border_color(border())
                    .child(notice("alert", red(), p.title.clone(), p.hint.clone()).child(icon_button("job-close", "x", 11., "Close").on_click(cx.listener(move |t, _, _, cx| t.actions.work.clone().update(cx, |w, cx| w.forget(number, cx))))))
                    .into_any_element(),
            ),
            _ => None,
        }
    }

    /// Everything that can be done with one container, for its menu.
    pub(super) fn container_items(&self, id: &str, cx: &mut Context<Self>) -> Vec<Item> {
        let Some(c) = self.container(id) else { return Vec::new() };
        let (running, paused) = (c.running(), c.state == "paused");
        let post = |order: &'static str| {
            let path = format!("/containers/{}/{order}", c.id);
            cx.listener(move |t, _, _, cx| t.docker_call("POST", path.clone(), cx))
        };
        let run = |verb: &'static str| {
            let id = c.id.clone();
            cx.listener(move |t, _, _, cx| t.run_container(&id, verb, cx))
        };
        let i = || c.id.clone();
        let (rename, update, copy, delete) = (i(), i(), i(), i());
        let mut items = Vec::new();
        if running {
            items.push(Item::new("Stop").icon("stop").keys_of(commands::StartStop).on_click(run("stop")));
            items.push(Item::new("Restart").icon("refresh").keys_of(commands::Restart).on_click(run("restart")));
            items.push(Item::new("Pause").icon("pause").on_click(post("pause")));
            items.push(Item::new("Kill").icon("x").on_click(post("kill")));
        } else if paused {
            items.push(Item::new("Go on").icon("play").on_click(post("unpause")));
            items.push(Item::new("Kill").icon("x").on_click(post("kill")));
        } else {
            items.push(Item::new("Start").icon("play").keys_of(commands::StartStop).on_click(run("start")));
        }
        items.push(Item::separator());
        if let Some(address) = c.address(self.own_addresses).filter(|_| running && !has_page(&c)) {
            items.push(Item::new(format!("Copy {address}")).icon("copy").on_click(cx.listener(move |t, _, _, cx| t.copy(address.clone(), cx))));
        }
        if running && has_page(&c) {
            for mac in c.ports.iter().filter_map(|p| p.split_once(" → ")).filter(|(_, inside)| inside.ends_with("/tcp")).map(|(mac, _)| mac.to_string()).take(3) {
                items.push(Item::new(format!("Open localhost:{mac}")).icon("globe").on_click(move |_, _, _| crate::mac::open(&format!("http://localhost:{mac}"))));
            }
            let domain = c.domain();
            items.push(Item::new(format!("Open {domain}")).icon("globe").on_click(move |_, _, _| crate::mac::open(&format!("https://{domain}"))));
        }
        items.push(Item::new("Copy as docker run").icon("copy").on_click(cx.listener(move |t, _, _, cx| t.copy_docker_run(&copy, cx))));
        for (label, value) in [("Copy its name", c.name.clone()), ("Copy its ID", c.id.chars().take(12).collect())] {
            items.push(Item::new(label).icon("copy").on_click(cx.listener(move |t, _, _, cx| t.copy(value.clone(), cx))));
        }
        items.push(Item::separator());
        items.push(Item::new("Rename…").icon("note").on_click(cx.listener(move |t, _, window, cx| t.open_rename(&rename, window, cx))));
        items.push(Item::new("Update to the newest image…").icon("download").on_click(cx.listener(move |t, _, _, cx| t.ask_update(&update, cx))));
        items.push(Item::separator());
        items.push(Item::new("Delete…").icon("delete").danger().keys_of(commands::Delete).on_click(cx.listener(move |t, _, _, cx| t.ask_delete_containers(vec![delete.clone()], cx))));
        items
    }

    /// Asks before containers are deleted, however many.
    pub(super) fn ask_delete_containers(&mut self, ids: Vec<String>, cx: &mut Context<Self>) {
        let some: Vec<Container> = self.containers.iter().filter(|c| ids.contains(&c.id)).cloned().collect();
        let running = some.iter().filter(|c| c.running()).count();
        let (title, lists) = match &some[..] {
            [] => return,
            [one] => (format!("Delete {}?", one.name), Vec::new()),
            many => (format!("Delete {} containers?", many.len()), vec![(String::new(), many.iter().map(|c| c.name.clone()).collect(), false)]),
        };
        let stops = match (running, some.len()) {
            (0, _) => "",
            (_, 1) => "It's stopped first. ",
            _ => "Those that run are stopped first. ",
        };
        let words = format!("{stops}Files written inside {}, outside volumes, are gone. Volumes and images stay.", if some.len() == 1 { "it" } else { "them" });
        self.ask(Ask { title, words, lists, extra: None, go: "Delete".into(), go_extra: None, act: std::rc::Rc::new(move |t, _, _, cx| t.delete_containers(&some, cx)) }, cx);
    }

    fn delete_containers(&mut self, some: &[Container], cx: &mut Context<Self>) {
        for c in some {
            if self.selected.as_ref() == Some(&c.id) {
                self.selected = None;
            }
            let (id, running) = (c.id.clone(), c.running());
            self.busy.insert(id.clone(), "Deleting");
            if running {
                self.watch_stopping(&id, cx);
            }
            cx.spawn(async move |this, cx| {
                let done = id.clone();
                // Asked to stop first: a database that's just killed has to repair itself later.
                let gone = cx.background_spawn(async move {
                    if running {
                        crate::docker::call("POST", &format!("/containers/{id}/stop"), None)?;
                    }
                    crate::docker::call("DELETE", &format!("/containers/{id}?force=1"), None)
                });
                let gone = gone.await;
                let _ = this.update(cx, |t, cx| {
                    t.busy.remove(&done);
                    t.actions.stopping.remove(&done);
                    match gone {
                        // Those started with --rm are gone once they've stopped.
                        Ok(_) | Err(crate::docker::Fault::Refused { status: 404 | 409, .. }) => {}
                        Err(e) => t.show_error(e.to_string(), cx),
                    }
                    cx.notify();
                });
            })
            .detach();
        }
        cx.notify();
    }

    fn copy_docker_run(&mut self, id: &str, cx: &mut Context<Self>) {
        let id = id.to_string();
        cx.spawn(async move |this, cx| {
            let words = cx.background_spawn(async move {
                let c = crate::docker::call("GET", &format!("/containers/{id}/json"), None)?;
                let image = crate::docker::call("GET", &format!("/images/{}/json", c["Image"].as_str().unwrap_or("")), None).unwrap_or_default();
                Ok::<_, crate::docker::Fault>(crate::run::as_text(&inspect::docker_run(&c, &image)))
            });
            let words = words.await;
            let _ = this.update(cx, |t, cx| match words {
                Ok(w) => {
                    t.copy(w, cx);
                    t.show_info("Copied the docker run command".into(), cx);
                }
                Err(e) => t.show_error(e.to_string(), cx),
            });
        })
        .detach();
    }

    /// Says what making a container again means, and what it loses, then does it.
    pub(super) fn ask_update(&mut self, id: &str, cx: &mut Context<Self>) {
        let Some(c) = self.container(id).cloned() else { return };
        // Compose keeps track of its containers, so it should be the one that replaces them.
        let compose = c.origin.clone().filter(|o| o.missing().is_none()).zip(c.service.clone());
        cx.spawn(async move |this, cx| {
            let ask = c.id.clone();
            let found = cx.background_spawn(async move { (crate::recreate::written_inside(&ask), compose.filter(|_| crate::compose::find().is_some())) });
            let (inside, compose) = found.await;
            let _ = this.update(cx, |t, cx| {
                let lost = if inside > 100_000 { format!(" It has written {} inside itself, outside volumes: that is lost.", data::fmt_bytes(inside)) } else { " Files written inside it, outside volumes, are lost.".to_string() };
                let (words, lists) = match &compose {
                    None => (format!("Pulls the newest {}. If there is one, {} is stopped and made again from it, with the same settings and volumes.{lost} If the new one doesn't start, the old one comes back.", c.image, c.label()), Vec::new()),
                    // It replaces all containers of a service, and deletes each before the new one has started.
                    Some((_, service)) => {
                        let all: Vec<String> = t.containers.iter().filter(|o| o.project == c.project && o.service == c.service).map(|o| o.name.clone()).collect();
                        let words = format!("Pulls the newest {}. If there is one, or the Compose file has changed, {service} is deleted and made again as the file says. Its volumes stay.{lost} The old one can't come back if the new one doesn't start.", c.image);
                        (words, if all.len() > 1 { vec![("All its containers".to_string(), all, false)] } else { Vec::new() })
                    }
                };
                t.ask(Ask { title: format!("Update {}?", c.label()), words, lists, extra: None, go: "Update".into(), go_extra: None, act: std::rc::Rc::new(move |t, _, _, cx| t.update_container(&c, compose.clone(), cx)) }, cx);
            });
        })
        .detach();
    }

    /// With Compose, for the service it names, or without, as the question said.
    fn update_container(&mut self, c: &Container, compose: Option<(crate::compose::Origin, String)>, cx: &mut Context<Self>) {
        let (id, title) = (c.id.clone(), format!("Updating {}", c.label()));
        if !self.free_for(&About::Container(id.clone()), cx) {
            return;
        }
        self.actions.work.clone().update(cx, |w, cx| {
            w.start(About::Container(id.clone()), title, cx, move |r| match compose {
                Some((origin, service)) => crate::compose::update(&origin, &service, r),
                None => crate::recreate::run(&id, r),
            })
        });
    }

    pub(super) fn open_rename(&mut self, id: &str, window: &mut Window, cx: &mut Context<Self>) {
        let Some(old) = self.container(id).map(|c| c.name.clone()) else { return };
        let name = cx.new(|cx| TextInput::new("Name", cx));
        name.update(cx, |i, cx| {
            i.set(&old, cx);
            i.enter(window, cx);
        });
        cx.observe(&name, |t, _, cx| {
            if let Some(r) = t.actions.rename.as_mut() {
                r.error = None;
            }
            cx.notify();
        })
        .detach();
        self.actions.rename = Some(Rename { id: id.to_string(), old, name, error: None });
        cx.notify();
    }

    fn rename_problem(&self, r: &Rename, cx: &App) -> Option<String> {
        let name = text_of(&r.name, cx);
        if r.error.is_some() {
            return r.error.clone();
        }
        if name != r.old && self.containers.iter().any(|c| c.name == name) {
            return Some(format!("There's already a container called {name}."));
        }
        (!name.is_empty() && !crate::run::valid_name(&name)).then(|| "A name has two or more letters, digits, dots, dashes or underscores.".into())
    }

    fn submit_rename(&mut self, cx: &mut Context<Self>) {
        let Some(r) = self.actions.rename.as_ref() else { return };
        let (id, name) = (r.id.clone(), text_of(&r.name, cx));
        if name == r.old {
            self.actions.rename = None;
            return cx.notify();
        }
        if name.is_empty() || self.rename_problem(r, cx).is_some() {
            return;
        }
        cx.spawn(async move |this, cx| {
            let path = format!("/containers/{id}/rename?name={}", crate::docker::enc(&name));
            let done = cx.background_spawn(async move { crate::docker::call("POST", &path, None) }).await;
            let _ = this.update(cx, |t, cx| {
                match done {
                    Ok(_) => t.actions.rename = None,
                    Err(e) => {
                        if let Some(r) = t.actions.rename.as_mut() {
                            r.error = Some(crate::work::sentence(&e.to_string()));
                        }
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    pub(super) fn render_rename(&mut self, window: &Window, cx: &mut Context<Self>) -> Option<AnyElement> {
        let r = self.actions.rename.as_ref()?;
        let wrong = self.rename_problem(r, cx);
        let compose = self.container(&r.id).is_some_and(|c| c.project.is_some());
        let name = text_of(&r.name, cx);
        let body = div()
            .flex()
            .flex_col()
            .mt_2()
            .child(field(&r.name, wrong.as_deref(), window, cx))
            .when(wrong.is_none() && !name.is_empty() && !compose, |d| d.child(hint(format!("Its address will be {}.firdock.local.", name.to_lowercase()), false)))
            .when(compose, |d| d.child(hint("Compose finds it by its label, and gives it its old name back when it makes it again.", false)));
        let foot = sheet_foot(None)
            .child(button("rename-cancel", "Cancel", false).cursor_pointer().on_click(cx.listener(|t, _, _, cx| {
                t.actions.rename = None;
                cx.notify();
            })))
            .child(unless(wrong.is_some() || name.is_empty(), button("rename-go", "Rename", true)).on_click(cx.listener(|t, _, _, cx| t.submit_rename(cx))));
        Some(
            sheet(400., &format!("Rename {}", r.old), body, foot, window)
                .on_key_down(cx.listener(|t, e: &KeyDownEvent, _, cx| {
                    if e.keystroke.key == "enter" {
                        t.submit_rename(cx);
                        cx.stop_propagation();
                    }
                }))
                .into_any_element(),
        )
    }
}

/// When the next health check will have something new to say. None without checks.
fn next_check(c: &Value) -> Option<Duration> {
    let test = c["Config"]["Healthcheck"]["Test"].as_array()?;
    if test.first().is_none_or(|t| t == "NONE") || c["State"]["Running"] != true {
        return None;
    }
    let every = c["Config"]["Healthcheck"]["Interval"].as_u64().filter(|n| *n > 0).unwrap_or(30_000_000_000);
    Some(Duration::from_nanos(every).max(Duration::from_secs(2)))
}
