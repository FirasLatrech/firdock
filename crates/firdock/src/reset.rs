// `firdock reset`: deletes everything that's in Firdock, so it starts out empty like on the first day. What's on
// the Mac itself stays: its folders, Firdock's settings and what `firdock setup` has done.
use crate::{ask, channel, is_alive, start, stop, Paths};
use serde_json::Value;
use std::fs::File;
use std::io::{IsTerminal, Write};
use std::time::{Duration, Instant};

const USAGE: &str = "Usage: firdock reset [--yes]

Deletes all containers, images, volumes and machines for good, and starts Firdock again without them.
Your Mac's own files and Firdock's settings stay.
";
const WORD: &str = "delete everything";
/// It may be about to end.
const PATIENCE: Duration = Duration::from_secs(2);

fn count(n: usize, one: &str) -> Option<String> {
    (n > 0).then(|| if n == 1 { format!("1 {one}") } else { format!("{n} {one}s") })
}

/// "4 containers, 12 images and 1 volume", as far as it's known without starting anything.
pub fn contents(p: &Paths) -> String {
    let read = |t: Option<String>| t.and_then(|t| serde_json::from_str::<Value>(&t).ok()).unwrap_or_default();
    let state = read(ask(p, "state"));
    let saved = read(std::fs::read_to_string(format!("{}/run/lists.json", p.home)).ok());
    let lists = if state["docker"] == true { read(ask(p, "lists")) } else { saved.clone() };
    let len = |v: &Value| v.as_array().map_or(0, Vec::len);
    let machines = len(if state["machines"].is_array() { &state["machines"] } else { &saved["machines"] });
    let all: Vec<String> = [count(len(&lists["containers"]), "container"), count(len(&lists["images"]), "image"), count(len(&lists["volumes"]["Volumes"]), "volume"), count(machines, "machine")].into_iter().flatten().collect();
    match all.split_last() {
        None => String::new(),
        Some((one, [])) => one.clone(),
        Some((last, rest)) => format!("{} and {last}", rest.join(", ")),
    }
}

pub fn command(p: &Paths, args: &[String]) -> Result<(), String> {
    let sure = match args.iter().map(String::as_str).collect::<Vec<_>>()[..] {
        [] => false,
        ["--yes"] => true,
        _ => {
            print!("{USAGE}");
            return Ok(());
        }
    };
    if !sure {
        if !std::io::stdin().is_terminal() {
            return Err("this deletes everything in Firdock. Say so with: --yes".into());
        }
        let what = Some(contents(p)).filter(|c| !c.is_empty()).map(|c| format!(": {c}")).unwrap_or_default();
        print!("This deletes everything in {} for good{what}. Your Mac's own files stay.\nType \"{WORD}\" to go on: ", channel::name());
        let _ = std::io::stdout().flush();
        let mut line = String::new();
        std::io::stdin().read_line(&mut line).map_err(|e| e.to_string())?;
        if line.trim().trim_matches('"') != WORD {
            return Err("nothing was deleted".into());
        }
    }
    let running = is_alive(p);
    if running {
        stop(p)?;
    }
    empty(p)?;
    println!("{} is empty.", channel::name());
    if running { start(p) } else { Ok(()) }
}

pub fn empty(p: &Paths) -> Result<(), String> {
    crate::home::prepare(p)?;
    // Whoever runs the VM holds this, so its disk can't be taken away from under it.
    let lock = File::create(format!("{}/lock", p.home)).map_err(|e| e.to_string())?;
    let begin = Instant::now();
    while lock.try_lock().is_err() {
        if begin.elapsed() > PATIENCE {
            return Err(format!("{} is still running, so nothing was deleted. Stop it first.", channel::name()));
        }
        std::thread::sleep(Duration::from_millis(20));
    }
    // What repairs have kept is all of the data once more. The lists last: they say what's there while the VM is off.
    let kept = std::fs::read_dir(&p.home).into_iter().flatten().flatten().map(|f| f.path().display().to_string());
    let kept: Vec<String> = kept.filter(|f| f.starts_with(&format!("{}.before-repair", p.data))).collect();
    for f in kept.into_iter().chain([p.data.clone(), format!("{}/default-machine", p.home), format!("{}/run/lists.json", p.home)]) {
        match std::fs::remove_file(&f) {
            Err(e) if e.kind() != std::io::ErrorKind::NotFound => return Err(format!("{f}: {e}")),
            _ => {}
        }
    }
    // The keys to a cluster that's gone.
    let _ = std::fs::remove_dir_all(format!("{}/k8s", p.home));
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn paths(home: &str) -> Paths {
        let f = |p: &str| format!("{home}/{p}");
        Paths { home: home.into(), kernel: f("k"), rootfs: f("r"), data: f("data.img"), config_dir: f("config"), console_log: f("c"), daemon_log: f("d"), mac_file: f("mac"), docker_sock: f("run/docker.sock"), control_sock: f("run/control.sock"), lock: f("lock") }
    }

    #[test]
    fn a_running_vm_keeps_its_disk() {
        let home = std::env::temp_dir().join(format!("firdock-reset-{}", std::process::id())).display().to_string();
        let p = paths(&home);
        crate::home::prepare(&p).unwrap();
        std::fs::write(&p.data, "disk").unwrap();
        std::fs::write(format!("{home}/run/lists.json"), r#"{"containers":[{},{}],"images":[{}],"volumes":{"Volumes":[]},"machines":[{"name":"m"}]}"#).unwrap();
        std::fs::write(format!("{home}/config.json"), "{}").unwrap();
        std::fs::create_dir(format!("{home}/k8s")).unwrap();
        assert_eq!(contents(&p), "2 containers, 1 image and 1 machine");
        let running = File::create(format!("{home}/lock")).unwrap();
        running.try_lock().unwrap();
        assert!(empty(&p).unwrap_err().contains("still running") && std::path::Path::new(&p.data).exists());
        drop(running);
        empty(&p).unwrap();
        empty(&p).unwrap();
        assert!(!std::path::Path::new(&p.data).exists() && contents(&p).is_empty());
        assert!(!std::path::Path::new(&format!("{home}/k8s")).exists(), "the app would take it for a cluster that's stopped");
        assert!(std::path::Path::new(&format!("{home}/config.json")).exists(), "the settings stay");
        std::fs::remove_dir_all(home).unwrap();
    }
}
