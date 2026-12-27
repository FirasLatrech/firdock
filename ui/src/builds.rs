//! The builds that BuildKit remembers and the ones it's working on, with their steps, their output and what
//! went wrong. All of it comes over Docker's socket, so no plugin has to be there.
use crate::grpc::{self, fields, Field, Tied};
use crate::lines::{self, About, Ansi, Level, Lines};
use crate::{data, logs};
use serde_json::Value;
use std::collections::HashMap;
use std::io::ErrorKind;

const HISTORY: &str = "/moby.buildkit.v1.Control/ListenBuildHistory";
const STATUS: &str = "/moby.buildkit.v1.Control/Status";
const FORGET: &str = "/moby.buildkit.v1.Control/UpdateBuildHistory";
const READ: &str = "/containerd.services.content.v1.Content/Read";
/// What's kept of a build's output. Older lines make room.
pub const KEEP: usize = 50_000;
pub const KEEP_BYTES: usize = 16_000_000;
const CANCELED: u64 = 1;

/// Seconds since 1970.
pub type Time = f64;

pub fn now() -> Time {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0., |d| d.as_secs_f64())
}

#[derive(Clone, Copy, PartialEq, Debug)]
pub enum State {
    Running,
    Done,
    Failed,
    Canceled,
}

/// What BuildKit remembers of a build.
#[derive(Clone, Default, PartialEq, Debug)]
pub struct Build {
    pub id: String,
    /// The tags it gave to what it made.
    pub images: Vec<String>,
    /// What was asked for: `target`, `filename`, `build-arg:NAME` and so on.
    asked: HashMap<String, String>,
    pub started: Time,
    pub ended: Option<Time>,
    /// The code and the message of what went wrong.
    error: Option<(u64, String)>,
    /// Where the rest of that is kept.
    details: Option<String>,
    pub cached: u64,
    pub steps: u64,
    pub finished: u64,
    pub warnings: u64,
    /// The folder on this Mac it was built from.
    pub folder: Option<String>,
}

impl Build {
    pub fn parse(record: &[u8]) -> Build {
        let mut b = Build::default();
        for (n, v) in fields(record) {
            match n {
                1 => b.id = v.text(),
                3 => b.asked.extend(pair(v)),
                4 => {
                    let attrs = fields(v.bytes()).filter(|(n, _)| *n == 2).filter_map(|(_, a)| pair(a));
                    b.images = attrs.filter(|(k, _)| k == "name").flat_map(|(_, names)| names.split(',').map(short_image).collect::<Vec<_>>()).filter(|n| !n.is_empty()).collect();
                }
                5 => b.error = Some((number(v, 1), field(v, 2).text())),
                6 => b.started = time(v),
                7 => b.ended = Some(time(v)),
                15 => b.cached = v.number(),
                16 => b.steps = v.number(),
                17 => b.finished = v.number(),
                18 => b.details = Some(field(v, 2).text()),
                19 => b.warnings = v.number(),
                _ => {}
            }
        }
        b
    }

    pub fn state(&self) -> State {
        match (&self.error, self.ended) {
            (Some((CANCELED, _)), _) => State::Canceled,
            (Some(_), _) => State::Failed,
            (None, None) => State::Running,
            (None, Some(_)) => State::Done,
        }
    }

    /// What BuildKit said when it failed.
    pub fn raw_error(&self) -> Option<&str> {
        self.error.as_ref().map(|e| e.1.as_str())
    }

    pub fn took(&self) -> f64 {
        (self.ended.unwrap_or_else(now) - self.started).max(0.)
    }

    pub fn asked(&self, what: &str) -> Option<&str> {
        self.asked.get(what).map(String::as_str).filter(|v| !v.is_empty())
    }

    /// The `--build-arg`s, by name.
    pub fn args(&self) -> Vec<(&str, &str)> {
        let mut args: Vec<_> = self.asked.iter().filter_map(|(k, v)| Some((k.strip_prefix("build-arg:")?, v.as_str()))).collect();
        args.sort();
        args
    }

    /// Where it was built from: a folder on this Mac, or an address.
    pub fn source(&self) -> Option<&str> {
        self.folder.as_deref().or(self.asked("context")).or(self.asked("vcs:source"))
    }

