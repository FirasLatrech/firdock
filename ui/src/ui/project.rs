//! The page of a Compose project: its services, its logs as one, and bringing it up and down.
use super::kit::*;
use super::*;
use crate::compose::{self, Act, Origin};
use crate::menu::Item;
use crate::work::{Problem, State};

/// Projects without containers that can be brought up again: taken down here, or opened from a file.
#[derive(Default)]
pub(super) struct Known(Vec<Origin>);

impl Known {
    fn file() -> String {
        crate::channel::home() + "/projects.json"
    }

    pub fn load() -> Known {
        let read = |v: &serde_json::Value| {
            let list = |k: &str| v[k].as_array().into_iter().flatten().filter_map(|f| f.as_str().map(String::from)).collect::<Vec<_>>();
            Some(Origin { name: v["name"].as_str()?.into(), dir: v["dir"].as_str()?.into(), files: list("files"), env_files: list("env_files") })
        };
        let saved: serde_json::Value = std::fs::read(Self::file()).ok().and_then(|b| serde_json::from_slice(&b).ok()).unwrap_or_default();
        Known(saved.as_array().into_iter().flatten().filter_map(read).collect())
    }

    fn save(&self) {
        let all: Vec<_> = self.0.iter().map(|o| json!({"name": o.name, "dir": o.dir, "files": o.files, "env_files": o.env_files})).collect();
        let file = Self::file();
        if std::fs::write(format!("{file}.tmp"), json!(all).to_string()).is_ok() {
            let _ = std::fs::rename(format!("{file}.tmp"), &file);
        }
    }

    pub fn remember(&mut self, origin: Origin) {
        if !origin.files.is_empty() && self.0.iter().all(|o| *o != origin) {
            self.0.retain(|o| o.name != origin.name);
            self.0.push(origin);
            self.save();
        }
    }

    fn forget(&mut self, name: &str) {
        self.0.retain(|o| o.name != name);
        self.save();
    }
}

impl Root {
    fn members(&self, project: &str) -> Vec<Container> {
        self.containers.iter().filter(|c| c.project.as_deref() == Some(project)).cloned().collect()
    }

    fn origin_of(&self, project: &str) -> Option<Origin> {
        self.containers.iter().filter(|c| c.project.as_deref() == Some(project)).find_map(|c| c.origin.clone()).or_else(|| self.actions.known.0.iter().find(|o| o.name == project).cloned())
    }

    /// Remembered projects that have no containers now, by name.
    pub(super) fn projects_down(&self) -> Vec<String> {
        self.actions.known.0.iter().map(|o| o.name.clone()).filter(|n| !self.containers.iter().any(|c| c.project.as_ref() == Some(n))).collect()
    }

    /// Whether there's anything to show of a project: containers, or a file to make them from.
    pub(super) fn has_project(&self, name: &str) -> bool {
        self.origin_of(name).is_some() || self.containers.iter().any(|c| c.project.as_deref() == Some(name))
    }

    pub(super) fn open_project(&mut self, name: &str, cx: &mut Context<Self>) {
        self.open_section(Section::Containers, cx);
        self.pick(&Row::Project(name.to_string()), cx);
    }

    /// Asks for a Compose file and shows its project.
    pub(super) fn choose_compose_file(&mut self, cx: &mut Context<Self>) {
        let picked = crate::mac::choose(PathPromptOptions { files: true, directories: false, multiple: false, prompt: Some("Open".into()) }, cx);
        cx.spawn(async move |this, cx| {
            let Some(file) = picked.await.and_then(|p| p.into_iter().next()) else { return };
            let _ = this.update(cx, |t, cx| t.open_compose_file(file, cx));
        })
        .detach();
    }

    pub(super) fn open_compose_file(&mut self, file: std::path::PathBuf, cx: &mut Context<Self>) {
        cx.spawn(async move |this, cx| {
            let checked = cx.background_spawn(async move { compose::check(&file) }).await;
            let _ = this.update(cx, |t, cx| match checked {
                Ok(origin) => {
                    let name = origin.name.clone();
                    t.actions.known.remember(origin);
                    t.open_project(&name, cx);
                    t.tab = Tab::Info;
                }
                Err(p) => t.show_problem(p, cx),
            });
        })
        .detach();
    }

