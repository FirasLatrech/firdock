// `firdock import`: copies images, networks, volumes and containers from another engine through
// the Docker API. The source only ever gets temporary, never-started helper containers.
use crate::Paths;
use serde_json::{json, Map, Value};
use std::collections::{BTreeMap, HashMap, HashSet};
use std::io::{BufRead, BufReader, ErrorKind, Read, Write};
use std::net::Shutdown;
use std::os::unix::net::UnixStream;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Mutex;
use std::time::{Duration, Instant};

const USAGE: &str = "Usage: firdock import [options]

  --from <source>  orbstack, docker or a socket path (otherwise whichever is running)
  --images         Only images
  --volumes        Only volumes
  --containers     Only containers, with their images, volumes and networks
  --only <name>    Pick a container, image, volume or Compose project (repeat for more)
  --start          Start imported containers that are running on the source
  --dry-run        Print what would happen and the sizes, changing nothing
  --json           Print one JSON object per line

Never changes the source, and skips anything Firdock already has.
";
const HELPER_REPO: &str = "alpine";
const HELPER_TAG: &str = "3.23";
const HELPER_LABEL: &str = "dev.firdock.import.helper";
const PROJECT_LABEL: &str = "com.docker.compose.project";
const MARGIN: u64 = 5_000_000_000;
// Stop copying before the Mac itself runs out, whatever the estimate said.
const MIN_FREE: u64 = 2_000_000_000;

static JSON: AtomicBool = AtomicBool::new(false);
static STOP: AtomicBool = AtomicBool::new(false);
// Held around each call that creates something, so cleanup can't run while one is in flight and
// miss what it creates.
static BUSY: Mutex<()> = Mutex::new(());
static TRASH: Mutex<Trash> = Mutex::new(Trash { active: Vec::new(), helpers: Vec::new(), partial: Vec::new(), pulled: Vec::new() });

// What has to go if the import ends early, in whichever way it ends.
struct Trash {
    active: Vec<UnixStream>,
    helpers: Vec<(String, String)>,
    partial: Vec<(String, String, String)>,
    pulled: Vec<String>,
}

fn trash() -> std::sync::MutexGuard<'static, Trash> {
    TRASH.lock().unwrap_or_else(|e| e.into_inner())
}

// A helper can't be removed while a stream holds it open, so streams are cut first. The lock is
// not held across the calls: a stream being opened right now must be able to register and get cut.
fn clean_volume_step() {
    let (active, helpers, partial) = {
        let mut t = trash();
        (std::mem::take(&mut t.active), std::mem::take(&mut t.helpers), std::mem::take(&mut t.partial))
    };
    for s in active {
        let _ = s.shutdown(Shutdown::Both);
    }
    for (sock, name) in helpers {
        let _ = call(&sock, "DELETE", &format!("/containers/{name}?force=1&v=0"), None);
    }
    for (sock, name, marker) in partial {
        // Kept on any other answer, so the next run knows this copy is incomplete.
        if matches!(call(&sock, "DELETE", &format!("/volumes/{name}"), None), Ok((s, _)) if s < 300 || s == 404) {
            let _ = std::fs::remove_file(marker);
        }
    }
}

fn cleanup() {
    let _busy = BUSY.lock().unwrap_or_else(|e| e.into_inner());
    clean_volume_step();
    for sock in std::mem::take(&mut trash().pulled) {
        let _ = call(&sock, "DELETE", &format!("/images/{HELPER_REPO}:{HELPER_TAG}"), None);
    }
}

// Registered before anything is read, and cut at once if cleanup has already gone past.
fn track(s: &UnixStream) -> Result<(), String> {
    trash().active.push(s.try_clone().map_err(|e| e.to_string())?);
    if STOP.load(Ordering::SeqCst) {
        let _ = s.shutdown(Shutdown::Both);
    }
    Ok(())
}

extern "C" fn on_signal(_: libc::c_int) {
    STOP.store(true, Ordering::SeqCst);
}

fn catch_signals() {
    unsafe {
        for s in [libc::SIGINT, libc::SIGTERM, libc::SIGHUP] {
            libc::signal(s, on_signal as *const () as libc::sighandler_t);
        }
    }
    std::thread::spawn(|| loop {
        if STOP.load(Ordering::SeqCst) {
            // An engine that stops answering can't keep the process alive. The next run sweeps.
            std::thread::spawn(|| {
                std::thread::sleep(Duration::from_secs(60));
                std::process::exit(130);
            });
            cleanup();
            finish_error("interrupted, temporary helpers removed");
            std::process::exit(130);
        }
        std::thread::sleep(Duration::from_millis(50));
    });
}

// The signal thread is cleaning up and will exit the process.
fn park_if_stopped() {
    while STOP.load(Ordering::SeqCst) {
        std::thread::sleep(Duration::from_secs(1));
    }
}

fn emit(v: Value) {
    let mut out = std::io::stdout();
    let _ = writeln!(out, "{v}");
    let _ = out.flush();
}

fn is_json() -> bool {
    JSON.load(Ordering::Relaxed)
}

fn say(msg: &str) {
    if !is_json() {
        let mut out = std::io::stdout();
        let _ = writeln!(out, "{msg}");
        let _ = out.flush();
    }
}

fn finish_error(msg: &str) {
    if is_json() {
        emit(json!({"error": msg}));
    } else {
        eprintln!("firdock: {msg}");
    }
}

fn warn(msg: &str, warnings: &mut usize) {
    *warnings += 1;
    if is_json() {
        emit(json!({"step": "warning", "message": msg}));
    } else {
        say(&format!("warning: {msg}"));
    }
}

fn size(n: u64) -> String {
    match n {
        n if n >= 1_000_000_000 => format!("{:.1} GB", n as f64 / 1e9),
        n if n >= 1_000_000 => format!("{:.1} MB", n as f64 / 1e6),
        n => format!("{} KB", n / 1000),
    }
}

fn free_bytes(path: &str) -> Result<u64, String> {
    let c = std::ffi::CString::new(path).map_err(|e| e.to_string())?;
    let mut s: libc::statfs = unsafe { std::mem::zeroed() };
    if unsafe { libc::statfs(c.as_ptr(), &mut s) } != 0 {
        return Err(format!("{path}: {}", std::io::Error::last_os_error()));
    }
    Ok(s.f_bavail * s.f_bsize as u64)
}

