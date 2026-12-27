//! Pulling images: the sheet that asks which, a row for each pull in the list, and its layers beside it.
use super::kit::*;
use super::*;
use crate::pull::{self, Reference};
use crate::work::{Job, Part, Stage, State};

const PLATFORMS: [(Option<&str>, &str); 3] = [(None, "Best for this Mac"), (Some("linux/arm64"), "Apple Silicon"), (Some("linux/amd64"), "Intel")];

pub(super) struct PullSheet {
    name: Entity<TextInput>,
    platform: Option<&'static str>,
    /// What's wrong with the name, once "Pull" was pressed.
    wrong: Option<&'static str>,
}

/// The name without what doesn't fit a list, and the tag: "ghcr.io/me/app" and "1.2".
fn repo_tag(image: &str) -> (String, String) {
    match image.rsplit_once(':') {
        Some((r, t)) if !t.contains('/') && !r.contains('@') => (r.to_string(), t.to_string()),
        _ => (image.split('@').next().unwrap_or(image).to_string(), String::new()),
    }
}

impl Root {
    pub(super) fn open_pull(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let name = cx.new(|cx| TextInput::new("nginx, postgres:18, ghcr.io/owner/app", cx));
        cx.observe(&name, |t, _, cx| {
            if let Some(s) = t.actions.pull_sheet.as_mut() {
                s.wrong = None;
            }
            cx.notify();
        })
        .detach();
        window.focus(&name.read(cx).focus);
        self.actions.pull_sheet = Some(PullSheet { name, platform: None, wrong: None });
        cx.notify();
    }

    fn submit_pull(&mut self, cx: &mut Context<Self>) {
        let Some(s) = self.actions.pull_sheet.as_mut() else { return };
        match Reference::parse(&s.name.read(cx).value) {
            Ok(image) => {
                let platform = s.platform;
                self.actions.pull_sheet = None;
                self.start_pull(image, platform, cx);
            }
            Err(why) => s.wrong = Some(why),
        }
        cx.notify();
    }

    /// Starts a pull, or shows the one that's already on it.
    pub(super) fn start_pull(&mut self, image: Reference, platform: Option<&'static str>, cx: &mut Context<Self>) {
        let about = About::Pull { image: image.name(), platform };
        let id = self.actions.work.clone().update(cx, |w, cx| match w.doing(&about) {
            Some(j) => j.id,
            None => w.start(about, format!("Pulling {}", image.name()), cx, move |report| pull::run(&image, platform, report)),
        });
        self.section = Section::Images;
        self.selected_image = None;
        self.actions.pull = Some(id);
        cx.notify();
    }

    /// Pulls once more what's in the detail pane, for another processor if one is given.
    pub(super) fn pull_again(&mut self, platform: Option<Option<&'static str>>, cx: &mut Context<Self>) {
        let about = self.actions.pull.and_then(|id| self.actions.work.read(cx).job(id)).map(|j| j.about.clone());
        if let Some(About::Pull { image, platform: old }) = about {
            if let Ok(image) = Reference::parse(&image) {
                self.start_pull(image, platform.unwrap_or(old), cx);
            }
        }
    }

    pub(super) fn render_pull_sheet(&mut self, window: &mut Window, cx: &mut Context<Self>) -> Option<AnyElement> {
        let s = self.actions.pull_sheet.as_ref()?;
        let empty = s.name.read(cx).value.trim().is_empty();
        let words = s.wrong.unwrap_or("From Docker Hub, unless the name starts with another registry.");
        let root = cx.entity();
        let body = div()
            .flex()
            .flex_col()
            .child(section_label("Image"))
            .child(field("pull-name", &s.name, s.wrong.is_some(), window, cx))
            .child(hint(words, s.wrong.is_some()))
            .child(section_label("Processor"))
            .child(div().flex().child(segments("pull-platform", &PLATFORMS, s.platform, move |p, _, cx| {
                root.update(cx, |t, cx| {
                    if let Some(s) = t.actions.pull_sheet.as_mut() {
                        s.platform = p;
                    }
                    cx.notify();
                })
            })));
        let foot = sheet_foot(None)
            .child(button("pull-cancel", "Cancel", false).cursor_pointer().on_click(cx.listener(|t, _, _, cx| {
                t.actions.pull_sheet = None;
                cx.notify();
            })))
            .child(unless(empty, button("pull-go", "Pull", true)).on_click(cx.listener(|t, _, _, cx| t.submit_pull(cx))));
        Some(
            sheet(440., "Pull an image", body, foot, window)
                .capture_key_down(cx.listener(|t, e: &KeyDownEvent, _, cx| {
                    match e.keystroke.key.as_str() {
                        "escape" => t.actions.pull_sheet = None,
                        "enter" => t.submit_pull(cx),
                        _ => return,
                    }
                    cx.stop_propagation();
                    cx.notify();
                }))
                .into_any_element(),
        )
    }