    pub(super) fn compose(&mut self, name: &str, act: Act, cx: &mut Context<Self>) {
        let origin = self.origin_of(name).unwrap_or(Origin { name: name.to_string(), ..Default::default() });
        let about = About::Project(name.to_string());
        let work = self.actions.work.clone();
        // A second click on the same button.
        if work.read(cx).doing(&about).is_some_and(|j| j.title == act.doing(name)) || !self.free_for(&about, cx) {
            return;
        }
        work.update(cx, |w, cx| w.start(about, act.doing(name), cx, move |report| compose::run(&origin, act, report)));
        cx.notify();
    }

    /// Takes a project down with exactly these volumes, and remembers it, so it can be brought up again.
    fn take_down(&mut self, name: &str, volumes: Vec<String>, cx: &mut Context<Self>) {
        let origin = self.origin_of(name).unwrap_or(Origin { name: name.to_string(), ..Default::default() });
        let about = About::Project(name.to_string());
        let work = self.actions.work.clone();
        if !self.free_for(&about, cx) {
            return;
        }
        self.actions.known.remember(origin.clone());
        work.update(cx, |w, cx| w.start(about, Act::Down.doing(name), cx, move |report| compose::down(&origin, &volumes, report)));
        cx.notify();
    }

    /// Compose makes a container again when its settings or its image changed, and that deletes the old one.
    fn ask_renew(&mut self, name: &str, cx: &mut Context<Self>) {
        let project = name.to_string();
        let words = "Containers whose settings or image have changed are deleted and made again. Files written inside those, outside volumes, are lost. Volumes stay.".to_string();
        let names = self.members(name).iter().map(|c| c.name.clone()).collect();
        self.ask(Ask { title: format!("Update {name} from its Compose file?"), words, lists: vec![("Its containers".into(), names, false)], extra: None, go: "Update".into(), go_extra: None, act: std::rc::Rc::new(move |t, _, _, cx| t.compose(&project, Act::Renew, cx)) }, cx);
    }

    /// Why Compose can't do anything with this project, if it can't.
    fn no_compose_for(&self, origin: &Option<Origin>) -> Option<Problem> {
        if self.actions.compose == Some(false) {
            return Some(compose::no_compose());
        }
        match origin.as_ref().map(|o| o.missing()) {
            Some(None) => None,
            Some(Some(file)) if file.starts_with('/') => Some(Problem::new("Its Compose file is gone", format!("There's no {file} any more. Its containers can still be stopped, started and deleted."))),
            Some(Some(_)) => Some(Problem::new("Its Compose file isn't known", "Its containers can still be stopped, started and deleted.")),
            None => Some(Problem::new("Its Compose file isn't known", "Its containers can still be stopped, started and deleted.")),
        }
    }

    /// Looks for Compose once, when it's first needed.
    fn look_for_compose(&mut self, cx: &mut Context<Self>) {
        if self.actions.compose.is_some() || std::mem::replace(&mut self.actions.looking, true) {
            return;
        }
        cx.spawn(async move |this, cx| {
            let found = cx.background_spawn(async { compose::find().is_some() }).await;
            let _ = this.update(cx, |t, cx| {
                t.actions.looking = false;
                t.actions.compose = Some(found);
                cx.notify();
            });
        })
        .detach();
    }

