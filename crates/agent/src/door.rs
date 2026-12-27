// Every connection to Docker goes through here, which is where its answers wait for the disk (late.rs).
//
// `docker run --rm` needn't. Docker deletes such a container when it ends, and also when it finds one after a
// power cut, so nothing is lost if it never got to the disk, unless it writes to something that stays. And who
// waits for its removal is told when its process has ended (image/moby, patch 06). Taking down its network and
// removing it takes some 20 ms more, and only requests that could notice wait for it.
//
// Whatever isn't a plain request like the docker command sends them takes the usual way.

use crate::{k8s, late};
use serde_json::Value;
use std::collections::HashMap;
use std::future::Future;
use std::io::Result;
use std::sync::{Arc, LazyLock, Mutex};
use std::time::{Duration, Instant};
use tokio::sync::Notify;

const MAX_HEAD: usize = 64 * 1024;
const MAX_CREATE: usize = 1024 * 1024;
const MAX_BRIEF: usize = 4096;
// If a removal takes longer, something is wrong with it. Nobody waits for that.
const REMOVAL: Duration = Duration::from_secs(2);

/// A container that is deleted when it ends.
struct Brief {
    name: String,
    keeps: bool,
    claims: bool,
    ended: Option<Instant>,
}

static BRIEF: LazyLock<Mutex<HashMap<String, Brief>>> = LazyLock::new(Default::default);
static GONE: Notify = Notify::const_new();

/// Docker has removed this container.
pub fn gone(id: &str) {
    if BRIEF.lock().unwrap().remove(id).is_some() {
        GONE.notify_waiters();
    }
}

/// Removals may have gone unheard.
pub fn forget() {
    BRIEF.lock().unwrap().clear();
    GONE.notify_waiters();
}

async fn until_removed() {
    // Others may end in the meantime, all the time.
    let asked = Instant::now();
    loop {
        let removed = GONE.notified();
        tokio::pin!(removed);
        removed.as_mut().enable();
        let left = {
            let mut brief = BRIEF.lock().unwrap();
            brief.retain(|_, c| c.ended.is_none_or(|t| t.elapsed() < REMOVAL));
            brief.values().filter_map(|c| c.ended).filter(|t| *t <= asked).map(|t| REMOVAL.saturating_sub(t.elapsed())).max()
        };
        let Some(left) = left else { return };
        let _ = tokio::time::timeout(left, removed).await;
    }
}

#[derive(Default, PartialEq)]
enum Reading {
    #[default]
    Head,
    Body(usize),
    /// No more requests, or none that can be told apart.
    Stream,
}

/// One connection: what was asked last, and what that means for the answer.
#[derive(Default)]
struct Talk {
    reading: Reading,
    buf: Vec<u8>,
    asked: bool,
    at_once: bool,
    create: Option<String>,
    login: bool,
    keeps: bool,
    claims: bool,
    ends: Option<String>,
    /// Output, a log or files, which confirm nothing once they've begun.
    stream: bool,
    /// The request may take over the connection. The answer tells whether it has.
    offered: bool,
}

fn find(data: &[u8], what: &[u8]) -> Option<usize> {
    data.windows(what.len()).position(|w| w == what)
}

fn is_id(s: &str) -> bool {
    s.len() == 64 && s.bytes().all(|b| b.is_ascii_hexdigit())
}

/// Whether a container can write to something that is still there when it's gone. What it writes to Mac
/// folders is on the Mac.
fn keeps(create: &Value) -> bool {
    let h = &create["HostConfig"];
    let stays = |path: &str| {
        let mac = ["/Users", "/Volumes", "/private", "/tmp", "/var/folders"].iter().any(|r| path.strip_prefix(r).is_some_and(|p| p.is_empty() || p.starts_with('/')));
        let sock = ["/var/run/docker.sock", "/run/docker.sock", crate::mac::SSH_SOCK].contains(&path);
        !(mac || sock) || path.split('/').any(|p| p == "..")
    };
    let any = |v: &Value, f: &dyn Fn(&Value) -> bool| match v {
        Value::Null => false,
        Value::Array(a) => a.iter().any(f),
        _ => true,
    };
    any(&h["Binds"], &|b| b.as_str().and_then(|b| b.split(':').next()).is_none_or(stays))
        || any(&h["VolumesFrom"], &|_| true)
        || any(&h["Mounts"], &|m| {
            let source = m["Source"].as_str().unwrap_or("");
            match m["Type"].as_str() {
                Some("bind") => stays(source),
                Some("volume") => !source.is_empty(),
                Some("tmpfs" | "image") => false,
                _ => true,
            }
        })
}

