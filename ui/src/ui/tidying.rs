//! The "Clean up" page: what takes the space, what of it can go, and what the Mac got back.
use super::kit::*;
use super::*;
use crate::cleanup::{self, Item, Kind, Usage, KINDS};
use crate::work::{Stage, State};

/// How tall the bar with the button is.
pub(super) const FOOT: f32 = 60.;

#[derive(Default)]
pub(super) struct CleanUp {
    usage: Option<Usage>,
    error: Option<String>,
    loading: bool,
    picked: HashSet<(Kind, String)>,
    /// Someone has picked something or taken it out. Until then it's what can safely go, whenever that turns up.
    touched: bool,
    /// The kinds whose things are listed one by one.
    open: HashSet<Kind>,
    /// The page is on screen, so it was measured when it came there.
    pub shown: bool,
}

fn title(kind: Kind) -> &'static str {
    match kind {
        Kind::Container => "Stopped containers",
        Kind::Image => "Images nobody uses",
        Kind::Cache => "Build cache",
        Kind::Volume => "Volumes nobody uses",
    }
}

fn about(kind: Kind) -> &'static str {
    match kind {
        Kind::Container => "Files written inside them go too. Volumes stay.",
        Kind::Image => "You can pull or build them again.",
        Kind::Cache => "Builds make it again. The next ones take longer.",
        Kind::Volume => "Their data is deleted for good.",
    }
}

fn color(kind: Option<Kind>) -> Rgba {
    match kind {
        Some(Kind::Image) => accent(),
        Some(Kind::Volume) => rgb(0x7fb4e6),
        Some(Kind::Cache) => amber(),
        Some(Kind::Container) => green(),
        None => rgb(0x5c5c6a),
    }
}

/// "3 images", "1 volume".
fn count(kind: Kind, n: usize) -> String {
    let one = match kind {
        Kind::Container => "container",
        Kind::Image => "image",
        Kind::Cache => return "the build cache".into(),
        Kind::Volume => "volume",
    };
    format!("{n} {one}{}", if n == 1 { "" } else { "s" })
}

/// "a, b and c".
fn listed(words: &[String]) -> String {
    match words {
        [] => String::new(),
        [one] => one.clone(),
        [most @ .., last] => format!("{} and {last}", most.join(", ")),
    }
}

impl Root {
    pub(super) fn open_clean_up(&mut self, cx: &mut Context<Self>) {
        self.open_section(Section::CleanUp, cx);
    }

    /// Asks Docker what there is. `fresh` forgets what was picked, and picks what can safely go.
    fn measure_space(&mut self, fresh: bool, cx: &mut Context<Self>) {
        self.actions.clean.touched &= !fresh;
        if std::mem::replace(&mut self.actions.clean.loading, true) {
            return;
        }
        cx.notify();
        cx.spawn(async move |this, cx| {
            let usage = cx.background_spawn(async { cleanup::usage() }).await;
            let _ = this.update(cx, |t, cx| {
                let c = &mut t.actions.clean;
                c.loading = false;
                c.error = usage.as_ref().err().map(|e| e.to_string());
                if let Ok(u) = usage {
                    if !c.touched {
                        c.picked = u.safe();
                    }
                    c.picked.retain(|(k, id)| u.items.iter().any(|i| i.kind == *k && i.id == *id));
                    c.usage = Some(u);
                }
                cx.notify();
            });
        })
        .detach();
    }

    /// Something in Docker changed. What's on screen is measured again, unless we're the ones changing it.
    pub(super) fn clean_up_changed(&mut self, cx: &mut Context<Self>) {
        if self.section == Section::CleanUp && self.cleaning(cx).is_none_or(|s| s != State::Running) {
            // Measuring keeps the VM awake, so it waits until someone looks.
            if self.actions.active {
                self.measure_space(false, cx);
            } else {
                self.actions.clean.shown = false;
            }
        }
    }