// HTTP over the Docker socket, std only.
struct Body {
    r: BufReader<UnixStream>,
    chunked: bool,
    left: u64,
    to_eof: bool,
    done: bool,
}

impl Read for Body {
    fn read(&mut self, out: &mut [u8]) -> std::io::Result<usize> {
        if self.done {
            return Ok(0);
        }
        if self.left == 0 {
            if !self.chunked {
                self.done = true;
                return Ok(0);
            }
            let mut line = String::new();
            self.r.read_line(&mut line)?;
            self.left = u64::from_str_radix(line.trim().split(';').next().unwrap_or(""), 16)
                .map_err(|_| std::io::Error::new(ErrorKind::UnexpectedEof, "the engine ended the stream early"))?;
            if self.left == 0 {
                self.done = true;
                return Ok(0);
            }
        }
        let cap = out.len().min(self.left.min(usize::MAX as u64) as usize);
        let n = self.r.read(&mut out[..cap])?;
        if n == 0 {
            if self.to_eof {
                self.done = true;
                return Ok(0);
            }
            // A cut stream must never look finished, or a partial copy would pass as complete.
            return Err(std::io::Error::new(ErrorKind::UnexpectedEof, "the engine ended the stream early"));
        }
        if !self.to_eof {
            self.left -= n as u64;
        }
        if self.chunked && self.left == 0 {
            let mut crlf = String::new();
            self.r.read_line(&mut crlf)?;
        }
        Ok(n)
    }
}

fn send(sock: &str, method: &str, path: &str, headers: &str) -> Result<UnixStream, String> {
    let mut s = UnixStream::connect(sock).map_err(|e| format!("{sock}: {e}"))?;
    write!(s, "{method} {path} HTTP/1.1\r\nHost: docker\r\nConnection: close\r\n{headers}\r\n").map_err(|e| e.to_string())?;
    Ok(s)
}

fn reply(s: UnixStream) -> Result<(u16, Body), String> {
    let mut r = BufReader::new(s);
    loop {
        let mut line = String::new();
        r.read_line(&mut line).map_err(|e| e.to_string())?;
        let status: u16 = line.split(' ').nth(1).and_then(|c| c.parse().ok()).ok_or("the engine sent no reply")?;
        let (mut chunked, mut length) = (false, None);
        loop {
            let mut h = String::new();
            r.read_line(&mut h).map_err(|e| e.to_string())?;
            let h = h.trim().to_ascii_lowercase();
            if h.is_empty() {
                break;
            }
            if let Some((k, v)) = h.split_once(':') {
                match k {
                    "transfer-encoding" => chunked = v.contains("chunked"),
                    "content-length" => length = v.trim().parse::<u64>().ok(),
                    _ => {}
                }
            }
        }
        if status == 100 {
            continue;
        }
        let to_eof = !chunked && length.is_none() && status != 204 && status != 304;
        let left = if to_eof { u64::MAX } else if chunked { 0 } else { length.unwrap_or(0) };
        return Ok((status, Body { r, chunked, left, to_eof, done: false }));
    }
}

fn call(sock: &str, method: &str, path: &str, body: Option<&Value>) -> Result<(u16, Vec<u8>), String> {
    let data = body.map(|b| b.to_string()).unwrap_or_default();
    let headers = if body.is_some() { format!("Content-Type: application/json\r\nContent-Length: {}\r\n", data.len()) } else { "Content-Length: 0\r\n".to_string() };
    let mut s = send(sock, method, path, &headers)?;
    s.write_all(data.as_bytes()).map_err(|e| e.to_string())?;
    let (status, mut b) = reply(s)?;
    let mut out = Vec::new();
    b.read_to_end(&mut out).map_err(|e| e.to_string())?;
    Ok((status, out))
}

fn message(bytes: &[u8]) -> String {
    let text = String::from_utf8_lossy(bytes);
    serde_json::from_slice::<Value>(bytes).ok().and_then(|v| v["message"].as_str().map(String::from)).unwrap_or_else(|| text.trim().to_string())
}

pub fn api(sock: &str, method: &str, path: &str, body: Option<&Value>) -> Result<Value, String> {
    let (status, out) = call(sock, method, path, body)?;
    if status >= 300 {
        return Err(format!("{method} {path}: {}", message(&out)));
    }
    Ok(serde_json::from_slice(&out).unwrap_or(Value::Null))
}

fn create(sock: &str, path: &str, body: Option<&Value>) -> Result<Value, String> {
    let _busy = BUSY.lock().unwrap_or_else(|e| e.into_inner());
    if STOP.load(Ordering::SeqCst) {
        drop(_busy);
        park_if_stopped();
    }
    api(sock, "POST", path, body)
}

fn inspect(sock: &str, path: &str) -> Result<Option<Value>, String> {
    let (status, out) = call(sock, "GET", path, None)?;
    match status {
        404 => Ok(None),
        s if s >= 300 => Err(format!("GET {path}: {}", message(&out))),
        _ => serde_json::from_slice(&out).map(Some).map_err(|e| e.to_string()),
    }
}

// Pulls and loads answer 200 and report failure inside the JSON stream.
fn stream_error(body: &[u8]) -> Option<String> {
    String::from_utf8_lossy(body).lines().filter_map(|l| serde_json::from_str::<Value>(l).ok()).find_map(|v| {
        v["error"].as_str().or(v["errorDetail"]["message"].as_str()).map(String::from)
    })
}

fn enc(s: &str) -> String {
    s.bytes().map(|b| if b.is_ascii_alphanumeric() || b"-_.~".contains(&b) { (b as char).to_string() } else { format!("%{b:02X}") }).collect()
}

// Copies one body into the next without holding more than a buffer of it. On failure both
// connections close, which makes the engine discard the upload.
fn pipe(from: &str, get: &str, to: &str, method: &str, put: &str, tick: impl FnMut(u64) -> Result<(), String>) -> Result<Vec<u8>, String> {
    let result = pipe_body(from, get, to, method, put, tick);
    for s in trash().active.drain(..) {
        let _ = s.shutdown(Shutdown::Both);
    }
    result
}

