// Background daemon: boots the VM, then serves docker.sock, port forwards, DNS and control.
use crate::lists::Lists;
use crate::ports::{self, Ports};
use crate::problems::Problems;
use crate::pulse::{Ended, Pulse};
use crate::settings::Settings;
use crate::network::Network;
use crate::{comeback, disk, dns, home, lend, localhost, relay};
use crate::vm::{self, Config, Vm};
use crate::watch::{Batch, Watches};
use crate::Paths;
use serde_json::Value;
use std::collections::{HashMap, HashSet};
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr};
use std::os::fd::{AsRawFd, FromRawFd, RawFd};
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
use tokio::net::{TcpListener, TcpStream, UdpSocket, UnixListener, UnixStream};
use tokio::sync::mpsc::UnboundedReceiver;
use tokio::sync::watch;
use tokio::task::JoinHandle;

const PORT_DOCKER: u32 = 1024;
pub const PORT_DIAL: u32 = 1025;
pub const PORT_CONTROL: u32 = 1026;
const PORT_API: u32 = 1027;
const MAX_UDP_FLOWS: usize = 1024;
const CONTROL_TIMEOUT: Duration = Duration::from_secs(5);
const TRIM_TIMEOUT: Duration = Duration::from_secs(50);
const BOOT_TIMEOUT: Duration = Duration::from_secs(120);
const POLL_BOOT: Duration = Duration::from_millis(10);
const STOP_TIMEOUT: Duration = Duration::from_secs(30);
const WATCH_VM: Duration = Duration::from_secs(30);
const MAX_OPEN_FILES: u64 = 65536;
// Recheck even when a guest event is missed.
const IDLE_CHECK: Duration = Duration::from_secs(15);
// After a spike, macOS still charges the VM for memory Linux has freed. Give a following command
// a short chance to reuse the VM, then give the memory back while nothing is running.
const LARGE_VM: u64 = 1 << 30;
const LARGE_VM_IDLE: Duration = Duration::from_secs(10);

// The VM's own network address. A new one is no loss, so whatever isn't one gets replaced.
fn load_mac(path: &str) -> std::io::Result<String> {
    let valid = |m: &String| m.split(':').count() == 6 && m.split(':').all(|b| b.len() == 2 && u8::from_str_radix(b, 16).is_ok());
    if let Some(m) = std::fs::read_to_string(path).ok().map(|m| m.trim().to_string()).filter(valid) {
        return Ok(m);
    }
    let m = vm::new_mac();
    std::fs::write(path, &m)?;
    Ok(m)
}

pub async fn control_call(vm: &Vm, line: impl std::fmt::Display) -> Result<String, String> {
    control_call_within(vm, line, CONTROL_TIMEOUT).await
}

async fn control_call_within(vm: &Vm, line: impl std::fmt::Display, limit: Duration) -> Result<String, String> {
    let call = async {
        let mut s = vm.connect(PORT_CONTROL).await?;
        s.write_all(format!("{line}\n").as_bytes()).await.map_err(|e| e.to_string())?;
        let mut r = BufReader::new(s);
        let mut out = String::new();
        r.read_line(&mut out).await.map_err(|e| e.to_string())?;
        Ok(out.trim_end().to_string())
    };
    tokio::time::timeout(limit, call).await.map_err(|_| "the VM did not respond".to_string())?
}

/// What the guest last said about itself: Docker, its running containers, machines and their ports.
type Guest = watch::Receiver<Arc<Value>>;
/// The VM's address, as it is now.
type Address = watch::Receiver<Option<Ipv4Addr>>;

// The guest pushes its state whenever it changes, so an idle VM is never woken just to be asked.
async fn follow_guest(vm: Arc<Vm>, engine: Arc<Engine>, state: watch::Sender<Arc<Value>>) {
    let mut warned = false;
    let boot = SystemTime::now().duration_since(UNIX_EPOCH).unwrap_or_default().as_millis() as u64;
    loop {
        if let Ok(mut s) = vm.connect(PORT_CONTROL).await {
            if s.write_all(b"watch\n").await.is_ok() {
                let mut lines = BufReader::new(s).lines();
                while let Ok(Some(line)) = lines.next_line().await {
                    match serde_json::from_str::<Value>(&line) {
                        Ok(mut v) if v.is_object() => {
                            v["boot"] = boot.into();
                            if let Some(ip) = v["ip"].as_str().and_then(|ip| ip.parse().ok()) {
                                engine.moved(ip);
                            }
                            let old = state.send_replace(Arc::new(v));
                            // Something big may have been deleted, and the Mac should get the space back. Or it just did.
                            if ["images", "volumes", "cuts"].iter().any(|k| old[*k] != state.borrow()[*k]) {
                                engine.pulse.check();
                            }
                        }
                        _ if !warned => {
                            warned = true;
                            eprintln!("the VM image is older than this build, so ports won't be forwarded. Run scripts/build-image.sh");
                        }
                        _ => {}
                    }
                }
            }
        }
        tokio::time::sleep(Duration::from_secs(1)).await;
    }
}

fn is_empty(list: &Value) -> bool {
    list.as_array().is_some_and(Vec::is_empty)
}

/// The VM, which may be asleep. Whoever asks for it waits while it starts.
struct Engine {
    vm: watch::Sender<Option<Arc<Vm>>>,
    /// The VM's address. Known a moment after the VM is up, and most requests don't need it. macOS can give the
    /// VM another one.
    ip: watch::Sender<Option<Ipv4Addr>>,
    wanted: tokio::sync::Notify,
    docker_wanted: AtomicBool,
    asleep: AtomicBool,
    vm_pid: std::sync::OnceLock<i32>,
    watches: Arc<Watches>,
    /// kubectl can reach the cluster.
    k8s_port: AtomicBool,
    /// What this VM was started with.
    settings: std::sync::OnceLock<Value>,
    idle: watch::Sender<IdlePolicy>,
    problems: Problems,
    pulse: Pulse,
    ports: Ports,
}

impl Engine {
    async fn vm(&self) -> Option<Arc<Vm>> {
        self.wanted.notify_one();
        self.vm.subscribe().wait_for(Option::is_some).await.ok().and_then(|v| v.clone())
    }

    fn running(&self) -> Option<Arc<Vm>> {
        self.vm.borrow().clone()
    }

    /// Waits until the VM is completely up.
    async fn ready(&self) {
        self.wanted.notify_one();
        let _ = self.ip.subscribe().wait_for(Option::is_some).await;
    }

    fn moved(&self, ip: Ipv4Addr) {
        if self.ip.send_if_modified(|at| at.replace(ip) != Some(ip)) {
            eprintln!("the VM's address is now {ip}");
        }
    }

    fn status(&self) -> String {
        match *self.ip.borrow() {
            _ if STOPPING.load(Ordering::SeqCst) => "stopping".into(),
            Some(ip) => format!("running {ip}"),
            None if self.asleep.load(Ordering::SeqCst) => "asleep".into(),
            None => "starting".into(),
        }
    }
}

/// Who is using the engine, which decides when the VM may rest.
struct Activity {
    open: AtomicUsize,
    working: AtomicUsize,
    worked: AtomicBool,
    last: Mutex<Instant>,
    finished: tokio::sync::Notify,
}

/// One connection. Reads, like an app's polling and event stream, aren't work. Anything else is.
struct Client {
    activity: Arc<Activity>,
    working: bool,
    passive: bool,
}

impl Client {
    fn new(activity: &Arc<Activity>) -> Client {
        activity.open.fetch_add(1, Ordering::SeqCst);
        Client { activity: activity.clone(), working: false, passive: false }
    }

    /// Only listening for events. That needn't keep a VM awake in which nothing can happen.
    fn listen(&mut self) {
        if !std::mem::replace(&mut self.passive, true) {
            self.activity.open.fetch_sub(1, Ordering::SeqCst);
        }
    }

    fn work(&mut self) {
        if !std::mem::replace(&mut self.working, true) {
            self.activity.working.fetch_add(1, Ordering::SeqCst);
            self.activity.worked.store(true, Ordering::SeqCst);
        }
    }
}