    pub(super) fn ask_down(&mut self, name: &str, cx: &mut Context<Self>) {
        let members = self.members(name);
        if members.is_empty() {
            // There's nothing left to take down but its place in the list.
            self.actions.known.forget(name);
            self.selected_project = None;
            return cx.notify();
        }
        let volumes: Vec<&Volume> = self.volumes.iter().filter(|v| v.project.as_deref() == Some(name)).collect();
        let list: Vec<String> = volumes.iter().map(|v| match v.size {
            Some(s) => format!("{} ({})", v.name, data::fmt_bytes(s)),
            None => v.name.clone(),
        }).collect();
        let n = members.len();
        let containers = members.iter().map(|c| c.name.clone()).collect::<Vec<_>>().join(", ");
        let words = format!("Deletes its {n} container{} and its networks: {containers}. Files written inside them, outside volumes, go too. Images stay, and you can bring it up again.", if n == 1 { "" } else { "s" });
        let project = name.to_string();
        // What's shown and what's deleted come from the same list, made now.
        let named: Vec<String> = volumes.iter().map(|v| v.name.clone()).collect();
        self.ask(
            Ask {
                title: format!("Take {name} down?"),
                words,
                lists: Vec::new(),
                extra: (!list.is_empty()).then(|| Extra { label: format!("Delete its {} too", if list.len() == 1 { "volume".to_string() } else { format!("{} volumes", list.len()) }), items: list, warning: "Their data can't be brought back.".into(), on: false }),
                go: "Take down".into(),
                go_extra: Some("Take down and delete data".into()),
                act: std::rc::Rc::new(move |t, volumes, _, cx| t.take_down(&project, if volumes { named.clone() } else { Vec::new() }, cx)),
            },
            cx,
        );
    }

    pub(super) fn project_items(&self, name: &str, cx: &mut Context<Self>) -> Vec<Item> {
        let origin = self.origin_of(name);
        let able = self.no_compose_for(&origin).is_none();
        let n = || name.to_string();
        let (up, renew, pull, last) = (n(), n(), n(), n());
        let mut items = vec![
            Item::new("Bring up").icon("play").on_click(cx.listener(move |t, _, _, cx| t.compose(&up, Act::Up, cx))).enabled(able),
            Item::new("Update from the Compose file…").icon("refresh").on_click(cx.listener(move |t, _, _, cx| t.ask_renew(&renew, cx))).enabled(able && !self.members(name).is_empty()),
            Item::new("Pull newer images").icon("download").on_click(cx.listener(move |t, _, _, cx| t.compose(&pull, Act::Pull, cx))).enabled(able),
            Item::separator(),
        ];
        if let Some(dir) = origin.as_ref().map(|o| o.dir.clone()).filter(|d| !d.is_empty()) {
            items.push(Item::new("Open its folder").icon("folder").on_click(move |_, _, _| crate::mac::open(&dir)));
        }
        if let Some(file) = origin.as_ref().and_then(|o| o.files.first().cloned()) {
            items.push(Item::new("Open the Compose file").icon("note").on_click(move |_, _, _| crate::mac::open(&file)));
        }
        items.push(Item::separator());
        items.push(if self.members(name).is_empty() {
            Item::new("Take off the list").icon("x").on_click(cx.listener(move |t, _, _, cx| {
                t.actions.known.forget(&last);
                t.selected_project = None;
                cx.notify();
            }))
        } else {
            Item::new("Take down…").icon("delete").danger().keys_of(commands::Delete).on_click(cx.listener(move |t, _, _, cx| t.ask_down(&last, cx)))
        });
        items
    }

    /// Images of this project that were pulled again since its containers were made.
    fn newer_images(&self, members: &[Container]) -> Vec<String> {
        let mut newer: Vec<String> = members.iter().filter(|c| self.has_newer_image(c)).map(|c| c.label().to_string()).collect();
        newer.sort();
        newer.dedup();
        newer
    }

    /// Whether the name a container was made with leads to another image now. Docker's list shows such a container
    /// with its image's ID in place of the name, which only its details still have.
    pub(super) fn has_newer_image(&self, c: &Container) -> bool {
        if !c.image.starts_with("sha256:") {
            return false;
        }
        match self.made_from(&c.id).and_then(|name| crate::pull::Reference::parse(&name).ok()) {
            Some(r) => self.images.iter().any(|i| i.id != c.image_id && i.tags.contains(&r.name())),
            None => c.project.is_some(),
        }
    }

