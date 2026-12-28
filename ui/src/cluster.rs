//! The Kubernetes cluster in the VM, as `firdock k8s` and `firdock kubectl` tell it: whether there is one, its pods and
//! services, and what happened to a pod. Everything here blocks: call it off the UI thread.
use crate::channel;
use crate::data;
use serde_json::Value;
use std::collections::BTreeMap;
use std::io::{BufRead, BufReader, Read};
use std::process::{Child, Command, Stdio};
use std::sync::{Arc, Mutex};
use std::time::Duration;

/// Between two watches of the same thing.
const AGAIN: Duration = Duration::from_secs(1);

/// What the daemon knows without asking the VM, so looking never wakes it.
#[derive(Clone, Default, PartialEq, Debug)]
pub struct Known {
    /// It has been started, and not stopped since. While nothing runs in it, the VM may be asleep all the same.
    pub on: bool,
    /// There is one, started or not.
    pub made: bool,
    /// The ports that lead to it from the Mac, and to which address in it.
    pub ports: Vec<(String, u16, String)>,
    /// Moves when a container starts or ends, those of pods too.
    pub mark: (u64, u64),
}

/// Where `firdock k8s start` keeps the keys.
fn folder() -> String {
    channel::home() + "/k8s"
}

pub fn look() -> Known {
    let state = data::ask("state").unwrap_or_default();
    Known { made: std::path::Path::new(&folder()).join("kubeconfig").exists(), ..Known::read(&state) }
}

impl Known {
    fn read(state: &Value) -> Known {
        let ports = state["k8s"]["ports"].as_array().into_iter().flatten();
        let port = |p: &Value| Some((text(&p["proto"]), u16::try_from(p["port"].as_u64()?).ok()?, text(&p["to"])));
        Known { on: state["k8s"].is_object(), made: false, ports: ports.filter_map(port).collect(), mark: (number(&state["boot"]), number(&state["changes"])) }
    }
}

fn text(v: &Value) -> String {
    v.as_str().unwrap_or("").to_string()
}

fn number(v: &Value) -> u64 {
    v.as_u64().unwrap_or(0)
}

fn list(v: &Value) -> impl Iterator<Item = &Value> {
    v.as_array().into_iter().flatten()
}

/// Seconds since 1970.
fn time(v: &Value) -> Option<u64> {
    Some((crate::logs::parse_rfc3339(v.as_str()?)? / 1_000_000_000) as u64)
}

/// How something is doing, for its colour.
#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Health {
    Good,
    /// On its way, up or down.
    Busy,
    Bad,
    Over,
}

/// How something is doing, in a few words, and more about it if it isn't well.
#[derive(Clone, PartialEq, Debug)]
pub struct Condition {
    pub health: Health,
    pub says: String,
    pub why: Option<String>,
}

#[derive(Clone, PartialEq, Debug)]
pub struct Part {
    pub name: String,
    pub image: String,
    /// The container Docker runs for it, or ran last.
    pub id: Option<String>,
    pub running: bool,
    /// It prepares something before the others start.
    pub first: bool,
    pub condition: Condition,
    pub restarts: u64,
}

#[derive(Clone, PartialEq, Debug)]
pub struct Pod {
    pub space: String,
    pub name: String,
    pub uid: String,
    pub condition: Condition,
    pub restarts: u64,
    pub created: Option<u64>,
    pub ip: String,
    /// What made it and makes a new one if it's gone: "deployment web".
    pub owner: Option<String>,
    pub labels: BTreeMap<String, String>,
    pub parts: Vec<Part>,
}

#[derive(Clone, PartialEq, Debug)]
pub struct Port {
    pub proto: String,
    pub port: u16,
    /// Where it answers on the Mac's localhost, if it does.
    pub here: Option<u16>,
}

#[derive(Clone, PartialEq, Debug)]
pub struct Service {
    pub space: String,
    pub name: String,
    pub kind: String,
    pub ip: String,
    pub ports: Vec<Port>,
    pub selector: BTreeMap<String, String>,
    /// The name outside that it stands for.
    pub outside: Option<String>,
}

/// Something that happened to a pod.
#[derive(Clone, PartialEq, Debug)]
pub struct Event {
    pub warning: bool,
    pub says: String,
    pub times: u64,
    pub last: Option<u64>,
}

