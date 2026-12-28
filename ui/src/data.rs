//! Talks to Docker and the Firdock agent. Everything here blocks: call it off the UI thread.
use serde_json::{json, Value};
use std::collections::HashSet;
use std::io::{BufRead, BufReader, Read, Write};
use std::os::unix::net::UnixStream;
use std::process::{Command, Stdio};
use std::time::Duration;

const TIMEOUT: Duration = Duration::from_secs(60);

fn home() -> String {
    crate::channel::home()
}

/// The brand logo for an image, from the logos bundled with the app. Nothing leaves the Mac: a known
/// image name decides it, and otherwise the language its base image declares (`GOLANG_VERSION`…).
///
/// The outer None means it isn't known yet, because finding out would wake the VM.
pub fn image_logo(image: &str, asleep: bool) -> Option<Option<&'static str>> {
    let base = image.split('@').next().unwrap_or(image);
    let base = base.rsplit('/').next().unwrap_or(base).split(':').next().unwrap_or(base).to_lowercase();
    let known = crate::logos::IMAGES.iter().find(|(k, _)| {
        base == *k || base.strip_prefix(k).is_some_and(|rest| rest.starts_with(['-', '_']) || rest.starts_with(|c: char| c.is_ascii_digit()))
    });
    if let Some((_, logo)) = known {
        return Some(*logo);
    }
    if asleep {
        return None;
    }
    let image = docker_json(&format!("/images/{image}/json")).unwrap_or_default();
    let env: Vec<&str> = image["Config"]["Env"].as_array().into_iter().flatten().filter_map(|e| e.as_str()?.split('=').next()).collect();
    Some(crate::logos::ENV.iter().find(|(k, _)| env.contains(k)).map(|(_, v)| *v))
}

pub fn docker_socket() -> String {
    home() + "/run/docker.sock"
}

fn control_socket() -> String {
    home() + "/run/control.sock"
}

#[derive(Clone, PartialEq)]
pub struct Container {
    pub id: String,
    pub name: String,
    pub image: String,
    pub image_id: String,
    /// Names of the named volumes it mounts.
    pub volumes: Vec<String>,
    pub state: String,
    pub status: String,
    pub project: Option<String>,
    pub service: Option<String>,
    /// Where its Compose project comes from.
    pub origin: Option<crate::compose::Origin>,
    pub ports: Vec<String>,
    pub domains: Vec<String>,
    pub networks: Vec<crate::networks::Place>,
    /// "host", "none", "container:ID", or the network it was made with.
    pub network_mode: String,
}

impl Container {
    pub fn running(&self) -> bool {
        self.state == "running"
    }
    pub fn label(&self) -> &str {
        self.service.as_deref().unwrap_or(&self.name)
    }
    /// How it ended, when it isn't running: "Exited (3) 2 minutes ago".
    pub fn exit_code(&self) -> Option<i32> {
        self.status.strip_prefix("Exited (")?.split(')').next()?.parse().ok()
    }
    /// What's wrong with it, in a few words, if something is.
    pub fn trouble(&self) -> Option<String> {
        if self.state == "restarting" {
            return Some("Keeps failing and restarting".into());
        }
        if self.running() {
            return self.status.contains("(unhealthy)").then(|| "Fails its health check".into());
        }
        // 0 is fine, and the others are what stopping it leaves behind: Ctrl-C, killed, terminated.
        self.exit_code().filter(|c| ![0, 130, 137, 143].contains(c)).map(|c| format!("Failed with exit code {c}"))
    }
    /// Where a program on the Mac reaches it: by its name if it has an address of its own, else at a port it has here.
    pub fn address(&self, own: bool) -> Option<String> {
        let ports = self.ports.iter().filter_map(|p| p.strip_suffix("/tcp")).map(|p| p.split_once(" → ").map_or((None, p), |(mac, inside)| (Some(mac), inside)));
        // The lowest one is what a database talks to its clients on.
        let (mac, inside) = ports.min_by_key(|(_, inside)| inside.parse::<u16>().unwrap_or(u16::MAX))?;
        if own { Some(format!("{}:{inside}", self.domain())) } else { mac.map(|m| format!("localhost:{m}")) }
    }
    pub fn domain(&self) -> String {
        match (&self.project, &self.service) {
            (Some(p), Some(s)) => format!("{s}.{p}.firdock.local").to_lowercase(),
            _ => format!("{}.firdock.local", self.name).to_lowercase(),
        }
    }
}

#[derive(Clone, PartialEq)]
pub struct Image {
    pub id: String,
    /// The first tag ("postgres:18-alpine"), or a short ID when untagged.
    pub name: String,
    pub tags: Vec<String>,
    pub size: u64,
    /// Unix seconds.
    pub created: u64,
    pub in_use: bool,
}

impl Image {
    pub fn untagged(&self) -> bool {
        self.tags.is_empty()
    }
    /// "postgres" and "18-alpine" from "postgres:18-alpine"; the tag is empty when there is none.
    pub fn repo_tag(&self) -> (String, String) {
        if self.untagged() {
            return (self.name.clone(), String::new());
        }
        // A registry port ("localhost:5000/app") is not a tag.
        match self.name.rsplit_once(':') {
            Some((r, t)) if !t.contains('/') => (r.to_string(), t.to_string()),
            _ => (self.name.clone(), String::new()),
        }
    }
}

