//! Compose projects. What they're made of is read from the labels Compose puts on its containers, and whatever
//! changes one goes through the `docker compose` on this Mac, pointed at this engine and no other.
use crate::docker::{self, enc, Fault};
use crate::work::{sentence, Outcome, Part, Problem, Progress, Remedy, Report, Stage};
use serde_json::{json, Value};
use std::collections::BTreeMap;
use std::io::{BufRead, BufReader, Read};
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

/// Where a project comes from.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Origin {
    pub name: String,
    pub dir: String,
    pub files: Vec<String>,
    pub env_files: Vec<String>,
}

impl Origin {
    pub fn from_labels(labels: &Value) -> Option<Origin> {
        let label = |k: &str| labels[format!("com.docker.compose.project{k}")].as_str().unwrap_or("");
        let list = |k: &str| label(k).split(',').filter(|f| !f.is_empty()).map(String::from).collect::<Vec<_>>();
        let name = label("").to_string();
        (!name.is_empty()).then(|| Origin { name, dir: label(".working_dir").into(), files: list(".config_files"), env_files: list(".environment_file") })
    }

    /// A project from a file the user picked. Compose names it after the folder, unless the file says otherwise.
    pub fn from_file(file: &Path) -> Origin {
        let dir = file.parent().unwrap_or(Path::new("/"));
        let named = std::fs::read_to_string(file).ok().and_then(|t| top_level_name(&t));
        Origin { name: named.unwrap_or_else(|| project_name(dir)), dir: dir.display().to_string(), files: vec![file.display().to_string()], env_files: Vec::new() }
    }

    /// The first file it was made from that's gone, which makes bringing it up impossible.
    pub fn missing(&self) -> Option<String> {
        match self.files.first() {
            None => Some("its Compose file".into()),
            Some(_) => self.files.iter().find(|f| !Path::new(f).exists()).cloned(),
        }
    }

    /// The words between the program and what it should do.
    fn args(&self) -> Vec<String> {
        let mut args = if self.name.is_empty() { Vec::new() } else { vec!["-p".to_string(), self.name.clone()] };
        // Without its files Compose still finds a project's containers by its name.
        if self.missing().is_none() {
            args.extend(["--project-directory".to_string(), self.dir.clone()]);
            args.extend(self.files.iter().flat_map(|f| ["-f".to_string(), f.clone()]));
            args.extend(self.env_files.iter().filter(|f| Path::new(f).exists()).flat_map(|f| ["--env-file".to_string(), f.clone()]));
        }
        args
    }
}

/// `name:` at the top of a Compose file, if it's a plain one.
fn top_level_name(yaml: &str) -> Option<String> {
    let value = yaml.lines().find_map(|l| l.strip_prefix("name:"))?.split(" #").next()?.trim().trim_matches(['"', '\'']);
    (!value.is_empty() && !value.contains('$')).then(|| value.to_string())
}