    /// What people call it: what it made, or else what it was made from.
    pub fn name(&self) -> String {
        let base = |p: &str| p.trim_end_matches('/').rsplit('/').next().unwrap_or(p).to_string();
        let name = self.images.first().cloned().or_else(|| self.source().map(base)).filter(|n| !n.is_empty()).unwrap_or_else(|| "Build".into());
        match self.asked("target").filter(|t| *t != "default" && self.images.is_empty()) {
            Some(target) => format!("{name} ({target})"),
            None => name,
        }
    }

    /// The Dockerfile, if it isn't called that.
    pub fn file(&self) -> &str {
        self.asked("filename").unwrap_or("Dockerfile")
    }
}

/// "docker.io/library/web:latest" as everybody writes it.
fn short_image(name: &str) -> String {
    let name = name.trim().trim_start_matches("docker.io/library/").trim_start_matches("docker.io/");
    name.strip_suffix(":latest").unwrap_or(name).to_string()
}

fn field(v: Field, n: u64) -> Field {
    fields(v.bytes()).find(|(k, _)| *k == n).map_or(Field::Bytes(&[]), |(_, v)| v)
}

fn number(v: Field, n: u64) -> u64 {
    field(v, n).number()
}

fn time(v: Field) -> Time {
    number(v, 1) as f64 + number(v, 2) as f64 / 1e9
}

fn pair(v: Field) -> Option<(String, String)> {
    Some((field(v, 1).text(), field(v, 2).text())).filter(|(k, _)| !k.is_empty())
}

/// What the docker command noted on this Mac about a build: which folder it came from. BuildKit only gets
/// to see what's in it.
fn noted_folder(id: &str) -> Option<String> {
    let var = |name: &str| std::env::var(name).ok().filter(|v| !v.is_empty());
    let config = var("BUILDX_CONFIG").or_else(|| Some(var("DOCKER_CONFIG")? + "/buildx")).unwrap_or(var("HOME")? + "/.docker/buildx");
    // refs/BUILDER/NODE/ID
    let below = |dir: std::path::PathBuf| std::fs::read_dir(dir).into_iter().flatten().flatten().map(|e| e.path());
    let note = below(format!("{config}/refs").into()).flat_map(below).find_map(|node| std::fs::read(node.join(id)).ok())?;
    let note: Value = serde_json::from_slice(&note).ok()?;
    note["LocalPath"].as_str().filter(|p| p.starts_with('/')).map(String::from)
}

#[derive(Debug)]
pub enum News {
    /// Everything there is.
    All(Vec<Build>),
    /// It has started, or there is more to say about it.
    Build(Build),
    Gone(String),
}

/// Why the builds can't be shown.
#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Trouble {
    /// Asking would start the VM, or Docker in it.
    Asleep,
    Unsupported,
    /// BuildKit doesn't know this build any more.
    Forgotten,
    Lost,
}

fn trouble(e: std::io::Error) -> Trouble {
    match e.kind() {
        ErrorKind::Unsupported => Trouble::Unsupported,
        ErrorKind::NotFound => Trouble::Forgotten,
        _ => Trouble::Lost,
    }
}

/// Tells about every build there is, and then about each change, until the cord is pulled or `tell` returns
/// false. Only with `wake` does this start the engine.
pub fn follow(wake: bool, cord: &Tied, mut tell: impl FnMut(News) -> bool) -> Trouble {
    if !wake && !awake() {
        return Trouble::Asleep;
    }
    let socket = data::docker_socket();
    // Nothing tells when the last one there is has been sent, so that's a question of its own. What starts
    // before the next one is asked is part of its answer.
    let mut all = Vec::new();
    let first = grpc::call(&socket, HISTORY, &grpc::flag(3), cord, |m| {
        if let Some(News::Build(b)) = parse_news(m) {
            all.push(b);
        }
        true
    });
    if let Err(e) = first {
        return trouble(e);
    }
    if !tell(News::All(all)) {
        return Trouble::Lost;
    }
    let r = grpc::call(&socket, HISTORY, &[], cord, |m| parse_news(m).is_none_or(&mut tell));
    // It never ends by itself. If the VM has gone to sleep, that's why.
    match r {
        _ if !awake() => Trouble::Asleep,
        Err(e) => trouble(e),
        Ok(()) => Trouble::Lost,
    }
}

fn parse_news(event: &[u8]) -> Option<News> {
    const DELETED: u64 = 2;
    let event = Field::Bytes(event);
    let mut b = Build::parse(field(event, 2).bytes());
    if b.id.is_empty() {
        return None;
    }
    b.folder = noted_folder(&b.id);
    Some(if number(event, 1) == DELETED { News::Gone(b.id) } else { News::Build(b) })
}