    /// Pulls that run or have failed, for the top of the list of images.
    pub(super) fn pull_rows(&self, cx: &mut Context<Self>) -> Vec<AnyElement> {
        let pulls: Vec<(u64, String, State, String, Option<f32>)> = self
            .actions
            .work
            .read(cx)
            .jobs
            .iter()
            .filter(|j| !matches!(j.state, State::Done(_) | State::Canceled))
            .filter_map(|j| match &j.about {
                About::Pull { image, .. } if self.matches(image) => Some((j.id, image.clone(), j.state.clone(), j.progress.note.clone(), j.progress.fraction)),
                _ => None,
            })
            .collect();
        pulls.into_iter().map(|(id, image, state, note, fraction)| self.pull_row(id, image, state, note, fraction, cx)).collect()
    }

    fn pull_row(&self, id: u64, image: String, state: State, note: String, fraction: Option<f32>, cx: &mut Context<Self>) -> AnyElement {
        let selected = self.selected_image.is_none() && self.actions.pull == Some(id);
        let running = state == State::Running;
        let group = SharedString::from(format!("pull-{id}"));
        let (repo, tag) = repo_tag(&image);
        // How much of it is here is said by the bar already. The speed isn't.
        let short = note.split(" · ").nth(1).unwrap_or(&note).to_string();
        let sub = if running { [tag, short].into_iter().filter(|s| !s.is_empty()).collect::<Vec<_>>().join(" · ") } else { "Not pulled".to_string() };
        let logo = data::image_logo(&image, true).flatten();
        div()
            .id(("pull", id))
            .group(group.clone())
            .flex()
            .flex_none()
            .items_center()
            .gap(px(10.))
            .pl(px(10.))
            .pr_1()
            .h(px(54.))
            .rounded_lg()
            .cursor_pointer()
            .when(selected, |d| d.bg(white(0.06)))
            .when(!selected, |d| d.hover(|s| s.bg(white(0.035))))
            .child(avatar(&image_base(&image), image_kind(&image), logo, None, 30.).when(running, |d| d.opacity(0.6)))
            .child(
                div()
                    .flex()
                    .flex_col()
                    .flex_1()
                    .min_w_0()
                    .child(div().truncate().text_sm().text_color(text()).child(repo))
                    .child(div().truncate().text_xs().text_color(if running { muted() } else { red() }).child(sub))
                    .when(running, |d| d.child(div().mt(px(3.)).child(bar(fraction, accent(), 2.)))),
            )
            .child(row_action(format!("pull-x-{id}"), "x", if running { "Cancel" } else { "Take off the list" }, &group).on_click(cx.listener(move |t, _, _, cx| {
                cx.stop_propagation();
                t.actions.work.clone().update(cx, |w, cx| if running { w.cancel(id, cx) } else { w.forget(id, cx) });
            })))
            .on_click(cx.listener(move |t, _, _, cx| {
                t.selected_image = None;
                t.actions.pull = Some(id);
                cx.notify();
            }))
            .into_any_element()
    }

