//! Making, copying and filling volumes, and files in and out of volumes and containers.
use super::kit::*;
use super::*;
use crate::menu::Item;
use crate::transfer::{self, Place};
use std::path::PathBuf;

#[derive(Clone, PartialEq)]
enum From {
    Nothing,
    Volume(String),
    Tar(PathBuf),
}

/// The sheet that makes a volume: an empty one, a copy, or one from a tar.
pub(super) struct NewVolume {
    from: From,
    name: Entity<TextInput>,
}

/// "backup" from "/x/backup.tar.gz", if a volume can be called that.
fn name_of_tar(file: &std::path::Path) -> String {
    let name = file.file_name().unwrap_or_default().to_string_lossy().to_string();
    let stem = [".tar.gz", ".tar.xz", ".tar.bz2", ".tar.zst", ".tgz", ".tar"].iter().find_map(|e| name.strip_suffix(e)).unwrap_or(&name);
    let clean: String = stem.chars().map(|c| if c.is_ascii_alphanumeric() || "_.-".contains(c) { c } else { '-' }).collect();
    clean.trim_start_matches(['-', '.', '_']).to_string()
}

fn place_of(target: &Target) -> Option<Place> {
    match target.kind {
        "container" => Some(Place::Container(target.name.clone())),
        "volume" => Some(Place::Volume(target.name.clone())),
        _ => None,
    }
}

impl Root {
    pub(super) fn new_volume_items(&mut self, cx: &mut Context<Self>) -> Vec<Item> {
        vec![
            Item::new("New volume…").icon("plus").on_click(cx.listener(|t, _, window, cx| t.open_new_volume(From::Nothing, window, cx))),
            Item::new("New volume from a tar…").icon("download").on_click(cx.listener(|_, _, window, cx| {
                let picked = crate::mac::choose(PathPromptOptions { files: true, directories: false, multiple: false, prompt: Some("Import".into()) }, cx);
                cx.spawn_in(window, async move |this, cx| {
                    let Some(file) = picked.await.and_then(|p| p.into_iter().next()) else { return };
                    let _ = this.update_in(cx, |t, window, cx| t.open_new_volume(From::Tar(file), window, cx));
                })
                .detach();
            })),
        ]
    }

    pub(super) fn volume_items(&self, name: &str, cx: &mut Context<Self>) -> Vec<Item> {
        let n = || name.to_string();
        let (copy, export, clone, delete, name_too) = (n(), n(), n(), n(), n());
        vec![
            Item::new("Copy files in…").icon("upload").on_click(cx.listener(move |t, _, _, cx| t.choose_files_in(Target { kind: "volume", name: copy.clone() }, cx))),
            Item::separator(),
            Item::new("Export as a tar…").icon("download").on_click(cx.listener(move |t, _, _, cx| t.export_volume(&export, cx))),
            Item::new("Clone…").icon("copy").on_click(cx.listener(move |t, _, window, cx| t.open_new_volume(From::Volume(clone.clone()), window, cx))),
            Item::new("Copy its name").icon("copy").on_click(cx.listener(move |t, _, _, cx| t.copy(name_too.clone(), cx))),
            Item::separator(),
            Item::new("Delete…").icon("delete").danger().keys_of(commands::Delete).on_click(cx.listener(move |t, _, _, cx| t.ask_delete_volumes(vec![delete.clone()], cx))),
        ]
    }

    pub(super) fn open_empty_volume(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.open_new_volume(From::Nothing, window, cx);
    }

    fn open_new_volume(&mut self, from: From, window: &mut Window, cx: &mut Context<Self>) {
        let taken: HashSet<String> = self.volumes.iter().map(|v| v.name.clone()).collect();
        let wanted = match &from {
            From::Nothing => String::new(),
            From::Volume(v) => crate::run::free_name(&if data::is_anonymous(v) { "volume-copy".to_string() } else { format!("{v}-copy") }, &taken),
            From::Tar(f) => crate::run::free_name(&name_of_tar(f), &taken),
        };
        let name = cx.new(|cx| TextInput::new("Name", cx));
        name.update(cx, |i, cx| {
            i.set(&wanted, cx);
            i.enter(window, cx);
        });
        cx.observe(&name, |_, _, cx| cx.notify()).detach();
        self.actions.new_volume = Some(NewVolume { from, name });
        cx.notify();
    }