/// Whether the VM is on and Docker runs in it, so that a question disturbs nobody.
pub fn awake() -> bool {
    data::overview().is_some_and(|o| !o.asleep && o.docker)
}

#[derive(Clone, Default)]
pub struct Step {
    id: String,
    /// The steps it needs.
    needs: Vec<String>,
    name: String,
    pub cached: bool,
    /// Each time it was worked on.
    spans: Vec<(Time, Option<Time>)>,
    pub error: Option<String>,
    /// How many lines of the output are its own.
    pub lines: usize,
    /// The beginning of a line it hasn't finished yet, and the colours it writes in.
    begun: String,
    ansi: Ansi,
    /// What's being moved, like the layers of an image: how much of how much.
    moved: HashMap<String, (u64, u64)>,
}

impl Step {
    /// The stage and number in front, and what it does: "2/5" and "RUN make".
    pub fn name(&self) -> (&str, String) {
        let (tag, what) = self.name.strip_prefix('[').and_then(|n| n.split_once("] ")).unwrap_or(("", &self.name));
        // An image as it's written in the Dockerfile: without where it comes from, and its long checksum.
        let short = |w: &str| w.split('@').next().filter(|_| w.contains("@sha256:")).unwrap_or(w).replace("docker.io/library/", "").replace("docker.io/", "").replace("docker-image://", "");
        (tag, if what.contains("docker.io/") || what.contains("@sha256:") { what.split(' ').map(short).collect::<Vec<_>>().join(" ") } else { what.to_string() })
    }

    /// BuildKit's own work, like reading the Dockerfile.
    pub fn internal(&self) -> bool {
        self.name.starts_with("[internal]") || self.name.starts_with("[auth]")
    }

    pub fn started(&self) -> Option<Time> {
        self.spans.iter().map(|s| s.0).reduce(f64::min)
    }

    pub fn running(&self) -> bool {
        self.spans.iter().any(|s| s.1.is_none()) && self.error.is_none()
    }

    pub fn ended(&self) -> Option<Time> {
        self.spans.iter().filter_map(|s| s.1).reduce(f64::max).filter(|_| !self.running())
    }

    /// The time it was worked on, without the pauses in between.
    pub fn took(&self) -> f64 {
        let mut spans = self.spans.clone();
        spans.sort_by(|a, b| a.0.total_cmp(&b.0));
        let (mut sum, mut until) = (0., f64::MIN);
        for (from, to) in spans {
            let to = to.unwrap_or_else(now);
            sum += (to - from.max(until)).max(0.);
            until = until.max(to);
        }
        sum
    }

    /// Bytes moved so far, of how many.
    pub fn moved(&self) -> Option<(u64, u64)> {
        let sum = self.moved.values().fold((0, 0), |a, b| (a.0 + b.0, a.1 + b.1));
        (sum.1 > 0).then_some(sum)
    }
}

/// The steps of one build, put together from what BuildKit says about them.
#[derive(Default)]
pub struct Steps {
    /// In the order BuildKit first spoke of them.
    pub list: Vec<Step>,
    /// What they wrote, in the order it was written, and which of them did.
    pub output: Lines,
    writers: Vec<usize>,
    pub warnings: Vec<Warning>,
}

#[derive(Clone, Default, PartialEq, Debug)]
pub struct Warning {
    pub text: String,
    pub url: String,
    pub line: Option<u64>,
}

impl Steps {
    fn index(&mut self, id: String) -> usize {
        self.list.iter().position(|s| s.id == id).unwrap_or_else(|| {
            self.list.push(Step { id, ..Default::default() });
            self.list.len() - 1
        })
    }

    /// Takes a piece of a step's output, which can begin and end anywhere in a line.
    fn write(&mut self, step: usize, piece: &str, nanos: i64, stderr: bool) {
        let whole = std::mem::take(&mut self.list[step].begun) + piece;
        let (done, rest) = whole.rsplit_once('\n').map_or((None, whole.as_str()), |(d, r)| (Some(d), r));
        self.list[step].begun = rest.to_string();
        for raw in done.into_iter().flat_map(|d| d.split('\n')) {
            self.write_line(step, raw, nanos, stderr);
        }
    }