/// What Kubernetes calls a state, in plain words. None for what isn't known here.
fn words(reason: &str) -> Option<(Health, &'static str)> {
    use Health::*;
    Some(match reason {
        "Running" => (Good, "Running"),
        "NotReady" => (Busy, "Running, not ready yet"),
        "Pending" | "ContainerCreating" | "PodInitializing" => (Busy, "Starting"),
        "Terminating" => (Busy, "Stopping"),
        "Completed" | "Succeeded" => (Over, "Finished"),
        "ErrImagePull" | "ImagePullBackOff" | "RegistryUnavailable" => (Bad, "Can't get its image"),
        "InvalidImageName" => (Bad, "Its image's name isn't valid"),
        "ErrImageNeverPull" => (Bad, "Its image isn't here"),
        "CrashLoopBackOff" => (Bad, "Keeps crashing"),
        "Error" | "Failed" => (Bad, "Failed"),
        "OOMKilled" => (Bad, "Ran out of memory"),
        "Evicted" => (Bad, "Ended to free memory or disk"),
        "CreateContainerConfigError" => (Bad, "Something it needs is missing"),
        "CreateContainerError" | "RunContainerError" | "StartError" | "ContainerCannotRun" => (Bad, "Can't be started"),
        "Unschedulable" => (Bad, "No room to run it"),
        _ => return None,
    })
}

fn condition(reason: &str, why: Option<String>) -> Condition {
    let (health, says) = words(reason).map_or((Health::Bad, reason.to_string()), |(h, w)| (h, w.to_string()));
    Condition { health, says, why: why.filter(|w| !w.is_empty()) }
}

/// A message of Kubernetes, in plain words where they're known.
pub fn explain(message: &str) -> String {
    let has = |s: &str| message.contains(s);
    let named = |s: &str| message.split_once(s).and_then(|(_, rest)| rest.split('"').nth(1)).map(String::from);
    if has("Insufficient memory") {
        "It asks for more memory than the VM has left.".into()
    } else if has("Insufficient cpu") {
        "It asks for more processor cores than the VM has left.".into()
    } else if has("didn't match Pod's node affinity") || has("untolerated taint") {
        "Its rules for where it may run don't fit this cluster, which has one node.".into()
    } else if has("unbound immediate PersistentVolumeClaims") || has("persistentvolumeclaim") && has("not found") {
        "The volume it asks for isn't there.".into()
    } else if let Some(name) = named("configmap ").filter(|_| has("not found")) {
        format!("There's no ConfigMap named {name}.")
    } else if let Some(name) = named("secret ").filter(|_| has("not found")) {
        format!("There's no Secret named {name}.")
    } else if has("Too Many Requests") {
        "The registry takes no more requests for a while. Kubernetes goes on trying.".into()
    } else if has("manifest unknown") || has("not found") && (has("manifest for ") || has("failed to resolve reference")) {
        "There's no image with this name and tag.".into()
    } else if has("probe failed") {
        let which = message.split(' ').next().unwrap_or("").to_lowercase();
        format!("Its {which} check fails: {}", message.split_once("probe failed: ").map_or(message, |m| m.1).trim())
    } else {
        crate::explain::explain(message).short
    }
}

/// Why a container ended, unless it did what it should.
fn ending(ended: &Value) -> Option<String> {
    let code = ended["exitCode"].as_i64()?;
    Some(match (ended["reason"].as_str(), code) {
        (Some("OOMKilled"), _) => "It needed more memory than it may use, so Linux ended it.".into(),
        (_, 0) => return None,
        (_, 127) => "Its command isn't in the image (exit code 127).".into(),
        (_, 126) => "Its command isn't a program that can run (exit code 126).".into(),
        (_, c) => format!("The program ended with exit code {c}. Its log may say why."),
    })
}

/// How one container is, with Kubernetes's own word for it.
fn part_reason(status: &Value) -> (String, Option<String>) {
    let (waiting, ended) = (&status["state"]["waiting"], &status["state"]["terminated"]);
    if let Some(reason) = waiting["reason"].as_str() {
        let last = ending(&status["lastState"]["terminated"]).filter(|_| reason == "CrashLoopBackOff");
        return (reason.into(), last.or_else(|| waiting["message"].as_str().map(explain)));
    }
    if ended.is_object() {
        let reason = ended["reason"].as_str().unwrap_or(if number(&ended["exitCode"]) == 0 { "Completed" } else { "Error" });
        return (reason.into(), ending(ended));
    }
    if status["state"]["running"].is_object() {
        return (if status["ready"] == true { "Running" } else { "NotReady" }.into(), None);
    }
    ("Pending".into(), None)
}