fn pipe_body(from: &str, get: &str, to: &str, method: &str, put: &str, mut tick: impl FnMut(u64) -> Result<(), String>) -> Result<Vec<u8>, String> {
    let src = send(from, "GET", get, "")?;
    track(&src)?;
    let (status, mut body) = reply(src)?;
    if status >= 300 {
        let mut out = Vec::new();
        let _ = body.read_to_end(&mut out);
        return Err(format!("GET {get}: {}", message(&out)));
    }
    let mut dst = send(to, method, put, "Content-Type: application/x-tar\r\nTransfer-Encoding: chunked\r\n")?;
    track(&dst)?;
    let mut buf = vec![0u8; 1 << 20];
    let mut total = 0u64;
    loop {
        let n = match body.read(&mut buf) {
            Ok(n) => n,
            Err(e) if e.kind() == ErrorKind::Interrupted => continue,
            Err(e) => return Err(format!("reading from the source: {e}")),
        };
        if n == 0 {
            break;
        }
        let wrote = write!(dst, "{n:x}\r\n").and_then(|_| dst.write_all(&buf[..n])).and_then(|_| dst.write_all(b"\r\n"));
        if let Err(e) = wrote {
            let why = reply(dst).ok().and_then(|(_, mut b)| {
                let mut out = Vec::new();
                b.read_to_end(&mut out).ok()?;
                Some(message(&out))
            });
            return Err(why.filter(|w| !w.is_empty()).unwrap_or_else(|| format!("writing to Firdock: {e}")));
        }
        total += n as u64;
        tick(total)?;
    }
    dst.write_all(b"0\r\n\r\n").map_err(|e| e.to_string())?;
    let (status, mut res) = reply(dst)?;
    let mut out = Vec::new();
    res.read_to_end(&mut out).map_err(|e| e.to_string())?;
    if status >= 300 {
        return Err(format!("{method} {put}: {}", message(&out)));
    }
    if let Some(e) = stream_error(&out) {
        return Err(e);
    }
    Ok(out)
}

#[derive(Default)]
struct Options {
    from: Option<String>,
    images: bool,
    volumes: bool,
    containers: bool,
    only: Vec<String>,
    start: bool,
    dry_run: bool,
}

fn parse(args: &[String]) -> Result<Option<Options>, String> {
    let mut o = Options::default();
    let mut it = args.iter();
    while let Some(a) = it.next() {
        let mut val = || it.next().cloned().ok_or_else(|| format!("{a} needs a value"));
        match a.as_str() {
            "--from" => o.from = Some(val()?),
            "--only" => o.only.push(val()?),
            "--images" => o.images = true,
            "--volumes" => o.volumes = true,
            "--containers" => o.containers = true,
            "--start" => o.start = true,
            "--dry-run" => o.dry_run = true,
            "--json" => JSON.store(true, Ordering::Relaxed),
            "-h" | "--help" => return Ok(None),
            other => return Err(format!("unknown option {other}\n\n{USAGE}")),
        }
    }
    Ok(Some(o))
}

fn alive(sock: &str) -> bool {
    matches!(call(sock, "GET", "/_ping", None), Ok((200, _)))
}

fn same_file(a: &str, b: &str) -> bool {
    matches!((std::fs::canonicalize(a), std::fs::canonicalize(b)), (Ok(x), Ok(y)) if x == y)
}

fn pick_source(p: &Paths, from: Option<&str>) -> Result<(String, String), String> {
    let user = std::env::var("HOME").map_err(|e| e.to_string())?;
    let orb = format!("{user}/.orbstack/run/docker.sock");
    let desktop = [format!("{user}/.docker/run/docker.sock"), "/var/run/docker.sock".to_string()];
    let usable = |s: &String| !same_file(s, &p.docker_sock) && alive(s);
    let (label, sock) = match from {
        None => {
            let found = if usable(&orb) { Some(("orbstack", orb.clone())) } else { desktop.iter().find(|s| usable(s)).map(|s| ("docker", s.clone())) };
            found.ok_or_else(|| format!("no running engine found at {orb}, {} or {}. Name one with --from <socket path>.", desktop[0], desktop[1]))?
        }
        Some("orbstack") => ("orbstack", orb),
        Some("docker") => ("docker", desktop.iter().find(|s| usable(s)).cloned().ok_or_else(|| format!("no running engine at {} or {}", desktop[0], desktop[1]))?),
        Some(path) => ("socket", path.to_string()),
    };
    if same_file(&sock, &p.docker_sock) {
        return Err(format!("{sock} is Firdock itself"));
    }
    if !alive(&sock) {
        return Err(format!("the engine at {sock} isn't running"));
    }
    Ok((label.to_string(), sock))
}

fn strs(v: &Value) -> impl Iterator<Item = &str> {
    v.as_array().into_iter().flatten().filter_map(Value::as_str)
}

fn u(v: &Value) -> u64 {
    v.as_i64().unwrap_or(0).max(0) as u64
}

fn containerd(sock: &str) -> Result<bool, String> {
    let info = api(sock, "GET", "/info", None)?;
    Ok(info["DriverStatus"].as_array().into_iter().flatten().any(|d| d[1].as_str().is_some_and(|s| s.contains("containerd.snapshotter"))))
}

struct Image {
    id: String,
    name: String,
    refs: Vec<String>,
    via: Option<String>,
    bytes: u64,
    exclusive: u64,
    shared: u64,
}

fn repo_of(tag: &str) -> &str {
    match tag.rsplit_once(':') {
        Some((repo, t)) if !t.contains('/') => repo,
        _ => tag,
    }
}

fn container_name(c: &Value) -> &str {
    c["Names"][0].as_str().or(c["Name"].as_str()).unwrap_or("").trim_start_matches('/')
}