    fn new_volume_problem(&self, name: &str) -> Option<String> {
        if self.volumes.iter().any(|v| v.name == name) {
            return Some(format!("There's already a volume called {name}."));
        }
        (!name.is_empty() && !crate::run::valid_name(name)).then(|| "A name has two or more letters, digits, dots, dashes or underscores.".into())
    }

    fn submit_new_volume(&mut self, cx: &mut Context<Self>) {
        let Some(s) = self.actions.new_volume.as_ref() else { return };
        let name = text_of(&s.name, cx);
        if name.is_empty() || self.new_volume_problem(&name).is_some() {
            return;
        }
        let from = s.from.clone();
        self.actions.new_volume = None;
        self.open_section(Section::Volumes, cx);
        let about = About::Volume(name.clone());
        let work = self.actions.work.clone();
        match from {
            From::Nothing => {
                cx.spawn(async move |this, cx| {
                    let ask = name.clone();
                    let made = cx.background_spawn(async move { transfer::create_volume(&ask) }).await;
                    let _ = this.update(cx, |t, cx| match made {
                        Ok(()) => {
                            t.selected_volume = None;
                            t.actions.expected = Some(About::Volume(name));
                            t.show_expected(cx);
                        }
                        Err(p) => t.show_problem(p, cx),
                    });
                })
                .detach();
            }
            From::Volume(old) => {
                let size = self.volumes.iter().find(|v| v.name == old).and_then(|v| v.size).unwrap_or(0);
                work.update(cx, |w, cx| w.start(about, format!("Cloning {old}"), cx, move |r| transfer::clone_volume(&old, &name, size, r)));
            }
            From::Tar(file) => {
                work.update(cx, |w, cx| w.start(about, format!("Importing {name}"), cx, move |r| transfer::import_volume(&name, &file, r)));
            }
        }
        cx.notify();
    }

    pub(super) fn render_new_volume(&mut self, window: &Window, cx: &mut Context<Self>) -> Option<AnyElement> {
        let s = self.actions.new_volume.as_ref()?;
        let name = text_of(&s.name, cx);
        let wrong = self.new_volume_problem(&name);
        let (title, words, go) = match &s.from {
            From::Nothing => ("New volume".to_string(), "It keeps its files when the containers that use it are deleted.".to_string(), "Create"),
            From::Volume(v) => (format!("Clone {}", if data::is_anonymous(v) { "this volume" } else { v }), "Makes a new volume with a copy of everything in it.".to_string(), "Clone"),
            From::Tar(f) => ("New volume from a tar".to_string(), format!("Unpacks {} into a new volume.", f.file_name().unwrap_or_default().to_string_lossy()), "Import"),
        };
        // Copying a database while it writes gives a copy it may not be able to open.
        let users: Vec<String> = match &s.from {
            From::Volume(v) => self.containers.iter().filter(|c| c.running() && c.volumes.contains(v)).map(|c| c.label().to_string()).collect(),
            _ => Vec::new(),
        };
        let body = div()
            .flex()
            .flex_col()
            .text_sm()
            .text_color(muted())
            .child(div().mt_1().mb_3().child(words))
            .when(!users.is_empty(), |d| d.child(div().mb_3().child(notice("alert", amber(), format!("{} uses it right now", users.join(", ")), "What it writes meanwhile may be copied half. Stop it first to be sure."))))
            .child(field(&s.name, wrong.as_deref(), window, cx));
        let foot = sheet_foot(None)
            .child(button("volume-cancel", "Cancel", false).cursor_pointer().on_click(cx.listener(|t, _, _, cx| {
                t.actions.new_volume = None;
                cx.notify();
            })))
            .child(unless(wrong.is_some() || name.is_empty(), button("volume-go", go, true)).on_click(cx.listener(|t, _, _, cx| t.submit_new_volume(cx))));
        Some(
            sheet(400., &title, body, foot, window)
                .on_key_down(cx.listener(|t, e: &KeyDownEvent, _, cx| {
                    if e.keystroke.key == "enter" {
                        t.submit_new_volume(cx);
                        cx.stop_propagation();
                    }
                }))
                .into_any_element(),
        )
    }