/// Whether a container has something that others could want, or see, right after its process has ended: a published
/// port, an address or a name of its own in a network, or other processes, which aren't stopped along with it.
fn claims(create: &Value) -> bool {
    let h = &create["HostConfig"];
    let some = |v: &Value| match v {
        Value::Null => false,
        Value::Bool(b) => *b,
        Value::String(s) => !s.is_empty(),
        Value::Array(a) => !a.is_empty(),
        Value::Object(o) => !o.is_empty(),
        _ => true,
    };
    let mut networks = create["NetworkingConfig"]["EndpointsConfig"].as_object().into_iter().flat_map(|e| e.values());
    ["PortBindings", "PublishAllPorts", "PidMode"].iter().any(|k| some(&h[k])) || networks.any(|n| some(&n["IPAMConfig"]) || some(&n["Aliases"]))
}

impl Talk {
    fn give_up(&mut self) {
        *self = Talk { reading: Reading::Stream, ..Default::default() };
    }

    /// Takes what the client sends. Returns what goes on to Docker, and whether that has to wait until
    /// containers that have ended are removed.
    fn ask(&mut self, data: Vec<u8>) -> (Vec<u8>, bool) {
        match self.reading {
            Reading::Stream => (data, false),
            Reading::Body(left) => {
                self.body(&data, left);
                (data, false)
            }
            Reading::Head => {
                self.buf.extend(data);
                let Some(end) = find(&self.buf, b"\r\n\r\n") else {
                    if self.buf.len() <= MAX_HEAD {
                        return (Vec::new(), false);
                    }
                    let all = std::mem::take(&mut self.buf);
                    self.give_up();
                    return (all, true);
                };
                let mut all = std::mem::take(&mut self.buf);
                let hold = self.head(&mut all, end + 4);
                (all, hold)
            }
        }
    }

    fn body(&mut self, data: &[u8], left: usize) {
        if data.len() > left {
            // More than one request at once: answers can't be told apart any more.
            return self.give_up();
        }
        if self.create.is_some() || self.login {
            self.buf.extend(data);
        }
        self.reading = Reading::Body(left - data.len());
        if left > data.len() {
            return;
        }
        self.reading = Reading::Head;
        let body = std::mem::take(&mut self.buf);
        if std::mem::take(&mut self.login) {
            crate::mac::before_login(&body);
        }
        if self.create.is_some() {
            let v: Value = serde_json::from_slice(&body).unwrap_or_default();
            if v["HostConfig"]["AutoRemove"] == true {
                self.keeps = keeps(&v);
                self.claims = claims(&v);
                self.at_once = !self.keeps;
            } else {
                self.create = None;
            }
        }
    }