    fn cleaning(&self, cx: &App) -> Option<State> {
        self.actions.work.read(cx).jobs.iter().rev().find(|j| j.about == About::CleanUp).map(|j| j.state.clone())
    }

    fn picked_items(&self) -> Vec<Item> {
        let c = &self.actions.clean;
        c.usage.iter().flat_map(|u| u.items.iter().filter(|i| c.picked.contains(&(i.kind, i.id.clone())) && u.free(i, &c.picked))).cloned().collect()
    }

    fn mark(&mut self, kind: Kind, ids: Vec<String>, on: bool, cx: &mut Context<Self>) {
        self.actions.clean.touched = true;
        for id in ids {
            if on {
                self.actions.clean.picked.insert((kind, id));
            } else {
                self.actions.clean.picked.remove(&(kind, id));
            }
        }
        cx.notify();
    }

    fn ask_clean_up(&mut self, cx: &mut Context<Self>) {
        let items = self.picked_items();
        if items.is_empty() {
            return;
        }
        let of = |k: Kind| items.iter().filter(|i| i.kind == k).map(|i| if i.tags.len() > 1 { i.tags.join(", ") } else { i.name.clone() }).collect::<Vec<_>>();
        let lists = KINDS
            .into_iter()
            .map(|k| (k, of(k)))
            .filter(|(_, names)| !names.is_empty())
            .map(|(k, names)| match k {
                Kind::Cache => ("The build cache".to_string(), Vec::new(), false),
                Kind::Volume => (format!("{}, and all the data in {}", count(k, names.len()), if names.len() == 1 { "it" } else { "them" }), names, true),
                _ => (count(k, names.len()), names, false),
            })
            .collect();
        let volumes = items.iter().any(|i| i.kind == Kind::Volume);
        let size = data::fmt_bytes(self.actions.clean.usage.as_ref().map_or(0, |u| u.freed(&self.actions.clean.picked)));
        self.ask(
            Ask {
                title: format!("Delete this and free {size}?"),
                words: if volumes { "Data in volumes can't be brought back.".into() } else { String::new() },
                lists,
                extra: None,
                go: "Delete".into(),
                go_extra: None,
                act: std::rc::Rc::new(move |t, _, _, cx| {
                    let items = items.clone();
                    t.actions.clean.touched = false;
                    t.actions.work.clone().update(cx, |w, cx| w.start(About::CleanUp, "Cleaning up", cx, move |r| cleanup::clean(&items, r)));
                }),
            },
            cx,
        );
    }