    fn export_volume(&mut self, name: &str, cx: &mut Context<Self>) {
        let short = if data::is_anonymous(name) { format!("volume-{}", &name[..12]) } else { name.to_string() };
        let picked = crate::mac::choose_new(&format!("{short}.tar"), cx);
        let (name, size) = (name.to_string(), self.volumes.iter().find(|v| v.name == name).and_then(|v| v.size).unwrap_or(0));
        cx.spawn(async move |this, cx| {
            let Some(to) = picked.await else { return };
            let _ = this.update(cx, |t, cx| {
                t.actions.work.clone().update(cx, |w, cx| w.start(About::Volume(name.clone()), format!("Exporting {short}"), cx, move |r| transfer::export_volume(&name, &to, size, r)));
            });
        })
        .detach();
    }

    pub(super) fn ask_delete_volumes(&mut self, names: Vec<String>, cx: &mut Context<Self>) {
        let users: Vec<(String, Vec<String>)> = names.iter().map(|n| (n.clone(), self.volume_users(n))).filter(|(_, u)| !u.is_empty()).collect();
        if let Some((name, by)) = users.first() {
            let short = if data::is_anonymous(name) { "This volume".to_string() } else { name.clone() };
            let hint = format!("Delete {} first.", if by.len() == 1 { "that container" } else { "those containers" });
            return self.show_problem(crate::work::Problem::new(format!("{short} is used by {}", by.join(", ")), hint), cx);
        }
        let size: u64 = self.volumes.iter().filter(|v| names.contains(&v.name)).filter_map(|v| v.size).sum();
        let title = match &names[..] {
            [one] if data::is_anonymous(one) => "Delete this volume?".to_string(),
            [one] => format!("Delete {one}?"),
            many => format!("Delete {} volumes?", many.len()),
        };
        let it = if names.len() == 1 { "it" } else { "them" };
        let words = format!("All the data in {it}{} is gone for good.", if size > 0 { format!(", {},", data::fmt_bytes(size)) } else { String::new() });
        let lists = if names.len() > 1 || data::is_anonymous(&names[0]) { vec![(String::new(), names.clone(), false)] } else { Vec::new() };
        let act = std::rc::Rc::new(move |t: &mut Root, _: bool, _: &mut Window, cx: &mut Context<Root>| {
            for n in &names {
                if t.selected_volume.as_ref() == Some(n) {
                    t.selected_volume = None;
                }
                t.docker_call("DELETE", format!("/volumes/{}", crate::docker::enc(n)), cx);
            }
        });
        self.ask(Ask { title, words, lists, extra: None, go: "Delete".into(), go_extra: None, act }, cx);
    }

    /// The folder on screen, when it's this target's.
    fn folder_of(&self, target: &Target) -> String {
        self.files.as_ref().filter(|f| f.target == *target).map_or("/".to_string(), |f| f.path.clone())
    }

    pub(super) fn choose_files_in(&mut self, target: Target, cx: &mut Context<Self>) {
        let picked = crate::mac::choose(PathPromptOptions { files: true, directories: true, multiple: true, prompt: Some("Copy in".into()) }, cx);
        cx.spawn(async move |this, cx| {
            let Some(files) = picked.await.filter(|f| !f.is_empty()) else { return };
            let _ = this.update(cx, |t, cx| t.copy_files_in(target, files, cx));
        })
        .detach();
    }