    fn head(&mut self, all: &mut Vec<u8>, end: usize) -> bool {
        let unanswered = std::mem::replace(&mut self.asked, true);
        (self.at_once, self.create, self.ends, self.stream, self.offered) = (false, None, None, false, false);
        let Some(head) = std::str::from_utf8(&all[..end]).ok().filter(|_| !unanswered) else {
            self.give_up();
            return true;
        };
        let mut lines = head.split("\r\n");
        let mut words = lines.next().unwrap_or("").split(' ');
        let (method, target) = (words.next().unwrap_or(""), words.next().unwrap_or(""));
        let (mut length, mut upgrade, mut chunked) = (0, false, false);
        for (name, value) in lines.filter_map(|l| l.split_once(':')) {
            match name.to_ascii_lowercase().as_str() {
                "content-length" => length = value.trim().parse().unwrap_or(usize::MAX),
                "transfer-encoding" => chunked = true,
                "upgrade" => upgrade = true,
                _ => {}
            }
        }
        let (path, params) = target.split_once('?').unwrap_or((target, ""));
        let param = |name: &str| params.split('&').find_map(|p| p.strip_prefix(name)?.strip_prefix('=')).unwrap_or("");
        let mut parts: Vec<&str> = path.split('/').skip(1).collect();
        if parts.first().is_some_and(|v| v.strip_prefix('v').is_some_and(|v| v.starts_with(|c: char| c.is_ascii_digit()))) {
            parts.remove(0);
        }
        let raw = matches!((method, &parts[..]), ("POST", ["containers", _, "attach"] | ["exec", _, "start"]));
        self.stream = raw || matches!((method, &parts[..]), ("GET", ["containers", _, "logs" | "stats" | "archive" | "export"] | ["images", .., "get"]));
        // For these two Docker needs no `Upgrade`.
        upgrade |= raw;
        let mut brief = BRIEF.lock().unwrap();
        let mut hold = true;
        let mut early = None;
        match parts[..] {
            ["_ping"] | ["version"] => (self.at_once, hold) = (true, false),
            ["containers", "create"] if method == "POST" => {
                let name = param("name");
                hold = !name.is_empty() && brief.values().any(|c| c.ended.is_some() && c.name == name);
                if length <= MAX_CREATE {
                    self.create = Some(name.to_string());
                }
            }
            ["containers", which, ref what @ ..] => {
                let id = if brief.contains_key(which) { Some(which.to_string()) } else { brief.iter().find(|(_, c)| !c.name.is_empty() && c.name == which).map(|(id, _)| id.clone()) };
                match id {
                    // From now on it's one like any other.
                    Some(id) if matches!(what, ["rename" | "update"]) => drop(brief.remove(&id)),
                    Some(id) => {
                        let c = &brief[&id];
                        self.at_once = !c.keeps;
                        hold = c.ended.is_some();
                        if *what == ["wait"] && param("condition") == "removed" {
                            // What it wrote to something that stays goes to the disk with Docker's last steps.
                            early = Some(if c.keeps || c.claims { "condition=next-exit" } else { "condition=firdock-ended" });
                            self.ends = Some(id);
                        }
                    }
                    None => hold = !is_id(which),
                }
            }
            ["images", ..] => hold = method == "DELETE" || parts == ["images", "prune"],
            ["auth"] => (self.login, hold) = (length <= MAX_CREATE, false),
            ["build" | "session" | "grpc" | "events" | "exec" | "distribution", ..] => hold = false,
            _ => {}
        }
        hold &= brief.values().any(|c| c.ended.is_some());
        drop(brief);
        let line = &head[..head.find("\r\n").unwrap_or(0)];
        let changed = match parts[..] {
            _ if early.is_some() => early.map(|condition| line.replace("condition=removed", condition)),
            ["containers", what @ ("json" | "prune")] => k8s::without_pods(target, what).map(|t| line.replacen(target, &t, 1)),
            _ => None,
        };
        let (old, mut end) = (line.len(), end);
        if let Some(line) = changed {
            end = end - old + line.len();
            all.splice(..old, line.into_bytes());
        }
        self.rest(all, end, length, upgrade, chunked, hold)
    }

    fn rest(&mut self, all: &[u8], end: usize, length: usize, upgrade: bool, chunked: bool, hold: bool) -> bool {
        if upgrade && !chunked {
            // What follows belongs to this request.
            self.reading = Reading::Stream;
            self.offered = true;
        } else if chunked {
            self.give_up();
        } else {
            self.body(&all[end..], length);
        }
        hold
    }