fn parts(pod: &Value) -> Vec<Part> {
    let of = |specs: &'static str, statuses: &'static str, first: bool| {
        list(&pod["spec"][specs]).map(move |c| {
            let name = text(&c["name"]);
            let status = list(&pod["status"][statuses]).find(|s| s["name"] == *name).cloned().unwrap_or_default();
            let (reason, why) = part_reason(&status);
            // What runs beside the others all the time says it's ready like them.
            let reason = if first && reason == "NotReady" { "Running".into() } else { reason };
            Part {
                image: text(&c["image"]),
                id: status["containerID"].as_str().and_then(|id| id.strip_prefix("docker://")).map(String::from),
                running: status["state"]["running"].is_object(),
                first,
                condition: condition(&reason, why),
                restarts: number(&status["restartCount"]),
                name,
            }
        })
    };
    of("initContainers", "initContainerStatuses", true).chain(of("containers", "containerStatuses", false)).collect()
}

/// How a pod is as a whole: what's worst about it.
fn whole(pod: &Value, parts: &[Part]) -> Condition {
    let status = &pod["status"];
    if !pod["metadata"]["deletionTimestamp"].is_null() {
        return condition("Terminating", None);
    }
    if let Some(p) = parts.iter().find(|p| p.condition.health == Health::Bad) {
        return p.condition.clone();
    }
    let phase = status["phase"].as_str().unwrap_or("Pending");
    if let Some(reason) = status["reason"].as_str() {
        return condition(reason, status["message"].as_str().map(explain));
    }
    if matches!(phase, "Succeeded" | "Failed") {
        return condition(phase, None);
    }
    if let Some(c) = list(&status["conditions"]).find(|c| c["type"] == "PodScheduled" && c["status"] == "False") {
        return condition("Unschedulable", c["message"].as_str().map(explain));
    }
    let (first, rest): (Vec<&Part>, Vec<&Part>) = parts.iter().partition(|p| p.first);
    let ready = list(&pod["status"]["initContainerStatuses"]).filter(|s| s["ready"] == true).count();
    if ready < first.len() && rest.iter().all(|p| !p.running) {
        return Condition { health: Health::Busy, says: format!("Preparing, {ready} of {} done", first.len()), why: None };
    }
    let worst = [Health::Busy, Health::Good].iter().find_map(|h| rest.iter().find(|p| p.condition.health == *h));
    worst.or(rest.first()).map_or_else(|| condition(phase, None), |p| p.condition.clone())
}

/// "deployment web", from what's written in one of its pods.
fn owner(meta: &Value) -> Option<String> {
    let by = list(&meta["ownerReferences"]).find(|o| o["controller"] == true)?;
    let (kind, name) = (by["kind"].as_str()?, by["name"].as_str()?);
    let hash = meta["labels"]["pod-template-hash"].as_str().unwrap_or("");
    Some(match (kind, name.strip_suffix(hash).and_then(|n| n.strip_suffix('-'))) {
        ("ReplicaSet", Some(deployment)) => format!("deployment {deployment}"),
        ("StatefulSet", _) => format!("stateful set {name}"),
        ("DaemonSet", _) => format!("daemon set {name}"),
        _ => format!("{} {name}", kind.to_lowercase()),
    })
}

fn labels(v: &Value) -> BTreeMap<String, String> {
    v.as_object().into_iter().flatten().map(|(k, v)| (k.clone(), text(v))).collect()
}

pub fn pod(v: &Value) -> Option<Pod> {
    let meta = &v["metadata"];
    let parts = parts(v);
    Some(Pod {
        space: meta["namespace"].as_str()?.into(),
        name: meta["name"].as_str()?.into(),
        uid: text(&meta["uid"]),
        condition: whole(v, &parts),
        restarts: parts.iter().map(|p| p.restarts).sum(),
        created: time(&meta["creationTimestamp"]),
        ip: text(&v["status"]["podIP"]),
        owner: owner(meta),
        labels: labels(&meta["labels"]),
        parts,
    })
}

