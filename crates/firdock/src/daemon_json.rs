// Docker's own settings (daemon.json), as `firdock config docker` and the app change them. New ones count once
// Docker has approved them and has started with them. If it doesn't, the old ones come back.
use crate::{ask, import::api, json_text, machine, setup, Paths};
use serde_json::{json, Value};
use std::path::{Path, PathBuf};

/// What Docker runs with while there's no file, and what a new one starts from.
pub const BUILT_IN: &str = include_str!("../../../image/daemon.json");
const DIDNT_START: &str = "Docker didn't start with these settings, so the old ones are back.";

#[derive(Debug)]
pub struct Refusal {
    pub says: String,
    /// The line and the column, when it's about one.
    pub place: Option<(usize, usize)>,
}

impl From<String> for Refusal {
    fn from(says: String) -> Refusal {
        Refusal { says, place: None }
    }
}

fn file(p: &Paths) -> PathBuf {
    Path::new(&p.config_dir).join("daemon.json")
}

/// The settings, and whether someone wrote them.
pub fn current(p: &Paths) -> (String, bool) {
    std::fs::read_to_string(file(p)).map_or((BUILT_IN.into(), false), |t| (t, true))
}

fn put(p: &Paths, text: Option<&str>) -> Result<(), String> {
    let (file, new) = (file(p), Path::new(&p.config_dir).join("daemon.json.new"));
    let done = match text {
        Some(t) => std::fs::write(&new, t).and_then(|_| std::fs::rename(&new, &file)),
        None if file.exists() => std::fs::remove_file(&file),
        None => Ok(()),
    };
    done.map_err(|e| format!("{}: {e}", file.display()))
}

/// Puts new settings in place, or goes back to the built-in ones with None, and says what came of it.
pub fn apply(p: &Paths, text: Option<&str>) -> Result<String, Refusal> {
    if let Some(t) = text {
        json_text::object(t).map_err(|m| Refusal { says: m.says, place: Some((m.line, m.column)) })?;
    }
    let old = std::fs::read_to_string(file(p)).ok();
    let state: Value = ask(p, "state").and_then(|s| serde_json::from_str(&s).ok()).unwrap_or_default();
    // Someone may have corrected the file by hand, and Docker still runs without it.
    if old.as_deref() == text && state["refused"] != true {
        return Ok("Nothing has changed.".into());
    }
    if !ask(p, "status").is_some_and(|s| s.starts_with("running")) {
        put(p, text)?;
        return Ok("Docker takes them when it next starts.".into());
    }
    if let Some(t) = text {
        approve(p, t)?;
    }
    // Listing them would start Docker.
    let running = if state["docker"] == true { running(p) } else { Vec::new() };
    put(p, text)?;
    if let Err(e) = machine::call(p, json!({"op": "docker_restart"})) {
        put(p, old.as_deref())?;
        let _ = machine::call(p, json!({"op": "docker_restart"}));
        start_again(p, &running);
        return Err(format!("{DIDNT_START} {}", in_words(&e)).into());
    }
    start_again(p, &running);
    Ok("Docker has restarted with them.".into())
}

/// Docker's own check, which knows every setting there is.
fn approve(p: &Paths, text: &str) -> Result<(), String> {
    let name = format!("check-{}.json", std::process::id());
    let file = Path::new(&p.config_dir).join(&name);
    std::fs::write(&file, text).map_err(|e| e.to_string())?;
    let approved = machine::call(p, json!({"op": "docker_check", "name": name}));
    let _ = std::fs::remove_file(file);
    approved.map(|_| ()).map_err(|e| in_words(&e))
}

fn running(p: &Paths) -> Vec<String> {
    let mut all: Vec<Value> = api(&p.docker_sock, "GET", "/containers/json", None).ok().and_then(|l| l.as_array().cloned()).unwrap_or_default();
    // What was made first is probably needed first.
    all.sort_by_key(|c| c["Created"].as_i64());
    all.iter().filter_map(|c| c["Id"].as_str().map(String::from)).collect()
}