    fn write_line(&mut self, step: usize, raw: &str, nanos: i64, stderr: bool) {
        let (mut text, mut spans) = (String::new(), Vec::new());
        self.list[step].ansi.read(raw, &mut text, &mut spans);
        let level = lines::level(&text);
        self.output.push(&text, &spans, About { nanos, source: step.min(u8::MAX as usize) as u8, stderr, level: level.unwrap_or(Level::Plain), says: level.is_some() });
        self.writers.push(step);
        self.list[step].lines += 1;
        for gone in self.writers.drain(..self.output.trim(KEEP, KEEP_BYTES)) {
            self.list[gone].lines -= 1;
        }
    }

    pub fn add(&mut self, message: &[u8]) {
        for (kind, v) in fields(message) {
            match kind {
                1 => {
                    let at = self.index(field(v, 1).text());
                    let s = &mut self.list[at];
                    let (mut from, mut to) = (None, None);
                    s.needs = fields(v.bytes()).filter(|(n, _)| *n == 2).map(|(_, v)| v.text()).collect();
                    for (n, v) in fields(v.bytes()) {
                        match n {
                            3 => s.name = v.text(),
                            4 => s.cached |= v.number() == 1,
                            5 => from = Some(time(v)),
                            6 => to = Some(time(v)),
                            7 => s.error = Some(v.text()).filter(|e| !e.is_empty()),
                            _ => {}
                        }
                    }
                    if let Some(from) = from {
                        match s.spans.iter_mut().find(|x| x.0 == from) {
                            Some(span) => span.1 = to.or(span.1),
                            None => s.spans.push((from, to)),
                        }
                    }
                }
                2 => {
                    let (id, done) = (field(v, 1).text(), !field(v, 8).bytes().is_empty());
                    let (current, total) = (number(v, 4), number(v, 5));
                    let at = self.index(field(v, 2).text());
                    let s = &mut self.list[at];
                    if total > 0 {
                        s.moved.insert(id, (if done { total } else { current.min(total) }, total));
                    }
                }
                3 => {
                    let at = self.index(field(v, 1).text());
                    let when = field(v, 2);
                    self.write(at, &field(v, 4).text(), (number(when, 1) * 1_000_000_000 + number(when, 2)) as i64, number(v, 3) == 2);
                }
                4 => {
                    let line = field(field(field(v, 7), 1), 1).number();
                    let w = Warning { text: field(v, 3).text(), url: field(v, 5).text(), line: (line > 0).then_some(line) };
                    if !self.warnings.contains(&w) {
                        self.warnings.push(w);
                    }
                }
                _ => {}
            }
        }
        // Whoever has ended doesn't finish its line any more.
        for at in 0..self.list.len() {
            if self.list[at].ended().is_some() && !self.list[at].begun.is_empty() {
                let last = std::mem::take(&mut self.list[at].begun);
                self.write_line(at, &last, 0, false);
            }
        }
    }

    /// In the order they were worked on, each with its place in the list. Then those that are still to come,
    /// each after what it needs.
    pub fn in_order(&self) -> Vec<(usize, &Step)> {
        let named = self.list.iter().enumerate().filter(|(_, s)| !s.name.is_empty());
        let (mut all, mut left): (Vec<_>, Vec<_>) = named.partition(|(_, s)| s.started().is_some());
        all.sort_by(|a, b| a.1.started().unwrap_or(0.).total_cmp(&b.1.started().unwrap_or(0.)));
        while !left.is_empty() {
            let ready = left.iter().position(|(_, s)| s.needs.iter().all(|n| left.iter().all(|(_, l)| l.id != *n))).unwrap_or(0);
            all.push(left.remove(ready));
        }
        all
    }

    /// How many are done, of those that are known so far.
    pub fn progress(&self) -> (usize, usize) {
        let named = self.list.iter().filter(|s| !s.name.is_empty());
        (named.clone().filter(|s| s.ended().is_some() || s.cached).count(), named.count())
    }

    /// What one of them wrote.
    pub fn output_of(&self, step: usize) -> impl Iterator<Item = &str> {
        self.writers.iter().enumerate().filter(move |(_, w)| **w == step).map(|(i, _)| self.output.line(i).text)
    }

    /// The output from a line on, counted from the very first one.
    pub fn output_from(&self, line: u64) -> Lines {
        let mut out = Lines::default();
        for i in line.saturating_sub(self.output.dropped) as usize..self.output.len() {
            let l = self.output.line(i);
            out.push(l.text, l.spans, l.about);
        }
        out
    }

