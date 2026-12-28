//! What the first sheet and the settings show and change. The command line tool does all of it (`firdock setup`,
//! `config` and `reset`, with --json), so the app can do nothing that a terminal can't, and the other way round.
//! Everything here blocks: call it off the UI thread.
use crate::data;
use serde_json::Value;
use std::io::{BufRead, BufReader, Read, Write};
use std::path::Path;
use std::process::{Command, Stdio};

/// How a step of the setup is, found out by looking.
#[derive(Clone, PartialEq, Default, Debug)]
pub struct Step {
    pub on: bool,
    pub says: String,
    pub problem: Option<String>,
    /// Who has what this step would take over: "OrbStack".
    pub other: Option<String>,
}

fn text(v: &Value) -> Option<String> {
    v.as_str().map(String::from)
}

/// Runs the tool. Each line it prints goes to `each`, and what it complains about at the end is the error.
fn run(args: &[&str], input: &str, mut each: impl FnMut(Value)) -> Result<(), String> {
    // A test of the window mustn't reach whatever `firdock` this Mac has.
    if cfg!(test) {
        return Err("not in a test".into());
    }
    let mut c = Command::new(data::cli());
    let mut child = c.args(args).stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::piped()).spawn().map_err(|e| format!("Firdock's command line tool doesn't start: {e}"))?;
    // It has to end before the tool goes on.
    let _ = child.stdin.take().map(|mut i| i.write_all(input.as_bytes()));
    if let Some(out) = child.stdout.take() {
        BufReader::new(out).lines().map_while(Result::ok).filter_map(|l| serde_json::from_str(&l).ok()).for_each(&mut each);
    }
    let mut said = String::new();
    let _ = child.stderr.take().map(|mut e| e.read_to_string(&mut said));
    match child.wait() {
        Ok(s) if s.success() => Ok(()),
        _ => Err(said.trim().trim_start_matches("firdock: ").to_string()),
    }
}

fn step(v: &Value) -> Step {
    Step { on: v["on"] == true, says: text(&v["says"]).unwrap_or_default(), problem: text(&v["problem"]), other: text(&v["other"]) }
}

/// Looks at these steps, and passes each on as soon as it's known.
pub fn look(names: &[&str], found: impl Fn(String, Result<Step, String>) + Sync) {
    // These ask the user's shell, which may take a second, so they share one answer. The others needn't wait for it.
    let (shell, rest): (Vec<&str>, Vec<&str>) = names.iter().partition(|n| matches!(**n, "context" | "current" | "path"));
    std::thread::scope(|scope| {
        for group in [shell].into_iter().chain(rest.into_iter().map(|n| vec![n])).filter(|g| !g.is_empty()) {
            let found = &found;
            scope.spawn(move || {
                let mut left = group.clone();
                let done = run(&[&["setup", "--status", "--json"], &group[..]].concat(), "", |v| {
                    left.retain(|n| v["step"] != **n);
                    found(text(&v["step"]).unwrap_or_default(), Ok(step(&v)));
                });
                for name in left {
                    found(name.into(), Err(done.clone().err().unwrap_or("It isn't known how this is.".into())));
                }
            });
        }
    });
}

/// Does a step or puts it back, and returns how it is then, with what went wrong.
pub fn change(name: &str, on: bool) -> (Option<Step>, Result<(), String>) {
    let args: &[&str] = if on { &["setup", "--json", name] } else { &["setup", "--json", "--undo", name] };
    let (mut state, mut error) = (None, None);
    let done = run(args, "", |v| (state, error) = (Some(step(&v)), text(&v["error"])));
    let result = match (error, done) {
        (Some(e), _) => Err(e),
        (None, Err(e)) if state.is_none() => Err(e),
        _ => Ok(()),
    };
    (state, result)
}

/// Puts everything back that the setup has done.
pub fn undo_all() -> Result<(), String> {
    let mut errors = Vec::new();
    let done = run(&["setup", "--json", "--undo"], "", |v| errors.extend(text(&v["error"])));
    if errors.is_empty() { done } else { Err(errors.join(" ")) }
}

#[derive(Clone, PartialEq, Debug)]
pub struct Setting {
    pub name: String,
    pub value: Value,
    pub default: Value,
    /// Where it comes from if it isn't the default. A variable can't be changed from here.
    pub source: Option<String>,
    pub least: u64,
    pub most: u64,
}

#[derive(Clone, PartialEq, Default, Debug)]
pub struct Config {
    pub settings: Vec<Setting>,
    pub problems: Vec<String>,
    /// What the running VM was started with.
    vm: Value,
    /// How big the VM's disk may get, and what it takes on the Mac now.
    pub disk: Option<(u64, u64)>,
    /// Docker's own settings, and whether someone wrote them.
    pub docker: String,
    pub docker_own: bool,
    pub docker_built_in: String,
    /// Docker didn't start with them, and runs without.
    pub docker_refused: bool,
}

impl Config {
    fn read(v: &Value) -> Config {
        let list = |v: &Value| v.as_array().cloned().unwrap_or_default();
        let setting = |s: &Value| Setting {
            name: text(&s["name"]).unwrap_or_default(),
            value: s["value"].clone(),
            default: s["default"].clone(),
            source: text(&s["source"]),
            least: s["least"].as_u64().unwrap_or(0),
            most: s["most"].as_u64().unwrap_or(0),
        };
        let docker = &v["docker"];
        Config {
            settings: list(&v["settings"]).iter().map(setting).collect(),
            problems: list(&v["problems"]).iter().chain([&v["vm"]["refused"]]).filter_map(text).collect(),
            vm: v["vm"].clone(),
            disk: v["disk"]["limit"].as_u64().zip(v["disk"]["used"].as_u64()),
            docker: text(&docker["text"]).unwrap_or_default(),
            docker_own: docker["own"] == true,
            docker_built_in: text(&docker["built_in"]).unwrap_or_default(),
            docker_refused: docker["refused"] == true,
        }
    }