/// What Compose calls a project in this folder.
fn project_name(dir: &Path) -> String {
    let name = dir.file_name().map(|n| n.to_string_lossy().to_lowercase()).unwrap_or_default();
    let name: String = name.chars().filter(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || "-_".contains(*c)).collect();
    name.trim_start_matches(['-', '_']).to_string()
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Act {
    /// Starts what's there and makes what's missing. Nothing that's there is made again, which would delete it.
    Up,
    /// Makes containers again whose settings or image have changed. What they wrote inside themselves is lost.
    Renew,
    /// Only what's there already, for when there's no Compose or no file.
    Start,
    Stop,
    Restart,
    /// Never with Compose's own `--volumes`: that also deletes the ones without a name, and before version 5 any
    /// that has a name from the file, whoever made it. See `down`.
    Down,
    Pull,
}

impl Act {
    fn args(self) -> &'static [&'static str] {
        match self {
            Act::Up => &["up", "-d", "--no-recreate"],
            Act::Renew => &["up", "-d"],
            Act::Start => &["start"],
            Act::Stop => &["stop"],
            Act::Restart => &["restart"],
            Act::Down => &["down"],
            Act::Pull => &["pull", "--ignore-buildable"],
        }
    }

    /// "Starting shop", while it happens.
    pub fn doing(self, name: &str) -> String {
        match self {
            Act::Up => format!("Bringing {name} up"),
            Act::Start => format!("Starting {name}"),
            Act::Stop => format!("Stopping {name}"),
            Act::Restart => format!("Restarting {name}"),
            Act::Renew => format!("Updating {name}"),
            Act::Down => format!("Taking {name} down"),
            Act::Pull => format!("Pulling images for {name}"),
        }
    }

    fn done(self, name: &str) -> String {
        match self {
            Act::Up => format!("{name} is up"),
            Act::Start => format!("Started {name}"),
            Act::Stop => format!("Stopped {name}"),
            Act::Restart => format!("Restarted {name}"),
            Act::Renew => format!("{name} is up to date"),
            Act::Down => format!("{name} is down"),
            Act::Pull => format!("Pulled the images for {name}"),
        }
    }

    fn failed(self, name: &str) -> String {
        match self {
            Act::Up => format!("Couldn't bring {name} up"),
            Act::Start => format!("Couldn't start {name}"),
            Act::Stop => format!("Couldn't stop {name}"),
            Act::Restart => format!("Couldn't restart {name}"),
            Act::Renew => format!("Couldn't update {name}"),
            Act::Down => format!("Couldn't take {name} down"),
            Act::Pull => format!("Couldn't pull the images for {name}"),
        }
    }
}

fn config_dir() -> PathBuf {
    std::env::var_os("DOCKER_CONFIG").map(PathBuf::from).unwrap_or_else(|| PathBuf::from(std::env::var("HOME").unwrap_or_default()).join(".docker"))
}

/// Folders where programs like `docker` are. An app opened from the Finder isn't told about them.
pub fn program_folders() -> Vec<PathBuf> {
    let home = std::env::var("HOME").unwrap_or_default();
    let mut all: Vec<PathBuf> = std::env::var_os("PATH").map(|p| std::env::split_paths(&p).collect()).unwrap_or_default();
    let more = ["/opt/homebrew/bin", "/usr/local/bin", "/Applications/Docker.app/Contents/Resources/bin", "/Applications/OrbStack.app/Contents/MacOS/xbin"].map(PathBuf::from);
    all.extend(more.into_iter().chain([format!("{home}/.docker/bin").into(), format!("{home}/.orbstack/bin").into()]));
    all
}

/// Where `docker-compose` may be, the likeliest first. As the docker command's own plugin it's the same program.
fn places(config: &Path, folders: &[PathBuf]) -> Vec<PathBuf> {
    let extra = std::fs::read(config.join("config.json")).ok().and_then(|c| serde_json::from_slice::<Value>(&c).ok()).unwrap_or_default();
    let extra = extra["cliPluginsExtraDirs"].as_array().into_iter().flatten().filter_map(|d| d.as_str().map(PathBuf::from)).collect::<Vec<_>>();
    let usual = ["/usr/local/lib/docker/cli-plugins", "/usr/local/libexec/docker/cli-plugins", "/opt/homebrew/lib/docker/cli-plugins", "/Applications/Docker.app/Contents/Resources/cli-plugins"].map(PathBuf::from);
    [config.join("cli-plugins")].into_iter().chain(extra).chain(usual).chain(folders.iter().cloned()).map(|d| d.join("docker-compose")).collect()
}

/// The Compose on this Mac. Version 1 is a different program, and long out of care.
pub fn find() -> Option<PathBuf> {
    static FOUND: std::sync::Mutex<Option<PathBuf>> = std::sync::Mutex::new(None);
    let mut found = FOUND.lock().unwrap_or_else(|e| e.into_inner());
    if found.as_ref().is_none_or(|f| !f.exists()) {
        *found = places(&config_dir(), &program_folders()).into_iter().filter(|p| p.exists()).find(|p| {
            let out = command(p).args(["version", "--short"]).stdin(Stdio::null()).output();
            out.is_ok_and(|o| o.status.success() && !String::from_utf8_lossy(&o.stdout).trim().trim_start_matches('v').starts_with("1."))
        });
    }
    found.clone()
}