    pub(super) fn render_clean_up(&mut self, _: &Window, cx: &mut Context<Self>) -> AnyElement {
        if self.actions.active && !std::mem::replace(&mut self.actions.clean.shown, true) {
            self.measure_space(false, cx);
        }
        let bar_top = top_bar().child(pane_title("Clean up".into())).child(icon_button("clean-again", "refresh", 14., "Measure again").on_click(cx.listener(|t, _, _, cx| t.measure_space(false, cx))));
        let page = |body: AnyElement, foot: Option<AnyElement>| div().flex().flex_col().flex_1().min_w_0().min_h_0().child(bar_top).child(body).children(foot).into_any_element();
        let job = self.actions.work.read(cx).jobs.iter().rev().find(|j| j.about == About::CleanUp).map(|j| (j.id, j.state.clone(), j.progress.clone()));
        if let Some((id, State::Running, progress)) = job {
            let note = if progress.note.is_empty() { "Starting".to_string() } else { progress.note.clone() };
            let body = div()
                .id("cleaning")
                .flex()
                .flex_col()
                .flex_1()
                .items_center()
                .overflow_y_scroll()
                .p_4()
                .child(
                    div()
                        .flex()
                        .flex_col()
                        .w_full()
                        .max_w(px(720.))
                        .gap_3()
                        .child(div().flex().items_center().gap_4().child(div().flex_1().min_w_0().truncate().text_sm().text_color(text()).child(note)).child(button("clean-stop", "Stop", false).h(px(26.)).text_xs().cursor_pointer().on_click(cx.listener(move |t, _, _, cx| t.actions.work.clone().update(cx, |w, cx| w.cancel(id, cx))))))
                        .child(bar(progress.fraction, accent(), 6.))
                        .child(parts_card(&progress.parts)),
                )
                .into_any_element();
            return page(body, None);
        }
        let c = &self.actions.clean;
        let Some(u) = c.usage.as_ref() else {
            let body = match &c.error {
                Some(e) => self.trouble("Couldn't measure what takes space", &explain(e).short, Some(e.clone()), |t, cx| t.measure_space(true, cx), cx),
                None => empty_state("clean", "Measuring…", "Docker is adding up what everything takes.").into_any_element(),
            };
            return page(body, None);
        };

        let mut column = div().flex().flex_col().w_full().max_w(px(720.)).pb_2();
        if let Some((id, state, progress)) = job {
            let failed: Vec<_> = progress.parts.iter().filter(|p| p.stage == Stage::Failed).cloned().collect();
            let close = icon_button("clean-close", "x", 11., "Close").on_click(cx.listener(move |t, _, _, cx| t.actions.work.clone().update(cx, |w, cx| w.forget(id, cx))));
            let said = match state {
                State::Done(done) => Some(notice("check", green(), done.words, if failed.is_empty() { String::new() } else { "Not everything could go:".into() })),
                State::Failed(p) => Some(notice("alert", red(), p.title, if failed.is_empty() { p.hint } else { String::new() })),
                State::Canceled => Some(notice("alert", muted(), "Stopped", "What was deleted before that is gone.")),
                State::Running => None,
            };
            column = column.children(said.map(|s| div().mb_3().child(s.child(close)).when(!failed.is_empty(), |d| d.child(div().mt_2().child(parts_card(&failed))))));
        }
        column = column.child(disk_card(u)).child(section_label("What can go"));
        if u.items.is_empty() {
            column = column.child(info_card().child(div().h(px(48.)).px_3().flex().items_center().gap_3().text_sm().text_color(muted()).child(icon("check", 14.).text_color(green())).child("Nothing. Everything that takes space is in use.")));
        } else {
            let mut card = info_card();
            let mut first = true;
            for kind in KINDS {
                let items: Vec<&Item> = u.items.iter().filter(|i| i.kind == kind).collect();
                if items.is_empty() {
                    continue;
                }
                card = card.child(self.kind_row(kind, &items, u, first, cx));
                first = false;
                if c.open.contains(&kind) {
                    for i in items {
                        card = card.child(self.item_row(i, u, cx));
                    }
                }
            }
            column = column.child(card);
        }
        let picked = self.picked_items();
        let freed = u.freed(&c.picked);
        let mut words: Vec<String> = KINDS.into_iter().map(|k| (k, picked.iter().filter(|i| i.kind == k).count())).filter(|(_, n)| *n > 0).map(|(k, n)| count(k, n)).collect();
        words.sort_by_key(|w| w.starts_with("the"));
        // Layers of an image that was built here belong to the build cache as well.
        let holds = picked.iter().any(|i| i.kind == Kind::Image) && u.items.iter().any(|i| i.kind == Kind::Cache) && !picked.iter().any(|i| i.kind == Kind::Cache);
        let summary = if picked.is_empty() { "Pick what should go.".to_string() } else { format!("Frees about {}: {}", data::fmt_bytes(freed), listed(&words)) };
        let foot = div()
            .flex()
            .flex_none()
            .items_center()
            .justify_center()
            .h(px(FOOT))
            .px_4()
            .border_t_1()
            .border_color(border())
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap_3()
                    .w_full()
                    .max_w(px(720.))
                    .child(div().flex().flex_col().flex_1().min_w_0().child(div().text_sm().text_color(if picked.is_empty() { muted() } else { text() }).child(summary)).when(holds, |d| d.child(div().text_xs().text_color(muted()).child("What was built here is in the build cache too, and only comes back with it."))))
                    .child(unless(picked.is_empty(), button("clean-go", "Clean up…", true)).flex_none().on_click(cx.listener(|t, _, _, cx| t.ask_clean_up(cx)))),
            )
            .into_any_element();
        page(div().id("clean-page").flex().flex_col().flex_1().min_h_0().items_center().overflow_y_scroll().p_4().child(column).into_any_element(), (!u.items.is_empty()).then_some(foot))
    }

    fn kind_row(&self, kind: Kind, items: &[&Item], u: &Usage, first: bool, cx: &mut Context<Self>) -> AnyElement {
        let c = &self.actions.clean;
        let can: Vec<&&Item> = items.iter().filter(|i| u.free(i, &c.picked)).collect();
        let on = can.iter().filter(|i| c.picked.contains(&(kind, i.id.clone()))).count();
        let state = if on == 0 { Some(false) } else if on == can.len() { Some(true) } else { None };
        // All of a kind at once frees layers that no single one would.
        let all: HashSet<(Kind, String)> = c.picked.iter().filter(|(k, _)| *k == Kind::Container).cloned().chain(can.iter().map(|i| (kind, i.id.clone()))).collect();
        let others: HashSet<(Kind, String)> = all.iter().filter(|(k, _)| *k != kind).cloned().collect();
        let size = u.freed(&all).saturating_sub(u.freed(&others));
        let open = c.open.contains(&kind);
        let ids: Vec<String> = can.iter().map(|i| i.id.clone()).collect();
        let single = kind == Kind::Cache;
        let name = if single { title(kind).to_string() } else { format!("{} · {}", title(kind), items.len()) };
        let blocked = can.is_empty();
        div()
            .id(SharedString::from(format!("kind-{kind:?}")))
            .when(!single, |d| d.access(|a| a.role(AccessRole::Row).expanded(open)))
            .flex()
            .items_center()
            .gap_3()
            .px_3()
            .py(px(10.))
            .when(!first, |d| d.border_t_1().border_color(white(0.06)))
            .child(div().id(SharedString::from(format!("all-{kind:?}"))).access(|a| a.label(format!("All of {}", title(kind))).disabled(blocked)).p_1().when(blocked, |d| d.opacity(0.35)).when(!blocked, |d| d.cursor_pointer()).child(tick_box(state)).on_click(cx.listener(move |t, _, _, cx| {
                cx.stop_propagation();
                t.mark(kind, ids.clone(), state != Some(true), cx)
            })))
            .child(
                div()
                    .flex()
                    .flex_col()
                    .flex_1()
                    .min_w_0()
                    .child(div().truncate().text_sm().text_color(text()).child(name))
                    .child(div().text_xs().text_color(if kind == Kind::Volume { amber() } else { muted() }).child(about(kind))),
            )
            .child(div().flex_none().text_sm().text_color(text()).child(data::fmt_bytes(size)))
            .child(div().flex_none().w(px(12.)).when(!single, |d| d.child(icon(if open { "chevron_down" } else { "chevron_right" }, 12.).text_color(muted()))))
            .when(!single, |d| {
                d.cursor_pointer().hover(|s| s.bg(white(0.025))).on_click(cx.listener(move |t, _, _, cx| {
                    if !t.actions.clean.open.remove(&kind) {
                        t.actions.clean.open.insert(kind);
                    }
                    cx.notify();
                }))
            })
            .into_any_element()
    }

    fn item_row(&self, i: &Item, u: &Usage, cx: &mut Context<Self>) -> AnyElement {
        let c = &self.actions.clean;
        let free = u.free(i, &c.picked);
        let on = free && c.picked.contains(&(i.kind, i.id.clone()));
        let (kind, id) = (i.kind, i.id.clone());
        let detail = if free { i.detail.clone() } else { "A stopped container has it. Pick that one too.".to_string() };
        div()
            .id(SharedString::from(format!("item-{:?}-{}", i.kind, i.id)))
            .access(|a| a.disabled(!free))
            .flex()
            .items_center()
            .gap_3()
            .pl(px(40.))
            .pr(px(36.))
            .h(px(40.))
            .when(free, |d| d.cursor_pointer().hover(|s| s.bg(white(0.025))))
            .when(!free, |d| d.opacity(0.6))
            .child(tick_box(Some(on)))
            .child(div().flex().flex_col().flex_1().min_w_0().child(div().truncate().text_sm().text_color(text()).child(i.name.clone())).when(!detail.is_empty(), |d| d.child(div().truncate().text_xs().text_color(muted()).child(detail))))
            .child(div().flex_none().text_xs().text_color(muted()).child(data::fmt_bytes(i.size)))
            .on_click(cx.listener(move |t, _, _, cx| {
                if free {
                    t.mark(kind, vec![id.clone()], !on, cx);
                }
            }))
            .into_any_element()
    }
}