    /// The page of a project: its logs as one, or its services, volumes and files.
    pub(super) fn render_project(&mut self, name: String, _: &Window, cx: &mut Context<Self>) -> AnyElement {
        let members = self.members(&name);
        let origin = self.origin_of(&name);
        self.look_for_compose(cx);
        let on = members.iter().filter(|c| c.running()).count();
        let trouble = self.no_compose_for(&origin);
        let with_compose = trouble.is_none();
        let n = || name.clone();
        let (up, stop, restart, more, root) = (n(), n(), n(), n(), cx.entity());
        let job = self.actions.work.read(cx).jobs.iter().rev().find(|j| j.about == About::Project(name.clone())).map(|j| (j.id, j.title.clone(), j.state.clone(), j.progress.clone()));
        let busy = matches!(&job, Some((_, _, State::Running, _)));
        let all_on = on == members.len() && on > 0;
        let bar_top = top_bar()
            .child(pane_title(name.clone()))
            .child(self.tab_bar(cx))
            .child(div().flex_none().w(px(4.)))
            .when(!all_on, |d| {
                let label = if members.is_empty() { "Bring up" } else { "Start" };
                d.child(unless(busy || members.is_empty() && !with_compose, button("project-up", label, true).h(px(26.)).text_xs()).on_click(cx.listener(move |t, _, _, cx| t.compose(&up, if with_compose { Act::Up } else { Act::Start }, cx))))
            })
            .when(on > 0 && self.page_width >= ROOMY, |d| {
                d.child(icon_button("project-restart", "refresh", 14., tip_keys("Restart all", "⇧⌘R")).on_click(cx.listener(move |t, _, _, cx| t.compose(&restart, Act::Restart, cx))))
                    .child(icon_button("project-stop", "stop", 14., tip_keys("Stop all", "⌘.")).on_click(cx.listener(move |t, _, _, cx| t.compose(&stop, Act::Stop, cx))))
            })
            .child(menu::button(icon_button("project-more", "more", 14., "More"), move |_, cx| root.update(cx, |t, cx| t.project_items(&more, cx))));

        let banner: Option<AnyElement> = job.and_then(|(id, title, state, progress)| match state {
            State::Running => {
                let words = if progress.note.is_empty() { title.to_string() } else { progress.note };
                Some(
                    div()
                        .flex()
                        .flex_none()
                        .items_center()
                        .gap_3()
                        .h(px(38.))
                        .pl_3()
                        .pr_2()
                        .border_b_1()
                        .border_color(border())
                        .child(icon("loading", 13.).text_color(accent()))
                        .child(div().flex_1().min_w_0().truncate().text_xs().text_color(text()).child(words))
                        .child(div().flex_none().w(px(90.)).child(bar(progress.fraction, accent(), 3.)))
                        .child(button("project-cancel", "Cancel", false).h(px(24.)).text_xs().cursor_pointer().on_click(cx.listener(move |t, _, _, cx| t.actions.work.clone().update(cx, |w, cx| w.cancel(id, cx)))))
                        .into_any_element(),
                )
            }
            State::Failed(p) => Some(
                div()
                    .flex_none()
                    .p_3()
                    .border_b_1()
                    .border_color(border())
                    .child(notice("alert", red(), p.title.clone(), p.hint.clone()))
                    .child(div().flex().gap_2().mt_2().children(self.remedy_button("project-remedy", &p, cx)).child(button("project-ok", "Close", false).cursor_pointer().on_click(cx.listener(move |t, _, _, cx| t.actions.work.clone().update(cx, |w, cx| w.forget(id, cx))))))
                    .into_any_element(),
            ),
            _ => None,
        });

        let newer = self.newer_images(&members);
        let hint_newer = (!newer.is_empty() && !busy && with_compose).then(|| {
            let up = name.clone();
            div()
                .flex()
                .flex_none()
                .items_center()
                .gap_3()
                .h(px(38.))
                .pl_3()
                .pr_2()
                .border_b_1()
                .border_color(border())
                .child(icon("layers", 13.).text_color(amber()))
                .child(div().flex_1().min_w_0().truncate().text_xs().text_color(text()).child(format!("There are newer images for {}.", newer.join(", "))))
                .child(button("project-newer", "Use them", false).h(px(24.)).text_xs().cursor_pointer().tooltip(tip("Makes those containers again from the newer images")).on_click(cx.listener(move |t, _, _, cx| t.ask_renew(&up, cx))))
        });

        let content = if self.tab == Tab::Logs && !members.is_empty() {
            self.render_logs(&members.iter().collect::<Vec<_>>(), cx)
        } else {
            self.render_services(&name, &members, origin, trouble, cx)
        };
        div().flex().flex_col().flex_1().min_w_0().min_h_0().child(bar_top).children(banner).children(hint_newer).child(content).into_any_element()
    }