    /// The pull in the detail pane, while no image is selected.
    pub(super) fn render_pull(&mut self, cx: &mut Context<Self>) -> Option<AnyElement> {
        let id = self.actions.pull?;
        let work = self.actions.work.read(cx);
        let Job { about: About::Pull { image, platform }, state, progress, .. } = work.job(id)? else { return None };
        let (image, platform, state, progress) = (image.clone(), *platform, state.clone(), progress.clone());
        let running = state == State::Running;
        let registry = Reference::parse(&image).map(|r| r.registry).unwrap_or_default();
        let from = if registry == "docker.io" { "Docker Hub".to_string() } else { registry };
        let subtitle = [Some(format!("From {from}")), platform.map(|p| if p.ends_with("amd64") { "Intel".to_string() } else { "Apple Silicon".to_string() })].into_iter().flatten().collect::<Vec<_>>().join(" · ");
        let pill = match &state {
            State::Running => ("Pulling", accent()),
            State::Done(_) => ("Here", green()),
            State::Failed(_) => ("Failed", red()),
            State::Canceled => ("Canceled", muted()),
        };
        let bar_top = top_bar().child(pane_title(image.clone())).when(running, |d| {
            d.child(button("pull-stop", "Cancel", false).h(px(26.)).text_xs().cursor_pointer().on_click(cx.listener(move |t, _, _, cx| t.actions.work.clone().update(cx, |w, cx| w.cancel(id, cx)))))
        });
        let mut body = div()
            .id("pull-page")
            .flex()
            .flex_col()
            .flex_1()
            .gap_3()
            .overflow_y_scroll()
            .p_4()
            .child(detail_header(avatar(&image_base(&image), image_kind(&image), data::image_logo(&image, true).flatten(), None, 44.), repo_tag(&image).0, subtitle, Some(pill)));
        match &state {
            State::Failed(p) => {
                body = body.child(notice("alert", red(), p.title.clone(), p.hint.clone())).child(
                    div()
                        .flex()
                        .flex_wrap()
                        .gap_2()
                        .children(self.remedy_button("pull-remedy", p, cx))
                        .child(button("pull-again", "Try again", p.remedy.is_none()).cursor_pointer().on_click(cx.listener(|t, _, _, cx| t.pull_again(None, cx)))),
                );
            }
            State::Canceled => {
                body = body
                    .child(notice("alert", muted(), "Canceled", "What was already downloaded is kept for a while, so another try goes faster."))
                    .child(div().flex().child(button("pull-again", "Pull again", true).cursor_pointer().on_click(cx.listener(|t, _, _, cx| t.pull_again(None, cx)))));
            }
            State::Running | State::Done(_) => {
                let done = !running;
                body = body.child(
                    div()
                        .flex()
                        .flex_col()
                        .gap_2()
                        .child(
                            div()
                                .flex()
                                .items_center()
                                .justify_between()
                                .gap_4()
                                .text_sm()
                                .child(div().min_w_0().truncate().text_color(text()).child(if done { "Downloaded and unpacked".to_string() } else { progress.note.clone() }))
                                .children(progress.fraction.filter(|_| running).map(|f| div().flex_none().text_color(muted()).child(format!("{:.0}%", f * 100.)))),
                        )
                        .child(bar(if done { Some(1.) } else { progress.fraction }, if done { green() } else { accent() }, 6.)),
                );
            }
        }
        if !progress.parts.is_empty() {
            let mut card = info_card();
            for (i, part) in progress.parts.iter().enumerate() {
                card = card.child(layer_row(i, part));
            }
            body = body.child(div().child(section_label("Layers").mt_1()).child(card));
        }
        Some(div().flex().flex_col().flex_1().min_w_0().min_h_0().child(bar_top).child(body).into_any_element())
    }
}

/// One layer: whether it's here, its short name, and how much of it.
fn layer_row(i: usize, part: &Part) -> Stateful<Div> {
    let size = match (part.stage, part.total) {
        (_, 0) => String::new(),
        (Stage::Working, total) if part.done < total => format!("{} of {}", data::fmt_bytes(part.done), data::fmt_bytes(total)),
        (_, total) => data::fmt_bytes(total),
    };
    let fraction = match part.stage {
        Stage::Done => Some(1.),
        Stage::Waiting => Some(0.),
        _ if part.total > 0 => Some(part.done as f32 / part.total as f32),
        _ => None,
    };
    div()
        .id(("layer", i))
        .flex()
        .items_center()
        .gap_3()
        .h(px(32.))
        .px_3()
        .text_xs()
        .when(i > 0, |d| d.border_t_1().border_color(white(0.04)))
        .child(stage_icon(part.stage))
        .child(div().flex_none().w(px(86.)).font_family(MONO).text_size(px(11.)).text_color(muted()).child(part.name.clone()))
        .child(div().flex_1().min_w(px(20.)).child(bar(fraction, if part.stage == Stage::Done { green() } else { accent() }, 3.)))
        .child(div().flex_none().w(px(76.)).text_color(muted()).child(part.text.clone()))
        .child(div().flex_none().w(px(104.)).text_right().text_color(muted()).child(size))
}