#[derive(Clone, PartialEq)]
pub struct Volume {
    pub name: String,
    pub size: Option<u64>,
    pub in_use: bool,
    /// Unix seconds, when Docker reports it.
    pub created: Option<u64>,
    /// The Compose project it was made for.
    pub project: Option<String>,
}

#[derive(Clone, PartialEq)]
pub struct Machine {
    pub name: String,
    pub state: String,
    pub distro: String,
    pub release: String,
    pub arch: String,
    pub ip: String,
}

impl Machine {
    pub fn running(&self) -> bool {
        self.state == "running"
    }
}

/// Whether Docker made up this volume's name, because nobody gave it one.
pub fn is_anonymous(volume: &str) -> bool {
    volume.len() == 64 && volume.bytes().all(|b| b.is_ascii_hexdigit())
}

/// Why a container that isn't running stopped, in a sentence. None when it just ended or was stopped.
pub fn why_ended(id: &str) -> Option<String> {
    let v = docker_json(&format!("/containers/{id}/json"))?;
    let s = &v["State"];
    if s["OOMKilled"] == true {
        return Some("It needed more memory than there was, so Linux ended it.".into());
    }
    if let Some(e) = s["Error"].as_str().filter(|e| !e.is_empty()) {
        return Some(crate::explain::explain(e).short);
    }
    match s["ExitCode"].as_i64()? {
        0 | 130 | 137 | 143 => None,
        126 => Some("Its command isn't a program that can run (exit code 126).".into()),
        127 => Some("Its command isn't in the image (exit code 127).".into()),
        132 | 133 | 134 | 136 | 138 | 139 => Some(format!("The program crashed (exit code {}).", s["ExitCode"])),
        c => Some(format!("The program reported an error (exit code {c}).")),
    }
}

pub fn docker(method: &str, path: &str) -> Result<Vec<u8>, String> {
    docker_send(method, path, "")
}

/// A request with JSON in it.
pub fn docker_send(method: &str, path: &str, body: &str) -> Result<Vec<u8>, String> {
    #[cfg(feature = "drive")]
    crate::drive::ASKED.lock().unwrap().push(format!("{method} {path}"));
    let mut s = UnixStream::connect(docker_socket()).map_err(|_| "Firdock isn't running".to_string())?;
    s.set_read_timeout(Some(TIMEOUT)).ok();
    let kind = if body.is_empty() { "" } else { "Content-Type: application/json\r\n" };
    s.write_all(format!("{method} {path} HTTP/1.0\r\nHost: docker\r\n{kind}Content-Length: {}\r\n\r\n{body}", body.len()).as_bytes()).map_err(|e| e.to_string())?;
    let mut raw = Vec::new();
    s.read_to_end(&mut raw).map_err(|e| e.to_string())?;
    let end = raw.windows(4).position(|w| w == b"\r\n\r\n").ok_or("No reply from Docker")?;
    let code: u32 = String::from_utf8_lossy(&raw[..end]).split(' ').nth(1).and_then(|c| c.parse().ok()).unwrap_or(0);
    let body = raw.split_off(end + 4);
    if code >= 400 {
        let msg = serde_json::from_slice::<Value>(&body).ok().and_then(|v| v["message"].as_str().map(String::from));
        return Err(msg.unwrap_or_else(|| format!("Docker returned an error ({code})")));
    }
    Ok(body)
}

fn docker_json(path: &str) -> Option<Value> {
    serde_json::from_slice(&docker("GET", path).ok()?).ok()
}

// One question to the daemon. None when it isn't running, or is an older version that doesn't know the
// question: after an update the engine stays on the old one until it next restarts.
pub fn ask(question: &str) -> Option<Value> {
    let mut s = UnixStream::connect(control_socket()).ok()?;
    s.set_read_timeout(Some(TIMEOUT)).ok();
    s.write_all(format!("{question}\n").as_bytes()).ok()?;
    let mut reply = Vec::new();
    s.read_to_end(&mut reply).ok()?;
    serde_json::from_slice(&reply).ok()
}

/// What the daemon knows about the VM. The VM tells it about every change, so asking costs nothing and
/// never wakes the VM.
pub struct Overview {
    /// Empty until the VM is up.
    pub ip: String,
    /// The VM is off until something needs it.
    pub asleep: bool,
    /// Docker has been started in it.
    pub docker: bool,
    pub machines: Option<Vec<Machine>>,
    /// The process macOS runs the VM in.
    pub vm_pid: Option<i32>,
    /// Containers have addresses of their own on this Mac, where all of their ports are open.
    pub own_addresses: bool,
}

pub fn overview() -> Option<Overview> {
    let Some(v) = ask("state") else {
        return status().map(|ip| Overview { ip, asleep: false, docker: docker_started(), machines: machines(), vm_pid: find_vm_pid(), own_addresses: false });
    };
    Some(Overview {
        ip: v["ip"].as_str().unwrap_or("").to_string(),
        asleep: v["asleep"] == true,
        docker: v["docker"] == true,
        machines: parse_machines(&v["machines"]),
        vm_pid: v["vm_pid"].as_i64().map(|p| p as i32),
        own_addresses: v["domains"].is_object(),
    })
}

