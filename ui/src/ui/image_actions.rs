//! What an image is made of, and exporting, importing and deleting images.
use super::kit::*;
use super::*;
use crate::menu::Item;
use crate::transfer;

/// A step that made an image, and what it added.
#[derive(Clone)]
struct Step {
    words: String,
    size: u64,
}

pub(super) struct ImagePage {
    id: String,
    steps: Vec<Step>,
    defaults: crate::run::Defaults,
    arch: String,
    error: Option<String>,
    /// Steps that added nothing are listed too.
    all: bool,
}

/// A step as it was written: "RUN apk add curl" from "RUN /bin/sh -c apk add curl # buildkit".
fn step_words(raw: &str) -> String {
    let s = raw.trim().trim_end_matches("# buildkit").trim();
    let s = s.strip_prefix("/bin/sh -c #(nop) ").map(|r| r.trim().to_string()).unwrap_or_else(|| match s.strip_prefix("/bin/sh -c ") {
        Some(rest) => format!("RUN {rest}"),
        None => s.replacen("RUN /bin/sh -c ", "RUN ", 1),
    });
    s.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// "nginx-alpine.tar" for "library/nginx:alpine".
fn tar_name(image: &str) -> String {
    let short = image.rsplit('/').next().unwrap_or(image);
    format!("{}.tar", short.chars().map(|c| if c.is_ascii_alphanumeric() || "._-".contains(c) { c } else { '-' }).collect::<String>())
}

impl Root {
    pub(super) fn new_image_items(&mut self, cx: &mut Context<Self>) -> Vec<Item> {
        vec![
            Item::new("Pull an image…").icon("download").on_click(cx.listener(|t, _, window, cx| t.open_pull(window, cx))),
            Item::new("Import from a tar…").icon("folder").on_click(cx.listener(|t, _, _, cx| t.import_images(cx))),
        ]
    }

    pub(super) fn image_items(&self, id: &str, cx: &mut Context<Self>) -> Vec<Item> {
        let Some(i) = self.images.iter().find(|i| i.id == id).cloned() else { return Vec::new() };
        let (run, pull, export, copy, delete) = (i.name.clone(), i.name.clone(), i.id.clone(), i.name.clone(), i.id.clone());
        let named = !i.untagged();
        vec![
            Item::new("Run…").icon("play").on_click(cx.listener(move |t, _, window, cx| t.open_run(&run, window, cx))).enabled(named),
            Item::new("Pull again").icon("download").on_click(cx.listener(move |t, _, _, cx| {
                if let Ok(r) = crate::pull::Reference::parse(&pull) {
                    t.start_pull(r, None, cx);
                }
            })).enabled(named),
            Item::separator(),
            Item::new("Export as a tar…").icon("upload").on_click(cx.listener(move |t, _, _, cx| t.export_images(vec![export.clone()], cx))),
            Item::new("Copy its name").icon("copy").on_click(cx.listener(move |t, _, _, cx| t.copy(copy.clone(), cx))),
            Item::separator(),
            Item::new("Delete…").icon("delete").danger().keys_of(commands::Delete).on_click(cx.listener(move |t, _, _, cx| t.ask_delete_images(vec![delete.clone()], cx))),
        ]
    }

    fn import_images(&mut self, cx: &mut Context<Self>) {
        let picked = crate::mac::choose(PathPromptOptions { files: true, directories: false, multiple: true, prompt: Some("Import".into()) }, cx);
        cx.spawn(async move |this, cx| {
            for file in picked.await.unwrap_or_default() {
                let name = file.file_name().unwrap_or_default().to_string_lossy().to_string();
                let _ = this.update(cx, |t, cx| t.actions.work.clone().update(cx, |w, cx| w.start(About::Image(name.clone()), format!("Importing {name}"), cx, move |r| transfer::import_images(&file, r))));
            }
        })
        .detach();
    }

    pub(super) fn export_images(&mut self, ids: Vec<String>, cx: &mut Context<Self>) {
        let some: Vec<Image> = self.images.iter().filter(|i| ids.contains(&i.id)).cloned().collect();
        let Some(first) = some.first() else { return };
        let (title, file) = if some.len() == 1 { (format!("Exporting {}", first.name), tar_name(&first.name)) } else { (format!("Exporting {} images", some.len()), "images.tar".into()) };
        let picked = crate::mac::choose_new(&file, cx);
        // All its names go along. An image without one goes by its ID.
        let names: Vec<String> = some.iter().flat_map(|i| if i.untagged() { vec![i.id.clone()] } else { i.tags.clone() }).collect();
        // The packed layers are what's exported, which is about a third of what an image takes unpacked and packed.
        let (about, size) = (About::Image(first.id.clone()), some.iter().map(|i| i.size / 3).sum());
        cx.spawn(async move |this, cx| {
            let Some(to) = picked.await else { return };
            let _ = this.update(cx, |t, cx| t.actions.work.clone().update(cx, |w, cx| w.start(about, title, cx, move |r| transfer::export_images(&names, &to, size, r))));
        })
        .detach();
    }

    pub(super) fn ask_delete_images(&mut self, ids: Vec<String>, cx: &mut Context<Self>) {
        let some: Vec<Image> = self.images.iter().filter(|i| ids.contains(&i.id)).cloned().collect();
        let used: Vec<String> = self.containers.iter().filter(|c| ids.contains(&c.image_id)).map(|c| c.name.clone()).collect();
        if !used.is_empty() {
            let which = if some.len() == 1 { some[0].name.clone() } else { "One of them".into() };
            let hint = format!("Delete {} first.", if used.len() == 1 { "that container" } else { "those containers" });
            return self.show_problem(crate::work::Problem::new(format!("{which} is still needed by {}", used.join(", ")), hint), cx);
        }
        let tags: Vec<String> = some.iter().flat_map(|i| if i.untagged() { vec![i.name.clone()] } else { i.tags.clone() }).collect();
        let (title, words) = match &some[..] {
            [] => return,
            [one] if one.tags.len() > 1 => (format!("Delete {} under all its names?", one.name), "They all lead to the same image. You can pull or build it again."),
            [one] => (format!("Delete {}?", one.name), "You can pull or build it again."),
            many => (format!("Delete {} images?", many.len()), "You can pull or build them again."),
        };
        let lists = if tags.len() > 1 { vec![(String::new(), tags, false)] } else { Vec::new() };
        let act = std::rc::Rc::new(move |t: &mut Root, _: bool, _: &mut Window, cx: &mut Context<Root>| {
            for i in some.clone() {
                if t.selected_image.as_ref() == Some(&i.id) {
                    t.selected_image = None;
                }
                cx.spawn(async move |this, cx| {
                    let gone = cx.background_spawn(async move { crate::cleanup::delete_image(&i.id, &i.tags) }).await;
                    if let Err(e) = gone {
                        let _ = this.update(cx, |t, cx| t.show_error(e.to_string(), cx));
                    }
                })
                .detach();
            }
        });
        self.ask(Ask { title, words: words.into(), lists, extra: None, go: "Delete".into(), go_extra: None, act }, cx);
    }

    /// One of an image's names. Any but the last can be taken off without deleting the image.
    pub(super) fn tag_row(&self, n: usize, id: &str, tag: &str, others: bool, cx: &mut Context<Self>) -> impl IntoElement {
        let (id, off, row) = (id.to_string(), tag.to_string(), self.copy_row(format!("tag-{n}"), tag.to_string(), cx));
        div().flex().items_center().child(div().flex_1().min_w_0().child(row)).when(others, |d| {
            d.child(icon_button(format!("untag-{n}"), "x", 11., "Take this name off").mr_1().on_click(cx.listener(move |_, _, _, cx| {
                let (id, off) = (id.clone(), off.clone());
                cx.spawn(async move |this, cx| {
                    let done = cx.background_spawn(async move { crate::cleanup::untag(&id, &off) }).await;
                    if let Err(e) = done {
                        let _ = this.update(cx, |t, cx| t.show_error(e.to_string(), cx));
                    }
                })
                .detach();
            })))
        })
    }

    fn load_image_page(&mut self, id: &str, cx: &mut Context<Self>) {
        self.actions.image = Some(ImagePage { id: id.to_string(), steps: Vec::new(), defaults: Default::default(), arch: String::new(), error: None, all: false });
        let id = id.to_string();
        cx.spawn(async move |this, cx| {
            let ask = id.clone();
            let found = cx.background_spawn(async move {
                let image = crate::docker::call("GET", &format!("/images/{ask}/json"), None)?;
                Ok::<_, crate::docker::Fault>((image, crate::docker::call("GET", &format!("/images/{ask}/history"), None)?))
            });
            let found = found.await;
            let _ = this.update(cx, |t, cx| {
                let Some(p) = t.actions.image.as_mut().filter(|p| p.id == id) else { return };
                match found {
                    Ok((image, history)) => {
                        p.defaults = crate::run::defaults(&image);
                        p.arch = image["Architecture"].as_str().unwrap_or("").to_string();
                        // Docker starts with the last step. Read from the first one, it's a story.
                        p.steps = history.as_array().into_iter().flatten().rev().map(|s| Step { words: step_words(s["CreatedBy"].as_str().unwrap_or("")), size: s["Size"].as_u64().unwrap_or(0) }).collect();
                    }
                    Err(e) => p.error = Some(e.to_string()),
                }
                cx.notify();
            });
        })
        .detach();
    }

    /// What the image does by itself, and its layers, for the end of its page.
    pub(super) fn image_insides(&mut self, i: &Image, cx: &mut Context<Self>) -> Vec<AnyElement> {
        if self.actions.image.as_ref().is_none_or(|p| p.id != i.id) {
            self.load_image_page(&i.id, cx);
        }
        let Some(p) = self.actions.image.as_ref() else { return Vec::new() };
        let mut out = Vec::new();
        if let Some(e) = &p.error {
            return vec![div().mt_4().child(notice("alert", red(), "Couldn't read what's in it", e.clone())).into_any_element()];
        }
        if p.steps.is_empty() {
            return out;
        }
        let d = &p.defaults;
        let command = [d.entrypoint.iter().map(|w| crate::run::quote(w)).collect::<Vec<_>>().join(" "), d.command.clone()].into_iter().filter(|s| !s.is_empty()).collect::<Vec<_>>().join(" ");
        let mut card = info_card().child(info_row("Processor", match p.arch.as_str() {
            "arm64" => "Apple Silicon (arm64)".into(),
            "amd64" => "Intel (amd64), through Rosetta".into(),
            other => other.to_string(),
        }));
        if !command.is_empty() {
            card = card.child(info_row("Runs", command));
        }
        if !d.ports.is_empty() {
            card = card.child(info_row("Listens on", d.ports.iter().map(|(p, udp)| format!("{p}{}", if *udp { "/udp" } else { "" })).collect::<Vec<_>>().join(", ")));
        }
        if !d.volumes.is_empty() {
            card = card.child(info_row("Keeps data in", d.volumes.join(", ")));
        }
        out.push(section_label("What it does").into_any_element());
        out.push(card.into_any_element());

        let most = p.steps.iter().map(|s| s.size).max().unwrap_or(1).max(1);
        let layers = p.steps.iter().filter(|s| s.size > 0).count();
        let (all, more) = (p.all, p.steps.len() - layers);
        let toggle = if all { "Only layers".to_string() } else { format!("Show {more} more step{}", if more == 1 { "" } else { "s" }) };
        out.push(
            div()
                .flex()
                .items_center()
                .justify_between()
                .child(section_label(&format!("Layers · {layers}")))
                .when(more > 0, |d| {
                    d.child(div().id("steps").mt_4().mb_1().px_1().text_xs().text_color(muted()).cursor_pointer().hover(|s| s.text_color(text())).child(toggle).on_click(cx.listener(|t, _, _, cx| {
                        if let Some(p) = t.actions.image.as_mut() {
                            p.all = !p.all;
                        }
                        cx.notify();
                    })))
                })
                .into_any_element(),
        );
        let mut card = info_card();
        for (n, s) in p.steps.iter().filter(|s| all || s.size > 0).enumerate() {
            card = card.child(
                div()
                    .id(("step", n))
                    .flex()
                    .items_center()
                    .gap_3()
                    .h(px(34.))
                    .px_3()
                    .when(n > 0, |d| d.border_t_1().border_color(white(0.04)))
                    .child(div().flex_1().min_w_0().truncate().font_family(MONO).text_size(px(11.)).text_color(if s.size > 0 { rgb(0xc8c8d0) } else { muted() }).child(s.words.clone()))
                    .child(div().flex_none().w(px(60.)).child(bar(Some(s.size as f32 / most as f32), accent(), 3.).access(|a| a.role(AccessRole::Naming))))
                    .child(div().flex_none().w(px(58.)).text_right().text_xs().text_color(muted()).child(if s.size > 0 { data::fmt_bytes(s.size) } else { "–".into() }))
                    .tooltip(tip(s.words.chars().take(400).collect::<String>())),
            );
        }
        out.push(card.into_any_element());
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[::core::prelude::v1::test]
    fn steps_read_as_they_were_written() {
        assert_eq!(step_words("RUN /bin/sh -c apk add   curl \t && rm x # buildkit"), "RUN apk add curl && rm x");
        assert_eq!(step_words("/bin/sh -c #(nop)  CMD [\"nginx\"]"), "CMD [\"nginx\"]");
        assert_eq!(step_words("/bin/sh -c make"), "RUN make");
        assert_eq!(step_words("COPY a b # buildkit"), "COPY a b");
        assert_eq!((tar_name("ghcr.io/me/app:v1.2"), tar_name("nginx:alpine")), ("app-v1.2.tar".into(), "nginx-alpine.tar".into()));
    }
}