impl Drop for Client {
    fn drop(&mut self) {
        *self.activity.last.lock().unwrap() = Instant::now();
        let disconnected = !self.passive && self.activity.open.fetch_sub(1, Ordering::SeqCst) == 1;
        let finished = self.working && self.activity.working.fetch_sub(1, Ordering::SeqCst) == 1;
        // The last Docker command can finish after the guest reports its last container gone.
        if disconnected || finished {
            self.activity.finished.notify_one();
        }
    }
}

#[derive(Clone, Copy, PartialEq)]
enum Rest {
    /// Nobody is connected: stop the VM until someone is.
    Sleep,
    /// Something is still listening, so only give back the memory that past work left behind.
    Restart,
}

#[derive(Clone, Copy, Default)]
struct IdlePolicy {
    after: Duration,
    automatic: bool,
}

impl IdlePolicy {
    fn from_settings(settings: &Settings) -> Self {
        Self { after: Duration::from_secs(settings.number("idle_secs")), automatic: settings.chosen("idle_secs").is_none() }
    }

    fn delay(self, rest: Rest, footprint: Option<u64>) -> Duration {
        // A read connection may still be transferring data. Never shorten its grace period.
        if self.automatic && rest == Rest::Sleep && footprint.is_some_and(|bytes| bytes >= LARGE_VM) {
            self.after.min(LARGE_VM_IDLE)
        } else {
            self.after
        }
    }
}

// The same charge Activity shows, including compressed memory. The configured VM size and RSS
// would both give the wrong answer here.
fn vm_footprint(pid: i32) -> Option<u64> {
    let mut info: libc::rusage_info_v4 = unsafe { std::mem::zeroed() };
    let ok = unsafe { libc::proc_pid_rusage(pid, libc::RUSAGE_INFO_V4, (&raw mut info).cast()) };
    (ok == 0).then_some(info.ri_phys_footprint)
}

fn has_work(g: &Value) -> bool {
    // Before the guest has said anything, nothing is known to be idle.
    !is_empty(&g["containers"]) || g["machines"].as_array().into_iter().flatten().any(|m| m["state"] == "running")
}

async fn idle_engine(vm: &Vm, mut guest: Guest, activity: &Activity, engine: &Engine) -> Rest {
    let mut policy = engine.idle.subscribe();
    let mut since = None;
    let mut check_in = Duration::ZERO;
    loop {
        // Start the clock when the last container or machine exits, even between periodic checks.
        tokio::select! {
            _ = tokio::time::sleep(check_in) => {},
            _ = activity.finished.notified() => {},
            Ok(()) = guest.changed() => {},
            Ok(()) = policy.changed() => {},
        }
        let setting = *policy.borrow_and_update();
        if setting.after.is_zero() {
            if policy.changed().await.is_err() {
                std::future::pending().await
            }
            since = None;
            check_in = Duration::ZERO;
            continue;
        }
        check_in = IDLE_CHECK;
        let g = guest.borrow_and_update().clone();
        if has_work(&g) {
            since = None;
            continue;
        }
        let empty = *since.get_or_insert_with(Instant::now);
        if activity.working.load(Ordering::SeqCst) > 0 {
            continue;
        }
        let rest = match activity.open.load(Ordering::SeqCst) {
            0 => Rest::Sleep,
            // A VM where nothing has been done is already small.
            _ if activity.worked.load(Ordering::SeqCst) => Rest::Restart,
            _ => continue,
        };
        let footprint = if setting.automatic { engine.vm_pid.get().copied().and_then(vm_footprint) } else { None };
        let patience = setting.delay(rest, footprint);
        let last = empty.max(*activity.last.lock().unwrap());
        let remaining = patience.saturating_sub(last.elapsed());
        if !remaining.is_zero() {
            check_in = remaining.min(IDLE_CHECK);
            continue;
        }
        // Stopping would kill anything running, so ask Docker itself before believing it's idle.
        let idle = control_call(vm, "machines").await.as_deref() == Ok("0")
            && control_call(vm, "k8s").await.as_deref() == Ok("0")
            && (g["docker"] != true || docker_get(vm, "/containers/json").await.is_some_and(|c| is_empty(&c)));
        // A command or a settings change could have arrived during those checks.
        if idle && !policy.has_changed().unwrap_or(true) && !has_work(&guest.borrow())
            && activity.working.load(Ordering::SeqCst) == 0 && *activity.last.lock().unwrap() <= last {
            return rest;
        }
        since = None;
    }
}

async fn serve_docker(engine: Arc<Engine>, l: Arc<UnixListener>, lists: Arc<Lists>, activity: Arc<Activity>) {
    loop {
        let Ok((c, _)) = l.accept().await else {
            tokio::time::sleep(Duration::from_millis(100)).await;
            continue;
        };
        let (engine, lists, mut client) = (engine.clone(), lists.clone(), Client::new(&activity));
        tokio::spawn(async move {
            if engine.asleep.load(Ordering::SeqCst) && !wake_for(&engine, &lists, &c).await {
                return;
            }
            engine.docker_wanted.store(true, Ordering::SeqCst);
            let Some(vm) = engine.vm().await else { return };
            let Ok(g) = vm.connect(PORT_DOCKER).await else { return engine.pulse.check() };
            let (mut first, mut follows) = (true, false);
            let (watches, socket, talk) = (engine.watches.clone(), c.as_raw_fd(), Mutex::new(ports::Talk::default()));
            let _ = relay::tunnel(c, g, |data| {
                if std::mem::take(&mut first) {
                    follows = follows_builds(data);
                    if follows || request_path(data).is_some_and(|p| p.starts_with("/events")) {
                        client.listen();
                    }
                }
                // A client may reuse one connection for reads and work.
                if !follows && !data.starts_with(b"GET ") && !data.starts_with(b"HEAD ") {
                    client.work();
                }
                let watches = may_read_files(data).then(|| watches.clone());
                let starts = talk.lock().unwrap().asked(data);
                let (engine, vm) = (&engine, &vm);
                async move {
                    if let Some(w) = watches {
                        w.before_command().await;
                    }
                    if let Some(container) = starts {
                        if let Some(why) = engine.ports.refusal(vm, &container).await {
                            ports::answer(socket, &why);
                            return Err(std::io::ErrorKind::AddrInUse.into());
                        }
                    }
                    Ok(())
                }
            }, |data| {
                talk.lock().unwrap().answered(&data, &engine.ports);
                relay::as_is(data)
            })
            .await;
        });
    }
}

/// Whether this is the app following the builds. It has to say so, because what it speaks with BuildKit
/// from then on looks the same as a build.
fn follows_builds(data: &[u8]) -> bool {
    data.starts_with(b"POST /grpc?listen ")
}

/// Whether a request can make something in the VM look at Mac files.
fn may_read_files(data: &[u8]) -> bool {
    let copies = |path: &str| path.starts_with("/containers/") && (path.contains("/archive") || path.ends_with("/export"));
    data.starts_with(b"POST ") || data.starts_with(b"PUT ") || (data.starts_with(b"GET ") && request_path(data).is_some_and(copies))
}

/// The path of a request that only reads, without its API version: "/containers/json?all=1".
fn request_path(head: &[u8]) -> Option<&str> {
    let line = std::str::from_utf8(head.split(|b| *b == b'\r').next()?).ok()?;
    let mut words = line.split(' ');
    if !matches!(words.next()?, "GET" | "HEAD") {
        return None;
    }
    let path = words.next()?;
    match path.strip_prefix("/v1.").and_then(|p| p.split_once('/')) {
        Some((version, _)) if version.bytes().all(|b| b.is_ascii_digit()) => Some(&path[3 + version.len() + 1..]),
        _ => Some(path),
    }
}