/// Calls `on_change` each time something in the VM changed, until it returns false or the connection ends.
pub fn watch(mut on_change: impl FnMut() -> bool) {
    let Ok(mut s) = UnixStream::connect(control_socket()) else { return };
    let mut known = false;
    if s.write_all(b"watch\n").is_ok() {
        for _ in BufReader::new(s).lines().map_while(Result::ok) {
            known = true;
            if !on_change() {
                return;
            }
        }
    }
    if !known {
        watch_docker(on_change);
    }
}

/// Returns when it's worth trying to reach the daemon again: its folder has changed, which is where it puts
/// its socket, or a minute has passed.
pub fn wait_for_engine() {
    let dir = std::ffi::CString::new(home() + "/run").unwrap_or_default();
    unsafe {
        let (folder, queue) = (libc::open(dir.as_ptr(), libc::O_EVTONLY), libc::kqueue());
        let wanted = libc::kevent { ident: folder as usize, filter: libc::EVFILT_VNODE, flags: libc::EV_ADD | libc::EV_CLEAR, fflags: libc::NOTE_WRITE, data: 0, udata: std::ptr::null_mut() };
        if folder >= 0 && libc::kevent(queue, &wanted, 1, std::ptr::null_mut(), 0, std::ptr::null()) == 0 {
            // It may have come just before that.
            if UnixStream::connect(control_socket()).is_err() {
                let (mut change, minute) = (wanted, libc::timespec { tv_sec: 60, tv_nsec: 0 });
                libc::kevent(queue, std::ptr::null(), 0, &mut change, 1, &minute);
            }
        } else {
            // There is no such folder before the engine's first start.
            std::thread::sleep(Duration::from_secs(5));
        }
        libc::close(folder);
        libc::close(queue);
    }
    // The socket is there a moment before anyone answers.
    std::thread::sleep(Duration::from_millis(500));
}

// For an older daemon. Health checks raise three `exec` events each, so only real changes are asked for.
fn watch_docker(mut on_change: impl FnMut() -> bool) {
    const EVENTS: &str = "%7B%22event%22%3A%5B%22create%22%2C%22start%22%2C%22die%22%2C%22destroy%22%2C%22pause%22%2C%22unpause%22%2C%22rename%22%2C%22health_status%22%2C%22pull%22%2C%22load%22%2C%22import%22%2C%22tag%22%2C%22untag%22%2C%22delete%22%2C%22prune%22%5D%7D";
    let Ok(mut s) = UnixStream::connect(docker_socket()) else { return };
    if s.write_all(format!("GET /events?filters={EVENTS} HTTP/1.0\r\nHost: docker\r\n\r\n").as_bytes()).is_ok() {
        let mut buf = [0u8; 8192];
        while s.read(&mut buf).is_ok_and(|n| n > 0) && on_change() {}
    }
}

/// Everything the window lists.
pub struct Lists {
    pub containers: Vec<Container>,
    pub images: Vec<Image>,
    pub volumes: Vec<Volume>,
    /// None from an engine that doesn't pass them on.
    pub networks: Option<Vec<crate::networks::Network>>,
}

/// The daemon only asks Docker for what changed, and remembers the lists while the VM is off. If nothing
/// is known yet, this starts Docker. Volume sizes make Docker walk every volume, so they're asked for
/// only while that list is on screen.
pub fn lists(volume_sizes: bool) -> Option<Lists> {
    let known = ask("lists").filter(|l| l["containers"].is_array());
    let raw = |kind: &str, path: &str| known.as_ref().map(|k| k[kind].clone()).or_else(|| docker_json(path));
    let (containers, used) = parse_containers(&raw("containers", "/containers/json?all=1")?)?;
    let sizes = volume_sizes.then(|| docker_json(VOLUME_SIZES)).flatten().filter(|v| v["Volumes"].is_array());
    Some(Lists {
        images: parse_images(&raw("images", "/images/json").unwrap_or_default(), &used),
        volumes: parse_volumes(&sizes.or_else(|| raw("volumes", "/volumes")).unwrap_or_default(), &containers),
        networks: known.as_ref().and_then(|k| crate::networks::parse(&k["networks"])),
        containers,
    })
}

/// The containers for the menu, which never starts Docker just to look.
pub fn containers() -> Vec<Container> {
    let raw = ask("containers").or_else(|| docker_started().then(|| docker_json("/containers/json?all=1")).flatten());
    raw.and_then(|r| parse_containers(&r)).map(|c| c.0).unwrap_or_default()
}

