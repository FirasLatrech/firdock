// What the Mac needs to know about the VM, pushed when it changes instead of polled for.
//
// Listing containers is expensive: for each one dockerd reads its image's manifests from containerd
// again. So Docker is asked once per real change, and only about the containers that changed.
use crate::{docker_wanted, machines, DOCKER_SOCK};
use serde_json::{json, Value};
use std::collections::{BTreeSet, HashMap, HashSet};
use std::sync::{LazyLock, Mutex};
use std::time::Duration;
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
use tokio::net::UnixStream;
use tokio::sync::watch;
use tokio_vsock::VsockStream;

// Only events that change what we show or forward. Health checks raise three `exec` events each.
const EVENTS: &str = r#"{"type":["container","network","image","volume"],"event":["create","start","die","destroy","pause","unpause","rename","update","health_status","connect","disconnect","pull","load","import","tag","untag","delete","prune"]}"#;
// A safety net, in case an event is ever lost.
const FULL_REFRESH: Duration = Duration::from_secs(600);
const RETRY: Duration = Duration::from_secs(1);
// Nothing announces a new listening port inside a machine, so running machines are scanned.
const MACHINE_SCAN: Duration = Duration::from_secs(2);
const MAX_IDS: usize = 32;
// Where containerd (image/containerd.toml) keeps each container's first process.
const TASKS: &str = "/run/docker/containerd/daemon/io.containerd.runtime.v2.task/moby";

#[derive(Default)]
struct Docker {
    /// Running containers by ID, as Docker's list describes them.
    containers: HashMap<String, Value>,
    /// The Mac folders each of them sees.
    mac: HashMap<String, BTreeSet<String>>,
    /// Counters the Mac compares to know what to ask for again.
    changes: u64,
    images: u64,
    volumes: u64,
    networks: u64,
    direct: crate::ports::Direct,
}

static DOCKER: LazyLock<Mutex<Docker>> = LazyLock::new(Default::default);
static CHANGED: LazyLock<watch::Sender<u64>> = LazyLock::new(|| watch::Sender::new(0));

/// Wakes everyone who is following the state.
pub fn changed() {
    CHANGED.send_modify(|n| *n += 1);
}

// Parses the HTTP/1.0 response body, which the Docker API ends with EOF.
pub async fn docker_get(path: &str) -> Option<Value> {
    let mut s = UnixStream::connect(DOCKER_SOCK).await.ok()?;
    s.write_all(format!("GET {path} HTTP/1.0\r\nHost: docker\r\n\r\n").as_bytes()).await.ok()?;
    let mut buf = Vec::new();
    s.read_to_end(&mut buf).await.ok()?;
    let at = buf.windows(4).position(|w| w == b"\r\n\r\n")?;
    serde_json::from_slice(&buf[at + 4..]).ok()
}

fn query(json: &str) -> String {
    json.bytes().map(|b| if b.is_ascii_alphanumeric() { (b as char).to_string() } else { format!("%{b:02X}") }).collect()
}

#[derive(Default)]
struct Change {
    everything: bool,
    ids: HashSet<String>,
    images: bool,
    volumes: bool,
    networks: bool,
}

impl Change {
    fn all() -> Change {
        Change { everything: true, images: true, volumes: true, networks: true, ..Default::default() }
    }

    fn add(&mut self, line: &str) {
        let Ok(e) = serde_json::from_str::<Value>(line) else { return };
        let actor = &e["Actor"];
        let id = match e["Type"].as_str() {
            Some("container") => {
                if e["Action"] == "destroy" {
                    crate::door::gone(actor["ID"].as_str().unwrap_or(""));
                }
                actor["ID"].as_str()
            }
            // Without a container, the network itself has come or gone.
            Some("network") => {
                let id = actor["Attributes"]["container"].as_str();
                self.networks |= id.is_none();
                id
            }
            Some("image") => {
                self.images = true;
                None
            }
            Some("volume") => {
                self.volumes = true;
                None
            }
            _ => None,
        };
        self.ids.extend(id.map(String::from));
    }
}

// Newest first, like Docker's own list.
fn sorted(d: &Docker) -> Vec<&Value> {
    let mut v: Vec<&Value> = d.containers.values().collect();
    v.sort_by_key(|c| (std::cmp::Reverse(c["Created"].as_i64()), c["Id"].as_str()));
    v
}

/// A container's first process.
pub fn init_pid(id: &str) -> Option<String> {
    Some(std::fs::read_to_string(format!("{TASKS}/{id}/init.pid")).ok()?.trim().to_string())
}