/// A Compose that can only reach this app's engine, whatever this Mac's docker command is set to.
fn command(program: &Path) -> Command {
    let mut c = Command::new(program);
    c.env("DOCKER_HOST", format!("unix://{}", crate::data::docker_socket()))
        .env("BUILDX_BUILDER", "default")
        .env("PATH", std::env::join_paths(program_folders()).unwrap_or_default());
    for v in ["DOCKER_CONTEXT", "DOCKER_TLS_VERIFY", "DOCKER_CERT_PATH", "COMPOSE_PROJECT_NAME", "COMPOSE_FILE", "COMPOSE_PROFILES"] {
        c.env_remove(v);
    }
    c
}

/// Runs Compose for a project. Canceling interrupts it, as Ctrl+C would.
pub fn run(project: &Origin, act: Act, report: &Report) -> Outcome {
    let Some(program) = find() else {
        return match act {
            Act::Up | Act::Renew | Act::Pull => Err(no_compose()),
            _ => by_hand(&project.name, act, report),
        };
    };
    let mut words: Vec<String> = act.args().iter().map(|a| a.to_string()).collect();
    if matches!(act, Act::Up | Act::Renew) {
        words.extend(keep_all(project, None)?);
    }
    match compose(&program, project, &words, report)? {
        None => Ok(act.done(&project.name).into()),
        Some(said) => Err(explain(act, &project.name, &said)),
    }
}

/// Takes a project down, and deletes exactly these volumes, which are the ones the user was shown.
pub fn down(project: &Origin, volumes: &[String], report: &Report) -> Outcome {
    let done = run(project, Act::Down, report)?;
    for v in volumes {
        report.note(format!("Deleting the volume {v}"));
        docker::call("DELETE", &format!("/volumes/{}", enc(v)), None).map_err(|f| Problem::new(format!("{} is down, but the volume {v} is still there", project.name), crate::explain::explain(&f.to_string()).short))?;
    }
    Ok(done)
}

/// Pulls a service's image and, if that brought a newer one, makes its containers again from it.
pub fn update(project: &Origin, service: &str, report: &Report) -> Outcome {
    let Some(program) = find() else { return Err(no_compose()) };
    if let Some(said) = compose(&program, project, &["pull", service], report)? {
        return Err(explain(Act::Pull, &project.name, &said));
    }
    let mut words: Vec<String> = ["up", "-d", "--no-deps"].map(String::from).to_vec();
    words.extend(keep_all(project, Some(service))?);
    words.push(service.to_string());
    match compose(&program, project, &words, report)? {
        None => Ok(format!("{service} runs the newest image").into()),
        Some(said) => Err(explain(Act::Up, &project.name, &said)),
    }
}

/// How many containers each service has. Those of `docker compose run` aren't the service's own.
fn counted(containers: &Value) -> BTreeMap<String, u64> {
    let mut now = BTreeMap::new();
    for l in containers.as_array().into_iter().flatten().map(|c| &c["Labels"]) {
        if let (Some(service), false) = (l["com.docker.compose.service"].as_str(), l["com.docker.compose.oneoff"] == "True") {
            *now.entry(service.to_string()).or_default() += 1;
        }
    }
    now
}

/// What tells `up` to keep as many containers as there are, for the services that have more than the file says.
fn scales(now: &BTreeMap<String, u64>, services: &Value) -> Vec<String> {
    let more = now.iter().filter(|(name, n)| {
        let s = &services[name.as_str()];
        s.is_object() && **n > s["deploy"]["replicas"].as_u64().or(s["scale"].as_u64()).unwrap_or(1)
    });
    more.flat_map(|(name, n)| ["--scale".to_string(), format!("{name}={n}")]).collect()
}