pub fn parse_containers(raw: &Value) -> Option<(Vec<Container>, HashSet<String>)> {
    let raw = raw.as_array()?;
    let mut used = HashSet::new();
    let mut out: Vec<Container> = raw
        .iter()
        .filter_map(|c| {
            if let Some(i) = c["ImageID"].as_str() {
                used.insert(i.to_string());
            }
            let labels = &c["Labels"];
            // Only there to reach a volume, for a moment.
            if labels[crate::transfer::HELPER].is_string() {
                return None;
            }
            let label = |k: &str| labels[k].as_str().map(String::from);
            let mut ports: Vec<String> = c["Ports"]
                .as_array()?
                .iter()
                .filter_map(|p| {
                    let private = p["PrivatePort"].as_u64()?;
                    let proto = p["Type"].as_str().unwrap_or("tcp");
                    Some(match p["PublicPort"].as_u64() {
                        Some(public) => format!("{public} → {private}/{proto}"),
                        None => format!("{private}/{proto}"),
                    })
                })
                .collect();
            ports.sort();
            ports.dedup();
            let domains = label("dev.firdock.domains")
                .unwrap_or_default()
                .split([',', '\n'])
                .map(|d| d.split('@').next().unwrap_or("").trim().to_string())
                .filter(|d| !d.is_empty() && !d.contains('*'))
                .collect();
            Some(Container {
                id: c["Id"].as_str()?.to_string(),
                name: c["Names"][0].as_str()?.trim_start_matches('/').to_string(),
                image: c["Image"].as_str().unwrap_or("").to_string(),
                image_id: c["ImageID"].as_str().unwrap_or("").to_string(),
                volumes: c["Mounts"].as_array().into_iter().flatten().filter(|m| m["Type"] == "volume").filter_map(|m| m["Name"].as_str().map(String::from)).collect(),
                state: c["State"].as_str().unwrap_or("").to_string(),
                status: c["Status"].as_str().unwrap_or("").to_string(),
                project: label("com.docker.compose.project"),
                service: label("com.docker.compose.service"),
                origin: crate::compose::Origin::from_labels(labels),
                ports,
                domains,
                networks: crate::networks::places(c),
                network_mode: c["HostConfig"]["NetworkMode"].as_str().unwrap_or("").to_string(),
            })
        })
        .collect();
    // Docker lists newest first. A fixed order stops rows moving under the pointer.
    out.sort_by_key(|c| c.name.to_lowercase());
    Some((out, used))
}

fn parse_images(raw: &Value, used: &HashSet<String>) -> Vec<Image> {
    let mut out: Vec<Image> = raw
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|i| {
            let id = i["Id"].as_str()?.to_string();
            let mut tags: Vec<String> = i["RepoTags"].as_array().into_iter().flatten().filter_map(Value::as_str).filter(|t| *t != "<none>:<none>").map(String::from).collect();
            tags.sort();
            if tags.iter().any(|t| t == crate::transfer::EMPTY_IMAGE) {
                return None;
            }
            Some(Image {
                name: tags.first().cloned().unwrap_or_else(|| id.trim_start_matches("sha256:").chars().take(12).collect()),
                tags,
                created: i["Created"].as_u64().unwrap_or(0),
                size: i["Size"].as_u64().unwrap_or(0),
                in_use: used.contains(&id),
                id,
            })
        })
        .collect();
    out.sort_by_key(|i| i.name.to_lowercase());
    out
}

// Only the volumes: measuring images and the build cache as well takes Docker longer.
const VOLUME_SIZES: &str = "/system/df?type=volume";

fn parse_volumes(raw: &Value, containers: &[Container]) -> Vec<Volume> {
    let mut out: Vec<Volume> = raw["Volumes"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|v| {
            let name = v["Name"].as_str()?.to_string();
            Some(Volume {
                size: v["UsageData"]["Size"].as_i64().filter(|s| *s >= 0).map(|s| s as u64),
                in_use: containers.iter().any(|c| c.volumes.contains(&name)),
                project: v["Labels"]["com.docker.compose.project"].as_str().map(String::from),
                name,
                created: v["CreatedAt"].as_str().and_then(crate::logs::parse_rfc3339).map(|n| (n / 1_000_000_000) as u64),
            })
        })
        .collect();
    out.sort_by_key(|v| v.name.to_lowercase());
    out
}

// The VM's address when Firdock is running, from a daemon that doesn't know `state`.
fn status() -> Option<String> {
    let mut s = UnixStream::connect(control_socket()).ok()?;
    s.set_read_timeout(Some(Duration::from_secs(5))).ok();
    s.write_all(b"status\n").ok()?;
    let mut line = String::new();
    BufReader::new(s).read_line(&mut line).ok()?;
    line.strip_prefix("running ").map(|ip| ip.trim().to_string())
}

/// One request to the VM agent. Progress lines go to `progress` as they arrive.
pub fn agent(req: Value, mut progress: impl FnMut(String)) -> Result<Value, String> {
    let mut s = UnixStream::connect(control_socket()).map_err(|_| "Firdock isn't running".to_string())?;
    s.write_all(b"agent\n").map_err(|e| e.to_string())?;
    let mut r = BufReader::new(s);
    let mut line = String::new();
    r.read_line(&mut line).map_err(|e| e.to_string())?;
    if line.trim() != "ok" {
        return Err("The VM isn't accepting requests".into());
    }
    r.get_mut().write_all(format!("{req}\n").as_bytes()).map_err(|e| e.to_string())?;
    loop {
        line.clear();
        if r.read_line(&mut line).map_err(|e| e.to_string())? == 0 {
            return Err("Connection to the VM was lost".into());
        }
        let v: Value = serde_json::from_str(&line).map_err(|e| e.to_string())?;
        if let Some(p) = v["progress"].as_str() {
            progress(p.to_string());
        } else if let Some(e) = v["error"].as_str() {
            return Err(e.to_string());
        } else {
            return Ok(v["ok"].clone());
        }
    }
}

pub fn machines() -> Option<Vec<Machine>> {
    parse_machines(&agent(json!({"op": "list"}), |_| {}).ok()?)
}

fn parse_machines(list: &Value) -> Option<Vec<Machine>> {
    let s = |m: &Value, k: &str| m[k].as_str().unwrap_or("").to_string();
    Some(
        list.as_array()?
            .iter()
            .map(|m| Machine { name: s(m, "name"), state: s(m, "state"), distro: s(m, "distro"), release: s(m, "release"), arch: s(m, "arch"), ip: s(m, "ip") })
            .collect(),
    )
}