/// Identify the operation that woke Docker without logging container names or query strings.
fn kind_of(head: &[u8]) -> String {
    let line = String::from_utf8_lossy(head.split(|b| *b == b'\r').next().unwrap_or_default()).into_owned();
    let mut words = line.split(' ');
    let (method, path) = (words.next().unwrap_or_default(), words.next().unwrap_or_default());
    let part = path.split(['/', '?']).find(|p| !p.is_empty() && !p.starts_with("v1.")).unwrap_or_default();
    let operation = match request_path(head).and_then(|p| p.split('?').next()?.strip_prefix("/containers/")) {
        Some("json") => " (list)",
        Some(p) => match p.split_once('/') {
            Some((_, "json")) => " (inspect)",
            Some((_, "logs")) => " (logs)",
            Some((_, "stats")) => " (stats)",
            _ => "",
        },
        None => "",
    };
    format!("{method} /{part}{operation}")
}

/// Recognize common clients without putting arbitrary process names, paths or arguments in reports.
fn wake_client(c: &UnixStream) -> &'static str {
    let Some(pid) = c.peer_cred().ok().and_then(|cred| cred.pid()) else { return "unknown client" };
    let mut name = [0u8; 64];
    let n = unsafe { libc::proc_name(pid, name.as_mut_ptr().cast(), name.len() as u32) };
    match name.get(..n.max(0) as usize).unwrap_or_default() {
        b"Firdock" => "Firdock",
        b"docker" => "Docker CLI",
        b"docker-compose" => "Compose",
        b"docker-buildx" => "Buildx",
        _ => "other client",
    }
}

// Decides what a request does to a sleeping VM. Tools ask what's running all day long, and while the VM
// sleeps the answer is known: nothing. True means the VM is needed.
async fn wake_for(engine: &Engine, lists: &Lists, c: &UnixStream) -> bool {
    let mut head = vec![0u8; 4096];
    // Only looks, so the VM still gets the whole request if it's needed.
    let peeked = c
        .async_io(tokio::io::Interest::READABLE, || {
            let n = unsafe { libc::recv(c.as_raw_fd(), head.as_mut_ptr().cast(), head.len(), libc::MSG_PEEK) };
            usize::try_from(n).map_err(|_| std::io::Error::last_os_error())
        })
        .await;
    let Ok(n @ 1..) = peeked else { return false };
    let whole = head[..n].ends_with(b"\r\n\r\n");
    let path = request_path(&head[..n]).filter(|_| whole).unwrap_or_default();
    if path.starts_with("/events") && !path.contains("since") {
        // Nothing happens until something else wakes the VM.
        let _ = engine.vm.subscribe().wait_for(Option::is_some).await;
        return true;
    }
    let Some(reply) = lists.answer(path, head.starts_with(b"HEAD ")).await else {
        eprintln!("woken by {} from {}", kind_of(&head[..n]), wake_client(c));
        return true;
    };
    let _ = c.try_read(&mut head[..n]);
    let mut left = reply.as_bytes();
    while !left.is_empty() {
        if c.writable().await.is_err() {
            break;
        }
        match c.try_write(left) {
            Ok(n) => left = &left[n..],
            Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {}
            Err(_) => break,
        }
    }
    false
}

/// The status line, headers and body of an HTTP/1.0 reply from Docker.
pub async fn docker_ask(vm: &Vm, method: &str, path: &str) -> Option<(String, Vec<u8>)> {
    let link = vm.connect(PORT_DOCKER).await.ok()?;
    let (mut s, far) = UnixStream::pair().ok()?;
    tokio::spawn(relay::tunnel(far, link, relay::at_once, relay::as_is));
    s.write_all(format!("{method} {path} HTTP/1.0\r\nHost: docker\r\n\r\n").as_bytes()).await.ok()?;
    let mut buf = Vec::new();
    s.read_to_end(&mut buf).await.ok()?;
    let at = buf.windows(4).position(|w| w == b"\r\n\r\n")?;
    let body = buf.split_off(at + 4);
    let head = String::from_utf8(buf).ok()?.trim_end().to_string();
    (head.split(' ').nth(1) == Some("200")).then_some((head, body))
}

pub async fn docker_get(vm: &Vm, path: &str) -> Option<Value> {
    serde_json::from_slice(&docker_ask(vm, "GET", path).await?.1).ok()
}

#[derive(Clone, PartialEq, Eq, Hash, Debug)]
struct Forward {
    proto: String,
    bind: IpAddr,
    port: u16,
    target: String,
    /// The port on the VM's own address that leads to the same place.
    direct: Option<u16>,
}

fn wanted_forwards(containers: &Value, direct: &Value) -> HashSet<Forward> {
    let mut out = HashSet::new();
    for c in containers.as_array().into_iter().flatten() {
        for p in c["Ports"].as_array().into_iter().flatten() {
            let (Some(public), Some(proto)) = (p["PublicPort"].as_u64(), p["Type"].as_str()) else { continue };
            if proto != "tcp" && proto != "udp" {
                continue;
            }
            let ip = p["IP"].as_str().unwrap_or("127.0.0.1");
            let Ok(bind) = ip.parse::<IpAddr>() else { continue };
            let port = public as u16;
            let target = match bind {
                IpAddr::V6(a) if a.is_unspecified() => "::1".to_string(),
                a if a.is_unspecified() => "127.0.0.1".to_string(),
                _ => ip.to_string(),
            };
            let target = if target.contains(':') { format!("[{target}]:{port}") } else { format!("{target}:{port}") };
            let target = format!("{proto} {target}");
            let direct = direct[port.to_string()].as_u64().filter(|_| proto == "tcp").map(|p| p as u16);
            let f = Forward { proto: proto.into(), bind, port, target, direct };
            out.extend(ports::binds(bind).into_iter().map(|bind| Forward { bind, ..f.clone() }));
        }
    }
    out
}

// Unix seconds until which the direct way is skipped, because it just didn't work. macOS refuses it
// until the user allows Firdock on the local network, and some VPNs swallow it.
static DIRECT_BLOCKED: AtomicU64 = AtomicU64::new(0);
const DIRECT_TIMEOUT: Duration = Duration::from_millis(500);
const DIRECT_RETRY_SECS: u64 = 30;

/// A connection to the container over the VM's own address. `Err` means to go over vsock instead.
async fn connect_direct(to: SocketAddr) -> Result<Option<TcpStream>, ()> {
    let now = SystemTime::now().duration_since(UNIX_EPOCH).unwrap_or_default().as_secs();
    if now < DIRECT_BLOCKED.load(Ordering::Relaxed) {
        return Err(());
    }
    match tokio::time::timeout(DIRECT_TIMEOUT, TcpStream::connect(to)).await {
        Ok(Ok(s)) => Ok(Some(s)),
        // The VM answered: nothing in the container is listening.
        Ok(Err(e)) if e.kind() == std::io::ErrorKind::ConnectionRefused => Ok(None),
        _ => {
            DIRECT_BLOCKED.store(now + DIRECT_RETRY_SECS, Ordering::Relaxed);
            Err(())
        }
    }
}

async fn forward_tcp(vm: Arc<Vm>, watches: Arc<Watches>, l: TcpListener, target: String, direct: Option<(Address, u16)>, loopback_only: bool) {
    let _ours = l.local_addr().ok().filter(|_| loopback_only).map(|a| localhost::Ours::new(a.port()));
    loop {
        let Ok((c, peer)) = l.accept().await else {
            tokio::time::sleep(Duration::from_millis(100)).await;
            continue;
        };
        if loopback_only && !peer.ip().to_canonical().is_loopback() {
            continue;
        }
        let (vm, watches, target, mut direct) = (vm.clone(), watches.clone(), target.clone(), direct.clone());
        tokio::spawn(async move {
            let _ = c.set_nodelay(true);
            let to = direct.as_mut().and_then(|(ip, port)| Some(SocketAddr::new((*ip.borrow_and_update())?.into(), *port)));
            let dial = async {
                match to {
                    Some(to) => connect_direct(to).await,
                    None => Err(()),
                }
            };
            match tokio::join!(dial, watches.before_connection()).0 {
                Ok(Some(g)) => {
                    let _ = g.set_nodelay(true);
                    let Some((ip, _)) = &mut direct else { return };
                    tokio::select! {
                        _ = relay::relay(c, g, relay::at_once, relay::as_is) => {}
                        // The VM has another address, so nothing will ever come from this one again.
                        _ = ip.changed() => {}
                    }
                    return;
                }
                Ok(None) => return,
                Err(()) => {}
            }
            let Ok(mut g) = vm.connect(PORT_DIAL).await else { return };
            if g.write_all(format!("{target}\n").as_bytes()).await.is_ok() {
                let _ = relay::tunnel(c, g, relay::at_once, relay::as_is).await;
            }
        });
    }
}