/// None for the two that every cluster has, and that nobody made.
pub fn service(v: &Value) -> Option<Service> {
    let (meta, spec) = (&v["metadata"], &v["spec"]);
    let (space, name) = (meta["namespace"].as_str()?, meta["name"].as_str()?);
    if matches!((space, name), ("default", "kubernetes") | ("kube-system", "kube-dns")) {
        return None;
    }
    let kind = spec["type"].as_str().unwrap_or("ClusterIP");
    let port = |v: &Value| u16::try_from(v.as_u64()?).ok().filter(|p| *p > 0);
    let ports = list(&spec["ports"]).filter_map(|p| {
        let here = match kind {
            "LoadBalancer" => port(&p["port"]),
            "NodePort" => port(&p["nodePort"]),
            _ => None,
        };
        Some(Port { proto: p["protocol"].as_str().unwrap_or("TCP").to_lowercase(), port: port(&p["port"])?, here })
    });
    Some(Service {
        space: space.into(),
        name: name.into(),
        kind: kind.into(),
        ip: spec["clusterIP"].as_str().filter(|ip| *ip != "None").unwrap_or("").into(),
        ports: ports.collect(),
        selector: labels(&spec["selector"]),
        outside: spec["externalName"].as_str().map(String::from),
    })
}

impl Service {
    /// Whether this port on the Mac leads here. Of two services that want the same one, only one gets it.
    pub fn has(&self, p: &Port, ports: &[(String, u16, String)]) -> bool {
        let to = format!("{}:{}", self.ip, p.port);
        p.here.is_some_and(|here| ports.iter().any(|(proto, port, leads)| *proto == p.proto && *port == here && *leads == to))
    }

    /// Whether a pod is one of those behind it.
    pub fn leads_to(&self, pod: &Pod) -> bool {
        pod.space == self.space && !self.selector.is_empty() && self.selector.iter().all(|(k, v)| pod.labels.get(k) == Some(v))
    }

    /// What it's called for programs in the cluster.
    pub fn domain(&self) -> String {
        format!("{}.{}.svc.cluster.local", self.name, self.space)
    }
}

pub fn event(v: &Value) -> Option<Event> {
    let last = ["lastTimestamp", "eventTime"].iter().find_map(|k| time(&v[*k])).or_else(|| time(&v["metadata"]["creationTimestamp"]));
    Some(Event { warning: v["type"] == "Warning", says: happened(v["reason"].as_str()?, v["message"].as_str().unwrap_or("")), times: number(&v["count"]).max(number(&v["series"]["count"])).max(1), last })
}

/// What happened, in a sentence.
fn happened(reason: &str, message: &str) -> String {
    let named = || message.split('"').nth(1).unwrap_or("it").to_string();
    match reason {
        "Scheduled" => "It was given a place to run.".into(),
        "Pulling" => format!("Getting the image {}.", named()),
        "Pulled" if message.contains("already present") => "Its image was here already.".into(),
        "Pulled" => format!("Got the image {}.", named()),
        "Created" => "Its container was made.".into(),
        "Started" => "Its container started.".into(),
        "Killing" => "It was told to stop.".into(),
        "BackOff" if message.contains("restarting failed container") => "It ended soon after its start, so Kubernetes waits a while before the next try.".into(),
        "BackOff" => format!("Waiting a while before the next try to get the image {}.", named()),
        "Failed" if message.starts_with("Error: ") => explain(message.trim_start_matches("Error: ")).replace("ErrImagePull", "Getting its image failed").replace("ImagePullBackOff", "Getting its image failed"),
        _ => explain(message),
    }
}

/// kubectl, following something. It ends when this is dropped.
pub struct Follow(Arc<Mutex<Line>>);

#[derive(Default)]
struct Line {
    over: bool,
    kubectl: Option<Child>,
}

impl Line {
    fn end(&mut self) {
        if let Some(mut k) = self.kubectl.take() {
            let _ = k.kill();
            let _ = k.wait();
        }
    }
}

impl Drop for Follow {
    fn drop(&mut self) {
        let mut line = self.0.lock().unwrap_or_else(|e| e.into_inner());
        line.over = true;
        line.end();
    }
}

fn kubectl(args: &[&str]) -> Command {
    let mut c = Command::new(data::cli());
    c.arg("kubectl").args(args).stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::piped());
    c
}