#[derive(Clone, PartialEq)]
pub struct FileEntry {
    pub name: String,
    pub kind: String,
    pub size: u64,
    pub target: Option<String>,
}

pub fn list_files(kind: &str, name: &str, path: &str) -> Result<(Vec<FileEntry>, bool), String> {
    let v = agent(json!({"op": "files", "kind": kind, "name": name, "path": path}), |_| {})?;
    let entries = v["entries"]
        .as_array()
        .into_iter()
        .flatten()
        .map(|e| FileEntry {
            name: e["name"].as_str().unwrap_or("").to_string(),
            kind: e["kind"].as_str().unwrap_or("").to_string(),
            size: e["size"].as_u64().unwrap_or(0),
            target: e["target"].as_str().map(String::from),
        })
        .collect();
    Ok((entries, v["truncated"] == true))
}

/// The start of a text file, or None for a binary one.
pub fn read_file(kind: &str, name: &str, path: &str) -> Result<(Option<String>, u64, bool), String> {
    let v = agent(json!({"op": "read_file", "kind": kind, "name": name, "path": path}), |_| {})?;
    Ok((v["text"].as_str().map(String::from), v["size"].as_u64().unwrap_or(0), v["truncated"] == true))
}

pub fn save_file(kind: &str, name: &str, path: &str) -> Result<String, String> {
    let dest = crate::mac::downloads();
    let v = agent(json!({"op": "save_file", "kind": kind, "name": name, "path": path, "dest": dest}), |_| {})?;
    Ok(v["path"].as_str().unwrap_or("").to_string())
}

#[derive(Clone, PartialEq)]
pub struct ImportSource {
    pub label: &'static str,
    pub from: &'static str,
    pub socket: String,
}

#[derive(Clone, PartialEq)]
pub struct ImportItem {
    pub kind: &'static str,
    pub name: String,
    pub detail: String,
    pub size: u64,
}

pub fn import_sources() -> Vec<ImportSource> {
    let home = crate::channel::user_home();
    [("OrbStack", "orbstack", format!("{home}/.orbstack/run/docker.sock")), ("Docker Desktop", "docker", format!("{home}/.docker/run/docker.sock"))]
        .into_iter()
        .filter(|(_, _, s)| UnixStream::connect(s).is_ok())
        .map(|(label, from, socket)| ImportSource { label, from, socket })
        .collect()
}

fn dechunk(mut body: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(body.len());
    while let Some(eol) = body.windows(2).position(|w| w == b"\r\n") {
        let size = std::str::from_utf8(&body[..eol]).ok().and_then(|h| usize::from_str_radix(h.split(';').next()?.trim(), 16).ok()).unwrap_or(0);
        let start = eol + 2;
        if size == 0 || start + size > body.len() {
            break;
        }
        out.extend_from_slice(&body[start..start + size]);
        body = body.get(start + size + 2..).unwrap_or(&[]);
    }
    out
}

// HTTP/1.1 with an explicit close: OrbStack's socket never closes after an HTTP/1.0 request.
fn source_get(socket: &str, path: &str) -> Result<Value, String> {
    let mut s = UnixStream::connect(socket).map_err(|_| "That engine isn't running".to_string())?;
    s.set_read_timeout(Some(Duration::from_secs(300))).ok();
    s.write_all(format!("GET {path} HTTP/1.1\r\nHost: docker\r\nConnection: close\r\n\r\n").as_bytes()).map_err(|e| e.to_string())?;
    let mut raw = Vec::new();
    s.read_to_end(&mut raw).map_err(|e| e.to_string())?;
    let end = raw.windows(4).position(|w| w == b"\r\n\r\n").ok_or("No reply from that engine")?;
    let head = String::from_utf8_lossy(&raw[..end]).to_lowercase();
    let body = &raw[end + 4..];
    if head.contains("transfer-encoding: chunked") {
        serde_json::from_slice(&dechunk(body)).map_err(|e| e.to_string())
    } else {
        serde_json::from_slice(body).map_err(|e| e.to_string())
    }
}

// What the other engine holds. Reads only, and quick: volume sizes come from `import_sizes`.
pub fn import_inventory(socket: &str) -> Result<Vec<ImportItem>, String> {
    let mut out = Vec::new();
    for c in source_get(socket, "/containers/json?all=1")?.as_array().into_iter().flatten() {
        let name = c["Names"][0].as_str().unwrap_or("").trim_start_matches('/').to_string();
        // Importing a container brings its image and volumes too, which are listed on their own.
        out.push(ImportItem { kind: "Containers", detail: c["Image"].as_str().unwrap_or("").to_string(), size: 0, name });
    }
    for v in source_get(socket, "/volumes")?["Volumes"].as_array().into_iter().flatten() {
        out.push(ImportItem { kind: "Volumes", name: v["Name"].as_str().unwrap_or("").to_string(), detail: String::new(), size: 0 });
    }
    for i in source_get(socket, "/images/json")?.as_array().into_iter().flatten() {
        let Some(tag) = i["RepoTags"].as_array().and_then(|t| t.iter().filter_map(Value::as_str).find(|t| *t != "<none>:<none>")) else { continue };
        out.push(ImportItem { kind: "Images", name: tag.to_string(), detail: String::new(), size: i["Size"].as_u64().unwrap_or(0) });
    }
    out.sort_by_key(|i| i.name.to_lowercase());
    Ok(out)
}