// One framed vsock flow per client address, closed after an idle period.
async fn forward_udp(vm: Arc<Vm>, sock: Arc<UdpSocket>, target: String, loopback_only: bool) {
    let flows: Arc<Mutex<HashMap<SocketAddr, tokio::sync::mpsc::Sender<Vec<u8>>>>> = Default::default();
    let mut buf = vec![0u8; 65535];
    // Flows belong to this task, so aborting a forward releases its port at once.
    let mut tasks = tokio::task::JoinSet::new();
    while let Ok((n, peer)) = sock.recv_from(&mut buf).await {
        while tasks.try_join_next().is_some() {}
        if loopback_only && !peer.ip().to_canonical().is_loopback() {
            continue;
        }
        let existing = flows.lock().unwrap().get(&peer).cloned();
        let tx = match existing {
            Some(tx) if !tx.is_closed() => tx,
            _ => {
                if flows.lock().unwrap().len() >= MAX_UDP_FLOWS {
                    continue;
                }
                let (tx, rx) = tokio::sync::mpsc::channel(256);
                flows.lock().unwrap().insert(peer, tx.clone());
                let (vm, sock, target, flows) = (vm.clone(), sock.clone(), target.clone(), Arc::downgrade(&flows));
                tasks.spawn(async move {
                    let _ = udp_flow(vm, sock, peer, target, rx).await;
                    if let Some(f) = flows.upgrade() {
                        f.lock().unwrap().remove(&peer);
                    }
                });
                tx
            }
        };
        let _ = tx.try_send(buf[..n].to_vec());
    }
}

async fn udp_flow(
    vm: Arc<Vm>,
    sock: Arc<UdpSocket>,
    peer: SocketAddr,
    target: String,
    mut rx: tokio::sync::mpsc::Receiver<Vec<u8>>,
) -> std::io::Result<()> {
    let mut g = vm.connect(PORT_DIAL).await.map_err(std::io::Error::other)?;
    g.write_all(format!("{target}\n").as_bytes()).await?;
    let (mut rd, mut wr) = g.into_split();
    let last = Mutex::new(tokio::time::Instant::now());
    let seen = || *last.lock().unwrap() = tokio::time::Instant::now();
    // Each way goes on by itself. Whatever interrupts reading a length halfway would lose the place in the stream.
    let there = async {
        while let Some(m) = rx.recv().await {
            seen();
            wr.write_u16(m.len() as u16).await?;
            wr.write_all(&m).await?;
        }
        Ok(())
    };
    let back = async {
        loop {
            let mut data = vec![0; rd.read_u16().await? as usize];
            rd.read_exact(&mut data).await?;
            seen();
            let _ = sock.send_to(&data, peer).await;
        }
    };
    tokio::select! {
        r = there => r,
        r = back => r,
        _ = relay::quiet(&last) => Ok(()),
    }
}

async fn open_forward(vm: &Arc<Vm>, watches: &Arc<Watches>, ip: &Address, f: &Forward) -> std::io::Result<JoinHandle<()>> {
    let (vm, watches, target) = (vm.clone(), watches.clone(), f.target.clone());
    let direct = f.direct.map(|p| (ip.clone(), p));
    let binds = ports::place(f.bind, f.port);
    if f.proto == "tcp" {
        let l = TcpListener::bind(binds.0).await?;
        Ok(tokio::spawn(forward_tcp(vm, watches, l, target, direct, binds.1)))
    } else {
        let s = Arc::new(UdpSocket::bind(binds.0).await?);
        Ok(tokio::spawn(forward_udp(vm, s, target, binds.1)))
    }
}

// Machines listen on their own loopback, reached through the agent's namespace dial.
fn machine_forwards(ports: &Value) -> HashSet<Forward> {
    let mut out = HashSet::new();
    for p in ports.as_array().into_iter().flatten() {
        let (Some(m), Some(proto), Some(port)) = (p["machine"].as_str(), p["proto"].as_str(), p["port"].as_u64()) else { continue };
        let target = format!("m{proto} {m} {port}");
        for bind in [IpAddr::V4(Ipv4Addr::LOCALHOST), IpAddr::V6(Ipv6Addr::LOCALHOST)] {
            out.insert(Forward { proto: proto.into(), bind, port: port as u16, target: target.clone(), direct: None });
        }
    }
    out
}

// The cluster's load balancers, node ports and Ingress.
fn cluster_forwards(ports: &Value) -> HashSet<Forward> {
    let mut out = HashSet::new();
    for p in ports.as_array().into_iter().flatten() {
        let (Some(proto), Some(port), Some(to)) = (p["proto"].as_str(), p["port"].as_u64(), p["to"].as_str()) else { continue };
        for bind in [IpAddr::V4(Ipv4Addr::LOCALHOST), IpAddr::V6(Ipv6Addr::LOCALHOST)] {
            out.insert(Forward { proto: proto.into(), bind, port: port as u16, target: format!("svc {proto} {to}"), direct: None });
        }
    }
    out
}

// The cluster's API on localhost. Like Docker's socket it's there while the VM sleeps, and wakes it up.
async fn serve_cluster(engine: Arc<Engine>, mut guest: Guest, activity: Arc<Activity>) {
    let port = crate::channel::k8s_port();
    let mut warned = false;
    while guest.wait_for(|g| g["k8s"].is_object()).await.is_ok() {
        let l = match TcpListener::bind((Ipv4Addr::LOCALHOST, port)).await {
            Ok(l) => l,
            Err(e) => {
                if !std::mem::replace(&mut warned, true) {
                    eprintln!("kubectl can't reach the cluster on port {port}: {e}");
                }
                tokio::time::sleep(FORWARD_RETRY).await;
                continue;
            }
        };
        engine.k8s_port.store(true, Ordering::SeqCst);
        loop {
            tokio::select! {
                c = l.accept() => match c {
                    Ok((c, _)) => drop(tokio::spawn(cluster_client(c, engine.clone(), Client::new(&activity)))),
                    Err(_) => tokio::time::sleep(Duration::from_millis(100)).await,
                },
                _ = async { guest.wait_for(|g| !g["k8s"].is_object()).await.is_ok() } => break,
            }
        }
        engine.k8s_port.store(false, Ordering::SeqCst);
    }
}

async fn cluster_client(c: TcpStream, engine: Arc<Engine>, mut client: Client) {
    client.work();
    let _ = c.set_nodelay(true);
    let Some(vm) = engine.vm().await else { return };
    engine.watches.before_connection().await;
    let Ok(mut g) = vm.connect(PORT_DIAL).await else { return };
    if g.write_all(b"k8s\n").await.is_ok() {
        let _ = relay::tunnel(c, g, relay::at_once, relay::as_is).await;
    }
}

#[derive(Default)]
struct Forwards {
    active: HashMap<Forward, JoinHandle<()>>,
    /// Ports that something else has, each with why.
    failed: HashMap<(String, u16), String>,
}