// The Mac folders a container sees, as the kernel mounted them. What Docker was asked to mount doesn't tell:
// a volume can lead to a Mac folder too, and mounting `/` brings all of them along.
fn mac_folders(id: &str) -> BTreeSet<String> {
    let mounts = init_pid(id).and_then(|pid| std::fs::read_to_string(format!("/proc/{pid}/mountinfo")).ok());
    // It may see any of them. If it has just stopped, the next event says so.
    mounts.map_or(BTreeSet::from(["/".to_string()]), |m| shared_folders(&m))
}

fn shared_folders(mountinfo: &str) -> BTreeSet<String> {
    let root = |l: &str| {
        let (mount, kind) = l.split_once(" - ")?;
        kind.starts_with("virtiofs mac ").then(|| unescape(mount.split(' ').nth(3).unwrap_or("/")))
    };
    mountinfo.lines().filter_map(root).collect()
}

// The kernel writes a space as \040.
fn unescape(s: &str) -> String {
    let (mut out, b, mut i) = (Vec::new(), s.as_bytes(), 0);
    while i < b.len() {
        let code = (b[i] == b'\\').then(|| s.get(i + 1..i + 4).and_then(|o| u8::from_str_radix(o, 8).ok())).flatten();
        out.push(code.unwrap_or(b[i]));
        i += if code.is_some() { 4 } else { 1 };
    }
    String::from_utf8_lossy(&out).into_owned()
}

async fn apply(c: &Change) -> bool {
    let everything = c.everything || c.ids.len() > MAX_IDS;
    let mut fresh = None;
    if everything || !c.ids.is_empty() {
        let path = if everything {
            "/containers/json".to_string()
        } else {
            format!("/containers/json?filters={}", query(&json!({"id": c.ids}).to_string()))
        };
        let Some(Value::Array(list)) = docker_get(&path).await else { return false };
        fresh = Some(list);
    }
    let mut d = DOCKER.lock().unwrap();
    if let Some(list) = fresh {
        if everything {
            d.containers.clear();
            d.mac.clear();
        }
        // A container that Docker no longer lists has stopped.
        for id in &c.ids {
            d.containers.remove(id);
            d.mac.remove(id);
        }
        for c in list {
            if let Some(id) = c["Id"].as_str().map(String::from) {
                d.mac.insert(id.clone(), mac_folders(&id));
                d.containers.insert(id, c);
            }
        }
        d.changes += 1;
    }
    d.images += u64::from(c.images);
    d.volumes += u64::from(c.volumes);
    d.networks += u64::from(c.networks);
    true
}

async fn subscribe() -> Option<BufReader<UnixStream>> {
    let mut s = crate::connect_docker().await?;
    s.write_all(format!("GET /events?filters={} HTTP/1.0\r\nHost: docker\r\n\r\n", query(EVENTS)).as_bytes()).await.ok()?;
    let mut r = BufReader::new(s);
    let mut line = String::new();
    r.read_line(&mut line).await.ok()?;
    if line.split(' ').nth(1) != Some("200") {
        return None;
    }
    while line.trim_end() != "" {
        line.clear();
        if r.read_line(&mut line).await.ok()? == 0 {
            return None;
        }
    }
    Some(r)
}

// Waits for an event, then takes every other one that has already arrived with it.
async fn next(events: &mut BufReader<UnixStream>) -> Option<Change> {
    let mut c = Change::default();
    let mut line = String::new();
    loop {
        line.clear();
        if events.read_line(&mut line).await.ok()? == 0 {
            return None;
        }
        c.add(&line);
        if !events.buffer().contains(&b'\n') {
            return Some(c);
        }
    }
}

/// Follows Docker once someone has started it, and passes on the running containers when they change.
pub async fn watch_docker(on_change: impl Fn(&[Value])) {
    crate::docker_started().await;
    loop {
        // Subscribing before the full list means a change in between can't be missed.
        if let Some(mut events) = subscribe().await {
            crate::door::forget();
            let mut change = Change::all();
            while apply(&change).await {
                let containers: Vec<Value> = sorted(&DOCKER.lock().unwrap()).into_iter().cloned().collect();
                on_change(&containers);
                // The way in must be open before the Mac hears about the port.
                let direct = crate::ports::publish(&containers).await;
                DOCKER.lock().unwrap().direct = direct;
                changed();
                change = match tokio::time::timeout(FULL_REFRESH, next(&mut events)).await {
                    Ok(Some(c)) => c,
                    Ok(None) => break,
                    Err(_) => Change { everything: true, ..Default::default() },
                };
            }
        }
        tokio::time::sleep(RETRY).await;
    }
}