    /// The whole output, with the name of each step above what it wrote.
    pub fn text(&self) -> String {
        let mut out = String::new();
        for (i, step) in self.writers.iter().enumerate() {
            if i == 0 || self.writers[i - 1] != *step {
                let (tag, what) = self.list[*step].name();
                out += &format!("{}[{tag}] {what}\n", if i > 0 { "\n" } else { "" });
            }
            out += self.output.line(i).text;
            out.push('\n');
        }
        out
    }
}

/// Follows a build's steps until it ends or the cord is pulled. A finished one is told in full, at once.
pub fn follow_steps(id: &str, cord: &Tied, all: &std::sync::Mutex<Steps>, mut changed: impl FnMut() -> bool) -> Result<(), Trouble> {
    grpc::call(&data::docker_socket(), STATUS, &grpc::text(1, id), cord, |m| {
        all.lock().unwrap().add(m);
        changed()
    })
    .map_err(trouble)
}

/// The place in the Dockerfile where a build failed.
#[derive(Clone, Default, PartialEq, Debug)]
pub struct Place {
    pub file: String,
    pub lines: Vec<String>,
    /// The first and the last line, counted from 1.
    pub from: usize,
    pub to: usize,
}

/// Where and why a build failed. The place isn't known when it isn't about the Dockerfile.
pub fn place(b: &Build, cord: &Tied) -> Option<Place> {
    let mut whole = Vec::new();
    grpc::call(&data::docker_socket(), READ, &grpc::text(1, b.details.as_deref()?), cord, |m| {
        whole.extend_from_slice(field(Field::Bytes(m), 2).bytes());
        true
    })
    .ok()?;
    parse_place(&whole)
}

fn parse_place(status: &[u8]) -> Option<Place> {
    // A list of notes that BuildKit attached, each with its type. The innermost place comes first.
    let source = fields(status).filter(|(n, _)| *n == 3).find(|(_, d)| field(*d, 1).text().contains("errdefs.Source"))?.1;
    let v: Value = serde_json::from_slice(field(source, 2).bytes()).ok()?;
    let line = |v: &Value| v["line"].as_u64().map(|l| l as usize).filter(|l| *l > 0);
    let ranges = v["ranges"].as_array()?;
    let from = ranges.iter().filter_map(|r| line(&r["start"])).min()?;
    let to = ranges.iter().filter_map(|r| line(&r["end"])).max().unwrap_or(from).max(from);
    let text = String::from_utf8_lossy(&unbase64(v["info"]["data"].as_str()?)).into_owned();
    let lines: Vec<String> = text.lines().map(|l| l.replace('\t', "    ")).collect();
    (from <= lines.len()).then(|| Place { file: v["info"]["filename"].as_str().unwrap_or("Dockerfile").to_string(), to: to.min(lines.len()), from, lines })
}

fn unbase64(s: &str) -> Vec<u8> {
    let (mut out, mut bits, mut held) = (Vec::with_capacity(s.len() * 3 / 4), 0u32, 0);
    for c in s.bytes() {
        let v = match c {
            b'A'..=b'Z' => c - b'A',
            b'a'..=b'z' => c - b'a' + 26,
            b'0'..=b'9' => c - b'0' + 52,
            b'+' => 62,
            b'/' => 63,
            _ => continue,
        };
        bits = bits << 6 | v as u32;
        held += 6;
        if held >= 8 {
            held -= 8;
            out.push((bits >> held) as u8);
        }
    }
    out
}

