// `firdock config`: Firdock's own settings, and Docker's.
use crate::settings::{self, word, Setting, Settings};
use crate::{ask, channel, daemon_json, Paths};
use serde_json::{json, Value};
use std::io::Read;

const USAGE: &str = "Usage: firdock config [--json] [command]

  (nothing)           Shows every setting
  get <name>          Shows one
  set <name> <value>  Changes one: firdock config set memory_gib 6
  reset [name]        Goes back to the default for one, or for all of them

  docker              Shows Docker's own settings (daemon.json)
  docker edit         Opens them in your editor, then checks them and restarts Docker with them
  docker set <file>   The same with a file, or with what's piped in for -
  docker reset        Goes back to the ones that Firdock comes with
";

fn named(name: &str) -> Result<&'static Setting, String> {
    let all = || settings::ALL.iter().map(|s| s.name).collect::<Vec<_>>().join(", ");
    settings::find(name).ok_or_else(|| format!("there's no setting {name}. There are: {}", all()))
}

fn state(p: &Paths) -> Value {
    ask(p, "state").and_then(|s| serde_json::from_str(&s).ok()).unwrap_or_default()
}

/// How big the VM's disk may get, and what it takes on the Mac now.
fn disk(p: &Paths) -> Option<(u64, u64)> {
    use std::os::unix::fs::MetadataExt;
    std::fs::metadata(&p.data).ok().map(|m| (m.len(), m.blocks() * 512))
}

/// Everything there is to know, for the app.
fn all(p: &Paths) -> Value {
    let (s, state) = (Settings::load(&p.home), state(p));
    let (text, own) = daemon_json::current(p);
    json!({
        "settings": s.list(),
        "problems": s.problems,
        "vm": state["settings"],
        "disk": disk(p).map(|(limit, used)| json!({"limit": limit, "used": used})),
        "docker": {"text": text, "own": own, "built_in": daemon_json::BUILT_IN, "refused": state["refused"] == true},
    })
}

fn show(p: &Paths) {
    let (s, state) = (Settings::load(&p.home), state(p));
    for x in s.list().as_array().into_iter().flatten() {
        let name = x["name"].as_str().unwrap_or_default();
        let from = x["source"].as_str().map_or("default".into(), |f| format!("from {f}"));
        println!("{name:14} {:8} {from}\n               {} ({})", word(&x["value"]), x["about"].as_str().unwrap_or_default(), x["allowed"].as_str().unwrap_or_default());
        let vm = &state["settings"][name];
        if !vm.is_null() && *vm != x["value"] {
            println!("               The VM still runs with {}, until: {} restart", word(vm), channel::context());
        }
    }
    if let Some((limit, used)) = disk(p) {
        println!("\nThe VM's disk may get {} GiB big and takes {:.1} GB on your Mac now.", limit >> 30, used as f64 / 1e9);
    }
    notes(p);
}

/// Settings that didn't work out. Firdock runs without them, so someone has to be told.
pub fn notes(p: &Paths) {
    let state = state(p);
    let vm = state["settings"]["refused"].as_str().map(String::from);
    let docker = (state["refused"] == true).then(|| format!("Docker doesn't start with your daemon.json, so it runs without it. To correct that: {} config docker edit", channel::context()));
    for n in Settings::load(&p.home).problems.into_iter().chain(vm).chain(docker) {
        eprintln!("Note: {n}");
    }
}

fn set(p: &Paths, name: &str, text: &str) -> Result<String, String> {
    let setting = named(name)?;
    let value = setting.read(text).ok_or_else(|| format!("{name} takes {}.", setting.allowed()))?;
    settings::save(&p.home, name, Some(value))?;
    Ok(counts(p, name))
}

/// Tells the daemon about a change, and the user from when on it counts.
fn counts(p: &Paths, name: &str) -> String {
    ask(p, "settings");
    let (s, state) = (Settings::load(&p.home), state(p));
    let value = format!("{name} is {}.", word(s.get(name)));
    match name {
        "disk_gib" if disk(p).is_some() => format!("{value} A bigger one counts when the VM next starts. The disk you have can't get smaller without a reset."),
        "memory_gib" | "cpus" | "disk_sync" if !state["settings"].is_null() && state["settings"][name] != *s.get(name) => {
            format!("{value} That counts when the VM next starts. To have it now: {} restart", channel::context())
        }
        _ => value,
    }
}

fn docker(p: &Paths, args: &[&str], json: bool) -> Result<(), String> {
    let applied = |text: Option<&str>| match daemon_json::apply(p, text) {
        Ok(said) if json => {
            println!("{}", all(p));
            let _ = said;
            Ok(())
        }
        Ok(said) => {
            println!("{said}");
            Ok(())
        }
        Err(r) if json => {
            println!("{}", json!({"error": r.says, "line": r.place.map(|x| x.0), "column": r.place.map(|x| x.1)}));
            std::process::exit(1)
        }
        Err(r) => Err(daemon_json::say(&r)),
    };
    match args {
        [] => {
            print!("{}", daemon_json::current(p).0);
            Ok(())
        }
        ["edit"] => daemon_json::edit(p),
        ["reset"] => applied(None),
        ["set", from] => {
            let mut text = String::new();
            let read = if *from == "-" { std::io::stdin().read_to_string(&mut text) } else { std::fs::File::open(from).and_then(|mut f| f.read_to_string(&mut text)) };
            read.map_err(|e| format!("{from}: {e}"))?;
            applied(Some(&text))
        }
        _ => Err(format!("that isn't a command\n\n{USAGE}")),
    }
}

pub fn command(p: &Paths, args: &[String]) -> Result<(), String> {
    let json = args.iter().any(|a| a == "--json");
    let args: Vec<&str> = args.iter().map(String::as_str).filter(|a| *a != "--json").collect();
    p.create_dirs().map_err(|e| format!("{}: {e}", p.home))?;
    let said = match args[..] {
        [] => {
            if !json {
                show(p);
            }
            String::new()
        }
        ["-h" | "--help"] => {
            print!("{USAGE}");
            return Ok(());
        }
        ["get", name] => word(Settings::load(&p.home).get(named(name)?.name)),
        ["set", name, value] => set(p, name, value)?,
        ["reset", name] => {
            settings::save(&p.home, named(name)?.name, None)?;
            counts(p, name)
        }
        ["reset"] => {
            settings::reset(&p.home)?;
            ask(p, "settings");
            "All settings are back to their defaults.".into()
        }
        ["docker", ..] => return docker(p, &args[1..], json),
        _ => return Err(format!("that isn't a command\n\n{USAGE}")),
    };
    if json {
        println!("{}", all(p));
    } else if !said.is_empty() {
        println!("{said}");
    }
    Ok(())
}