    /// What the files of a project that's down say it has. Compose reads them once per visit.
    fn services_in_file(&mut self, origin: Option<&Origin>, cx: &mut Context<Self>) -> Vec<(String, String)> {
        let Some(o) = origin else { return Vec::new() };
        if let Some((_, services)) = self.actions.services.as_ref().filter(|(n, _)| *n == o.name) {
            return services.clone();
        }
        self.actions.services = Some((o.name.clone(), Vec::new()));
        let o = o.clone();
        cx.spawn(async move |this, cx| {
            let name = o.name.clone();
            let found = cx.background_spawn(async move { compose::services(&o) }).await;
            let _ = this.update(cx, |t, cx| {
                if t.actions.services.as_ref().is_some_and(|(n, _)| *n == name) {
                    t.actions.services = Some((name, found));
                    cx.notify();
                }
            });
        })
        .detach();
        Vec::new()
    }

    fn render_services(&mut self, name: &str, members: &[Container], origin: Option<Origin>, trouble: Option<Problem>, cx: &mut Context<Self>) -> AnyElement {
        let on = members.iter().filter(|c| c.running()).count();
        let volumes: Vec<Volume> = self.volumes.iter().filter(|v| v.project.as_deref() == Some(name)).cloned().collect();
        let subtitle = match (members.len(), volumes.len()) {
            (0, 0) => "Not running".to_string(),
            (0, _) => "Not running. Its volumes are still there".into(),
            (n, _) => format!("{on} of {n} running"),
        };
        let pill = if on > 0 { ("Up", green()) } else if members.is_empty() { ("Down", muted()) } else { ("Stopped", muted()) };
        let mut body = div().id("project-page").flex().flex_col().flex_1().overflow_y_scroll().p_4().child(detail_header(div().flex_none().child(stack_icon()), name.to_string(), subtitle, Some(pill)));
        if let Some(p) = &trouble {
            body = body.child(div().mt_2().child(notice("alert", amber(), p.title.clone(), p.hint.clone())).children(self.remedy_button("project-trouble", p, cx).map(|b| div().flex().mt_2().child(b))));
        }
        if !members.is_empty() {
            let mut card = info_card();
            for (i, c) in members.iter().enumerate() {
                let pick = c.id.clone();
                let state = if c.running() { green() } else { faint() };
                let mut sub = vec![c.image.clone()];
                sub.extend(c.ports.first().cloned());
                card = card.child(
                    div()
                        .id(("service", i))
                        .flex()
                        .items_center()
                        .gap_3()
                        .h(px(48.))
                        .px_3()
                        .when(i > 0, |d| d.border_t_1().border_color(white(0.04)))
                        .cursor_pointer()
                        .hover(|s| s.bg(white(0.03)))
                        .child(container_avatar(&c.image, self.logos.get(&c.image).copied().flatten(), state))
                        .child(div().flex().flex_col().flex_1().min_w_0().child(div().truncate().text_sm().text_color(text()).child(c.label().to_string())).child(div().truncate().text_xs().text_color(muted()).child(sub.join(" · "))))
                        .child(div().flex_none().max_w(px(150.)).truncate().text_xs().text_color(muted()).child(c.status.clone()))
                        .child(icon("chevron_right", 12.).text_color(faint()))
                        .on_click(cx.listener(move |t, _, window, cx| t.go_to(Section::Containers, &Row::Container(pick.clone(), true), window, cx))),
                );
            }
            body = body.child(section_label("Services")).child(card);
        }
        if members.is_empty() && trouble.is_none() {
            let services = self.services_in_file(origin.as_ref(), cx);
            if !services.is_empty() {
                let mut card = info_card();
                for (i, (service, image)) in services.into_iter().enumerate() {
                    let logo = data::image_logo(&image, true).flatten();
                    card = card.child(
                        div()
                            .flex()
                            .items_center()
                            .gap_3()
                            .h(px(48.))
                            .px_3()
                            .when(i > 0, |d| d.border_t_1().border_color(white(0.04)))
                            .child(avatar(&image_base(&image), image_kind(&image), logo, None, 30.).opacity(0.6))
                            .child(div().flex().flex_col().flex_1().min_w_0().child(div().truncate().text_sm().text_color(text()).child(service)).child(div().truncate().text_xs().text_color(muted()).child(image))),
                    );
                }
                body = body.child(section_label("Services")).child(card);
            }
        }
        if !volumes.is_empty() {
            let mut card = info_card();
            for (i, v) in volumes.into_iter().enumerate() {
                let pick = v.name.clone();
                card = card.child(
                    div()
                        .id(("project-volume", i))
                        .flex()
                        .items_center()
                        .gap_3()
                        .h(px(34.))
                        .px_3()
                        .text_sm()
                        .cursor_pointer()
                        .hover(|s| s.bg(white(0.03)))
                        .child(icon("drive", 13.).text_color(muted()))
                        .child(div().flex_1().min_w_0().truncate().text_color(text()).child(v.name.clone()))
                        .children(v.size.map(|s| div().flex_none().text_xs().text_color(muted()).child(data::fmt_bytes(s))))
                        .child(icon("chevron_right", 12.).text_color(faint()))
                        .on_click(cx.listener(move |t, _, window, cx| {
                            t.tab = Tab::Files;
                            t.go_to(Section::Volumes, &Row::Volume(pick.clone()), window, cx);
                        })),
                );
            }
            body = body.child(section_label("Volumes")).child(card);
        }
        if let Some(o) = origin.filter(|o| !o.files.is_empty()) {
            let mut card = info_card();
            for (i, f) in o.files.iter().enumerate() {
                let (open, show) = (f.clone(), f.clone());
                card = card.child(
                    div()
                        .flex()
                        .items_center()
                        .gap_1()
                        .h(px(34.))
                        .pl_3()
                        .pr_1()
                        .text_sm()
                        .child(div().flex_1().min_w_0().truncate().text_color(text()).child(f.clone()))
                        .child(icon_button(format!("file-open-{i}"), "note", 13., "Open").on_click(move |_, _, _| crate::mac::open(&open)))
                        .child(icon_button(format!("file-show-{i}"), "folder", 13., "Show in Finder").on_click(move |_, _, _| crate::mac::reveal(std::path::Path::new(&show)))),
                );
            }
            body = body.child(section_label(if o.files.len() == 1 { "Compose file" } else { "Compose files" })).child(card);
        }
        body.into_any_element()
    }