/// Hands over all objects of a kind, and all of them again whenever one has changed. If that ends by itself, `tell`
/// hears why, and nothing is tried again: that could wake a VM that has just fallen asleep.
pub fn follow<T: Clone + PartialEq + Send + 'static>(path: &str, read: fn(&Value) -> Option<T>, tell: impl Fn(Result<Vec<T>, String>) -> bool + Send + 'static) -> Follow {
    let join = if path.contains('?') { '&' } else { '?' };
    let path = format!("{path}{join}watch=1&allowWatchBookmarks=true&sendInitialEvents=true&resourceVersionMatch=NotOlderThan");
    let line = Arc::new(Mutex::new(Line::default()));
    let follow = Follow(line.clone());
    // A test of the window mustn't reach whatever `firdock` this Mac has.
    if cfg!(test) {
        return follow;
    }
    std::thread::spawn(move || loop {
        let mut kubectl = match kubectl(&["get", "--raw", &path]).spawn() {
            Ok(k) => k,
            Err(e) => {
                tell(Err(e.to_string()));
                return;
            }
        };
        let (out, err) = (kubectl.stdout.take(), kubectl.stderr.take());
        {
            let mut line = line.lock().unwrap_or_else(|e| e.into_inner());
            line.kubectl = Some(kubectl);
            if line.over {
                return line.end();
            }
        }
        let complete = out.is_some_and(|o| watch(BufReader::new(o), read, &tell));
        let mut said = String::new();
        let _ = err.map(|mut e| e.read_to_string(&mut said));
        let mut line = line.lock().unwrap_or_else(|e| e.into_inner());
        let well = line.kubectl.take().and_then(|mut k| k.wait().ok()).is_some_and(|s| s.success());
        if line.over {
            return;
        }
        drop(line);
        // Every hour or so Kubernetes ends a watch, and expects a new one.
        if !(well && complete) {
            tell(Err(said.trim().trim_start_matches("firdock: ").to_string()));
            return;
        }
        std::thread::sleep(AGAIN);
    });
    follow
}

/// Reads one watch to its end. Returns whether it got as far as knowing everything.
fn watch<T: Clone + PartialEq>(mut from: impl BufRead + Buffered, read: fn(&Value) -> Option<T>, tell: &impl Fn(Result<Vec<T>, String>) -> bool) -> bool {
    let (mut all, mut complete, mut told, mut line) = (BTreeMap::new(), false, None, String::new());
    while matches!(from.read_line(&mut line), Ok(1..)) {
        if apply(&mut all, &line, read, &mut complete).is_none() {
            break;
        }
        line.clear();
        // What has arrived together is passed on together.
        if complete && !from.more() {
            let now: Vec<T> = all.values().cloned().collect();
            if told.as_ref() != Some(&now) {
                if !tell(Ok(now.clone())) {
                    break;
                }
                told = Some(now);
            }
        }
    }
    complete
}

/// Whether another line has arrived already.
trait Buffered {
    fn more(&self) -> bool;
}

impl<R: Read> Buffered for BufReader<R> {
    fn more(&self) -> bool {
        self.buffer().contains(&b'\n')
    }
}

impl Buffered for &[u8] {
    fn more(&self) -> bool {
        self.contains(&b'\n')
    }
}

/// Takes one line of a watch. What was there before comes first, up to a bookmark. None if it can't go on from there.
fn apply<T>(all: &mut BTreeMap<String, T>, line: &str, read: fn(&Value) -> Option<T>, complete: &mut bool) -> Option<()> {
    let v: Value = serde_json::from_str(line).ok()?;
    let (kind, object) = (v["type"].as_str()?, &v["object"]);
    let key = format!("{}/{}", text(&object["metadata"]["namespace"]), text(&object["metadata"]["name"]));
    match (kind, read(object)) {
        ("ADDED" | "MODIFIED", Some(o)) => drop(all.insert(key, o)),
        ("ADDED" | "MODIFIED" | "DELETED", _) => drop(all.remove(&key)),
        ("BOOKMARK", _) => *complete |= object["metadata"]["annotations"]["k8s.io/initial-events-end"] == "true",
        _ => return None,
    }
    Some(())
}

pub fn events_of(pod: &Pod) -> String {
    format!("/api/v1/namespaces/{}/events?fieldSelector=involvedObject.uid%3D{}", pod.space, pod.uid)
}