/// `up` deletes the containers a service has beyond what the file says, like those made with `--scale`, and says
/// nothing about it. This keeps them, for one service or all.
fn keep_all(project: &Origin, only: Option<&str>) -> Result<Vec<String>, Problem> {
    let labeled = enc(&json!({"label": [format!("com.docker.compose.project={}", project.name)]}).to_string());
    let mut now = counted(&docker::call("GET", &format!("/containers/json?all=1&filters={labeled}"), None)?);
    now.retain(|name, n| *n > 1 && only.is_none_or(|o| o == name));
    if now.is_empty() { Ok(Vec::new()) } else { Ok(scales(&now, &config(project)?["services"])) }
}

/// Runs one Compose command, passing on what it says. Returns what it complained about, if it failed.
fn compose(program: &Path, project: &Origin, words: &[impl AsRef<std::ffi::OsStr>], report: &Report) -> Result<Option<String>, Problem> {
    let mut c = command(program);
    c.args(["--progress", "json"]).args(project.args()).args(words);
    if Path::new(&project.dir).is_dir() {
        c.current_dir(&project.dir);
    }
    // A group of its own, so its helpers are interrupted with it.
    let child = c.stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::piped()).process_group(0).spawn();
    let mut child = child.map_err(|e| Problem::new("Couldn't start Docker Compose", sentence(&e.to_string())))?;
    let group = -(child.id() as i32);
    let armed = report.cancel.on_cancel(move || unsafe {
        libc::kill(group, libc::SIGINT);
    });
    let mut said = Said::default();
    if let Some(e) = child.stderr.take() {
        for line in BufReader::new(e).split(b'\n').map_while(Result::ok) {
            said.line(&String::from_utf8_lossy(&line));
            report.set(said.progress());
        }
    }
    let status = child.wait();
    drop(armed);
    if report.cancel.canceled() {
        return Err(Fault::Canceled.into());
    }
    Ok(match status {
        Ok(s) if s.success() => None,
        _ => Some(said.error()),
    })
}

/// What needs no Compose file, done with plain Docker requests when there's no Compose.
fn by_hand(name: &str, act: Act, report: &Report) -> Outcome {
    let labeled = enc(&json!({"label": [format!("com.docker.compose.project={name}")]}).to_string());
    let list = |path: &str| docker::call("GET", &format!("{path}filters={labeled}"), None).map(|v| v.as_array().cloned().unwrap_or_default());
    let failed = |f: Fault| Problem { title: act.failed(name), ..f.into() };
    let containers = list("/containers/json?all=1&").map_err(failed)?;
    let order = match act {
        Act::Start => "start",
        Act::Restart => "restart",
        _ => "stop",
    };
    report.note(act.doing(name));
    // All at once, because one that won't stop takes ten seconds.
    let done: Vec<Result<Value, Fault>> = std::thread::scope(|s| {
        let jobs: Vec<_> = containers.iter().filter_map(|c| c["Id"].as_str()).map(|id| s.spawn(move || docker::call("POST", &format!("/containers/{id}/{order}"), None))).collect();
        jobs.into_iter().filter_map(|j| j.join().ok()).collect()
    });
    done.into_iter().collect::<Result<Vec<_>, _>>().map_err(failed)?;
    if act == Act::Down {
        let delete = |all: Vec<Value>, path: &str, key: &str| all.iter().filter_map(|v| v[key].as_str()).try_for_each(|n| docker::call("DELETE", &format!("{path}/{}", enc(n)), None).map(|_| ()));
        delete(containers, "/containers", "Id").map_err(failed)?;
        delete(list("/networks?").map_err(failed)?, "/networks", "Id").map_err(failed)?;
    }
    Ok(act.done(name).into())
}

/// Whether a file is one Compose can use, and what's wrong with it if not. Knows the project's real name.
pub fn check(file: &Path) -> Result<Origin, Problem> {
    let origin = Origin::from_file(file);
    let config = config(&Origin { name: String::new(), ..origin.clone() })?;
    let name = config["name"].as_str().map(String::from);
    Ok(Origin { name: name.unwrap_or(origin.name.clone()), ..origin })
}