/// The container address behind a port published on the VM.
pub fn published(proto: &str, port: u16) -> Option<std::net::SocketAddr> {
    let d = DOCKER.lock().unwrap();
    d.containers.values().find_map(|c| {
        let private = c["Ports"].as_array()?.iter().find(|p| p["Type"] == proto && p["PublicPort"] == port)?["PrivatePort"].as_u64()?;
        let ip = c["NetworkSettings"]["Networks"].as_object()?.values().find_map(|n| n["IPAddress"].as_str()?.parse().ok())?;
        Some(std::net::SocketAddr::new(ip, private as u16))
    })
}

/// Running containers and the network mode of each, with a number that moves whenever they change.
pub fn running() -> (u64, Vec<(String, String)>) {
    let d = DOCKER.lock().unwrap();
    let mode = |c: &Value| c["HostConfig"]["NetworkMode"].as_str().unwrap_or("").to_string();
    (d.changes, d.containers.iter().map(|(id, c)| (id.clone(), mode(c))).collect())
}

fn snapshot() -> String {
    let d = DOCKER.lock().unwrap();
    let containers: Vec<Value> = sorted(&d).iter().map(|c| json!({"Ports": c["Ports"]})).collect();
    // A Linux machine sees them all.
    let mac: BTreeSet<&str> = d.mac.values().flatten().map(String::as_str).chain(machines::any_running().then_some("/")).collect();
    json!({
        "docker": docker_wanted(),
        "containers": containers,
        "mac": mac,
        "changes": d.changes,
        "images": d.images,
        "volumes": d.volumes,
        "networks": d.networks,
        "direct": d.direct,
        "machines": machines::list(),
        "ports": machines::ports(),
    })
    .to_string()
}

/// Sends the state to the Mac now, and again each time it changes, as one JSON line.
pub async fn push(mut s: VsockStream) {
    let mut changes = CHANGED.subscribe();
    let mut last = String::new();
    loop {
        changes.borrow_and_update();
        let now = snapshot();
        if now != last {
            if s.write_all(format!("{now}\n").as_bytes()).await.is_err() {
                return;
            }
            last = now;
        }
        let scan = async {
            match machines::any_running() {
                true => tokio::time::sleep(MACHINE_SCAN).await,
                false => std::future::pending().await,
            }
        };
        tokio::select! {
            _ = changes.changed() => {}
            _ = scan => {}
            // The Mac never writes here, so this only ends when it hangs up.
            _ = s.read_u8() => return,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn mac_folders_are_what_the_kernel_mounted() {
        let mountinfo = "123 90 0:51 / / rw,relatime master:9 - overlay overlay rw,lowerdir=/x\n\
            132 123 0:32 /Users/me/app /srv rw,relatime - virtiofs mac rw\n\
            133 123 0:32 /Users/me/a\\040b\\134c /v rw,relatime master:15 - virtiofs mac rw\n\
            134 123 0:33 / /mnt/rosetta rw,relatime - virtiofs rosetta rw\n\
            135 123 254:16 /docker/volumes/x/_data /data rw - ext4 /dev/vdb rw\n";
        assert_eq!(shared_folders(mountinfo), BTreeSet::from(["/Users/me/app".to_string(), "/Users/me/a b\\c".to_string()]));
        assert_eq!(unescape("/caf\u{e9}\\040\\0"), "/caf\u{e9} \\0");
        assert_eq!(mac_folders("no such container"), BTreeSet::from(["/".to_string()]), "unknown means any of them");
    }

    #[test]
    fn events_name_what_changed() {
        let mut c = Change::default();
        c.add(r#"{"Type":"container","Action":"start","Actor":{"ID":"abc","Attributes":{"name":"web"}}}"#);
        c.add(r#"{"Type":"network","Action":"connect","Actor":{"ID":"net1","Attributes":{"container":"def"}}}"#);
        c.add(r#"{"Type":"network","Action":"create","Actor":{"ID":"net2","Attributes":{}}}"#);
        assert_eq!(c.ids, HashSet::from(["abc".to_string(), "def".to_string()]));
        assert!(!c.images && !c.volumes && !c.everything && c.networks);
        let mut joined = Change::default();
        joined.add(r#"{"Type":"network","Action":"connect","Actor":{"ID":"net1","Attributes":{"container":"def"}}}"#);
        assert!(!joined.networks, "the list of networks is the same");
        c.add(r#"{"Type":"image","Action":"pull","Actor":{"ID":"alpine:3.23"}}"#);
        c.add(r#"{"Type":"volume","Action":"create","Actor":{"ID":"v"}}"#);
        c.add("not json");
        assert!(c.images && c.volumes);
        assert_eq!(c.ids.len(), 2);
    }

    #[test]
    fn filters_are_safe_in_a_url() {
        assert_eq!(query(r#"{"id":["a1"]}"#), "%7B%22id%22%3A%5B%22a1%22%5D%7D");
        assert!(serde_json::from_str::<Value>(EVENTS).is_ok());
    }
}