/// What the VM's disk takes on the Mac, and what's in it.
fn disk_card(u: &Usage) -> Div {
    let known: u64 = u.totals.iter().map(|t| t.0).sum();
    let whole = u.disk.max(known).max(1);
    let mut shares: Vec<(Option<Kind>, &str, u64)> = vec![
        (Some(Kind::Image), "Images", u.totals[1].0),
        (Some(Kind::Volume), "Volumes", u.totals[3].0),
        (Some(Kind::Cache), "Build cache", u.totals[2].0),
        (Some(Kind::Container), "Containers", u.totals[0].0),
    ];
    shares.push((None, "Everything else", u.disk.saturating_sub(known)));
    div()
        .flex()
        .flex_col()
        .gap_3()
        .p_4()
        .rounded_lg()
        .bg(white(0.03))
        .border_1()
        .border_color(border())
        .child(
            div()
                .flex()
                .items_end()
                .justify_between()
                .gap_4()
                .child(div().flex().flex_col().child(div().text_xs().text_color(muted()).child("Firdock takes on this Mac")).child(div().text_size(px(24.)).text_color(text()).child(data::fmt_bytes(u.disk))))
                .child(div().pb(px(4.)).text_xs().text_color(muted()).child(format!("{} free", data::fmt_bytes(data::free_disk())))),
        )
        .child(div().flex().gap(px(2.)).h(px(8.)).w_full().rounded_full().overflow_hidden().bg(white(0.06)).children(shares.iter().filter(|(_, _, s)| *s * 200 > whole).map(|(k, _, s)| div().h_full().w(relative(*s as f32 / whole as f32)).bg(color(*k)))))
        .child(div().flex().flex_wrap().gap_x_4().gap_y_1().children(shares.iter().map(|(k, name, s)| {
            let row = div().id(SharedString::from(format!("share-{name}"))).flex().items_center().gap(px(6.)).text_xs().child(dot(color(*k))).child(div().text_color(muted()).child(name.to_string())).child(div().text_color(text()).child(data::fmt_bytes(*s)));
            row.when(k.is_none(), |d| d.tooltip(tip("Linux machines, Docker's own files, and the disk's bookkeeping")))
        })))
}

/// Each piece of a job, and how it stands.
pub(super) fn parts_card(parts: &[crate::work::Part]) -> Div {
    let mut card = info_card();
    for (i, p) in parts.iter().enumerate() {
        card = card.child(
            div()
                .id(("part", i))
                .flex()
                .items_center()
                .gap_3()
                .min_h(px(32.))
                .px_3()
                .text_xs()
                .when(i > 0, |d| d.border_t_1().border_color(white(0.04)))
                .child(stage_icon(p.stage))
                .child(div().flex_1().min_w_0().truncate().text_color(text()).child(p.name.clone()))
                .child(div().flex_none().max_w(px(300.)).truncate().text_color(if p.stage == Stage::Failed { red() } else { muted() }).child(p.text.clone()))
                .when(p.total > 0, |d| d.child(div().flex_none().w(px(64.)).text_right().text_color(muted()).child(data::fmt_bytes(p.total)))),
        );
    }
    card
}