/// Runs a command to its end. The error is what it complained about.
fn run(mut c: Command, mut each: impl FnMut(&str)) -> Result<String, String> {
    // A test of the window mustn't reach whatever `firdock` this Mac has.
    if cfg!(test) {
        return Err("not in a test".into());
    }
    let mut child = c.stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::piped()).spawn().map_err(|e| format!("Firdock's command line tool doesn't start: {e}"))?;
    let mut said = String::new();
    for l in child.stderr.take().into_iter().flat_map(|e| BufReader::new(e).lines()).map_while(Result::ok) {
        match l.strip_suffix("...") {
            Some(step) => each(step),
            None => said = said + &l + "\n",
        }
    }
    let mut out = String::new();
    let _ = child.stdout.take().map(|mut o| o.read_to_string(&mut out));
    match child.wait() {
        Ok(s) if s.success() => Ok(out),
        _ => Err(said.trim().trim_start_matches("firdock: ").to_string()),
    }
}

/// `start`, `stop` or `delete`. `each` hears what it's doing.
pub fn change(what: &str, each: impl FnMut(&str)) -> Result<(), String> {
    let mut c = Command::new(data::cli());
    c.args(["k8s", what]);
    run(c, each).map(|_| ())
}

pub fn delete_pod(space: &str, name: &str) -> Result<(), String> {
    run(kubectl(&["delete", "pod", name, "-n", space, "--wait=false"]), |_| {}).map(|_| ())
}

/// The volumes that pods have asked for, which go with the cluster.
pub fn volumes() -> Result<Vec<String>, String> {
    let said = run(kubectl(&["get", "--raw", "/api/v1/persistentvolumeclaims"]), |_| {})?;
    let v: Value = serde_json::from_str(&said).map_err(|e| e.to_string())?;
    Ok(list(&v["items"]).map(|c| text(&c["metadata"]["name"])).collect())
}

fn kubeconfig() -> String {
    channel::user_home() + "/.kube/config"
}

/// Whether the user's own kubectl knows the cluster.
pub fn is_shared() -> bool {
    std::fs::read_to_string(kubeconfig()).is_ok_and(|t| t.contains(&format!("{}/client.crt", folder())))
}

/// Adds the cluster to the user's own kubeconfig, or takes it out again.
pub fn share(on: bool) -> Result<(), String> {
    let mut c = Command::new(data::cli());
    // An app that wasn't started from a terminal has no KUBECONFIG, and one that was shouldn't do something else.
    c.args(["k8s", "kubeconfig", if on { "--merge" } else { "--unmerge" }]).env("HOME", channel::user_home()).env_remove("KUBECONFIG");
    run(c, |_| {}).map(|_| ())
}

/// "just now", "5 min", "3 h", "2 days".
pub fn age(since: u64, now: u64) -> String {
    match now.saturating_sub(since) {
        0..=59 => "just now".into(),
        s @ 60..=5999 => format!("{} min", s / 60),
        s @ 6000..=172_799 => format!("{} h", s / 3600),
        s => format!("{} days", s / 86400),
    }
}