    /// Takes what Docker sends. Returns whether that may go on before everything is on disk.
    fn answer(&mut self, data: &[u8]) -> bool {
        self.asked = false;
        if std::mem::take(&mut self.offered) && !data.starts_with(b"HTTP/1.1 101") && find(data, b"application/vnd.docker.").is_none() {
            // Refused, or done already. What comes next is a request like any other.
            self.reading = Reading::Head;
            self.stream = false;
        }
        if let Some(name) = &self.create {
            self.buf.extend(data);
            let id = find(&self.buf, b"\"Id\":\"").and_then(|at| std::str::from_utf8(self.buf.get(at + 6..at + 70)?).ok()).filter(|id| is_id(id));
            if let Some(id) = id {
                let mut brief = BRIEF.lock().unwrap();
                if brief.len() >= MAX_BRIEF {
                    brief.clear();
                }
                brief.insert(id.to_string(), Brief { name: name.clone(), keeps: self.keeps, claims: self.claims, ended: None });
            }
            // Refused, or not like Docker answers.
            if id.is_some() || !self.buf.starts_with(b"HTTP/1.1 201") || self.buf.len() > MAX_HEAD {
                self.create = None;
                self.buf.clear();
            }
        }
        if let Some(id) = self.ends.take_if(|_| find(data, b"\"StatusCode\"").is_some()) {
            if let Some(c) = BRIEF.lock().unwrap().get_mut(&id) {
                c.ended = Some(Instant::now());
            }
        }
        let at_once = self.at_once;
        self.at_once |= self.stream;
        at_once
    }
}

#[derive(Clone, Default)]
pub struct Door(Arc<Mutex<Talk>>);