/// The services in a project's files, each with its image, or "built here".
pub fn services(project: &Origin) -> Vec<(String, String)> {
    let config = config(project).unwrap_or_default();
    config["services"].as_object().into_iter().flatten().map(|(name, s)| (name.clone(), s["image"].as_str().unwrap_or("Built here").to_string())).collect()
}

/// A project's files as Compose understands them.
fn config(project: &Origin) -> Result<Value, Problem> {
    let Some(program) = find() else { return Err(no_compose()) };
    let mut c = command(&program);
    c.args(project.args()).args(["config", "--format", "json"]);
    let mut child = c.stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::piped()).spawn().map_err(|e| Problem::new("Couldn't start Docker Compose", sentence(&e.to_string())))?;
    let mut out = Vec::new();
    let _ = child.stdout.take().map(|mut o| o.read_to_end(&mut out));
    let mut err = String::new();
    let _ = child.stderr.take().map(|mut e| e.read_to_string(&mut err));
    if !child.wait().is_ok_and(|s| s.success()) {
        let file = project.files.first().and_then(|f| f.rsplit('/').next()).unwrap_or("This");
        return Err(Problem::new(format!("{file} isn't a Compose file that works"), sentence(&words(&err))));
    }
    Ok(serde_json::from_slice(&out).unwrap_or_default())
}

pub fn no_compose() -> Problem {
    Problem::new("There's no Docker Compose on this Mac", "It's what brings projects up and down. Install it, for example with Homebrew. Stopping, starting and deleting containers works without it.").remedy(Remedy::Copy("brew install docker-compose".into()))
}

/// What Compose has said so far, line by line.
#[derive(Default)]
struct Said {
    parts: Vec<Part>,
    /// The layers of images being pulled: how much there is and how much is here.
    layers: Vec<(String, u64, u64)>,
    building: Option<String>,
    error: Option<String>,
    /// Lines that aren't JSON, which is how old versions and crashes complain.
    plain: Vec<String>,
}

impl Said {
    fn line(&mut self, line: &str) {
        let line = line.trim();
        let Some(v) = serde_json::from_str::<Value>(line).ok().filter(Value::is_object) else {
            if !line.is_empty() {
                self.plain.push(line.to_string());
            }
            return;
        };
        if v["error"] == true {
            self.error = v["message"].as_str().map(String::from);
            return;
        }
        if let Some(step) = v["vertexes"].as_array().into_iter().flatten().filter_map(|s| s["name"].as_str()).last() {
            self.building = Some(step.to_string());
            return;
        }
        let Some(id) = v["id"].as_str() else { return };
        // Version 2 puts the word into `status`, later ones keep that for how it stands.
        let (status, text) = (v["status"].as_str().unwrap_or(""), v["text"].as_str().unwrap_or(""));
        let word = if text.is_empty() { status } else { text };
        let bytes = |k: &str| v[k].as_u64().unwrap_or(0);
        if v["parent_id"].is_string() || word == "Downloading" || word == "Extracting" || word == "Pulling fs layer" {
            match self.layers.iter_mut().find(|l| l.0 == id) {
                Some(l) => (l.1, l.2) = (bytes("current").max(l.1), bytes("total").max(l.2)),
                None => self.layers.push((id.to_string(), bytes("current"), bytes("total"))),
            }
            return;
        }
        let stage = match status {
            "Done" => Stage::Done,
            "Error" => Stage::Failed,
            "Working" => Stage::Working,
            _ => stage_of(word),
        };
        let name = id.replace('"', "");
        // An error's text is a whole message, which has its place elsewhere.
        let text = if stage == Stage::Failed { "Failed".to_string() } else { word.to_string() };
        let part = Part { name, text, stage, done: 0, total: 0 };
        match self.parts.iter_mut().find(|p| p.name == part.name) {
            Some(p) => *p = part,
            None => self.parts.push(part),
        }
    }