async fn reconcile(vm: &Arc<Vm>, engine: &Engine, ip: &Address, f: &mut Forwards, mut want: HashSet<Forward>, machines: HashSet<Forward>) {
    // A container that already publishes a port wins over a machine listening on it.
    // Check against containers only: a machine's IPv4 and IPv6 forwards mustn't block each other.
    let taken: HashSet<(String, u16)> = want.iter().map(|w| (w.proto.clone(), w.port)).collect();
    want.extend(machines.into_iter().filter(|m| !taken.contains(&(m.proto.clone(), m.port))));
    let gone: Vec<Forward> = f.active.keys().filter(|x| !want.contains(*x)).cloned().collect();
    for x in gone {
        if let Some(h) = f.active.remove(&x) {
            h.abort();
            // Wait, so the port is free if the same one is being opened again below.
            let _ = h.await;
            eprintln!("forward closed: {} {}:{}", x.proto, x.bind, x.port);
        }
    }
    let before = std::mem::take(&mut f.failed);
    for x in want {
        if f.active.contains_key(&x) {
            continue;
        }
        // Keep retrying: whatever holds the port may go away.
        match open_forward(vm, &engine.watches, ip, &x).await {
            Ok(h) => {
                eprintln!("forward open: {} {}:{} -> {}", x.proto, x.bind, x.port, x.target);
                f.active.insert(x, h);
            }
            Err(e) => {
                let port = (x.proto.clone(), x.port);
                let why = match before.get(&port).or(f.failed.get(&port)) {
                    Some(why) => why.clone(),
                    None => ports::not_reachable(&x.proto, x.port, &e).await,
                };
                f.failed.insert(port, why);
            }
        }
    }
    *engine.ports.ours.lock().unwrap() = f.active.keys().map(|x| (x.proto.clone(), x.port)).collect();
    let about = |(proto, port): &(String, u16)| format!("port {port}/{proto}");
    for port in before.keys().filter(|p| !f.failed.contains_key(p)) {
        engine.problems.solved(&about(port), &format!("{} is no longer a problem", about(port)));
    }
    for (port, why) in &f.failed {
        engine.problems.found(&about(port), why.clone());
    }
}