fn run(p: &Paths, o: &Options) -> Result<Value, String> {
    if !alive(&p.docker_sock) {
        return Err("Firdock isn't running. Start it with: firdock start".into());
    }
    let (label, src) = pick_source(p, o.from.as_deref())?;
    let dst = p.docker_sock.clone();
    if is_json() {
        emit(json!({"step": "source", "name": label, "socket": src, "chosen": o.from.is_none()}));
    } else if o.from.is_none() {
        say(&format!("Source: {label} ({src}), chosen because no --from was given"));
    } else {
        say(&format!("Source: {label} ({src})"));
    }

    let mut warnings = 0usize;
    let df = api(&src, "GET", "/system/df", None)?;
    let empty = Vec::new();
    let df_images = df["Images"].as_array().unwrap_or(&empty);
    let df_volumes = df["Volumes"].as_array().unwrap_or(&empty);
    let df_containers: Vec<&Value> = df["Containers"].as_array().unwrap_or(&empty).iter().filter(|c| c["Labels"][HELPER_LABEL].is_null()).collect();
    let src_networks = api(&src, "GET", "/networks", None)?;
    let src_networks = src_networks.as_array().unwrap_or(&empty);

    let dst_images = api(&dst, "GET", "/images/json", None)?;
    let dst_tags: HashSet<&str> = dst_images.as_array().unwrap_or(&empty).iter().flat_map(|i| strs(&i["RepoTags"])).collect();
    let dst_volumes = api(&dst, "GET", "/volumes", None)?;
    let dst_volume_names: HashSet<&str> = dst_volumes["Volumes"].as_array().unwrap_or(&empty).iter().filter_map(|v| v["Name"].as_str()).collect();
    let dst_networks = api(&dst, "GET", "/networks", None)?;
    let dst_network_names: HashSet<&str> = dst_networks.as_array().unwrap_or(&empty).iter().filter_map(|n| n["Name"].as_str()).collect();
    let dst_containers = api(&dst, "GET", "/containers/json?all=1", None)?;
    let dst_container_names: HashSet<&str> = dst_containers.as_array().unwrap_or(&empty).iter().flat_map(|c| strs(&c["Names"])).map(|n| n.trim_start_matches('/')).collect();

    // Which kinds, and which names of them.
    let every_kind = !(o.images || o.volumes || o.containers);
    let (want_images, want_volumes, want_containers) = (every_kind || o.images, every_kind || o.volumes, every_kind || o.containers);
    let mut hit: HashSet<&str> = HashSet::new();
    let mut picked = |names: &[&str], project: Option<&str>| -> bool {
        if o.only.is_empty() {
            return true;
        }
        let mut any = false;
        for n in names.iter().copied().chain(project) {
            if let Some(m) = o.only.iter().find(|m| m.as_str() == n) {
                hit.insert(m);
                any = true;
            }
        }
        any
    };

    let by_id: HashMap<&str, &&Value> = df_containers.iter().filter_map(|c| Some((c["Id"].as_str()?, c))).collect();
    let by_name: HashMap<&str, &&Value> = df_containers.iter().map(|c| (container_name(c), c)).collect();
    let mut chosen: Vec<&&Value> = Vec::new();
    if want_containers {
        for c in &df_containers {
            if c["State"] != "dead" && picked(&[container_name(c)], c["Labels"][PROJECT_LABEL].as_str()) {
                chosen.push(c);
            }
        }
    }

    // Inspect output is what gets recreated. A container that shares another's network or volumes
    // can't exist without it, so that one comes along.
    let mut to_create: Vec<Value> = Vec::new();
    let mut seen: HashSet<String> = HashSet::new();
    let mut queue: Vec<String> = chosen.iter().filter_map(|c| c["Id"].as_str().map(String::from)).collect();
    while let Some(id) = queue.pop() {
        if !seen.insert(id.clone()) {
            continue;
        }
        let Some(c) = inspect(&src, &format!("/containers/{id}/json"))? else { continue };
        let net = c["HostConfig"]["NetworkMode"].as_str().unwrap_or("");
        let shared = net.strip_prefix("container:").into_iter().map(String::from);
        let from_vols = strs(&c["HostConfig"]["VolumesFrom"]).map(|v| v.split(':').next().unwrap_or(v).to_string());
        for dep in shared.chain(from_vols).collect::<Vec<_>>() {
            let found = by_id.get(dep.as_str()).or(by_name.get(dep.as_str()));
            if let Some(d) = found.and_then(|d| d["Id"].as_str()) {
                queue.push(d.to_string());
            }
        }
        to_create.push(c);
    }
    // Dependents after what they depend on, then a stable order.
    to_create.sort_by_key(|c| {
        let h = &c["HostConfig"];
        let dependent = h["NetworkMode"].as_str().unwrap_or("").starts_with("container:") || !h["VolumesFrom"].is_null();
        (dependent, c["Name"].as_str().unwrap_or("").to_string())
    });

    let mut skipped = 0usize;
    let mut skip = |kind: &str, name: &str, why: &str| {
        skipped += 1;
        if is_json() {
            emit(json!({"step": kind, "name": name, "skipped": true, "reason": why}));
        } else {
            say(&format!("{kind} {name}: {why}, skipping"));
        }
    };

    let mut image_ids: BTreeMap<String, ()> = BTreeMap::new();
    let mut volume_names: BTreeMap<String, ()> = BTreeMap::new();
    let mut network_names: BTreeMap<String, ()> = BTreeMap::new();
    to_create.retain(|c| {
        let name = c["Name"].as_str().unwrap_or("").trim_start_matches('/');
        if dst_container_names.contains(name) {
            skip("container", name, "already present");
            return false;
        }
        if let Some(i) = c["Image"].as_str() {
            image_ids.insert(i.to_string(), ());
        }
        for m in c["Mounts"].as_array().unwrap_or(&empty) {
            if let (Some("volume"), Some(n)) = (m["Type"].as_str(), m["Name"].as_str()) {
                volume_names.insert(n.to_string(), ());
            }
        }
        if let Some(nets) = c["NetworkSettings"]["Networks"].as_object() {
            for n in nets.keys() {
                network_names.insert(n.clone(), ());
            }
        }
        true
    });

    // Images. Overlay2 sources save uncompressed layers, and the containerd store keeps those next
    // to the unpacked copy, so they take twice their size here.
    let image_factor = if !containerd(&src)? && containerd(&dst)? { 2 } else { 1 };
    let layers = |v: &Value| v["RootFS"]["Layers"].clone();
    let mut images: Vec<Image> = Vec::new();
    for i in df_images {
        let id = i["Id"].as_str().unwrap_or("");
        let tags: Vec<&str> = strs(&i["RepoTags"]).filter(|t| !t.contains("<none>")).collect();
        let needed = image_ids.contains_key(id);
        let mut names: Vec<&str> = tags.clone();
        names.extend(tags.iter().map(|t| repo_of(t)));
        let selected = want_images && !tags.is_empty() && picked(&names, i["Labels"][PROJECT_LABEL].as_str());
        if !needed && !selected {
            continue;
        }
        let name = tags.first().map(|t| t.to_string()).unwrap_or_else(|| id.trim_start_matches("sha256:").chars().take(12).collect());
        let refs: Vec<String> = tags.iter().filter(|t| !dst_tags.contains(*t)).map(|t| t.to_string()).collect();
        let mut via = None;
        let present: Vec<&&str> = tags.iter().filter(|t| dst_tags.contains(*t)).collect();
        if !present.is_empty() {
            let here = inspect(&src, &format!("/images/{id}/json"))?.unwrap_or(Value::Null);
            for t in present {
                let there = inspect(&dst, &format!("/images/{t}/json"))?.unwrap_or(Value::Null);
                if layers(&here) == layers(&there) {
                    via.get_or_insert(t.to_string());
                } else {
                    warn(&format!("image {t} already exists on Firdock with different content, keeping Firdock' copy"), &mut warnings);
                }
            }
        }
        if !tags.is_empty() && refs.is_empty() {
            skip("image", &name, "already present");
            continue;
        }
        let bytes = u(&i["Size"]);
        let shared = u(&i["SharedSize"]).min(bytes);
        images.push(Image { id: id.to_string(), name, refs, via, bytes, exclusive: bytes - shared, shared });
    }
    let copied: Vec<&Image> = images.iter().filter(|i| i.via.is_none()).collect();
    // Layers shared between images count once. Upper bound: every shared layer of the selection,
    // never more than all the shared layers there are.
    let all_exclusive: u64 = df_images.iter().map(|i| u(&i["Size"]).saturating_sub(u(&i["SharedSize"]))).sum();
    let pool = u(&df["LayersSize"]).saturating_sub(all_exclusive);
    let images_source: u64 = copied.iter().map(|i| i.exclusive).sum::<u64>() + copied.iter().map(|i| i.shared).sum::<u64>().min(pool);
    let images_needed = images_source * image_factor;

    // Volumes.
    let partial_dir = format!("{}/import-partial", p.home);
    let marker = |n: &str| format!("{partial_dir}/{n}");
    let running_users: HashMap<&str, Vec<&str>> = {
        let mut m: HashMap<&str, Vec<&str>> = HashMap::new();
        for c in df_containers.iter().filter(|c| c["State"] == "running") {
            for v in c["Mounts"].as_array().unwrap_or(&empty) {
                if let Some(n) = v["Name"].as_str() {
                    m.entry(n).or_default().push(container_name(c));
                }
            }
        }
        m
    };
    let mut volumes: Vec<&Value> = Vec::new();
    for v in df_volumes {
        let name = v["Name"].as_str().unwrap_or("");
        let by_choice = want_volumes && picked(&[name], v["Labels"][PROJECT_LABEL].as_str());
        if !(by_choice || volume_names.contains_key(name)) {
            continue;
        }
        // A marker means an earlier run was killed mid-copy, so what's there is not the user's.
        if dst_volume_names.contains(name) && !std::path::Path::new(&marker(name)).exists() {
            skip("volume", name, "already present");
            continue;
        }
        volumes.push(v);
    }
    for n in volume_names.keys().filter(|n| !df_volumes.iter().any(|v| v["Name"] == n.as_str())) {
        warn(&format!("volume {n} is used by a container but the source doesn't list it"), &mut warnings);
    }
    let copies = |v: &Value| v["Driver"] == "local" && v["Options"].as_object().is_none_or(Map::is_empty);
    let volumes_needed: u64 = volumes.iter().filter(|v| copies(v)).map(|v| u(&v["UsageData"]["Size"])).sum();
    for v in &volumes {
        let name = v["Name"].as_str().unwrap_or("");
        if let Some(users) = running_users.get(name) {
            warn(&format!("volume {name} is in use by running {}, so its copy may be inconsistent. Stop it yourself first if that matters.", users.join(", ")), &mut warnings);
        }
        if !copies(v) {
            warn(&format!("volume {name} uses driver options, so it is recreated without copying data"), &mut warnings);
        }
    }

    // Networks.
    let mut networks: Vec<&Value> = Vec::new();
    for n in src_networks {
        let name = n["Name"].as_str().unwrap_or("");
        if ["bridge", "host", "none"].contains(&name) || n["Scope"] != "local" {
            continue;
        }
        let by_choice = every_kind && picked(&[name], n["Labels"][PROJECT_LABEL].as_str());
        if !(by_choice || network_names.contains_key(name)) {
            continue;
        }
        if dst_network_names.contains(name) {
            skip("network", name, "already present");
            continue;
        }
        networks.push(n);
    }

    for c in &to_create {
        let name = c["Name"].as_str().unwrap_or("").trim_start_matches('/');
        let rw = df_containers.iter().find(|d| d["Id"] == c["Id"]).map_or(0, |d| u(&d["SizeRw"]));
        if rw > 0 {
            warn(&format!("container {name}: {} written inside it, outside any volume, is not copied", size(rw)), &mut warnings);
        }
        let binds = strs(&c["HostConfig"]["Binds"]).filter_map(|b| b.split(':').next());
        let mounts = c["HostConfig"]["Mounts"].as_array().into_iter().flatten().filter(|m| m["Type"] == "bind").filter_map(|m| m["Source"].as_str());
        for path in binds.chain(mounts).filter(|s| s.starts_with('/')) {
            if !["/Users/", "/private/", "/Volumes/", "/var/run/docker.sock"].iter().any(|s| path.starts_with(s)) {
                warn(&format!("container {name}: bind mount {path} isn't shared with the VM, so it will point inside the VM"), &mut warnings);
            }
        }
    }

    if !o.only.is_empty() {
        let missing: Vec<&str> = o.only.iter().map(String::as_str).filter(|m| !hit.contains(m)).collect();
        if !missing.is_empty() {
            return Err(format!("nothing on the source matches --only {}", missing.join(", ")));
        }
    }

    // The plan, and the disk check, before anything changes.
    let total = images.len() + networks.len() + volumes.len() + to_create.len();
    let plan = |kind: &str, name: &str, bytes: u64| {
        if is_json() {
            emit(json!({"step": "plan", "kind": kind, "name": name, "size": bytes}));
        } else if bytes > 0 {
            say(&format!("Would import {kind} {name} ({})", size(bytes)));
        } else {
            say(&format!("Would import {kind} {name}"));
        }
    };
    if o.dry_run {
        images.iter().for_each(|i| plan("image", &i.name, if i.via.is_some() { 0 } else { i.bytes }));
        networks.iter().for_each(|n| plan("network", n["Name"].as_str().unwrap_or(""), 0));
        volumes.iter().for_each(|v| plan("volume", v["Name"].as_str().unwrap_or(""), u(&v["UsageData"]["Size"])));
        to_create.iter().for_each(|c| plan("container", c["Name"].as_str().unwrap_or("").trim_start_matches('/'), 0));
    }
    let needed = images_needed + volumes_needed;
    let free = free_bytes(&p.home)?;
    let sizes = if image_factor > 1 {
        format!("images {} ({} on the source, stored twice by Firdock' image store), volumes {}", size(images_needed), size(images_source), size(volumes_needed))
    } else {
        format!("images {}, volumes {}", size(images_needed), size(volumes_needed))
    };
    if needed + MARGIN > free {
        if is_json() {
            emit(json!({"step": "disk", "needed": needed, "images": images_needed, "volumes": volumes_needed, "margin": MARGIN, "free": free, "fits": false}));
        }
        return Err(format!(
            "not enough free disk on this Mac, nothing was changed.\n  Selection: {} ({sizes})\n  Margin:    {}\n  Free:      {}\nPick less with --only <name> (a container, image, volume or Compose project).",
            size(needed), size(MARGIN), size(free)
        ));
    }
    if is_json() {
        emit(json!({"step": "disk", "needed": needed, "images": images_needed, "volumes": volumes_needed, "margin": MARGIN, "free": free, "fits": true}));
    } else {
        say(&format!("Needs {} ({sizes}), {} free on this Mac.", size(needed), size(free)));
    }
    if o.dry_run {
        say(&format!("Dry run: would import {total}, skip {skipped}. Nothing was changed."));
        return Ok(json!({"done": true, "dry_run": true, "would_import": total, "skipped": skipped, "needed": needed, "free": free, "warnings": warnings}));
    }

    // From here on things change, so only one import at a time.
    let lock = std::fs::File::create(format!("{}/import.lock", p.home)).map_err(|e| e.to_string())?;
    if lock.try_lock().is_err() {
        return Err("another import is running".into());
    }
    catch_signals();
    for sock in [&src, &dst] {
        let filter = enc(&json!({"label": [HELPER_LABEL]}).to_string());
        let left = api(sock, "GET", &format!("/containers/json?all=1&filters={filter}"), None)?;
        for h in left.as_array().unwrap_or(&empty) {
            let _ = call(sock, "DELETE", &format!("/containers/{}?force=1&v=0", h["Id"].as_str().unwrap_or("")), None);
        }
    }

    let mut current = 0usize;
    let mut imported = 0usize;
    let mut failed: Vec<String> = Vec::new();
    let mut dest_ids: HashMap<String, String> = HashMap::new();
    let done_line = |kind: &str, name: &str, current: usize, extra: &str| {
        if is_json() {
            emit(json!({"step": kind, "name": name, "current": current, "total": total, "imported": true}));
        } else {
            say(&format!("[{current}/{total}] {kind} {name}: {extra}"));
        }
    };
    let home = p.home.clone();
    let disk_ok = || -> Result<(), String> {
        let f = free_bytes(&home)?;
        if f < MIN_FREE {
            return Err(format!("stopped, this Mac has only {} free", size(f)));
        }
        Ok(())
    };
    let progress = |kind: &'static str, name: String, current: usize, bytes_total: u64| {
        let mut last = Instant::now();
        let every = if is_json() { Duration::from_millis(500) } else { Duration::from_secs(2) };
        let disk_ok = &disk_ok;
        move |bytes: u64| {
            if last.elapsed() >= every {
                last = Instant::now();
                disk_ok()?;
                if is_json() {
                    emit(json!({"step": kind, "name": name, "current": current, "total": total, "bytes": bytes, "bytes_total": bytes_total.max(bytes)}));
                } else {
                    say(&format!("  {name}: {} of {}", size(bytes), size(bytes_total.max(bytes))));
                }
            }
            Ok(())
        }
    };

    for i in &images {
        park_if_stopped();
        disk_ok()?;
        current += 1;
        let result = (|| -> Result<(), String> {
            let mut base = i.via.clone();
            let mut rest = i.refs.iter();
            if base.is_none() {
                // Asked by tag, the engine puts only that tag in the archive, so a load can't
                // move any other tag on Firdock.
                let first = rest.next().unwrap_or(&i.id);
                let out = pipe(&src, &format!("/images/{first}/get"), &dst, "POST", "/images/load?quiet=1", progress("image", i.name.clone(), current, i.bytes))?;
                let text = String::from_utf8_lossy(&out);
                let loaded = text.lines().filter_map(|l| serde_json::from_str::<Value>(l).ok()).find_map(|v| {
                    v["stream"].as_str().and_then(|s| s.trim().strip_prefix("Loaded image ID: ").map(String::from))
                });
                if let Some(id) = loaded {
                    dest_ids.insert(i.id.clone(), id);
                }
                base = Some(first.clone());
            }
            let base = base.unwrap_or_default();
            for t in rest {
                let Some((repo, tag)) = t.rsplit_once(':') else { continue };
                create(&dst, &format!("/images/{base}/tag?repo={}&tag={}", enc(repo), enc(tag)), None)?;
            }
            Ok(())
        })();
        park_if_stopped();
        match result {
            Ok(()) => {
                imported += 1;
                done_line("image", &i.name, current, "imported");
            }
            Err(e) => failed.push(format!("image {}: {e}", i.name)),
        }
    }

    let mut subnet_moved: HashSet<String> = HashSet::new();
    for n in &networks {
        park_if_stopped();
        current += 1;
        let name = n["Name"].as_str().unwrap_or("");
        let mut body = json!({
            "Name": name, "Driver": n["Driver"], "Options": n["Options"], "Labels": n["Labels"], "IPAM": n["IPAM"],
            "Internal": n["Internal"], "Attachable": n["Attachable"], "EnableIPv6": n["EnableIPv6"], "EnableIPv4": n["EnableIPv4"],
        });
        if body["EnableIPv4"].is_null() {
            body.as_object_mut().map(|b| b.remove("EnableIPv4"));
        }
        let mut result = create(&dst, "/networks/create", Some(&body));
        if result.is_err() && !n["IPAM"]["Config"].as_array().is_none_or(Vec::is_empty) {
            body["IPAM"]["Config"] = json!([]);
            if let Some(o) = body["Options"].as_object_mut() {
                o.remove("com.docker.network.bridge.name");
            }
            result = create(&dst, "/networks/create", Some(&body));
            if result.is_ok() {
                subnet_moved.insert(name.to_string());
                warn(&format!("network {name}: its subnet isn't free on Firdock, so Docker chose another"), &mut warnings);
            }
        }
        match result {
            Ok(_) => {
                imported += 1;
                done_line("network", name, current, "created");
            }
            Err(e) => failed.push(format!("network {name}: {e}")),
        }
    }

    let mut helper_ready: HashSet<String> = HashSet::new();
    let mut helper_count = 0u32;
    std::fs::create_dir_all(&partial_dir).map_err(|e| e.to_string())?;
    for v in &volumes {
        park_if_stopped();
        disk_ok()?;
        current += 1;
        let name = v["Name"].as_str().unwrap_or("");
        let result = (|| -> Result<(), String> {
            let mark = marker(name);
            if std::path::Path::new(&mark).exists() && dst_volume_names.contains(name) {
                api(&dst, "DELETE", &format!("/volumes/{name}"), None).map_err(|e| format!("removing the partial copy from an earlier run: {e}"))?;
            }
            std::fs::write(&mark, "").map_err(|e| e.to_string())?;
            trash().partial.push((dst.clone(), name.to_string(), mark.clone()));
            let body = json!({"Name": name, "Driver": v["Driver"], "DriverOpts": v["Options"], "Labels": v["Labels"]});
            create(&dst, "/volumes/create", Some(&body))?;
            if copies(v) {
                for sock in [&src, &dst] {
                    if helper_ready.insert(sock.clone()) && inspect(sock, &format!("/images/{HELPER_REPO}:{HELPER_TAG}/json"))?.is_none() {
                        trash().pulled.push(sock.clone());
                        pull_helper(sock)?;
                    }
                }
                // Never started: the archive API mounts the volume itself. Both sides mount at
                // /data, and the root entry of the tar is what keeps the volume root's owner.
                let mut helper = |sock: &str, read_only: bool| -> Result<String, String> {
                    helper_count += 1;
                    let h = format!("firdock-import-helper-{}-{helper_count}", std::process::id());
                    trash().helpers.push((sock.to_string(), h.clone()));
                    let body = json!({
                        "Image": format!("{HELPER_REPO}:{HELPER_TAG}"), "Cmd": ["true"], "Labels": {HELPER_LABEL: "1"},
                        "HostConfig": {"Mounts": [{"Type": "volume", "Source": name, "Target": "/data", "ReadOnly": read_only, "VolumeOptions": {"NoCopy": true}}]},
                    });
                    create(sock, &format!("/containers/create?name={h}"), Some(&body))?;
                    Ok(h)
                };
                let (from, to) = (helper(&src, true)?, helper(&dst, false)?);
                pipe(
                    &src,
                    &format!("/containers/{from}/archive?path=/data"),
                    &dst,
                    "PUT",
                    &format!("/containers/{to}/archive?path=/"),
                    progress("volume", name.to_string(), current, u(&v["UsageData"]["Size"])),
                )?;
            }
            Ok(())
        })();
        park_if_stopped();
        if result.is_ok() {
            trash().partial.clear();
            let _ = std::fs::remove_file(marker(name));
        }
        clean_volume_step();
        match result {
            Ok(()) => {
                imported += 1;
                done_line("volume", name, current, "copied");
            }
            Err(e) => failed.push(format!("volume {name}: {e}")),
        }
    }
    let _ = std::fs::remove_dir(&partial_dir);

    let net_subnet = |sock: &str, name: &str| inspect(sock, &format!("/networks/{}", enc(name))).ok().flatten().map(|n| n["IPAM"]["Config"][0]["Subnet"].clone());
    let dst_arch = api(&dst, "GET", "/version", None)?["Arch"].clone();
    let mut started = 0usize;
    let mut created: Vec<(String, bool)> = Vec::new();
    for c in &to_create {
        park_if_stopped();
        current += 1;
        let name = c["Name"].as_str().unwrap_or("").trim_start_matches('/');
        let result = (|| -> Result<(), String> {
            let image_id = c["Image"].as_str().unwrap_or("");
            let wanted = c["Config"]["Image"].as_str().unwrap_or("");
            let image = inspect(&src, &format!("/images/{image_id}/json"))?.unwrap_or(Value::Null);
            // A tag can have moved on since the container was made, and digests don't survive a load.
            let tag_still_right = !wanted.contains('@') && inspect(&src, &format!("/images/{wanted}/json"))?.is_some_and(|i| i["Id"] == image_id);
            let reference = if tag_still_right {
                wanted.to_string()
            } else if let Some(t) = strs(&image["RepoTags"]).find(|t| !t.contains("<none>")) {
                t.to_string()
            } else {
                dest_ids.get(image_id).cloned().unwrap_or_else(|| image_id.to_string())
            };

            let mut body = c["Config"].clone();
            body["Image"] = json!(reference);
            let id = c["Id"].as_str().unwrap_or("");
            if body["Hostname"].as_str().is_some_and(|h| id.starts_with(h)) {
                body.as_object_mut().map(|b| b.remove("Hostname"));
            }
            let mut host = c["HostConfig"].clone();
            host["ContainerIDFile"] = json!("");
            if let Some(dep) = host["NetworkMode"].as_str().and_then(|m| m.strip_prefix("container:")).map(String::from) {
                let dep_name = by_id.get(dep.as_str()).map_or(dep.as_str(), |d| container_name(d)).to_string();
                host["NetworkMode"] = json!(format!("container:{dep_name}"));
            }
            // Anonymous volumes show up only in Mounts. Without a bind they'd come up empty.
            if host["VolumesFrom"].is_null() {
                let mut binds: Vec<Value> = host["Binds"].as_array().cloned().unwrap_or_default();
                let covered: Vec<&str> = strs(&host["Binds"]).filter_map(|b| b.split(':').nth(1)).chain(host["Mounts"].as_array().into_iter().flatten().filter_map(|m| m["Target"].as_str())).collect();
                for m in c["Mounts"].as_array().unwrap_or(&empty).iter().filter(|m| m["Type"] == "volume") {
                    let (Some(n), Some(d)) = (m["Name"].as_str(), m["Destination"].as_str()) else { continue };
                    if !covered.contains(&d) {
                        binds.push(json!(format!("{n}:{d}{}", if m["RW"] == false { ":ro" } else { "" })));
                    }
                }
                if !binds.is_empty() {
                    host["Binds"] = json!(binds);
                }
            }
            body["HostConfig"] = host;

            let mode = c["HostConfig"]["NetworkMode"].as_str().unwrap_or("");
            if !(mode == "host" || mode == "none" || mode.starts_with("container:")) {
                let mut endpoints = Map::new();
                for (net, e) in c["NetworkSettings"]["Networks"].as_object().into_iter().flatten() {
                    let mut ep = json!({});
                    let aliases: Vec<&str> = strs(&e["Aliases"]).filter(|a| !id.starts_with(*a)).collect();
                    if !aliases.is_empty() {
                        ep["Aliases"] = json!(aliases);
                    }
                    if !e["Links"].is_null() {
                        ep["Links"] = e["Links"].clone();
                    }
                    if !e["DriverOpts"].is_null() {
                        ep["DriverOpts"] = e["DriverOpts"].clone();
                    }
                    // A fixed address only makes sense if the network kept its subnet.
                    if !e["IPAMConfig"].is_null() {
                        if !subnet_moved.contains(net) && net_subnet(&src, net) == net_subnet(&dst, net) {
                            ep["IPAMConfig"] = e["IPAMConfig"].clone();
                        } else {
                            warn(&format!("container {name}: dropped its fixed address on {net}, the subnet changed"), &mut warnings);
                        }
                    }
                    endpoints.insert(net.clone(), ep);
                }
                body["NetworkingConfig"] = json!({"EndpointsConfig": endpoints});
            }
            let platform = if !image["Architecture"].is_null() && image["Architecture"] != dst_arch { format!("&platform={}", enc(&format!("linux/{}", image["Architecture"].as_str().unwrap_or("")))) } else { String::new() };
            let made = create(&dst, &format!("/containers/create?name={name}{platform}"), Some(&body))?;
            created.push((made["Id"].as_str().unwrap_or(name).to_string(), c["State"]["Running"] == true));
            Ok(())
        })();
        match result {
            Ok(()) => {
                imported += 1;
                done_line("container", name, current, "created, not started");
            }
            Err(e) => failed.push(format!("container {name}: {e}")),
        }
    }

    if o.start {
        for (id, _) in created.iter().filter(|c| c.1) {
            park_if_stopped();
            match create(&dst, &format!("/containers/{id}/start"), None) {
                Ok(_) => started += 1,
                Err(e) => failed.push(format!("starting {id}: {e}")),
            }
        }
    }

    for f in &failed {
        if !is_json() {
            eprintln!("failed: {f}");
        }
    }
    if !failed.is_empty() {
        return Ok(json!({"error": format!("{} item(s) failed: {}", failed.len(), failed.join("; ")), "failed": failed, "imported": imported, "skipped": skipped, "warnings": warnings}));
    }
    say(&format!("Done: imported {imported}, skipped {skipped}, started {started}, warnings {warnings}."));
    Ok(json!({"done": true, "imported": imported, "skipped": skipped, "started": started, "warnings": warnings}))
}