    fn progress(&self) -> Progress {
        let (done, total) = self.layers.iter().fold((0, 0), |(d, t), l| (d + l.1.min(l.2), t + l.2));
        let working = self.parts.iter().rev().find(|p| p.stage == Stage::Working);
        let note = match (working, &self.building) {
            (Some(p), _) if total > 0 && p.text == "Pulling" => format!("{} · {} of {}", short(p), crate::data::fmt_bytes(done), crate::data::fmt_bytes(total)),
            (Some(p), Some(step)) if p.text.starts_with("Build") => format!("Building: {step}"),
            (Some(p), _) => short(p),
            (None, Some(step)) => format!("Building: {step}"),
            (None, None) => String::new(),
        };
        let ready = self.parts.iter().filter(|p| p.stage == Stage::Done).count();
        Progress { note, fraction: (!self.parts.is_empty()).then(|| ready as f32 / self.parts.len() as f32), parts: self.parts.clone() }
    }

    fn error(&self) -> String {
        self.error.clone().unwrap_or_else(|| self.plain.last().cloned().unwrap_or_default())
    }
}

/// "Starting shop-db-1" from "Container shop-db-1" and "Starting".
fn short(p: &Part) -> String {
    let name = ["Container ", "Network ", "Volume ", "Image ", "Service "].iter().find_map(|k| p.name.strip_prefix(k)).unwrap_or(&p.name);
    format!("{} {name}", p.text)
}

fn stage_of(word: &str) -> Stage {
    match word {
        "Running" | "Healthy" | "Exited" | "Skipped" => Stage::Done,
        "Error" => Stage::Failed,
        w if w.ends_with("ed") || w.starts_with("Skipped") => Stage::Done,
        _ => Stage::Working,
    }
}

/// The message in what a failed Compose wrote, JSON or not.
fn words(err: &str) -> String {
    let mut said = Said::default();
    err.lines().for_each(|l| said.line(l));
    said.error()
}