/// What went wrong, in words. BuildKit wraps the reason in everything it was doing at that moment.
pub fn reason(b: &Build) -> Option<String> {
    let (_, message) = b.error.as_ref()?;
    if b.state() == State::Canceled {
        return Some("It was stopped before it finished.".into());
    }
    if let Some((command, rest)) = message.split_once("process \"").and_then(|(_, m)| m.rsplit_once("\" did not complete successfully: ")) {
        let command = command.trim_start_matches("/bin/sh -c ").trim_start_matches("/dev/.buildkit_qemu_emulator ");
        let how = match rest.trim().strip_prefix("exit code: ") {
            Some("137") => "ran out of memory or was killed (exit code 137)".to_string(),
            Some("127") => "wasn't found (exit code 127)".to_string(),
            Some(code) => format!("ended with exit code {code}"),
            None => format!("didn't finish: {}", rest.trim()),
        };
        return Some(format!("“{}” {how}.", shorten(command, 160)));
    }
    if let Some(helper) = message.split_once("exec: \"docker-credential-").and_then(|(_, r)| r.split_once('"')).map(|(h, _)| h).filter(|_| message.contains("not found")) {
        return Some(format!("The docker command couldn't read your saved logins, because docker-credential-{helper} isn't there. Install it, or take “credsStore” out of ~/.docker/config.json."));
    }
    let last = |m: &str| m.rsplit_once("failed to solve: ").map_or(m, |(_, m)| m).trim().to_string();
    let m = last(message);
    if let Some(what) = m.strip_suffix(": not found") {
        return Some(match what.rsplit_once("\": ").or_else(|| what.split_once(": ")) {
            // COPY and ADD: failed to calculate checksum of ref …: "/nope.txt"
            _ if what.contains("failed to calculate checksum") => format!("{} isn't in the folder that's built, or .dockerignore leaves it out.", what.rsplit(": ").next().unwrap_or(what).replace('"', "")),
            _ => format!("{} wasn't found.", shorten(what.rsplit(": ").next().unwrap_or(what), 160)),
        });
    }
    Some(shorten(&m, 400))
}

fn shorten(s: &str, most: usize) -> String {
    let s = s.split_whitespace().collect::<Vec<_>>().join(" ");
    if s.chars().count() <= most {
        return s;
    }
    s.chars().take(most - 1).collect::<String>() + "…"
}

/// Takes a build out of the history. What it made stays.
pub fn forget(id: &str) -> Result<(), String> {
    let cord = grpc::Cord::default();
    let request = [grpc::text(1, id), grpc::flag(3)].concat();
    grpc::call(&data::docker_socket(), FORGET, &request, &cord.tie(), |_| true).map_err(|_| "This build couldn't be deleted from the history. Try again.".to_string())
}

/// What the build cache takes on the VM's disk, and how much of that nothing else needs.
pub fn cache_size() -> Option<(u64, u64)> {
    let v: Value = serde_json::from_slice(&data::docker("GET", "/system/df?type=build-cache").ok()?).ok()?;
    let v = &v["BuildCacheUsage"];
    Some((v["TotalSize"].as_u64()?, v["Reclaimable"].as_u64().unwrap_or(0)))
}

/// Deletes the whole build cache. Returns how much was freed.
pub fn clear_cache() -> Result<u64, String> {
    let v: Value = serde_json::from_slice(&data::docker("POST", "/build/prune?all=1")?).unwrap_or_default();
    Ok(v["SpaceReclaimed"].as_u64().unwrap_or(0))
}

/// "0.4 s", "12 s", "3 min 5 s", "1 h 4 min".
pub fn fmt_time(secs: f64) -> String {
    let s = secs.max(0.);
    if s < 9.95 {
        return format!("{s:.1} s");
    }
    let s = s.round() as u64;
    match s {
        0..=59 => format!("{s} s"),
        60..=3599 if s % 60 == 0 => format!("{} min", s / 60),
        60..=3599 => format!("{} min {} s", s / 60, s % 60),
        _ => format!("{} h {} min", s / 3600, s % 3600 / 60),
    }
}

/// The time something has taken so far, which changes once a second.
pub fn fmt_so_far(secs: f64) -> String {
    if secs < 10. { format!("{} s", secs.max(0.) as u64) } else { fmt_time(secs.floor()) }
}

/// "14:05:09" in local time.
pub fn fmt_clock(t: Time) -> String {
    logs::local_time((t * 1e9) as i128)
}

#[cfg(test)]
mod tests {
    use super::*;

    // As Docker 29.5 sent them: each message with its length in front.
    fn messages(file: &[u8]) -> Vec<&[u8]> {
        let (mut rest, mut out) = (file, Vec::new());
        while let Some((n, m)) = rest.split_at_checked(4) {
            let (m, r) = m.split_at(u32::from_be_bytes(n.try_into().unwrap()) as usize);
            out.push(m);
            rest = r;
        }
        out
    }

    fn history() -> Vec<Build> {
        messages(include_bytes!("testdata/history.bin")).iter().filter_map(|m| parse_news(m)).map(|n| if let News::Build(b) = n { b } else { panic!("{n:?}") }).collect()
    }