fn pull_helper(sock: &str) -> Result<(), String> {
    let path = format!("/images/create?fromImage={HELPER_REPO}&tag={HELPER_TAG}");
    let _busy = BUSY.lock().unwrap_or_else(|e| e.into_inner());
    let (status, out) = call(sock, "POST", &path, None)?;
    match stream_error(&out) {
        Some(e) => Err(format!("pulling {HELPER_REPO}:{HELPER_TAG}: {e}")),
        None if status >= 300 => Err(format!("pulling {HELPER_REPO}:{HELPER_TAG}: {}", message(&out))),
        None => Ok(()),
    }
}

pub fn command(p: &Paths, args: &[String]) -> Result<(), String> {
    let Some(o) = parse(args)? else {
        print!("{USAGE}");
        return Ok(());
    };
    // Release builds abort on panic, which skips every destructor.
    std::panic::set_hook(Box::new(|i| {
        eprintln!("{i}");
        cleanup();
    }));
    let result = run(p, &o);
    cleanup();
    match result {
        Ok(v) if v["error"].is_null() => {
            if is_json() {
                emit(v);
            }
            Ok(())
        }
        Ok(v) => {
            if is_json() {
                emit(v);
                std::process::exit(1);
            }
            Err(v["error"].as_str().unwrap_or("import failed").to_string())
        }
        Err(e) if is_json() => {
            emit(json!({"error": e}));
            std::process::exit(1);
        }
        Err(e) => Err(e),
    }
}