impl Door {
    /// For what goes to Docker.
    pub fn asked(&self, data: Vec<u8>) -> impl Future<Output = Result<Vec<u8>>> + Send + 'static {
        let (data, hold) = self.0.lock().unwrap().ask(data);
        async move {
            if hold {
                until_removed().await;
            }
            Ok(data)
        }
    }

    /// For what Docker says.
    pub fn answered(&self, data: &[u8]) -> impl Future<Output = Result<()>> + Send + 'static {
        let at_once = self.0.lock().unwrap().answer(data);
        async move { if at_once { Ok(()) } else { late::on_disk().await } }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    const ID: &str = "ac6776c67a799763963e1024d05857ee31a940e116983d6d3837464e08dff91a";

    // They all look at one list of containers, so only one of them may at a time.
    fn alone() -> std::sync::MutexGuard<'static, ()> {
        static ALONE: Mutex<()> = Mutex::new(());
        ALONE.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn post(path: &str, body: &str) -> Vec<u8> {
        format!("POST /v1.47{path} HTTP/1.1\r\nHost: d\r\nContent-Length: {}\r\n\r\n{body}", body.len()).into_bytes()
    }

    fn created(id: &str) -> Vec<u8> {
        format!("HTTP/1.1 201 Created\r\nContent-Length: 88\r\n\r\n{{\"Id\":\"{id}\",\"Warnings\":[]}}\n").into_bytes()
    }

    #[test]
    fn a_brief_container_from_create_to_removal() {
        let _alone = alone();
        let (mut t, mut other) = (Talk::default(), Talk::default());
        let ask = post("/containers/create?name=job", r#"{"Image":"x","HostConfig":{"AutoRemove":true,"Binds":["/Users/me/a:/a"]}}"#);
        assert_eq!(t.ask(ask.clone()), (ask, false));
        assert!(t.answer(&created(ID)), "nothing of it has to be on disk");
        // The same connection goes on with the wait.
        let (sent, hold) = t.ask(post(&format!("/containers/{ID}/wait?condition=removed"), ""));
        assert!(String::from_utf8(sent).unwrap().starts_with(&format!("POST /v1.47/containers/{ID}/wait?condition=firdock-ended HTTP/1.1\r\n")) && !hold);
        assert!(t.answer(b"HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\n"));
        assert!(!other.ask(post("/containers/job/start", "")).1 && other.answer(b"HTTP/1.1 204 No Content\r\n\r\n"));
        assert!(!other.ask(b"GET /v1.47/containers/json?all=1 HTTP/1.1\r\n\r\n".to_vec()).1, "it still runs");
        assert!(!other.answer(b"HTTP/1.1 200 OK\r\n\r\n[]"));
        assert!(t.answer(b"11\r\n{\"StatusCode\":0}\n\r\n0\r\n\r\n"));
        // It has ended, but isn't removed yet.
        assert!(other.ask(b"GET /v1.47/containers/json?all=1 HTTP/1.1\r\n\r\n".to_vec()).1);
        other.answer(b"HTTP/1.1 200 OK\r\n\r\n[]");
        assert!(other.ask(post("/containers/create?name=job", "{}")).1, "its name is still taken");
        other.answer(b"HTTP/1.1 201 Created\r\n\r\n");
        assert!(!other.ask(post("/containers/create?name=job2", "{}")).1);
        other.answer(b"HTTP/1.1 201 Created\r\n\r\n");
        assert!(!other.ask(b"HEAD /_ping HTTP/1.1\r\n\r\n".to_vec()).1 && other.answer(b"HTTP/1.1 200 OK\r\n\r\n"));
        assert!(other.ask(post("/containers/amazing_hertz/start", "")).1, "that could be its name");
        other.answer(b"HTTP/1.1 204 No Content\r\n\r\n");
        gone(ID);
        assert!(!other.ask(b"GET /v1.47/containers/json?all=1 HTTP/1.1\r\n\r\n".to_vec()).1);
    }

    #[test]
    fn whatever_else_takes_the_usual_way() {
        let _alone = alone();
        let disk = |ask: Vec<u8>| {
            let mut t = Talk::default();
            t.ask(ask);
            !t.answer(&created(&"b".repeat(64)))
        };
        assert!(disk(post("/containers/create", r#"{"HostConfig":{"AutoRemove":false}}"#)));
        assert!(disk(post("/containers/create", r#"{"HostConfig":{"AutoRemove":true,"Binds":["named:/n"]}}"#)));
        assert!(disk(post("/containers/create", "not json")));
        // Only the beginning of an output waits.
        let mut t = Talk::default();
        t.ask(b"POST /v1.47/exec/abc/start HTTP/1.1\r\nUpgrade: tcp\r\nContent-Length: 2\r\n\r\n{}".to_vec());
        assert!(!t.answer(b"HTTP/1.1 101 UPGRADED\r\n\r\n") && t.answer(b"hello") && t.answer(b"again"));
        let mut t = Talk::default();
        t.ask(post("/images/create?fromImage=x", ""));
        assert!(!t.answer(b"HTTP/1.1 200 OK\r\n\r\n") && !t.answer(b"{\"status\":\"Downloaded\"}"));
        assert!(disk(b"POST /containers/create HTTP/1.1\r\nTransfer-Encoding: chunked\r\n\r\n".to_vec()));
        // Two requests at once.
        let mut two = post("/containers/create", r#"{"HostConfig":{"AutoRemove":true}}"#);
        two.extend(b"GET /_ping HTTP/1.1\r\n\r\n");
        assert!(disk(two));
        let mut t = Talk::default();
        t.ask(post("/volumes/create", "{}"));
        t.ask(b"HEAD /_ping HTTP/1.1\r\n\r\n".to_vec());
        assert!(!t.answer(b"HTTP/1.1 201 Created\r\n\r\n"), "this answers the first of two");
        gone(&"b".repeat(64));
    }

    #[test]
    fn a_request_that_takes_over_the_connection() {
        let _alone = alone();
        let exec = |head: &str| format!("POST /v1.47/exec/abc/start HTTP/1.1\r\n{head}Content-Length: 2\r\n\r\n{{}}").into_bytes();
        for head in ["Upgrade: tcp\r\n", ""] {
            let mut t = Talk::default();
            t.ask(exec(head));
            // A client may send input before it has seen the answer.
            assert_eq!(t.ask(b"early".to_vec()), (b"early".to_vec(), false));
            assert!(!t.answer(b"HTTP/1.1 200 OK\r\nContent-Type: application/vnd.docker.raw-stream\r\n\r\n"));
            assert_eq!(t.ask(b"no line end".to_vec()), (b"no line end".to_vec(), false), "input goes on at once");
            assert!(t.answer(b"output"));
            // Refused, or nothing to stream: the connection is used for the next request.
            for refused in ["HTTP/1.1 409 Conflict\r\nContent-Length: 2\r\n\r\n{}", "HTTP/1.1 200 OK\r\nContent-Length: 0\r\n\r\n"] {
                let mut t = Talk::default();
                t.ask(exec(head));
                assert!(!t.answer(refused.as_bytes()));
                t.ask(post("/volumes/create", "{}"));
                assert!(!t.answer(b"HTTP/1.1 201 Created\r\n\r\n") && !t.answer(b"{}"), "this has to be on disk");
                t.ask(post("/containers/create", r#"{"HostConfig":{"AutoRemove":true}}"#));
                assert!(t.answer(&created(&"d".repeat(64))));
            }
        }
        gone(&"d".repeat(64));
    }

    #[test]
    fn requests_can_come_in_pieces() {
        let _alone = alone();
        let whole = post("/containers/create", r#"{"HostConfig":{"AutoRemove":true}}"#);
        let id = "c".repeat(64);
        for cut in 1..whole.len() {
            let mut t = Talk::default();
            let mut sent = t.ask(whole[..cut].to_vec()).0;
            sent.extend(t.ask(whole[cut..].to_vec()).0);
            assert_eq!(sent, whole);
            let answer = created(&id);
            let half = cut.min(answer.len() - 1);
            t.answer(&answer[..half]);
            assert!(t.answer(&answer[half..]) && t.create.is_none());
        }
        gone(&id);
    }

    #[test]
    fn what_others_could_want_is_given_back_first() {
        let _alone = alone();
        let c = |v: Value| claims(&v);
        let usual = json!({"HostConfig": {"PortBindings": {}, "PublishAllPorts": false, "PidMode": ""}, "NetworkingConfig": {"EndpointsConfig": {"default": {"IPAMConfig": null, "Aliases": null}}}});
        assert!(!c(json!({})) && !c(usual));
        assert!(c(json!({"HostConfig": {"PortBindings": {"80/tcp": [{"HostPort": "8080"}]}}})) && c(json!({"HostConfig": {"PublishAllPorts": true}})));
        assert!(c(json!({"HostConfig": {"PidMode": "host"}})));
        assert!(c(json!({"NetworkingConfig": {"EndpointsConfig": {"n": {"IPAMConfig": {"IPv4Address": "10.0.0.5"}}}}})));
        assert!(c(json!({"NetworkingConfig": {"EndpointsConfig": {"n": {"Aliases": ["db"]}}}})));
        // It's told that it can go when it has stopped, not when its process has ended.
        let id = "d".repeat(64);
        let mut t = Talk::default();
        t.ask(post("/containers/create", r#"{"HostConfig":{"AutoRemove":true,"PublishAllPorts":true}}"#));
        t.answer(&created(&id));
        let (sent, _) = t.ask(post(&format!("/containers/{id}/wait?condition=removed"), ""));
        assert!(String::from_utf8(sent).unwrap().contains("condition=next-exit HTTP/1.1"));
        gone(&id);
    }

    #[tokio::test]
    async fn nobody_waits_for_what_ends_later() {
        let _alone = alone();
        let (first, later) = ("e".repeat(64), "f".repeat(64));
        let ended = |id: &str| BRIEF.lock().unwrap().insert(id.to_string(), Brief { name: String::new(), keeps: false, claims: false, ended: Some(Instant::now()) });
        ended(&first);
        let wait = tokio::spawn(until_removed());
        tokio::time::sleep(Duration::from_millis(20)).await;
        ended(&later);
        gone(&first);
        assert!(tokio::time::timeout(Duration::from_millis(500), wait).await.is_ok());
        gone(&later);
    }

    #[test]
    fn what_stays_is_kept() {
        let _alone = alone();
        let k = |h: Value| keeps(&json!({"HostConfig": h}));
        assert!(!k(json!({})) && !k(json!({"Binds": null, "Mounts": [], "VolumesFrom": null})));
        assert!(!k(json!({"Binds": ["/Users/me:/w:ro", "/tmp/x:/x", "/var/run/docker.sock:/var/run/docker.sock", "/run/host-services/ssh-auth.sock:/agent"]})));
        assert!(k(json!({"Binds": ["data:/w"]})) && k(json!({"Binds": ["/data/x:/w"]})) && k(json!({"Binds": ["/Users/../data:/w"]})) && k(json!({"Binds": ["/Usersx:/w"]})));
        assert!(!k(json!({"Mounts": [{"Type": "bind", "Source": "/Users/me"}, {"Type": "tmpfs"}, {"Type": "volume"}]})));
        assert!(k(json!({"Mounts": [{"Type": "volume", "Source": "data"}]})) && k(json!({"Mounts": [{"Type": "cluster"}]})));
        assert!(k(json!({"VolumesFrom": ["other"]})) && k(json!({"Binds": "odd"})));
    }
}