/// Docker stops all containers when it restarts, and only starts those again that have a restart policy.
fn start_again(p: &Paths, before: &[String]) {
    let now = running(p);
    for id in before.iter().filter(|id| !now.contains(id)) {
        let _ = api(&p.docker_sock, "POST", &format!("/containers/{id}/start"), None);
    }
}

/// What Docker says about its settings, for people who don't write Go.
fn in_words(e: &str) -> String {
    let e = e.trim();
    let e = e.split_once("daemon.json: ").map_or(e, |(_, rest)| rest);
    if let Some(names) = e.strip_prefix("the following directives don't match any configuration option: ") {
        return format!("Docker has no setting named {}.", names.replace(", ", " or "));
    }
    // "json: cannot unmarshal string into Go struct field Config.debug of type bool"
    if let Some((_, rest)) = e.split_once("Go struct field ") {
        if let Some((field, kind)) = rest.split_once(" of type ") {
            let kind = match kind.trim_start_matches('*') {
                "bool" => "true or false",
                k if k.starts_with("int") || k.starts_with("uint") => "a number",
                "string" => "a text in \"quotes\"",
                k if k.starts_with("[]") => "a list in [ ]",
                k if k.starts_with("map") => "an object in { }",
                other => other,
            };
            return format!("{} has to be {kind}.", field.rsplit('.').next().unwrap_or(field));
        }
    }
    let mut c = e.chars();
    let e = c.next().map(|f| f.to_uppercase().chain(c).collect::<String>()).unwrap_or_default();
    if e.ends_with('.') { e } else { e + "." }
}

/// Lets the user's own editor at them, for as long as it takes.
pub fn edit(p: &Paths) -> Result<(), String> {
    let editor = ["VISUAL", "EDITOR"].iter().find_map(|v| std::env::var(v).ok().filter(|e| !e.is_empty())).unwrap_or("nano".into());
    let file = std::env::temp_dir().join(format!("firdock-daemon-{}.json", std::process::id()));
    let mut text = current(p).0;
    let done = loop {
        std::fs::write(&file, &text).map_err(|e| e.to_string())?;
        // An editor may be a command with options.
        let ok = std::process::Command::new("/bin/sh").args(["-c", &format!("{editor} \"$0\"")]).arg(&file).status().is_ok_and(|s| s.success());
        if !ok {
            break Err(format!("{editor} didn't finish, so nothing was changed."));
        }
        let new = std::fs::read_to_string(&file).map_err(|e| e.to_string())?;
        if new == text {
            println!("Nothing has changed.");
            break Ok(());
        }
        text = new;
        match apply(p, Some(&text)) {
            Ok(said) => {
                println!("{said}");
                break Ok(());
            }
            Err(r) => println!("{}", say(&r)),
        }
        if !setup::yes("Edit it again?", true)? {
            break Err("nothing was changed.".into());
        }
    };
    let _ = std::fs::remove_file(file);
    done
}

pub fn say(r: &Refusal) -> String {
    r.place.map_or(r.says.clone(), |(line, _)| format!("Line {line}: {}", r.says))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dockers_words_become_plain() {
        for (says, plain) in [
            ("unable to configure the Docker daemon with file daemon.json: the following directives don't match any configuration option: foo, bar", "Docker has no setting named foo or bar."),
            ("unable to configure the Docker daemon with file daemon.json: json: cannot unmarshal string into Go struct field Config.debug of type bool", "debug has to be true or false."),
            ("json: cannot unmarshal string into Go struct field Config.CommonConfig.dns of type []string", "dns has to be a list in [ ]."),
            ("invalid log level: loud", "Invalid log level: loud."),
        ] {
            assert_eq!(in_words(says), plain);
        }
    }

    #[test]
    fn the_built_in_settings_are_fine() {
        assert_eq!(json_text::object(BUILT_IN).unwrap()["default-runtime"], "crun");
    }
}