fn explain(act: Act, name: &str, message: &str) -> Problem {
    let title = act.failed(name);
    let m = message.trim_start_matches("Error response from daemon: ");
    let low = m.to_lowercase();
    if low.contains("port is already allocated") || low.contains("address already in use") {
        let port = low.split("bind for ").nth(1).and_then(|r| r.split(" failed").next()).and_then(|a| a.rsplit(':').next()).unwrap_or("").to_string();
        let which = if port.is_empty() { "One of its ports is taken".to_string() } else { format!("Port {port} is taken") };
        return Problem::new(title, format!("{which}. Stop what uses it, or choose another one in the Compose file."));
    }
    if low.contains("pull access denied") || low.contains("repository does not exist") {
        let image = low.split("denied for ").nth(1).and_then(|r| r.split(',').next()).unwrap_or("one of its images").to_string();
        return Problem::new(title, format!("There's no {image} on Docker Hub, or it's private. Check the name in the Compose file, or log in."));
    }
    if low.contains("cannot connect to the docker daemon") {
        return Problem::new(title, "Firdock isn't running. Start it, then try again.");
    }
    Problem::new(title, if m.is_empty() { "Docker Compose ended without saying why.".to_string() } else { sentence(m) })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn follow(lines: &[&str]) -> Said {
        let mut s = Said::default();
        lines.iter().for_each(|l| s.line(l));
        s
    }

    fn told(s: &Said) -> Vec<(String, String, Stage)> {
        s.parts.iter().map(|p| (p.name.clone(), p.text.clone(), p.stage)).collect()
    }

    /// The same project coming up, as version 2.32 and version 5.8 tell it.
    #[test]
    fn both_ways_of_telling_mean_the_same() {
        let old = follow(&[
            r#"{"id":"Network demo_default","status":"Creating"}"#,
            r#"{"id":"Network demo_default","status":"Created"}"#,
            r#"{"id":"Volume \"demo_data\"","status":"Creating"}"#,
            r#"{"id":"Volume \"demo_data\"","status":"Created"}"#,
            r#"{"id":"Container demo-web-1","status":"Starting"}"#,
        ]);
        let new = follow(&[
            r#"{"id":"Network demo_default","status":"Working","text":"Creating"}"#,
            r#"{"id":"Network demo_default","status":"Done","text":"Created"}"#,
            r#"{"id":"Volume demo_data","status":"Working","text":"Creating"}"#,
            r#"{"id":"Volume demo_data","status":"Done","text":"Created"}"#,
            r#"{"id":"Container demo-web-1","status":"Working","text":"Starting"}"#,
        ]);
        assert_eq!(told(&old), told(&new));
        assert_eq!((old.progress().note.as_str(), old.progress().fraction), ("Starting demo-web-1", Some(2. / 3.)));
        let running = follow(&[r#"{"id":"Container a","status":"Running"}"#, r#"{"id":"web","text":"Pulled"}"#, r#"{"id":"Container b","status":"Healthy"}"#]);
        assert!(running.parts.iter().all(|p| p.stage == Stage::Done));
    }

    #[test]
    fn failures_name_what_to_change() {
        let s = follow(&[
            r#"{"id":"Container bad-a-1","status":"Error","text":"Error response from daemon: Bind for 0.0.0.0:18081 failed: port is already allocated"}"#,
            r#"{"error":true,"message":"Error response from daemon: failed to set up container networking: driver failed programming external connectivity on endpoint bad-a-1 (99e4): Bind for 0.0.0.0:18081 failed: port is already allocated"}"#,
        ]);
        assert_eq!(told(&s), [("Container bad-a-1".into(), "Failed".into(), Stage::Failed)]);
        assert_eq!(explain(Act::Up, "bad", &s.error()), Problem::new("Couldn't bring bad up", "Port 18081 is taken. Stop what uses it, or choose another one in the Compose file."));
        let denied = explain(Act::Pull, "x", "Error response from daemon: pull access denied for nosuch, repository does not exist or may require 'docker login'");
        assert!(denied.hint.starts_with("There's no nosuch on Docker Hub"), "{}", denied.hint);
        assert_eq!(words("time=\"x\" level=warning\nyaml: line 3: mapping values are not allowed\n"), "yaml: line 3: mapping values are not allowed");
        assert_eq!(explain(Act::Stop, "x", "").hint, "Docker Compose ended without saying why.");
    }

    #[test]
    fn pulls_and_builds_are_told_in_one_line() {
        let s = follow(&[
            r#"{"id":"Image nginx:alpine","status":"Working","text":"Pulling"}"#,
            r#"{"id":"4f4fb700ef54","parent_id":"Image nginx:alpine","status":"Working","text":"Downloading","current":5000000,"total":10000000}"#,
            r#"{"id":"b99cfc03b181","parent_id":"Image nginx:alpine","status":"Done","text":"Pull complete","current":2000000,"total":2000000}"#,
        ]);
        assert_eq!(s.progress().note, "Pulling nginx:alpine · 7 MB of 12 MB");
        assert_eq!(s.parts.len(), 1);
        let s = follow(&[r#"{"vertexes":[{"digest":"sha256:1","name":"[2/5] RUN npm ci","started":"2026-12-27T10:00:00Z"}]}"#]);
        assert_eq!(s.progress().note, "Building: [2/5] RUN npm ci");
    }

    #[test]
    fn a_project_is_known_by_its_labels_or_its_file() {
        let labels = json!({"com.docker.compose.project": "shop", "com.docker.compose.project.working_dir": "/nowhere/shop", "com.docker.compose.project.config_files": "/nowhere/a.yaml,/nowhere/b.yaml"});
        let o = Origin::from_labels(&labels).unwrap();
        assert_eq!((o.name.as_str(), o.files.len(), o.missing()), ("shop", 2, Some("/nowhere/a.yaml".into())));
        // Its files are gone, but its containers can still be stopped by name.
        assert_eq!(o.args(), ["-p", "shop"]);
        assert_eq!(Origin::from_labels(&json!({})), None);
        let dir = std::env::temp_dir().join(format!("firdock-compose-{}/My Shop!", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let file = dir.join("compose.yaml");
        std::fs::write(&file, "services:\n  web:\n    name: x\n").unwrap();
        let o = Origin::from_file(&file);
        assert_eq!((o.name.as_str(), o.missing()), ("myshop", None));
        assert_eq!(o.args(), ["-p", "myshop", "--project-directory", dir.to_str().unwrap(), "-f", file.to_str().unwrap()]);
        std::fs::write(&file, "# x\nname: \"real\" # a comment\nservices: {}\n").unwrap();
        assert_eq!(Origin::from_file(&file).name, "real");
        std::fs::remove_dir_all(dir.parent().unwrap()).unwrap();
    }

    #[test]
    fn up_keeps_the_containers_there_are() {
        let of = |service: &str, oneoff: &str| json!({"Labels": {"com.docker.compose.service": service, "com.docker.compose.oneoff": oneoff}});
        let now = counted(&json!([of("web", "False"), of("worker", "False"), of("worker", "False"), of("worker", "False"), of("web", "True"), of("gone", "False"), of("gone", "False"), of("three", "False"), of("three", "False"), {"Labels": {}}]));
        assert_eq!(now.get("web"), Some(&1), "one that was only run doesn't count");
        let services = json!({"web": {}, "worker": {"scale": 2}, "three": {"deploy": {"replicas": 3}}});
        assert_eq!(scales(&now, &services), ["--scale", "worker=3"], "none for what the file no longer has, and fewer than it says are made complete");
    }

    /// What these two do can't be taken back, so they may never do more than they say.
    #[test]
    fn nothing_is_deleted_that_nobody_was_told_about() {
        assert_eq!(Act::Down.args(), ["down"], "volumes are deleted one by one, by the names that were shown");
        assert!(Act::Up.args().contains(&"--no-recreate"));
        for act in [Act::Up, Act::Renew, Act::Start, Act::Stop, Act::Restart, Act::Down, Act::Pull] {
            assert!(!act.args().iter().any(|a| ["-v", "--volumes", "--rmi", "--remove-orphans", "--force-recreate", "-V"].contains(a)), "{act:?}");
        }
    }

    /// Anything else would let a click here change another engine's containers.
    #[test]
    fn compose_only_reaches_this_engine() {
        std::env::set_var("DOCKER_CONTEXT", "another");
        let c = command(Path::new("/bin/true"));
        let env: std::collections::HashMap<String, Option<String>> = c.get_envs().map(|(k, v)| (k.to_string_lossy().into(), v.map(|v| v.to_string_lossy().into()))).collect();
        std::env::remove_var("DOCKER_CONTEXT");
        assert_eq!(env["DOCKER_HOST"], Some(format!("unix://{}", crate::data::docker_socket())));
        assert_eq!(env["DOCKER_CONTEXT"], None);
        assert_eq!(env["COMPOSE_FILE"], None);
        assert_eq!(env["BUILDX_BUILDER"].as_deref(), Some("default"));
        assert!(env["PATH"].as_ref().unwrap().contains("/opt/homebrew/bin"), "credential helpers have to be found");
    }

    #[test]
    fn compose_is_found_where_the_docker_command_finds_it() {
        let dir = std::env::temp_dir().join(format!("firdock-places-{}", std::process::id()));
        std::fs::create_dir_all(dir.join("extra")).unwrap();
        std::fs::write(dir.join("config.json"), format!("{{\"cliPluginsExtraDirs\": [\"{}\"]}}", dir.join("extra").display())).unwrap();
        let all = places(&dir, &["/usr/bin".into()]);
        assert_eq!(all[0], dir.join("cli-plugins/docker-compose"));
        assert_eq!(all[1], dir.join("extra/docker-compose"));
        assert_eq!(all.last().unwrap(), Path::new("/usr/bin/docker-compose"));
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