    fn steps_of(file: &[u8]) -> Steps {
        let mut s = Steps::default();
        messages(file).iter().for_each(|m| s.add(m));
        s
    }

    #[test]
    fn the_history_as_buildkit_sends_it() {
        let all = history();
        assert_eq!(all.iter().map(|b| (b.name(), b.state(), b.steps, b.cached)).collect::<Vec<_>>(), [
            // Its note is only on the Mac that built it.
            (all[0].name(), State::Done, 17, 0),
            ("uia-one".to_string(), State::Done, 10, 1),
            ("uia-two".to_string(), State::Failed, 6, 1),
            ("uia-one".to_string(), State::Done, 10, 4),
        ]);
        let two = &all[2];
        assert_eq!((fmt_time(two.took()), two.file(), two.started as u64), ("0.2 s".to_string(), "Dockerfile", 1798366656));
        assert_eq!(reason(two).unwrap(), "“echo about to fail; exit 7” ended with exit code 7.");
        assert!(two.details.as_ref().unwrap().starts_with("sha256:") && reason(&all[0]).is_none());
    }

    #[test]
    fn steps_of_a_finished_build() {
        let s = steps_of(include_bytes!("testdata/steps.bin"));
        let names: Vec<_> = s.in_order().iter().map(|(_, s)| s.name()).collect();
        assert_eq!(names[0], ("internal", "load build definition from Dockerfile".to_string()));
        assert!(names.contains(&("base 1/3", "FROM alpine:3.23".into())) && names.contains(&("base 3/3", "RUN for i in 1 2 3; do echo \"line $i\"; sleep 0.3; done".into())), "{names:?}");
        assert_eq!(names.last(), Some(&("", "exporting to image".into())));
        let step = |what: &str| s.in_order().into_iter().find(|(_, s)| s.name().1.starts_with(what)).unwrap();
        let (at, lines) = step("RUN for i");
        assert_eq!(s.output_of(at).collect::<Vec<_>>(), ["line 1", "line 2", "line 3"]);
        assert!(lines.took() > 0.9 && lines.took() < 1.1 && !lines.running() && !lines.cached);
        assert_eq!(s.progress(), (10, 10));
        assert!(step("FROM alpine").1.cached && step("load build").1.internal());
    }

    #[test]
    fn a_failed_build_says_where() {
        let s = steps_of(include_bytes!("testdata/steps-failed.bin"));
        let bad: Vec<_> = s.in_order().into_iter().filter(|(_, s)| s.error.is_some()).collect();
        assert_eq!((bad.len(), bad[0].1.name(), s.output_of(bad[0].0).next()), (1, ("3/3", "RUN echo about to fail; exit 7".to_string()), Some("about to fail")));
        let p = parse_place(include_bytes!("testdata/error.bin")).unwrap();
        assert_eq!((p.file.as_str(), p.from, p.to, p.lines.len(), p.lines[2].as_str()), ("Dockerfile", 3, 3, 3, "RUN echo about to fail; exit 7"));
        assert!(parse_place(b"").is_none() && parse_place(&[0x1a, 0xff]).is_none());
    }

    #[test]
    fn output_comes_in_pieces() {
        let ended = Step { spans: vec![(1., Some(2.))], ..Default::default() };
        let mut s = Steps { list: vec![Step::default(), ended], ..Default::default() };
        for piece in ["one\ntw", "o\n", "\n", "10%\r50%\r", "100%\r\n\x1b[31mlast"] {
            s.write(0, piece, 5, false);
            // Another step writes at the same time.
            s.write(1, ".", 0, true);
        }
        assert_eq!((s.output_of(0).collect::<Vec<_>>(), s.output_of(1).count()), (vec!["one", "two", "", "100%"], 0));
        // The end of a step is the end of its last line. The other one isn't done yet.
        s.add(&[]);
        assert_eq!((s.output_of(1).collect::<Vec<_>>(), s.output_of(0).count()), (vec!["....."], 4));
        s.write(0, "\n", 0, false);
        assert_eq!((s.output.line(5).text, s.output.line(5).spans.len(), s.output.line(0).about.nanos), ("last", 1, 5));
        assert_eq!((s.output_from(4).len(), s.output_from(4).line(0).about.source, s.output_from(9).len()), (2, 1, 0));
        for i in 0..KEEP + 2000 {
            s.write(0, &format!("{i}\n"), 0, false);
        }
        assert!(s.output.len() <= KEEP + 1000 && s.output.dropped > 0 && s.writers.len() == s.output.len());
        assert_eq!((s.output_of(0).last(), s.list[1].lines, s.list[0].lines), (Some(format!("{}", KEEP + 1999).as_str()), 0, s.output.len()));
        assert_eq!(s.output_from(s.output.dropped + s.output.len() as u64 - 1).line(0).text, format!("{}", KEEP + 1999));
    }