pub fn now() -> u64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_secs())
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    /// A pod with one container in this state.
    fn made(status: Value) -> Pod {
        pod(&json!({
            "metadata": {"name": "web-5d6c-x1", "namespace": "shop", "uid": "u1", "creationTimestamp": "2026-12-28T08:00:00Z", "labels": {"app": "web", "pod-template-hash": "5d6c"},
                "ownerReferences": [{"kind": "ReplicaSet", "name": "web-5d6c", "controller": true}]},
            "spec": {"containers": [{"name": "web", "image": "nginx:alpine"}]},
            "status": {"phase": "Running", "podIP": "10.42.0.7", "containerStatuses": [status]},
        }))
        .unwrap()
    }

    #[test]
    fn a_pod_that_runs() {
        let p = made(json!({"name": "web", "containerID": "docker://abc", "ready": true, "restartCount": 2, "state": {"running": {}}}));
        assert_eq!((p.condition.health, p.condition.says.as_str(), p.restarts, p.created), (Health::Good, "Running", 2, Some(1_798_444_800)));
        assert_eq!((p.owner.as_deref(), p.parts[0].id.as_deref(), p.parts[0].running), (Some("deployment web"), Some("abc"), true));
        let p = made(json!({"name": "web", "ready": false, "state": {"running": {}}}));
        assert_eq!((p.condition.health, p.condition.says.as_str()), (Health::Busy, "Running, not ready yet"));
    }

    #[test]
    fn a_pod_that_does_not_start_says_why() {
        let says = |status: Value| {
            let c = made(status).condition;
            (c.health, c.says, c.why.unwrap_or_default())
        };
        let waits = |reason: &str, message: &str| json!({"name": "web", "restartCount": 0, "state": {"waiting": {"reason": reason, "message": message}}});
        assert_eq!(says(waits("ImagePullBackOff", "Back-off pulling image \"x:9\": ErrImagePull: failed to resolve reference \"x:9\": x:9: not found")), (Health::Bad, "Can't get its image".into(), "There's no image with this name and tag.".into()));
        assert_eq!(says(waits("CreateContainerConfigError", "configmap \"settings\" not found")).2, "There's no ConfigMap named settings.");
        assert_eq!(says(waits("CreateContainerConfigError", "secret \"keys\" not found")).2, "There's no Secret named keys.");
        assert_eq!(says(waits("SomethingNew", "in its own words")), (Health::Bad, "SomethingNew".into(), "In its own words.".into()));
        let mut crash = waits("CrashLoopBackOff", "back-off 10s restarting failed container=web");
        crash["lastState"]["terminated"] = json!({"exitCode": 3, "reason": "Error"});
        assert_eq!(says(crash), (Health::Bad, "Keeps crashing".into(), "The program ended with exit code 3. Its log may say why.".into()));
        let killed = json!({"name": "web", "state": {"terminated": {"exitCode": 137, "reason": "OOMKilled"}}});
        assert_eq!(says(killed).1, "Ran out of memory");
        assert_eq!(says(json!({"name": "web", "state": {"terminated": {"exitCode": 0, "reason": "Completed"}}})), (Health::Over, "Finished".into(), String::new()));
    }

    #[test]
    fn a_pod_as_a_whole() {
        let whole = |spec: Value, status: Value, meta: Value| {
            let mut v = json!({"metadata": {"name": "a", "namespace": "b"}, "spec": spec, "status": status});
            v["metadata"].as_object_mut().unwrap().extend(meta.as_object().unwrap().clone());
            pod(&v).unwrap().condition
        };
        let one = json!({"containers": [{"name": "a", "image": "i"}]});
        let unplaced = json!({"phase": "Pending", "conditions": [{"type": "PodScheduled", "status": "False", "message": "0/1 nodes are available: 1 Insufficient memory. preemption: ..."}]});
        let c = whole(one.clone(), unplaced, json!({}));
        assert_eq!((c.health, c.says.as_str(), c.why.as_deref()), (Health::Bad, "No room to run it", Some("It asks for more memory than the VM has left.")));
        assert_eq!(whole(one.clone(), json!({"phase": "Pending"}), json!({})).says, "Starting");
        assert_eq!(whole(one.clone(), json!({"phase": "Running"}), json!({"deletionTimestamp": "2026-12-28T08:00:00Z"})).says, "Stopping");
        assert_eq!(whole(one.clone(), json!({"phase": "Failed", "reason": "Evicted", "message": "The node was low on resource: memory."}), json!({})).says, "Ended to free memory or disk");
        let first = json!({"initContainers": [{"name": "x"}, {"name": "y"}], "containers": [{"name": "a"}]});
        let status = json!({"phase": "Pending", "initContainerStatuses": [{"name": "x", "ready": true, "state": {"terminated": {"exitCode": 0}}}, {"name": "y", "ready": false, "state": {"running": {}}}], "containerStatuses": [{"name": "a", "state": {"waiting": {"reason": "PodInitializing"}}}]});
        assert_eq!(whole(first, status, json!({})).says, "Preparing, 1 of 2 done");
        // The worst of several counts, wherever it stands.
        let two = json!({"containers": [{"name": "a"}, {"name": "b"}]});
        let status = json!({"phase": "Running", "containerStatuses": [{"name": "a", "ready": true, "state": {"running": {}}}, {"name": "b", "state": {"waiting": {"reason": "CrashLoopBackOff"}}}]});
        assert_eq!(whole(two, status, json!({})).says, "Keeps crashing");
        assert!(pod(&json!({"metadata": {}})).is_none());
    }

    #[test]
    fn services_and_their_ports_on_the_mac() {
        let of = |name: &str, spec: Value| service(&json!({"metadata": {"name": name, "namespace": "default"}, "spec": spec}));
        assert!(of("kubernetes", json!({})).is_none(), "nobody made that one");
        let web = of("web", json!({"type": "LoadBalancer", "clusterIP": "10.43.0.7", "selector": {"app": "web"}, "ports": [{"port": 8080, "nodePort": 30080, "protocol": "TCP"}]})).unwrap();
        let known = Known::read(&json!({"boot": 5, "changes": 7, "k8s": {"ready": true, "ports": [{"proto": "tcp", "port": 8080, "to": "10.43.0.7:8080"}, {"proto": "udp", "port": 30053, "to": "10.43.0.8:53"}]}}));
        assert_eq!((known.on, known.mark, known.ports.len()), (true, (5, 7), 2));
        assert!(web.has(&web.ports[0], &known.ports));
        // Another service had the port first.
        let late = of("late", json!({"type": "LoadBalancer", "clusterIP": "10.43.0.9", "ports": [{"port": 8080}]})).unwrap();
        assert!(!late.has(&late.ports[0], &known.ports));
        let dns = of("dns", json!({"type": "NodePort", "clusterIP": "10.43.0.8", "ports": [{"port": 53, "nodePort": 30053, "protocol": "UDP"}]})).unwrap();
        assert!(dns.has(&dns.ports[0], &known.ports) && dns.ports[0].here == Some(30053));
        let inner = of("inner", json!({"clusterIP": "None", "ports": [{"port": 5432}]})).unwrap();
        assert_eq!((inner.ports[0].here, inner.ip.as_str(), inner.domain().as_str()), (None, "", "inner.default.svc.cluster.local"));
        let mut pod = made(json!({}));
        assert!(!web.leads_to(&pod), "it's in another namespace");
        pod.space = "default".into();
        assert!(web.leads_to(&pod) && !inner.leads_to(&pod));
        assert_eq!(Known::read(&Value::Null), Known::default());
    }

    #[test]
    fn a_watch_tells_everything_once_and_then_each_change() {
        let line = |kind: &str, name: &str, reason: &str| json!({"type": kind, "object": {"metadata": {"name": name, "namespace": "n"}, "reason": reason, "type": "Normal"}}).to_string() + "\n";
        let end = r#"{"type":"BOOKMARK","object":{"metadata":{"annotations":{"k8s.io/initial-events-end":"true"}}}}"#.to_string() + "\n";
        let told = std::cell::RefCell::new(Vec::new());
        let tell = |r: Result<Vec<Event>, String>| {
            told.borrow_mut().push(r.unwrap().len());
            true
        };
        // One byte at a time, so nothing arrives together.
        struct Slow(Vec<u8>);
        impl Read for Slow {
            fn read(&mut self, out: &mut [u8]) -> std::io::Result<usize> {
                if self.0.is_empty() {
                    return Ok(0);
                }
                out[0] = self.0.remove(0);
                Ok(1)
            }
        }
        let all = [line("ADDED", "a", "Started"), line("ADDED", "b", "Created"), end.clone(), line("MODIFIED", "b", "Created"), line("ADDED", "c", "Killing"), line("DELETED", "a", "Started")].concat();
        assert!(watch(BufReader::new(Slow(all.clone().into_bytes())), event, &tell));
        assert_eq!(told.take(), [2, 3, 2], "what changes nothing isn't told");
        assert!(watch(all.as_bytes(), event, &tell));
        assert_eq!(told.take(), [2], "what comes together is told together");
        assert!(!watch(line("ADDED", "a", "Started").as_bytes(), event, &tell) && told.take().is_empty(), "cut off before all was known");
        assert!(watch([end, r#"{"type":"ERROR","object":{"code":410}}"#.into(), line("ADDED", "d", "Started")].concat().as_bytes(), event, &tell));
    }

    #[test]
    fn what_happened_in_words() {
        let says = |reason: &str, message: &str| happened(reason, message);
        assert_eq!(says("Pulling", "Pulling image \"nginx:alpine\""), "Getting the image nginx:alpine.");
        assert_eq!(says("Pulled", "Container image \"x\" already present on machine"), "Its image was here already.");
        assert_eq!(says("BackOff", "Back-off restarting failed container web in pod web"), "It ended soon after its start, so Kubernetes waits a while before the next try.");
        assert_eq!(says("Unhealthy", "Readiness probe failed: HTTP probe failed with statuscode: 500"), "Its readiness check fails: HTTP probe failed with statuscode: 500");
        assert_eq!(says("FailedMount", "MountVolume.SetUp failed for volume \"c\" : configmap \"settings\" not found"), "There's no ConfigMap named settings.");
        assert_eq!([30, 90, 5999, 7200, 200_000].map(|s| age(0, s)), ["just now", "1 min", "99 min", "2 h", "2 days"]);
    }
}