    /// The row of a project that's down, at the end of the list of containers.
    pub(super) fn down_face(&self, name: &str, group: &SharedString, cx: &mut Context<Self>) -> rows::Face {
        let up = name.to_string();
        let bring_up = row_action(format!("down-up-{name}"), "play", "Bring up", group).on_click(cx.listener(move |t, _, _, cx| {
            cx.stop_propagation();
            t.open_project(&up, cx);
            t.compose(&up, Act::Up, cx);
        }));
        rows::Face { badge: div().flex_none().opacity(0.45).child(stack_icon()).into_any_element(), title: name.to_string(), sub: "Down".into(), tint: None, actions: vec![bring_up.into_any_element()] }
    }
}

#[cfg(test)]
mod tests {
    use super::super::actions::tests::endless;
    use super::*;

    #[::core::prelude::v1::test]
    fn what_was_confirmed_never_just_vanishes() {
        let mut app = TestAppContext::single();
        app.executor().allow_parking();
        let (root, cx) = app.add_window_view(|window, cx| Root::new(window, cx));
        cx.run_until_parked();
        root.update(cx, |t, cx| {
            let said = |t: &mut Root| t.toast.take().map(|t| t.text.to_string()).unwrap_or_default();
            t.actions.work.clone().update(cx, |w, cx| w.start(About::Project("shop".into()), "Pulling images for shop", cx, endless));
            t.take_down("shop", vec!["shop_data".into()], cx);
            assert!(said(t).contains("Pulling images for shop"));
            t.compose("shop", Act::Pull, cx);
            assert_eq!(said(t), "", "a second click on the same button");
            t.busy.insert("machine:u".into(), "Starting");
            t.machine_call("delete", "u".into(), cx);
            assert!(said(t).contains("Starting u"));
            assert_eq!(t.busy.get("machine:u"), Some(&"Starting"), "it isn't being deleted");
        });
    }
}