    #[test]
    fn what_is_still_to_come_is_in_the_order_it_will_run() {
        let step = |id: &str, needs: &[&str], from: Option<f64>| Step { id: id.into(), name: id.into(), needs: needs.iter().map(|n| n.to_string()).collect(), spans: from.map(|f| (f, None)).into_iter().collect(), ..Default::default() };
        let s = Steps { list: vec![step("export", &["copy", "run"], None), step("run", &["copy"], None), step("copy", &["from", "make"], None), step("make", &["from"], Some(2.)), step("from", &[], Some(1.))], ..Default::default() };
        assert_eq!(s.in_order().iter().map(|(at, s)| (*at, s.id.as_str())).collect::<Vec<_>>(), [(4, "from"), (3, "make"), (2, "copy"), (1, "run"), (0, "export")]);
        // Two that need each other can't happen, but mustn't hang the window.
        let s = Steps { list: vec![step("a", &["b"], None), step("b", &["a"], None)], ..Default::default() };
        assert_eq!(s.in_order().len(), 2);
    }

    #[test]
    fn a_step_can_be_worked_on_more_than_once() {
        let s = Step { spans: vec![(5., Some(7.)), (1., Some(2.)), (1.5, Some(3.))], ..Default::default() };
        assert_eq!((s.took(), s.started(), s.ended()), (4., Some(1.), Some(7.)));
        let s = Step { spans: vec![(1., Some(2.)), (now(), None)], ..Default::default() };
        assert!(s.running() && s.ended().is_none());
    }

    #[test]
    fn reasons_in_words() {
        let why = |m: &str| reason(&Build { error: Some((2, m.into())), ..Default::default() }).unwrap();
        assert_eq!(why("process \"/bin/sh -c make all\" did not complete successfully: exit code: 137"), "“make all” ran out of memory or was killed (exit code 137).");
        assert_eq!(why("failed to solve: failed to compute cache key: failed to calculate checksum of ref abc::def: \"/nope.txt\": not found"), "/nope.txt isn't in the folder that's built, or .dockerignore leaves it out.");
        assert_eq!(why("alpine:nope: failed to resolve source metadata for docker.io/library/alpine:nope: docker.io/library/alpine:nope: not found"), "docker.io/library/alpine:nope wasn't found.");
        assert!(why("error getting credentials - err: exec: \"docker-credential-osxkeychain\": executable file not found in $PATH, out: ``").starts_with("The docker command couldn't read your saved logins, because docker-credential-osxkeychain isn't there."));
        assert_eq!(why("dockerfile parse error on line 3: unknown instruction: RUNN (did you mean RUN?)"), "dockerfile parse error on line 3: unknown instruction: RUNN (did you mean RUN?)");
        assert_eq!(reason(&Build { error: Some((CANCELED, "context canceled".into())), ..Default::default() }).unwrap(), "It was stopped before it finished.");
    }

    #[test]
    fn names_people_use() {
        assert_eq!(["docker.io/library/web:latest", "docker.io/me/api:1.2", "ghcr.io/me/x:latest", " a:b "].map(short_image), ["web", "me/api:1.2", "ghcr.io/me/x", "a:b"]);
        let mut b = Build { folder: Some("/Users/me/shop/".into()), ..Default::default() };
        assert_eq!(b.name(), "shop");
        b.asked.insert("target".into(), "dev".into());
        assert_eq!(b.name(), "shop (dev)");
        b.images = vec!["shop-api".into()];
        assert_eq!(b.name(), "shop-api");
        b.asked.insert("build-arg:B".into(), "2".into());
        b.asked.insert("build-arg:A".into(), "1".into());
        assert_eq!(b.args(), [("A", "1"), ("B", "2")]);
        assert_eq!([0.04, 9.96, 60., 185., 3840.].map(fmt_time), ["0.0 s", "10 s", "1 min", "3 min 5 s", "1 h 4 min"]);
    }
}