    pub fn get(&self, name: &str) -> Option<&Setting> {
        self.settings.iter().find(|s| s.name == name)
    }

    pub fn number(&self, name: &str) -> u64 {
        self.get(name).and_then(|s| s.value.as_u64()).unwrap_or(0)
    }

    pub fn is(&self, name: &str, value: &Value) -> bool {
        self.get(name).is_some_and(|s| s.value == *value)
    }

    /// The settings that the running VM doesn't have yet.
    pub fn waiting(&self) -> Vec<&str> {
        self.settings.iter().filter(|s| self.vm.get(&s.name).is_some_and(|v| *v != s.value)).map(|s| s.name.as_str()).collect()
    }
}

/// What's wrong with settings for Docker, and where.
#[derive(Clone, PartialEq, Debug)]
pub struct Mistake {
    pub says: String,
    pub place: Option<(usize, usize)>,
}

fn config_with(args: &[&str], input: &str) -> Result<Config, Mistake> {
    let mut last = Value::Null;
    let all = [&["config", "--json"], args].concat();
    let done = run(&all, input, |v| last = v);
    if let Some(says) = text(&last["error"]) {
        return Err(Mistake { says, place: last["line"].as_u64().zip(last["column"].as_u64()).map(|(l, c)| (l as usize, c as usize)) });
    }
    done.map_err(|says| Mistake { says, place: None })?;
    Ok(Config::read(&last))
}

pub fn config() -> Result<Config, String> {
    config_with(&[], "").map_err(|m| m.says)
}

/// None goes back to the default.
pub fn set(name: &str, value: Option<&str>) -> Result<Config, String> {
    match value {
        Some(v) => config_with(&["set", name, v], ""),
        None => config_with(&["reset", name], ""),
    }
    .map_err(|m| m.says)
}

pub fn reset_settings() -> Result<Config, String> {
    config_with(&["reset"], "").map_err(|m| m.says)
}

/// Gives Docker these settings, or the built-in ones with None, and restarts it with them.
pub fn set_docker(text: Option<&str>) -> Result<Config, Mistake> {
    match text {
        Some(t) => config_with(&["docker", "set", "-"], t),
        None => config_with(&["docker", "reset"], ""),
    }
}

/// `start`, `restart` or `reset`, with the last thing it said if that fails.
pub fn engine(args: &[&str]) -> Result<(), String> {
    run(args, "", |_| {}).map_err(|e| {
        let last = e.lines().rev().find(|l| !l.trim().is_empty()).unwrap_or("That didn't work.").to_string();
        last.trim_start_matches("firdock: ").to_string()
    })
}

/// Has the tool write down what helps to find a problem. Returns the file.
pub fn report() -> Result<std::path::PathBuf, String> {
    let out = Command::new(data::cli()).arg("report").stdin(Stdio::null()).output().map_err(|e| format!("Firdock's command line tool doesn't start: {e}"))?;
    let file = String::from_utf8_lossy(&out.stdout).lines().next().map(std::path::PathBuf::from);
    file.filter(|_| out.status.success()).ok_or_else(|| String::from_utf8_lossy(&out.stderr).trim().trim_start_matches("firdock: ").to_string())
}

/// The version of the Docker that answers.
pub fn docker_version() -> Option<String> {
    let v: Value = serde_json::from_slice(&data::docker("GET", "/version").ok()?).ok()?;
    text(&v["Version"])
}

fn seen() -> std::path::PathBuf {
    Path::new(&crate::channel::home()).join("welcomed")
}

/// Whether nobody has used Firdock here yet. A script that drives the app sees the first sheet only if it has
/// brought a Mac of its own to change (see `mac.rs`), and a test never.
pub fn first_time() -> bool {
    let used = ["data.img", "setup.json", "welcomed"].iter().any(|f| Path::new(&crate::channel::home()).join(f).exists());
    !used && !cfg!(test) && (!cfg!(feature = "drive") || Path::new(&crate::channel::user_home()).is_dir())
}

pub fn welcomed() {
    if cfg!(test) {
        return;
    }
    let _ = std::fs::create_dir_all(crate::channel::home());
    let _ = std::fs::write(seen(), "");
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn settings_say_what_waits_for_a_restart() {
        let setting = |name: &str, value: Value| json!({"name": name, "value": value, "default": 8, "source": null, "least": 1, "most": 16});
        let v = json!({
            "settings": [setting("memory_gib", json!(6)), setting("cpus", json!(4)), setting("idle_secs", json!(90))],
            "problems": ["a"], "vm": {"memory_gib": 8, "cpus": 4, "refused": "b"},
            "disk": {"limit": 100, "used": 5}, "docker": {"text": "{}", "own": true, "refused": true},
        });
        let c = Config::read(&v);
        assert_eq!((c.waiting(), c.problems.len(), c.disk, c.number("cpus")), (vec!["memory_gib"], 2, Some((100, 5)), 4));
        assert!(c.docker_own && c.docker_refused);
        // The VM is off, or older than this app.
        assert!(Config::read(&json!({"settings": [setting("cpus", json!(4))], "vm": null})).waiting().is_empty());
        assert_eq!(Config::read(&Value::Null), Config { docker: String::new(), ..Default::default() });
    }

    #[test]
    fn a_test_is_never_welcomed() {
        assert!(!first_time());
    }
}