    /// Copies files into the folder on screen, and asks first if some would replace others.
    pub(super) fn copy_files_in(&mut self, target: Target, files: Vec<PathBuf>, cx: &mut Context<Self>) {
        if place_of(&target).is_none() {
            return;
        }
        let folder = self.folder_of(&target);
        let (kind, name, path) = (target.kind, target.name.clone(), folder.clone());
        cx.spawn(async move |this, cx| {
            // What's on screen may be old by now.
            let listed = cx.background_spawn(async move { data::list_files(kind, &name, &path) }).await;
            let names: Vec<String> = files.iter().filter_map(|f| f.file_name()).map(|n| n.to_string_lossy().to_string()).collect();
            let _ = this.update(cx, |t, cx| {
                // Without a look at the folder nobody can say what would be replaced.
                let (there, cut) = match listed {
                    Ok(l) => l,
                    Err(e) => return t.show_error(e, cx),
                };
                let same: Vec<String> = there.into_iter().map(|e| e.name).filter(|n| names.contains(n)).collect();
                if same.is_empty() && !cut {
                    return t.send_files_in(target, folder, files, cx);
                }
                if same.is_empty() {
                    let words = "This folder has more in it than can be checked. What has the same name as one of these would be replaced.";
                    let act = std::rc::Rc::new(move |t: &mut Root, _: bool, _: &mut Window, cx: &mut Context<Root>| t.send_files_in(target.clone(), folder.clone(), files.clone(), cx));
                    return t.ask(Ask { title: "Copy into this folder?".into(), words: words.into(), lists: vec![(String::new(), names, false)], extra: None, go: "Copy in".into(), go_extra: None, act }, cx);
                }
                let title = if same.len() == 1 { format!("Replace {}?", same[0]) } else { format!("Replace {} files?", same.len()) };
                let lists = if same.len() == 1 { Vec::new() } else { vec![(String::new(), same.clone(), false)] };
                let act = std::rc::Rc::new(move |t: &mut Root, _: bool, _: &mut Window, cx: &mut Context<Root>| t.send_files_in(target.clone(), folder.clone(), files.clone(), cx));
                t.ask(Ask { title, words: "There's something with that name in this folder already. In a folder, only what has the same name is replaced.".into(), lists, extra: None, go: "Replace".into(), go_extra: None, act }, cx);
            });
        })
        .detach();
    }

    fn send_files_in(&mut self, target: Target, folder: String, files: Vec<PathBuf>, cx: &mut Context<Self>) {
        let Some(place) = place_of(&target) else { return };
        let what = if files.len() == 1 { files[0].file_name().unwrap_or_default().to_string_lossy().to_string() } else { format!("{} files", files.len()) };
        self.actions.work.clone().update(cx, |w, cx| w.start(About::Files(target.name.clone()), format!("Copying {what} in"), cx, move |r| transfer::copy_in(&place, &folder, &files, r)));
    }

    /// Copies a file or folder to the Mac's Downloads folder.
    pub(super) fn save_out(&mut self, target: Target, path: String, cx: &mut Context<Self>) {
        let Some(place) = place_of(&target) else { return self.save_file(target, path, cx) };
        let name = path.rsplit('/').next().unwrap_or("").to_string();
        self.actions.work.clone().update(cx, |w, cx| {
            w.start(About::Files(target.name.clone()), format!("Saving {name}"), cx, move |r| {
                let to = transfer::copy_out(&place, &path, &crate::mac::downloads(), r)?;
                Ok(format!("Saved {} to Downloads", to.file_name().unwrap_or_default().to_string_lossy()).into())
            })
        });
    }

    /// The listing on screen is old once files were copied into it.
    pub(super) fn files_changed(&mut self, name: &str, cx: &mut Context<Self>) {
        if let Some((target, path)) = self.files.as_ref().filter(|f| f.target.name == name).map(|f| (f.target.clone(), f.path.clone())) {
            self.load_files(target, path, cx);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[::core::prelude::v1::test]
    fn a_tar_names_its_volume() {
        let n = |s: &str| name_of_tar(std::path::Path::new(s));
        assert_eq!((n("/x/shop_db-data.tar"), n("back up (1).tar.gz"), n("a.b.tgz"), n(".tar")), ("shop_db-data".into(), "back-up--1-".into(), "a.b".into(), String::new()));
    }
}