/// Volume sizes, by name. Docker has to walk every volume for this, so it can take a while.
pub fn import_sizes(socket: &str) -> Vec<(String, u64)> {
    let v = source_get(socket, VOLUME_SIZES).ok().filter(|v| v["Volumes"].is_array()).or_else(|| source_get(socket, "/system/df").ok()).unwrap_or_default();
    v["Volumes"].as_array().into_iter().flatten().filter_map(|v| Some((v["Name"].as_str()?.to_string(), v["UsageData"]["Size"].as_u64()?))).collect()
}

/// Free space on the Mac, which is what limits an import: the VM's disk is a sparse file.
pub fn free_disk() -> u64 {
    let Ok(path) = std::ffi::CString::new(home()) else { return 0 };
    unsafe {
        let mut st: libc::statfs = std::mem::zeroed();
        if libc::statfs(path.as_ptr(), &mut st) != 0 {
            return 0;
        }
        st.f_bavail * st.f_bsize as u64
    }
}

/// Runs the import, passing each progress line on. The last line says how it ended.
pub fn run_import(from: &str, names: &[String], start: bool, mut progress: impl FnMut(String)) -> Result<(), String> {
    use std::process::Stdio;
    let mut cmd = Command::new(cli());
    cmd.args(["import", "--from", from, "--json"]);
    for n in names {
        cmd.args(["--only", n]);
    }
    if start {
        cmd.arg("--start");
    }
    let mut child = cmd.stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::piped()).spawn().map_err(|e| e.to_string())?;
    let out = child.stdout.take().ok_or("no output")?;
    let mut error = None;
    for line in BufReader::new(out).lines().map_while(Result::ok) {
        let Ok(v) = serde_json::from_str::<Value>(&line) else { continue };
        if let Some(e) = v["error"].as_str() {
            error = Some(e.to_string());
        } else if let Some(step) = v["step"].as_str() {
            let name = v["name"].as_str().unwrap_or(step);
            if let (Some(c), Some(t)) = (v["current"].as_u64(), v["total"].as_u64()) {
                progress(format!("Importing {name} ({c} of {t})"));
            }
        }
    }
    let status = child.wait().map_err(|e| e.to_string())?;
    match error {
        Some(e) => Err(e),
        None if status.success() => Ok(()),
        None => {
            let mut text = String::new();
            if let Some(mut e) = child.stderr.take() {
                let _ = e.read_to_string(&mut text);
            }
            Err(if text.trim().is_empty() { "The import failed".to_string() } else { text.trim().to_string() })
        }
    }
}

extern "C" {
    // libSystem: the process macOS holds responsible for another, such as an XPC service's client.
    fn responsibility_get_pid_responsible_for_pid(pid: libc::pid_t) -> libc::pid_t;
}

/// This app's daemon, from the pid file it writes at start.
fn daemon_pid() -> Option<i32> {
    std::fs::read_to_string(home() + "/run/daemon.pid").ok()?.trim().parse().ok()
}

/// Whether `pid` is the VM process of this app's daemon. Firdock, Firdock Dev, Docker Desktop and
/// others all run VMs in identically named processes; macOS makes the daemon responsible for its own.
fn is_our_vm(pid: i32) -> bool {
    daemon_pid().is_some_and(|d| unsafe { responsibility_get_pid_responsible_for_pid(pid) } == d) && footprint(pid).is_some()
}

/// The process running this app's VM, whose memory is what Activity Monitor charges to it.
fn find_vm_pid() -> Option<i32> {
    let out = Command::new("/usr/bin/pgrep").args(["-f", "com.apple.Virtualization.VirtualMachine"]).output().ok()?;
    String::from_utf8_lossy(&out.stdout).lines().filter_map(|l| l.trim().parse().ok()).find(|p| is_our_vm(*p))
}

/// The logo of a Linux distribution, by the name machines use ("arch", "rocky", "alma"…).
pub fn distro_logo(distro: &str) -> Option<&'static str> {
    let name = match distro.to_lowercase().as_str() {
        "arch" => "archlinux".to_string(),
        "rocky" => "rockylinux".to_string(),
        "alma" => "almalinux".to_string(),
        other => other.to_string(),
    };
    crate::logos::IMAGES.iter().find(|(k, _)| *k == name).and_then(|(_, l)| *l)
}

/// "18 Nov 2026" in local time.
pub fn fmt_date(secs: u64) -> String {
    const MONTHS: [&str; 12] = ["Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec"];
    let t = secs as libc::time_t;
    let mut tm: libc::tm = unsafe { std::mem::zeroed() };
    if secs == 0 || unsafe { libc::localtime_r(&t, &mut tm) }.is_null() {
        return "Unknown".into();
    }
    format!("{} {} {}", tm.tm_mday, MONTHS[tm.tm_mon.clamp(0, 11) as usize], tm.tm_year + 1900)
}