// Tells the guest's kernel about the Mac's files. What it doesn't hear of it goes on trusting, so each batch
// is sent until it's answered.
async fn tell_guest(vm: Arc<Vm>, engine: Arc<Engine>, mut rx: UnboundedReceiver<Batch>) {
    let watches = &engine.watches;
    let mut next = None;
    loop {
        if let Ok(mut s) = vm.connect(PORT_CONTROL).await {
            if s.write_all(b"mac\n").await.is_ok() {
                let (rd, mut wr) = s.into_split();
                let mut lines = BufReader::new(rd).lines();
                loop {
                    let batch: Batch = match next.take() {
                        Some(b) => b,
                        None => tokio::select! {
                            b = rx.recv() => match b {
                                Some(b) => b,
                                None => return,
                            },
                            l = lines.next_line() => match l {
                                Ok(Some(l)) => {
                                    watches.heard(&l);
                                    continue;
                                }
                                _ => break,
                            },
                        },
                    };
                    let text = batch.lines.iter().map(|l| format!("{l}\n")).collect::<String>() + "\n";
                    let mut done = false;
                    if wr.write_all(text.as_bytes()).await.is_ok() {
                        while let Ok(Some(l)) = lines.next_line().await {
                            watches.heard(&l);
                            if l.starts_with("ok") {
                                done = true;
                                break;
                            }
                        }
                    }
                    if !done {
                        next = Some(batch);
                        break;
                    }
                    for d in batch.done {
                        let _ = d.send(());
                    }
                }
                // The guest never ends this by itself.
                engine.pulse.check();
            }
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
}

const FORWARD_RETRY: Duration = Duration::from_secs(2);

async fn watch_ports(vm: Arc<Vm>, engine: Arc<Engine>, ip: Address, mut guest: Guest) {
    let mut f = Forwards::default();
    loop {
        let g = guest.borrow_and_update().clone();
        engine.watches.update(g["mac"].as_array().into_iter().flatten().filter_map(|r| r.as_str().map(String::from)).collect());
        match g["down"].as_str() {
            Some(why) => engine.problems.found("docker", why.into()),
            None => engine.problems.solved("docker", "Docker works again"),
        }
        // The cluster was told to open its ports. What listens in a machine just does.
        let mut others = cluster_forwards(&g["k8s"]["ports"]);
        let taken: HashSet<(String, u16)> = others.iter().map(|x| (x.proto.clone(), x.port)).collect();
        others.extend(machine_forwards(&g["ports"]).into_iter().filter(|m| !taken.contains(&(m.proto.clone(), m.port))));
        reconcile(&vm, &engine, &ip, &mut f, wanted_forwards(&g["containers"], &g["direct"]), others).await;
        // Whatever holds a port may go away, so only failed forwards need a timer.
        let retry = async {
            match f.failed.is_empty() {
                true => std::future::pending().await,
                false => tokio::time::sleep(FORWARD_RETRY).await,
            }
        };
        tokio::select! {
            r = guest.changed() => if r.is_err() { return },
            _ = retry => {}
        }
    }
}

// Passes the state to the app each time it changes, until the app hangs up.
async fn follow_state(mut c: UnixStream, engine: Arc<Engine>, mut guest: Guest) {
    loop {
        let line = overview(&engine, &guest.borrow_and_update());
        if c.write_all(line.as_bytes()).await.is_err() {
            return;
        }
        tokio::select! {
            r = guest.changed() => if r.is_err() { return },
            _ = c.read_u8() => return,
        }
    }
}

fn overview(engine: &Engine, g: &Value) -> String {
    let v = serde_json::json!({
        "ip": engine.ip.borrow().map(|ip| ip.to_string()),
        "asleep": engine.asleep.load(Ordering::SeqCst),
        "vm_pid": engine.vm_pid.get(),
        "docker": g["docker"] == true,
        // Docker didn't start with the user's daemon.json, and runs without it.
        "refused": g["refused"] == true,
        "settings": engine.settings.get(),
        "machines": g["machines"],
        // The addresses that names lead to here. Null without a network of our own: then they lead to the VM.
        "domains": g["domains"],
        "k8s": g["k8s"],
        "k8s_port": engine.k8s_port.load(Ordering::SeqCst),
        // The counters start over with each VM, so they only mean something together with it.
        "boot": g["boot"],
        "changes": g["changes"],
        "images": g["images"],
        "volumes": g["volumes"],
        "networks": g["networks"],
        "problems": engine.problems.list(),
    });
    format!("{v}\n")
}

// The app's window needs to know what there is, so for it Docker is started if nothing is known.
async fn all_lists(engine: &Engine, guest: &Guest, lists: &Lists) -> Option<Value> {
    let kinds = ["containers", "images", "volumes", "networks"];
    let g = guest.borrow().clone();
    if let Some(l) = lists.get(engine.running().as_deref(), &g, &kinds).await {
        return Some(l);
    }
    engine.docker_wanted.store(true, Ordering::SeqCst);
    let vm = engine.vm().await?;
    // Any request starts Docker. The guest then reports what it found.
    docker_get(&vm, "/version").await?;
    let g = tokio::time::timeout(BOOT_TIMEOUT, guest.clone().wait_for(|g| g["changes"].as_u64() > Some(0))).await.ok()?.ok()?.clone();
    lists.get(Some(&vm), &g, &kinds).await
}

/// The address that a container or machine has here itself (crates/agent/src/own.rs). An exact name comes first, then
/// wildcards from the most specific one down.
fn own_address(domains: &Value, name: &str) -> Option<Ipv4Addr> {
    let find = |d: &str| domains[d].as_str()?.parse().ok();
    find(name).or_else(|| {
        let mut rest = name;
        while let Some((_, parent)) = rest.split_once('.') {
            if let Some(ip) = find(&format!("*.{parent}")) {
                return Some(ip);
            }
            rest = parent;
        }
        None
    })
}

// Every name under the suffix leads to the VM, where the edge proxy picks the container, unless it's one of a container
// that has an address of its own.
async fn dns_server(ip: &Address, guest: &Guest) -> std::io::Result<()> {
    let s = UdpSocket::bind((Ipv4Addr::LOCALHOST, crate::channel::dns_port())).await?;
    let mut buf = [0u8; 1500];
    loop {
        let (n, peer) = s.recv_from(&mut buf).await?;
        let now = *ip.borrow();
        if let (Some((name, end, qtype)), Some(ip)) = (dns::question(&buf[..n]), now) {
            if dns::is_local(&name) {
                let ip = own_address(&guest.borrow()["domains"], &name).unwrap_or(ip);
                let _ = s.send_to(&dns::answer(&buf[..n], end, qtype, ip.octets()), peer).await;
            }
        }
    }
}

// Shuts the VM down, and keeps its lists for while it's off. A Docker that doesn't answer isn't waited for.
async fn put_away(vm: &Vm, guest: &Guest, lists: &Lists) {
    STOPPING.store(true, Ordering::SeqCst);
    let g = guest.borrow().clone();
    let _ = tokio::time::timeout(CONTROL_TIMEOUT, lists.save(vm, &g)).await;
    stop(vm).await;
}

async fn stop(vm: &Vm) {
    STOPPING.store(true, Ordering::SeqCst);
    let _ = control_call(vm, "shutdown").await;
    let begin = Instant::now();
    while begin.elapsed() < STOP_TIMEOUT {
        if !vm.running().await {
            return;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    eprintln!("guest did not power off, forcing stop");
    vm.force_stop().await;
}

async fn serve_control(engine: Arc<Engine>, l: Arc<UnixListener>, guest: Guest, lists: Arc<Lists>, activity: Arc<Activity>) {
    let (stopped_tx, mut stopped) = tokio::sync::mpsc::channel::<()>(1);
    loop {
        let c = tokio::select! {
            c = l.accept() => c,
            _ = stopped.recv() => return,
        };
        let Ok((c, _)) = c else {
            tokio::time::sleep(Duration::from_millis(100)).await;
            continue;
        };
        // Each request gets its own task, so one silent client can't block `stop`.
        let (engine, stopped_tx) = (engine.clone(), stopped_tx.clone());
        let (guest, lists, activity) = (guest.clone(), lists.clone(), activity.clone());
        tokio::spawn(async move {
            let (mut rd, mut wr) = c.into_split();
            let mut line = String::new();
            {
                let mut reader = BufReader::new(&mut rd);
                let read = reader.read_line(&mut line);
                if !tokio::time::timeout(CONTROL_TIMEOUT, read).await.is_ok_and(|r| r.is_ok()) {
                    return;
                }
            }
            match line.trim() {
                "status" => {
                    if engine.ip.borrow().is_some() && !STOPPING.load(Ordering::SeqCst) {
                        engine.pulse.fresh().await;
                    }
                    let lines: Vec<String> = std::iter::once(engine.status()).chain(engine.problems.list()).collect();
                    let _ = wr.write_all(format!("{}\n", lines.join("\n")).as_bytes()).await;
                }
                // `firdock config` has changed something. The rest counts when the VM next starts.
                "settings" => {
                    engine.idle.send_replace(IdlePolicy::from_settings(&Settings::load(&crate::channel::home())));
                    let _ = wr.write_all(b"ok\n").await;
                }
                "wake" => {
                    if engine.asleep.load(Ordering::SeqCst) {
                        eprintln!("woken by explicit start");
                    }
                    engine.ready().await;
                    let _ = wr.write_all(format!("{}\n", engine.status()).as_bytes()).await;
                }
                "state" => {
                    let line = overview(&engine, &guest.borrow());
                    let _ = wr.write_all(line.as_bytes()).await;
                }
                // What everything uses. Whoever looks on neither wakes the VM nor keeps it awake.
                ask if ask.split(' ').next() == Some("usage") => {
                    let Some(vm) = engine.running() else { return };
                    if let Ok(usage) = control_call(&vm, ask).await {
                        let _ = wr.write_all(usage.as_bytes()).await;
                    }
                }
                // Someone has deleted something, and wants to know what the Mac got back.
                "trim" => {
                    let Some(vm) = engine.running() else { return };
                    let done = control_call_within(&vm, "trim", TRIM_TIMEOUT).await.is_ok();
                    let _ = wr.write_all(format!("{done}\n").as_bytes()).await;
                }
                // For the menu, which never starts Docker just to look.
                "containers" => {
                    let g = guest.borrow().clone();
                    let list = match lists.get(engine.running().as_deref(), &g, &["containers"]).await {
                        Some(l) => l["containers"].to_string(),
                        None if g["docker"] == true => return,
                        None => "[]".into(),
                    };
                    let _ = wr.write_all(list.as_bytes()).await;
                }
                "lists" => {
                    if let Some(l) = all_lists(&engine, &guest, &lists).await {
                        let _ = wr.write_all(l.to_string().as_bytes()).await;
                    }
                }
                "watch" => {
                    let Ok(c) = rd.reunite(wr) else { return };
                    follow_state(c, engine, guest).await;
                }
                "ca" => {
                    let Some(vm) = engine.vm().await else { return };
                    let ca = control_call(&vm, "ca").await.unwrap_or_default().replace("\\n", "\n");
                    let _ = wr.write_all(ca.as_bytes()).await;
                }
                // Hands the connection to the agent's API, for machine commands and shells.
                "agent" => {
                    // Creating a machine takes a while before anything runs in it.
                    let mut client = Client::new(&activity);
                    client.work();
                    let Ok(mut c) = rd.reunite(wr) else { return };
                    let Some(vm) = engine.vm().await else { return };
                    let Ok(g) = vm.connect(PORT_API).await else { return };
                    if c.write_all(b"ok\n").await.is_ok() {
                        let _ = relay::tunnel(c, g, relay::at_once, relay::as_is).await;
                    }
                }
                "stop" => {
                    if !engine.asleep.load(Ordering::SeqCst) {
                        if let Some(vm) = engine.vm().await {
                            put_away(&vm, &guest, &lists).await;
                        }
                    }
                    let _ = wr.write_all(b"stopped\n").await;
                    let _ = stopped_tx.send(()).await;
                }
                _ => {}
            }
        });
    }
}

static STOPPING: AtomicBool = AtomicBool::new(false);

// A guest that powered itself off must not leave `status` saying "running". macOS reports it, and
// the slow check is there in case that report never comes.
async fn watch_vm(vm: &Vm) {
    while vm.running().await {
        let _ = tokio::time::timeout(WATCH_VM, vm.stopped()).await;
    }
    // Being told to stop isn't a failure. Whoever asked is still waiting for `stop` to finish.
    if STOPPING.load(Ordering::SeqCst) {
        std::future::pending().await
    }
}

fn raise_file_limit() {
    unsafe {
        let mut l: libc::rlimit = std::mem::zeroed();
        if libc::getrlimit(libc::RLIMIT_NOFILE, &mut l) == 0 {
            l.rlim_cur = l.rlim_max.min(MAX_OPEN_FILES);
            libc::setrlimit(libc::RLIMIT_NOFILE, &l);
        }
    }
}

pub async fn run(p: Paths) -> Result<(), String> {
    if !vm::supported() {
        return Err("Virtualization.framework is not available on this Mac".into());
    }
    let e = |err: std::io::Error| err.to_string();
    raise_file_limit();
    // Sockets and disks here give full control of the VM, so they're for this user only.
    unsafe { libc::umask(0o077) };
    home::prepare(&p)?;
    let lock = home::lock(&p)?;
    // The app finds this daemon's VM process (and its memory) through it.
    std::fs::write(format!("{}/run/daemon.pid", p.home), std::process::id().to_string()).map_err(|e| home::unusable(&p, &e))?;
    home::check_image(&p)?;
    let mut settings = Settings::load(&p.home);

    let (control, docker) = listeners(&p).map_err(|e| home::unusable(&p, &e))?;
    let asleep = std::env::var_os(ASLEEP).is_some();
    let (tell, told) = tokio::sync::mpsc::unbounded_channel();
    let watches = Arc::new(Watches::new(&format!("{}/run/markers", p.home), tell));
    let engine = Arc::new(Engine { vm: watch::Sender::new(None), k8s_port: false.into(), ip: watch::Sender::new(None), wanted: Default::default(), docker_wanted: false.into(), asleep: asleep.into(), vm_pid: Default::default(), watches, settings: Default::default(), idle: watch::Sender::new(IdlePolicy::default()), problems: Default::default(), pulse: Pulse::new().map_err(e)?, ports: Default::default() });
    if let Some(text) = comeback::news(&p.console_log) {
        engine.problems.found("crash", text);
    }
    let activity = Arc::new(Activity { open: 0.into(), working: 0.into(), worked: false.into(), last: Instant::now().into(), finished: Default::default() });
    let lists = Arc::new(Lists::load(format!("{}/run/lists.json", p.home)));
    let (state, guest) = watch::channel(Arc::new(serde_json::json!({"machines": lists.last("machines").await, "k8s": lists.last("k8s").await, "boot": 0})));
    tokio::spawn(crate::ssh::follow(p.home.clone(), guest.clone()));
    // Both sockets answer from the start. Whoever needs the VM waits for it.
    let mut serving_docker = tokio::spawn(serve_docker(engine.clone(), docker.clone(), lists.clone(), activity.clone()));
    let mut serving = tokio::spawn(serve_control(engine.clone(), control.clone(), guest.clone(), lists.clone(), activity.clone()));
    tokio::spawn(serve_cluster(engine.clone(), guest.clone(), activity.clone()));
    let mut term = tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate()).map_err(e)?;
    // However this ends, the sockets go with it. Starting over keeps them, because nothing is dropped then.
    let _files = SocketFiles([p.control_sock.clone(), p.docker_sock.clone()]);
    if asleep {
        eprintln!("asleep until Docker or a machine is used");
        let woken = tokio::select! {
            _ = engine.wanted.notified() => true,
            _ = &mut serving => false,
            _ = term.recv() => false,
            _ = tokio::signal::ctrl_c() => false,
        };
        if !woken {
            eprintln!("stopped");
            return Ok(());
        }
        engine.asleep.store(false, Ordering::SeqCst);
        settings = Settings::load(&p.home);
    }

    let format_data = disk::prepare(&p.data, settings.chosen("disk_gib"), settings.number("disk_gib"))?;
    let mut lender = lend::start();
    let mut cfg = Config {
        kernel: p.kernel.clone(),
        rootfs: p.rootfs.clone(),
        data: p.data.clone(),
        config_dir: p.config_dir.clone(),
        console_log: p.console_log.clone(),
        mac: load_mac(&p.mac_file).map_err(e)?,
        cpus: 0,
        memory: 0,
        format_data,
        fast_disk: false,
        repair: std::env::var_os(disk::REPAIR).is_some(),
        docker: engine.docker_wanted.load(Ordering::SeqCst),
        docker_sock: p.docker_sock.clone(),
        proxies: lender.proxies(),
        network: if settings.is("network", "shared") { None } else { Network::make(&p.home, settings.chosen_network()) },
    };
    // What the last VM said stays, because it may tell why it ended.
    let _ = std::fs::rename(&p.console_log, crate::log::old(&p.console_log));
    // A VM that was just stopped can still hold the disks for a moment, which macOS reports as an
    // invalid attachment. Starting again right after a stop must not fail on that.
    let mut tries = 0;
    let begin = Instant::now();
    let vm = loop {
        (cfg.cpus, cfg.memory, cfg.fast_disk) = (settings.number("cpus") as usize, settings.number("memory_gib") << 30, settings.is("disk_sync", "fsync"));
        match Vm::start(&cfg).await {
            Ok(vm) => break vm,
            Err(e) if tries < 20 && e.contains("storage device attachment is invalid") => {
                tries += 1;
                tokio::time::sleep(Duration::from_millis(500)).await;
            }
            Err(e) if e.contains("storage device attachment is invalid") => {
                return Err(format!("another program has Docker's disk {} open, maybe a second Firdock with the same disk. Two of them would destroy it, so this one doesn't start.", p.data));
            }
            // Whatever is wrong with them, the VM comes first.
            Err(e) if !settings.is_default() => {
                eprintln!("the VM doesn't start with these settings, so it gets the defaults: {e}");
                settings.fall_back(&e);
            }
            Err(e) => return Err(e),
        }
    };
    settings.problems.iter().for_each(|p| eprintln!("settings: {p}"));
    let _ = engine.settings.set(settings.of_vm());
    engine.idle.send_replace(IdlePolicy::from_settings(&settings));
    eprintln!("VM started in {} ms", begin.elapsed().as_millis());
    let booting = Instant::now();

    let ip = loop {
        // The guest names that folder in its messages.
        if let Ok(ip) = control_call(&vm, format!("ip {}", p.config_dir)).await {
            // The guest answers, so whoever is waiting for the VM can go ahead.
            engine.vm.send_if_modified(|v| v.replace(vm.clone()).is_none());
            if let Ok(ip) = ip.parse() {
                break ip;
            }
        }
        if !vm.running().await {
            if std::fs::metadata(&p.console_log).is_ok_and(|m| m.len() == 0) {
                return Err(format!("the VM stopped before Linux said a word, so {} may be damaged. {}", p.kernel, home::REINSTALL));
            }
            let last = comeback::last_words(&p.console_log).unwrap_or("it stopped while starting".into());
            return Err(format!("the VM didn't start: {last}. See {}", p.console_log));
        }
        if booting.elapsed() > BOOT_TIMEOUT && comeback::is_checking(&p.console_log) {
            // All of the disk is looked through after an error, and that takes as long as it takes.
            engine.problems.found("check", "Docker's disk is being checked after an error. With a lot on it, that takes some minutes".into());
            tokio::time::sleep(Duration::from_secs(1)).await;
        } else if booting.elapsed() > BOOT_TIMEOUT {
            vm.force_stop().await;
            return Err(format!("the VM didn't finish starting within {} seconds. See {}", BOOT_TIMEOUT.as_secs(), p.console_log));
        }
        tokio::time::sleep(POLL_BOOT).await;
    };
    eprintln!("guest ready at {ip} in {} ms", begin.elapsed().as_millis());

    if let Some(pid) = vm_pid(&p.data) {
        let _ = engine.vm_pid.set(pid);
        engine.watches.set_vm(pid);
    }
    engine.ip.send_replace(Some(ip));
    engine.problems.solved("check", "Docker's disk has been checked");
    // The app shows the address.
    state.send_modify(|_| {});
    tokio::spawn(lender.serve(vm.clone()));
    tokio::spawn(follow_guest(vm.clone(), engine.clone(), state));
    tokio::spawn(tell_guest(vm.clone(), engine.clone(), told));
    tokio::spawn(localhost::serve(vm.clone()));
    let ip = engine.ip.subscribe();
    tokio::spawn(watch_ports(vm.clone(), engine.clone(), ip.clone(), guest.clone()));
    let names = guest.clone();
    // Something else may hold the port for now, so keep trying instead of losing domains until restart.
    tokio::spawn(async move {
        let mut logged = false;
        loop {
            if let Err(e) = dns_server(&ip, &names).await {
                if !logged {
                    eprintln!("DNS server: {e}");
                    logged = true;
                }
            }
            tokio::time::sleep(Duration::from_secs(5)).await;
        }
    });

    let why = loop {
        let rest = tokio::select! {
            r = idle_engine(&vm, guest.clone(), &activity, &engine) => r,
            _ = &mut serving => break None,
            _ = watch_vm(&vm) => break Some("the old one stopped by itself"),
            ended = engine.pulse.follow(&p, &engine.problems, || guest.borrow()["cuts"].as_u64().unwrap_or(0), |line| control_call(&vm, line)) => break Some(match ended {
                Ended::StartedOver => "Linux in the old one crashed",
                Ended::CanBeWritten => "Docker's disk couldn't be written, and now it can",
                Ended::DriveGone => {
                    vm.force_stop().await;
                    return Err(format!("the drive with Firdock's folder {} is gone, so the VM has been switched off.", p.home));
                }
            }),
            _ = term.recv() => break None,
            _ = tokio::signal::ctrl_c() => break None,
        };
        // Someone has deleted the disk, so all that's on it ends with this VM.
        if !std::path::Path::new(&p.data).exists() {
            continue;
        }
        // From here on new clients wait in the socket's queue, for the VM that comes after this one.
        serving_docker.abort();
        let _ = (&mut serving_docker).await;
        let someone = match rest {
            Rest::Sleep => &activity.open,
            Rest::Restart => &activity.working,
        };
        if someone.load(Ordering::SeqCst) > 0 {
            // One got in just before.
            serving_docker = tokio::spawn(serve_docker(engine.clone(), docker.clone(), lists.clone(), activity.clone()));
            continue;
        }
        put_away(&vm, &guest, &lists).await;
        eprintln!("idle, {}", if rest == Rest::Sleep { "going to sleep" } else { "restarting to give memory back" });
        drop(lock);
        return Err(format!("could not restart: {}", start_over(rest, &control, &docker, None)));
    };
    let Some(why) = why else {
        if vm.running().await {
            put_away(&vm, &guest, &lists).await;
        }
        eprintln!("stopped");
        return Ok(());
    };
    eprintln!("starting a new VM, because {why}");
    if vm.running().await {
        stop(&vm).await;
    }
    let Some(crashes) = comeback::again() else { return Err(comeback::gave_up(&p.console_log)) };
    drop(lock);
    Err(format!("could not start the VM again: {}", start_over(Rest::Restart, &control, &docker, Some((crashes, why)))))
}

struct SocketFiles([String; 2]);

impl Drop for SocketFiles {
    fn drop(&mut self) {
        for f in &self.0 {
            let _ = std::fs::remove_file(f);
        }
    }
}

extern "C" {
    // libSystem: the processes that have a file open.
    fn proc_listpidspath(kind: u32, info: u32, path: *const libc::c_char, flags: u32, pids: *mut libc::c_void, size: libc::c_int) -> libc::c_int;
}

/// The process macOS runs this VM in, which is the one charged for its memory. Every app with a VM has
/// one with the same name, so it's found by the disk it has open.
fn vm_pid(disk: &str) -> Option<i32> {
    const PROC_ALL_PIDS: u32 = 1;
    let path = std::ffi::CString::new(disk).ok()?;
    let mut pids = [0i32; 16];
    let size = std::mem::size_of_val(&pids) as libc::c_int;
    let n = unsafe { proc_listpidspath(PROC_ALL_PIDS, 0, path.as_ptr(), 0, pids.as_mut_ptr().cast(), size) };
    let n = usize::try_from(n).ok()? / std::mem::size_of::<i32>();
    pids[..n.min(pids.len())].iter().copied().find(|p| *p > 0 && *p != std::process::id() as i32)
}

const ASLEEP: &str = "FIRDOCK_ASLEEP";
const SOCKETS: &str = "FIRDOCK_SOCKETS";

// The sockets outlive the VM and this process image, so a client never finds nobody listening.
fn listeners(p: &Paths) -> std::io::Result<(Arc<UnixListener>, Arc<UnixListener>)> {
    let handed = std::env::var(SOCKETS).unwrap_or_default();
    let mut handed = handed.split(',').map(|f| f.parse::<RawFd>().ok());
    let mut listen = |path: &str| {
        if let Some(l) = handed.next().flatten().and_then(|fd| inherited(fd, path)) {
            return UnixListener::from_std(l).map(Arc::new);
        }
        let _ = std::fs::remove_file(path);
        UnixListener::bind(path).map(Arc::new)
    };
    Ok((listen(&p.control_sock)?, listen(&p.docker_sock)?))
}

fn inherited(fd: RawFd, path: &str) -> Option<std::os::unix::net::UnixListener> {
    let l = std::mem::ManuallyDrop::new(unsafe { std::os::unix::net::UnixListener::from_raw_fd(fd) });
    // Never take over a descriptor that isn't this very socket.
    if l.local_addr().ok()?.as_pathname() != Some(std::path::Path::new(path)) {
        return None;
    }
    unsafe { libc::fcntl(fd, libc::F_SETFD, libc::FD_CLOEXEC) };
    Some(std::mem::ManuallyDrop::into_inner(l))
}

// Replaces this process with a fresh one: macOS only gives back everything a VM used once the process
// that ran it has let go of it. Returns only if that failed.
fn start_over(rest: Rest, control: &UnixListener, docker: &UnixListener, crashed: Option<(String, &str)>) -> std::io::Error {
    let exe = match std::env::current_exe() {
        Ok(exe) => exe,
        Err(e) => return e,
    };
    let fds = [control.as_raw_fd(), docker.as_raw_fd()];
    for fd in fds {
        unsafe { libc::fcntl(fd, libc::F_SETFD, 0) };
    }
    let mut c = std::process::Command::new(exe);
    c.arg("daemon").env(SOCKETS, format!("{},{}", fds[0], fds[1]));
    match rest {
        Rest::Sleep => c.env(ASLEEP, "1"),
        Rest::Restart => c.env_remove(ASLEEP),
    };
    // Once is enough.
    c.env_remove(disk::REPAIR);
    if let Some((when, why)) = crashed {
        c.env(comeback::CRASHES, when).env(comeback::WHY, why);
    }
    std::os::unix::process::CommandExt::exec(&mut c)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_large_vms_on_automatic_sleep_get_the_short_wait() {
        let normal = Duration::from_secs(90);
        let auto = IdlePolicy { after: normal, automatic: true };
        assert_eq!(auto.delay(Rest::Sleep, None), normal);
        assert_eq!(auto.delay(Rest::Sleep, Some((1 << 30) - 1)), normal);
        assert_eq!(auto.delay(Rest::Sleep, Some(1 << 30)), Duration::from_secs(10));
        assert_eq!(auto.delay(Rest::Restart, Some(8 << 30)), normal);
        for seconds in [0, 5, 90, 300] {
            let after = Duration::from_secs(seconds);
            assert_eq!(IdlePolicy { after, automatic: false }.delay(Rest::Sleep, Some(8 << 30)), after);
        }
    }

    #[test]
    fn only_an_empty_guest_can_start_the_idle_timer() {
        use serde_json::json;
        assert!(has_work(&Value::Null));
        assert!(has_work(&json!({"containers": [{"State": "paused"}]})));
        assert!(has_work(&json!({"containers": [], "machines": [{"state": "running"}]})));
        assert!(!has_work(&json!({"containers": [], "machines": [{"state": "stopped"}]})));
    }

    #[test]
    fn request_paths_lose_their_version() {
        assert_eq!(request_path(b"GET /v1.47/containers/json?all=1 HTTP/1.1\r\nHost: x\r\n\r\n"), Some("/containers/json?all=1"));
        assert_eq!(request_path(b"HEAD /_ping HTTP/1.1\r\n"), Some("/_ping"));
        assert_eq!(request_path(b"GET /v1.x/info HTTP/1.1\r\n"), Some("/v1.x/info"));
        assert_eq!(request_path(b"POST /v1.47/containers/create HTTP/1.1\r\n"), None);
        assert_eq!(request_path(b"\xff\xfe"), None);
        assert_eq!(kind_of(b"GET /v1.47/containers/secret-name/json?all=1 HTTP/1.1\r\nHost: x\r\n\r\n"), "GET /containers (inspect)");
        assert_eq!(kind_of(b"GET /containers/secret-name/logs?stdout=1 HTTP/1.0\r\n"), "GET /containers (logs)");
        assert_eq!(kind_of(b"GET /containers/json?filters=private HTTP/1.0\r\n"), "GET /containers (list)");
        assert_eq!(kind_of(b"GET /containers/private/custom?token=private HTTP/1.0\r\n"), "GET /containers");
        assert_eq!(kind_of(b"\xff"), "\u{fffd} /");
        assert_eq!(request_path(b"GET"), None);
    }

    #[test]
    fn names_lead_to_the_container_that_has_them() {
        let domains = serde_json::json!({"db.firdock.local": "192.168.215.9", "*.firdock.local": "192.168.215.10", "*.db.firdock.local": "192.168.215.11"});
        let to = |name: &str| own_address(&domains, name).map(|ip| ip.octets()[3]);
        assert_eq!([to("db.firdock.local"), to("web.firdock.local"), to("a.b.db.firdock.local"), to("firdock.local")], [Some(9), Some(10), Some(11), None]);
        assert_eq!(own_address(&Value::Null, "db.firdock.local"), None, "the VM has no network of its own");
    }

    #[test]
    fn a_build_is_work_and_looking_at_builds_is_not() {
        assert!(follows_builds(b"POST /grpc?listen HTTP/1.1\r\nUpgrade: h2c\r\n\r\n"));
        assert!(!follows_builds(b"POST /grpc HTTP/1.1\r\nUpgrade: h2c\r\n\r\n") && !follows_builds(b"GET /events HTTP/1.1\r\n\r\n"));
    }
}