/// "3 days ago", "just now".
pub fn fmt_ago(secs: u64) -> String {
    let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0);
    let d = now.saturating_sub(secs);
    let (n, unit) = match d {
        0..=59 => return "just now".into(),
        60..=3599 => (d / 60, "minute"),
        3600..=86399 => (d / 3600, "hour"),
        86400..=2591999 => (d / 86400, "day"),
        2592000..=31535999 => (d / 2592000, "month"),
        _ => (d / 31536000, "year"),
    };
    format!("{n} {unit}{} ago", if n == 1 { "" } else { "s" })
}

/// What each running container uses, as `docker stats` counts it (cache excluded): (label, bytes).
pub fn container_memory(ids: &[(String, String)]) -> Vec<(String, u64)> {
    // One question for all of them. An engine from before an update doesn't know it, and asking Docker takes
    // it some 20 ms of work for each container.
    if let Some(all) = ask("usage") {
        return ids.iter().filter_map(|(id, label)| Some((label.clone(), all["containers"][id]["memory"].as_u64()?))).collect();
    }
    std::thread::scope(|scope| {
        let jobs: Vec<_> = ids
            .iter()
            .map(|(id, label)| {
                scope.spawn(move || {
                    let body = docker("GET", &format!("/containers/{id}/stats?stream=false&one-shot=true")).ok()?;
                    let v: Value = serde_json::from_slice(&body).ok()?;
                    let m = &v["memory_stats"];
                    let usage = m["usage"].as_u64()?;
                    let cache = m["stats"]["inactive_file"].as_u64().or(m["stats"]["cache"].as_u64()).unwrap_or(0);
                    Some((label.clone(), usage.saturating_sub(cache)))
                })
            })
            .collect();
        jobs.into_iter().filter_map(|j| j.join().ok().flatten()).collect()
    })
}

/// Memory macOS charges a process, as Activity Monitor shows it.
pub fn footprint(pid: i32) -> Option<u64> {
    rusage(pid).map(|info| info.ri_phys_footprint)
}

/// Everything macOS counts about a process.
pub fn rusage(pid: i32) -> Option<libc::rusage_info_v4> {
    unsafe {
        let mut info: libc::rusage_info_v4 = std::mem::zeroed();
        let ok = libc::proc_pid_rusage(pid, libc::RUSAGE_INFO_V4, (&mut info as *mut libc::rusage_info_v4).cast());
        (ok == 0).then_some(info)
    }
}

/// How long a process has been computing, on all processors together.
pub fn cpu_time(pid: i32) -> Option<Duration> {
    extern "C" {
        // libSystem: how long a tick of the Mac's clock is, as a fraction of nanoseconds.
        fn mach_timebase_info(tick: *mut [u32; 2]) -> i32;
    }
    unsafe {
        let mut info: libc::rusage_info_v4 = std::mem::zeroed();
        let mut tick = [0; 2];
        if libc::proc_pid_rusage(pid, libc::RUSAGE_INFO_V4, (&raw mut info).cast()) != 0 || mach_timebase_info(&mut tick) != 0 {
            return None;
        }
        Some(Duration::from_nanos((info.ri_user_time + info.ri_system_time) * tick[0] as u64 / tick[1].max(1) as u64))
    }
}

pub fn cli() -> String {
    let exe = std::env::current_exe().unwrap_or_default();
    let bundled = exe.with_file_name("firdock-cli");
    if bundled.exists() {
        return bundled.display().to_string();
    }
    "firdock".to_string()
}

pub fn run_cli(args: &[&str]) -> bool {
    // The daemon outlives this app, so it must not inherit any of our pipes.
    Command::new(cli()).args(args).stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null()).status().is_ok_and(|s| s.success())
}

fn quote(s: &str) -> String {
    format!("'{}'", s.replace('\'', "'\\''"))
}

/// Opens Terminal running one command. A `.command` file needs no automation permission.
fn open_terminal(command: &str) {
    use std::os::unix::fs::PermissionsExt;
    let file = std::env::temp_dir().join(format!("firdock-{}.command", std::process::id()));
    if std::fs::write(&file, format!("#!/bin/sh\nrm -f \"$0\"\nexec {command}\n")).is_ok() {
        let _ = std::fs::set_permissions(&file, std::fs::Permissions::from_mode(0o700));
        crate::mac::open(&file.display().to_string());
    }
}

/// Runs a shell inside a container, for the built-in terminal.
pub fn container_shell_argv(id: &str) -> Vec<String> {
    [cli().as_str(), "docker", "exec", "-it", id, "sh", "-c", "command -v bash >/dev/null && exec bash || exec sh"].iter().map(|s| s.to_string()).collect()
}

pub fn machine_shell_argv(name: &str) -> Vec<String> {
    vec![cli(), "shell".into(), name.into()]
}

pub fn container_terminal(id: &str) {
    open_terminal(&format!("{} docker exec -it {} sh -c 'command -v bash >/dev/null && exec bash || exec sh'", quote(&cli()), quote(id)));
}

/// Whether Docker has been started yet. Unlike any Docker request, asking doesn't start it.
fn docker_started() -> bool {
    agent(json!({"op": "docker_state"}), |_| {}).is_ok_and(|v| v == true)
}

pub fn machine_shell(name: &str) {
    open_terminal(&format!("{} shell {}", quote(&cli()), quote(name)));
}

pub fn open_url(url: &str) {
    crate::mac::open(url);
}

/// "12,345".
pub fn fmt_count(n: usize) -> String {
    let digits = n.to_string();
    let first = digits.len() % 3;
    let mut out = digits[..first].to_string();
    for (i, c) in digits[first..].chars().enumerate() {
        if i % 3 == 0 && !out.is_empty() {
            out.push(',');
        }
        out.push(c);
    }
    out
}

/// "120 B", "4 KB", "84 MB", "1.3 GB".
pub fn fmt_bytes(n: u64) -> String {
    if n < 1000 {
        return format!("{n} B");
    }
    if n < 1_000_000 {
        return format!("{:.0} KB", n as f64 / 1000.);
    }
    let mb = n as f64 / 1_000_000.;
    if mb >= 1000. {
        format!("{:.1} GB", mb / 1000.)
    } else {
        format!("{mb:.0} MB")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn volumes_in_use_belong_to_a_container() {
        let raw = json!([{"Id": "1", "Names": ["/db"], "State": "exited", "Ports": [], "Mounts": [{"Type": "volume", "Name": "data"}, {"Type": "bind", "Source": "/x"}], "ImageID": "sha256:a"}]);
        let (containers, used) = parse_containers(&raw).unwrap();
        let volumes = parse_volumes(&json!({"Volumes": [{"Name": "old"}, {"Name": "data", "UsageData": {"Size": 5, "RefCount": 1}}]}), &containers);
        assert_eq!(volumes.iter().map(|v| (v.name.as_str(), v.in_use, v.size)).collect::<Vec<_>>(), [("data", true, Some(5)), ("old", false, None)]);
        assert!(parse_images(&json!([{"Id": "sha256:a", "RepoTags": ["db:1"], "Size": 1}]), &used)[0].in_use);
    }

    #[test]
    fn a_database_is_reached_at_its_lowest_port() {
        let with = |ports: Value| parse_containers(&json!([{"Id": "1", "Names": ["/Db"], "State": "running", "Status": "Up", "Ports": ports}])).unwrap().0.remove(0);
        let mysql = with(json!([{"PrivatePort": 33060, "Type": "tcp"}, {"PrivatePort": 3306, "PublicPort": 13306, "Type": "tcp"}, {"PrivatePort": 53, "Type": "udp"}]));
        assert_eq!((mysql.address(true).as_deref(), mysql.address(false).as_deref()), (Some("db.firdock.local:3306"), Some("localhost:13306")));
        let hidden = with(json!([{"PrivatePort": 6379, "Type": "tcp"}]));
        assert_eq!((hidden.address(true).as_deref(), hidden.address(false)), (Some("db.firdock.local:6379"), None), "nothing leads there");
        assert_eq!(with(json!([])).address(true), None);
    }

    #[test]
    fn counts_and_what_is_wrong() {
        assert_eq!([0, 7, 999, 1000, 12345, 1234567].map(fmt_count), ["0", "7", "999", "1,000", "12,345", "1,234,567"]);
        let c = |state: &str, status: &str| {
            let raw = json!([{"Id": "1", "Names": ["/a"], "State": state, "Status": status, "Ports": []}]);
            parse_containers(&raw).unwrap().0.remove(0)
        };
        assert_eq!(c("exited", "Exited (3) 2 minutes ago").trouble().as_deref(), Some("Failed with exit code 3"));
        assert_eq!(c("exited", "Exited (143) 2 minutes ago").trouble(), None);
        assert_eq!((c("exited", "Exited (0) 1 second ago").exit_code(), c("running", "Up 2 minutes").exit_code()), (Some(0), None));
        assert!(c("running", "Up 2 minutes (unhealthy)").trouble().is_some() && c("running", "Up 2 minutes (healthy)").trouble().is_none());
        assert!(c("restarting", "Restarting (1) 4 seconds ago").trouble().is_some() && c("created", "Created").trouble().is_none());
    }

    #[test]
    fn dechunk_joins_chunks() {
        assert_eq!(dechunk(b"3\r\nabc\r\n2;x=y\r\nde\r\n0\r\n\r\n"), b"abcde");
        assert_eq!(dechunk(b"0\r\n\r\n"), b"");
        // A cut-off body must not panic.
        assert_eq!(dechunk(b"ff\r\nabc"), b"");
    }

    /// Needs a running engine: `cargo test --release -- --ignored memory`.
    #[test]
    #[ignore]
    fn container_memory_matches_docker_stats() {
        let list = containers();
        let ids: Vec<(String, String)> = list.iter().filter(|c| c.running()).map(|c| (c.id.clone(), c.label().to_string())).collect();
        let mem = container_memory(&ids);
        for (name, bytes) in &mem {
            println!("{name}: {}", fmt_bytes(*bytes));
        }
        assert_eq!(mem.len(), ids.len());
        assert!(mem.iter().all(|(_, b)| *b > 0));
    }

    /// Reads whatever other engines run on this Mac, so only on request.
    #[test]
    #[ignore]
    fn inventory_reads_a_live_engine_when_there_is_one() {
        for s in import_sources() {
            let items = import_inventory(&s.socket).expect("inventory");
            println!("{}: {} items, {} containers, {} volumes, {} images", s.label, items.len(), items.iter().filter(|i| i.kind == "Containers").count(), items.iter().filter(|i| i.kind == "Volumes").count(), items.iter().filter(|i| i.kind == "Images").count());
            let sizes = import_sizes(&s.socket);
            println!("{} volume sizes, total {}", sizes.len(), fmt_bytes(sizes.iter().map(|x| x.1).sum()));
        }
    }
}
