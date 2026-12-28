// Guest agent: PID 1 of the VM. Supervises dockerd and serves the host over vsock.
mod address;
mod api;
mod debug;
mod door;
mod down;
mod edge;
mod emulators;
mod files;
mod gateway;
mod k8s;
mod late;
mod localhost;
mod mac;
mod machines;
mod macsock;
mod netlink;
mod own;
mod ports;
mod queue;
mod proxy;
mod rosetta;
mod settings;
mod recover;
mod space;
mod ssh;
mod state;
mod swarm;
mod usage;
#[path = "../../../common/dns.rs"]
mod dns;
#[path = "../../../common/relay.rs"]
mod relay;

use std::net::{IpAddr, Ipv4Addr, UdpSocket as StdUdp};
use std::os::fd::{AsRawFd, BorrowedFd, OwnedFd};
use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt};
use std::process::Stdio;
use std::sync::atomic::{AtomicBool, AtomicI32, Ordering};
use std::sync::{Arc, LazyLock};
use std::time::{Duration, Instant};
use tokio::io::{copy_bidirectional, AsyncBufReadExt, AsyncRead, AsyncReadExt, AsyncWriteExt, BufReader};
use tokio::net::{TcpStream, UdpSocket, UnixListener, UnixStream};
use tokio::process::Command;
use tokio::sync::{watch, Semaphore};
use tokio_vsock::{VsockAddr, VsockListener, VsockStream, VMADDR_CID_ANY};

const PORT_DOCKER: u32 = 1024;
const PORT_DIAL: u32 = 1025;
const PORT_CONTROL: u32 = 1026;
const PORT_API: u32 = 1027;
const PORT_LEND: u32 = 1030;
const HOST_CID: u32 = 2;
const WORKERS: usize = 4;
const DOCKER_WAIT_TRIES: u32 = 6000;
const DIRECT_TIMEOUT: Duration = Duration::from_millis(500);
const STOP_MACHINES: Duration = Duration::from_secs(10);
// The kernel reports it as soon as programs have waited 50 ms for memory within half a second.
const MEM_PRESSURE: &str = "some 50000 500000\0";
// It says so twice a second at most. When programs spent over half the time waiting, this many times in
// a row, they're using more than there is. A compiler waits now and then, for a tenth to a third of it.
const MEM_SIGNALS: u32 = 4;
// Memory is added in steps, because macOS never gets back what the VM has once used.
const MEM_STEP_MIB: &str = "128";
const MEM_SHORT_TICK: Duration = Duration::from_millis(20);
const MEM_LOW_KIB: u64 = 256 * 1024;
// Below this the guest is about to run out whatever else it has tried.
const MEM_EMERGENCY_KIB: u64 = 64 * 1024;
// Compressed swap gets this much real memory before the VM grows instead.
const ZRAM_GROW_BYTES: u64 = 256 * 1024 * 1024;
const LONG_SLEEP: f64 = 300.0;
const MAX_DNS_IN_FLIGHT: usize = 256;
// Docker's own socket. Containers that use Docker mount the other one, which is served here.
pub const DOCKER_SOCK: &str = "/run/firdock/docker.sock";
const PUBLIC_SOCK: &str = "/run/docker.sock";
// Set as the containers' DNS server in daemon.json. firdock-init assigns the address, ports.rs leads its port 53 here,
// which leaves the real one free for containers that publish it, like Pi-hole.
const DNS_ADDR: &str = "198.19.249.1:28053";
// An answer that takes longer may never come.
const DNS_LATE: Duration = Duration::from_millis(100);
static UPSTREAM_ANSWERS: AtomicBool = AtomicBool::new(false);
/// The kinds of address in DNS.
const A: u16 = 1;
const AAAA: u16 = 28;

static SHUTTING_DOWN: AtomicBool = AtomicBool::new(false);
static DOCKERD_PID: AtomicI32 = AtomicI32::new(0);
static CONTAINERD_PID: AtomicI32 = AtomicI32::new(0);
/// Since dockerd was started last, it has answered.
static DOCKER_READY: AtomicBool = AtomicBool::new(false);
static DOCKER_WANTED: LazyLock<watch::Sender<bool>> = LazyLock::new(|| watch::Sender::new(false));
/// Ours. Someone may name one of their own in Docker's settings, and go back on that later.
static CONTAINERD_WANTED: LazyLock<watch::Sender<bool>> = LazyLock::new(|| watch::Sender::new(false));

// Docker is the VM's biggest memory user, so it waits until someone actually uses it. Containers
// that are meant to come back on their own are the exception.
fn has_restart_policy() -> bool {
    std::fs::read_dir("/var/lib/docker/containers").into_iter().flatten().flatten().any(|c| {
        std::fs::read(c.path().join("hostconfig.json"))
            .ok()
            .and_then(|b| serde_json::from_slice::<serde_json::Value>(&b).ok())
            .and_then(|h| h["RestartPolicy"]["Name"].as_str().map(|n| !n.is_empty() && n != "no"))
            .unwrap_or(false)
    })
}

pub fn docker_wanted() -> bool {
    *DOCKER_WANTED.borrow()
}

fn want_docker() {
    if DOCKER_WANTED.send_if_modified(|w| !std::mem::replace(w, true)) {
        state::changed();
    }
}

/// Returns once someone has asked for Docker.
pub async fn docker_started() {
    let _ = DOCKER_WANTED.subscribe().wait_for(|w| *w).await;
}

// dockerd takes connections before it knows whether it can start.
async fn docker_is_ready() -> bool {
    if DOCKER_READY.load(Ordering::SeqCst) {
        return true;
    }
    let ping = async {
        let mut s = UnixStream::connect(DOCKER_SOCK).await?;
        s.write_all(b"GET /_ping HTTP/1.0\r\nHost: docker\r\n\r\n").await?;
        s.read_u8().await
    };
    let ready = ping.await.is_ok();
    if ready {
        DOCKER_READY.store(true, Ordering::SeqCst);
        down::works();
    }
    ready
}

// Starts Docker if needed, and connects once it's ready. Or says why it doesn't start.
async fn connect_docker(client: down::Client) -> Result<UnixStream, String> {
    want_docker();
    mac::has_certificates().await;
    for _ in 0..DOCKER_WAIT_TRIES {
        if docker_is_ready().await {
            if let Ok(d) = UnixStream::connect(DOCKER_SOCK).await {
                return Ok(d);
            }
        }
        if let Some(why) = client.failed() {
            return Err(why);
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    Err("Docker didn't start within a minute. See `firdock logs`".into())
}

async fn serve_docker(client: UnixStream) {
    match connect_docker(down::Client::new(true)).await {
        Ok(d) => {
            let door = door::Door::default();
            let _ = relay::relay(d, client, |data| door.answered(data), |data| door.asked(data)).await;
        }
        Err(why) => down::answer(client, &why).await,
    }
}

async fn serve_public_sock() -> std::io::Result<()> {
    let l = UnixListener::bind(PUBLIC_SOCK)?;
    late::like_dockers(PUBLIC_SOCK, None)?;
    if let Err(e) = macsock::cover(PUBLIC_SOCK) {
        eprintln!("agent: Docker's socket can't be mounted by its path on the Mac: {e}");
    }
    loop {
        match l.accept().await {
            Ok((c, _)) => {
                tokio::spawn(serve_docker(c));
            }
            Err(_) => tokio::time::sleep(Duration::from_millis(100)).await,
        }
    }
}

pub const DAEMON_JSON: &str = "/mnt/firdock/daemon.json";
const RUN_DIR: &str = "/run/firdock";
const CONTAINERD_SOCK: &str = "/run/containerd/containerd.sock";

// The engine runs in a control group of its own. Docker looks there to see whether containers can be kept from
// swapping, and the VM's top group doesn't say. Without that, `docker run -m` is no limit at all.
pub fn control_group(name: &str) -> std::io::Result<std::fs::File> {
    std::fs::write("/sys/fs/cgroup/cgroup.subtree_control", "+memory")?;
    std::fs::create_dir_all(format!("/sys/fs/cgroup/{name}"))?;
    std::fs::OpenOptions::new().write(true).open(format!("/sys/fs/cgroup/{name}/cgroup.procs"))
}

/// Puts the process that calls it into the group. "0" is whoever writes it.
pub fn join_group(fd: i32) -> std::io::Result<()> {
    if unsafe { libc::write(fd, c"0".as_ptr().cast(), 1) } == 1 { Ok(()) } else { Err(std::io::Error::last_os_error()) }
}

// Asked each time dockerd starts, because someone may be correcting the settings that keep it from starting.
fn dockerd_args() -> Vec<String> {
    settings::starting();
    let s = settings::current();
    late::follow(s.only_door);
    proxy::settings_may_have_changed();
    let config = format!("{RUN_DIR}/daemon.json");
    if let Err(e) = std::fs::write(&config, &s.text).and_then(|_| late::like_dockers(PUBLIC_SOCK, s.group.as_deref())) {
        eprintln!("agent: Docker's settings: {e}");
    }
    let mut args = vec!["--config-file".to_string(), config];
    // Someone's own settings needn't say how containers find the Mac. By name, our DNS server knows, and with
    // `--add-host name:host-gateway` Docker would lead them to the VM.
    if !s.text.contains("\"dns\"") {
        args.extend(["--dns", DNS_ADDR.split(':').next().unwrap_or_default()].map(String::from));
    }
    if !s.text.contains("\"host-gateway-ip") {
        args.extend(["--host-gateway-ip".to_string(), localhost::ADDRESS.to_string()]);
    }
    // The rules of own.rs count for iptables only.
    if s.text.contains("nftables") && !s.text.contains("\"bridge-accept-fwmark\"") {
        args.extend(["--bridge-accept-fwmark".to_string(), format!("{:#x}", own::MARK)]);
    }
    // Someone who names their own containerd gets it. Naming ours as well would stop dockerd starting.
    if !s.containerd {
        CONTAINERD_WANTED.send_replace(true);
        args.extend(["--containerd", CONTAINERD_SOCK].map(String::from));
    }
    args
}

// Keeps one of the engine's daemons running until the VM shuts down.
async fn supervise(name: &'static str, args: impl Fn() -> Vec<String>, pid: &AtomicI32, was_ready: impl Fn() -> bool) {
    // They hold memory for every processor they may use. Four are plenty, and save about 17 MB of twelve.
    let threads = std::thread::available_parallelism().map_or(4, |n| n.get().min(4)).to_string();
    let group = control_group("engine").inspect_err(|e| eprintln!("agent: {name} runs without a control group: {e}")).ok();
    let mut wait = Duration::ZERO;
    loop {
        let mut daemon = Command::new(name);
        daemon.args(args()).env("GOGC", "50").env("GOMAXPROCS", &threads).stdin(Stdio::null()).stderr(Stdio::piped());
        // Builds don't look at Docker's default runtime.
        daemon.env("DOCKER_BUILDKIT_RUNC_COMMAND", "crun").envs(proxy::for_docker());
        // Prepared by firdock-init.
        daemon.env("DOCKER_TMPDIR", "/data/firdock/tmp");
        // /tmp is the Mac's, and each `docker exec` would leave a file there for a moment. This one is in memory.
        if name == "containerd" {
            daemon.env("TMPDIR", "/var/tmp");
        }
        if let Some(group) = &group {
            let fd = group.as_raw_fd();
            unsafe { daemon.pre_exec(move || join_group(fd)) };
        }
        let mut words = String::new();
        match daemon.spawn() {
            Ok(mut c) => {
                pid.store(c.id().unwrap_or(0) as i32, Ordering::SeqCst);
                let out = c.stderr.take().map(|out| tokio::spawn(down::last_words(out)));
                let _ = c.wait().await;
                pid.store(0, Ordering::SeqCst);
                // Not for long, because something it has started may still have that open.
                if let Some(out) = out {
                    words = tokio::time::timeout(Duration::from_millis(200), out).await.map_or(String::new(), Result::unwrap_or_default);
                }
            }
            Err(e) => words = e.to_string(),
        }
        if SHUTTING_DOWN.load(Ordering::SeqCst) {
            return;
        }
        if settings::restarting() {
            // It was asked to, so nothing went wrong.
            was_ready();
            wait = Duration::ZERO;
        } else if was_ready() {
            eprintln!("agent: {name} ended, starting it again");
            wait = Duration::ZERO;
            match name {
                "dockerd" => drop(tokio::spawn(recover::after_dockerd(state::running_ids()))),
                _ => drop(tokio::spawn(recover::after_containerd())),
            }
        } else {
            eprintln!("agent: {name} didn't start");
            down::failed(name, &words);
            wait = down::pause(wait).await;
        }
    }
}

async fn run_engine() {
    // The Mac says so when it starts the VM for someone who is waiting for Docker.
    let waiting = std::fs::read_to_string("/proc/cmdline").is_ok_and(|c| c.split_whitespace().any(|w| w == "firdock.docker"));
    if waiting || swarm::active() || has_restart_policy() {
        want_docker();
    }
    docker_started().await;
    let settings = settings::current();
    // Before containerd opens its databases.
    if let Err(e) = late::start(settings.only_door) {
        eprintln!("agent: Docker waits for the disk at every step: {e}");
    }
    CONTAINERD_WANTED.send_replace(!settings.containerd);
    let was_ready = || DOCKER_READY.swap(false, Ordering::SeqCst);
    let containerd = async {
        let _ = CONTAINERD_WANTED.subscribe().wait_for(|w| *w).await;
        supervise("containerd", Vec::new, &CONTAINERD_PID, || std::fs::remove_file(CONTAINERD_SOCK).is_ok()).await;
    };
    let dockerd = async {
        // If its first connection fails, dockerd waits a full second before trying again.
        for _ in 0..DOCKER_WAIT_TRIES {
            if settings.containerd || UnixStream::connect(CONTAINERD_SOCK).await.is_ok() {
                break;
            }
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
        supervise("dockerd", dockerd_args, &DOCKERD_PID, was_ready).await;
    };
    tokio::join!(containerd, dockerd);
}

async fn terminate(pid: &AtomicI32) {
    let p = pid.load(Ordering::SeqCst);
    if p <= 0 {
        return;
    }
    unsafe { libc::kill(p, libc::SIGTERM) };
    for _ in 0..240 {
        // The next one may be running already.
        if pid.load(Ordering::SeqCst) != p {
            return;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
}

pub async fn stop_docker() {
    terminate(&DOCKERD_PID).await;
}

async fn shutdown() {
    SHUTTING_DOWN.store(true, Ordering::SeqCst);
    unsafe { libc::sync() };
    rosetta::stop();
    // The machines first. Kubernetes goes before Docker, or it would start its containers again.
    let _ = tokio::time::timeout(STOP_MACHINES, machines::stop_all()).await;
    k8s::halt().await;
    // Docker first: it still needs containerd to stop its containers.
    stop_docker().await;
    terminate(&CONTAINERD_PID).await;
    unsafe {
        libc::sync();
        libc::mount(
            std::ptr::null(),
            c"/data".as_ptr(),
            std::ptr::null(),
            libc::MS_REMOUNT | libc::MS_RDONLY,
            std::ptr::null(),
        );
        libc::sync();
        libc::reboot(libc::RB_POWER_OFF);
    }
}

pub async fn read_line<S: AsyncRead + Unpin>(s: &mut S) -> Option<String> {
    let mut line = Vec::new();
    loop {
        let b = s.read_u8().await.ok()?;
        if b == b'\n' {
            return String::from_utf8(line).ok();
        }
        line.push(b);
        if line.len() > 4096 {
            return None;
        }
    }
}

// Slews small drift so the clock never runs backwards, and steps only after a real jump. Returns how many seconds
// the Mac was ahead.
fn set_time(secs: i64, nanos: i64) -> f64 {
    unsafe {
        let mut now: libc::timespec = std::mem::zeroed();
        libc::clock_gettime(libc::CLOCK_REALTIME, &mut now);
        let diff = (secs - now.tv_sec) as f64 + (nanos - now.tv_nsec) as f64 / 1e9;
        if diff.abs() > 1.0 {
            let ts = libc::timespec { tv_sec: secs, tv_nsec: nanos };
            libc::clock_settime(libc::CLOCK_REALTIME, &ts);
        } else {
            let tv = libc::timeval { tv_sec: 0, tv_usec: (diff * 1e6) as _ };
            libc::adjtime(&tv, std::ptr::null_mut());
        }
        diff
    }
}

// Passes what the Mac says about its files on to the kernel (image/kernel/patches), a line each. An empty
// line asks for an answer once everything before it is done: "ok", and "used" if a container has relied on
// what's cached since the last answer. "want" goes to the Mac when one could again.
fn tell_kernel(link: std::fs::File) {
    use std::io::{BufRead, Read, Write};
    let Ok(mut kernel) = std::fs::OpenOptions::new().read(true).write(true).open("/proc/kiri-fsnotify") else { return };
    let mut lines = std::io::BufReader::new(&link);
    let mut line = Vec::new();
    loop {
        // What's in the buffer already doesn't show up as readable.
        if lines.buffer().is_empty() {
            let poll = |fd: i32| libc::pollfd { fd, events: libc::POLLIN, revents: 0 };
            let mut p = [poll(link.as_raw_fd()), poll(kernel.as_raw_fd())];
            unsafe { libc::poll(p.as_mut_ptr(), 2, -1) };
            if p[0].revents == 0 {
                // Reading takes back that it's wanted.
                let _ = kernel.read(&mut [0; 16]);
                if p[1].revents != 0 && (&link).write_all(b"want\n").is_err() {
                    return;
                }
                continue;
            }
        }
        line.clear();
        if !lines.read_until(b'\n', &mut line).is_ok_and(|n| n > 0) {
            return;
        }
        line.pop();
        if !line.is_empty() {
            // Fails for a file that's gone again already.
            let _ = kernel.write(&line);
            continue;
        }
        let mut said = [0; 16];
        let n = kernel.read(&mut said).unwrap_or(0);
        let answer = [b"ok ", &said[..n.max(1)]].concat();
        let answer = if n == 0 { b"ok\n".to_vec() } else { answer };
        if (&link).write_all(&answer).is_err() {
            return;
        }
    }
}

/// Memory that programs could still get without anything being added, in KiB.
pub fn available() -> Option<u64> {
    let text = std::fs::read_to_string("/proc/meminfo").ok()?;
    let kib = |key: &str| text.lines().find_map(|l| l.strip_prefix(key)?.strip_prefix(':')?.trim().split(' ').next()?.parse::<u64>().ok());
    // Linux counts memory that it hasn't added yet as available.
    Some(kib("MemAvailable")?.saturating_sub(kib("NotAdded")?))
}

/// Real memory the compressed swap is holding, in bytes (`mem_used_total` of /sys/block/zram0/mm_stat).
/// None if there is no compressed swap.
fn zram_used_bytes() -> Option<u64> {
    std::fs::read_to_string("/sys/block/zram0/mm_stat").ok()?.split_whitespace().nth(2)?.parse().ok()
}

/// Whether the VM needs more memory, rather than a moment's squeeze the kernel can ride out by compressing
/// what's cold.
fn needs_more_memory(available: u64) -> bool {
    available < MEM_LOW_KIB && (available < MEM_EMERGENCY_KIB || zram_used_bytes().is_none_or(|used| used > ZRAM_GROW_BYTES))
}

/// How long programs have waited for memory since boot, in microseconds.
fn time_waited() -> u64 {
    std::fs::read_to_string("/proc/pressure/memory").ok().and_then(|t| t.lines().next()?.rsplit_once("total=")?.1.trim().parse().ok()).unwrap_or(0)
}

fn pressure_trigger() -> Option<OwnedFd> {
    let mut f = std::fs::OpenOptions::new().read(true).write(true).custom_flags(libc::O_NONBLOCK).open("/proc/pressure/memory").ok()?;
    std::io::Write::write_all(&mut f, MEM_PRESSURE.as_bytes()).ok()?;
    Some(f.into())
}

// Linux starts with little memory (image/kernel/patches). It adds more itself for a program that would have to
// wait, but doesn't notice when programs are merely slow because what they use keeps being compressed. This
// does.
//
// Under pressure everything crawls, this included, so it must be quick and depend on nothing that needs
// memory: it has its own thread and goes before others.
fn guard_memory() {
    use std::io::Write;
    unsafe {
        let mut priority: libc::sched_param = std::mem::zeroed();
        priority.sched_priority = 1;
        libc::sched_setscheduler(0, libc::SCHED_RR, &priority);
    }
    let Some(pressure) = pressure_trigger() else { return };
    let Ok(mut kernel) = std::fs::OpenOptions::new().write(true).open("/proc/late-memory") else { return };
    let (mut signals, mut last_signal, mut waited) = (0, Instant::now(), 0);
    loop {
        // Sleeps until there is pressure.
        let mut p = libc::pollfd { fd: pressure.as_raw_fd(), events: libc::POLLPRI, revents: 0 };
        if unsafe { libc::poll(&mut p, 1, -1) } < 1 {
            continue;
        }
        let now = time_waited();
        let most = Duration::from_micros(now.saturating_sub(waited)) > last_signal.elapsed() / 2;
        signals = if most { signals + 1 } else { 0 };
        (last_signal, waited) = (Instant::now(), now);
        // Programs that keep waiting are using what was compressed, so it isn't cold and needs room.
        let mut lasting = signals >= MEM_SIGNALS;
        while let Some(left) = available() {
            if !needs_more_memory(left) && !(lasting && left < MEM_LOW_KIB) {
                break;
            }
            if kernel.write(MEM_STEP_MIB.as_bytes()).is_err() {
                // The VM has all of it.
                return;
            }
            // One step for this. If it wasn't enough, the next signal comes within half a second.
            lasting = false;
            std::thread::sleep(MEM_SHORT_TICK);
        }
    }
}

async fn control(mut s: VsockStream) {
    while let Some(line) = read_line(&mut s).await {
        match line.as_str() {
            "watch" => return state::push(s).await,
            "localhost" => return localhost::link(s).await,
            "mac" => {
                // On its own thread, because the kernel may have to wait for the Mac.
                let Ok(link) = unsafe { BorrowedFd::borrow_raw(s.as_raw_fd()) }.try_clone_to_owned() else { return };
                let _ = tokio::task::spawn_blocking(move || {
                    unsafe { libc::fcntl(link.as_raw_fd(), libc::F_SETFL, 0) };
                    tell_kernel(link.into())
                })
                .await;
                return;
            }
            _ => {}
        }
        let mut parts = line.split(' ');
        let reply = match parts.next().unwrap_or("") {
            "machines" => u8::from(machines::any_running()).to_string(),
            "k8s" => u8::from(k8s::busy().await).to_string(),
            "ip" => {
                if let Some((_, folder)) = line.split_once(' ') {
                    let _ = down::CONFIG.set(folder.into());
                }
                address::current().map(|i| i.to_string()).unwrap_or_default()
            }
            "usage" => {
                let one = parts.next().map(String::from);
                // Some milliseconds with many containers, which others needn't wait for.
                tokio::task::spawn_blocking(move || usage::read(one.as_deref())).await.unwrap_or_default()
            }
            "ca" => edge::ca_pem().replace('\n', "\\n"),
            // They have changed on the Mac.
            "certificates" => {
                mac::update_certificates().await;
                "ok".into()
            }
            "proxies" => {
                proxy::set(parts.next() == Some("true")).await;
                "ok".into()
            }
            "trim" => {
                let _ = tokio::task::spawn_blocking(space::give_back).await;
                "ok".into()
            }
            "time" => {
                if let (Some(secs), Some(nanos)) = (parts.next().and_then(|t| t.parse().ok()), parts.next().and_then(|t| t.parse().ok())) {
                    // The Mac has slept, and the VM's address may have run out meanwhile. This asks for it again.
                    if set_time(secs, nanos) > LONG_SLEEP {
                        let _ = Command::new("pkill").args(["-USR1", "-x", "udhcpc"]).status().await;
                    }
                }
                let mut number = || parts.next().and_then(|n| n.parse().ok());
                if let (Some(room), Some(taken), Some(cuts)) = (number(), number(), number()) {
                    space::keep(room, taken, cuts);
                }
                let boot = std::fs::read_to_string("/proc/sys/kernel/random/boot_id").unwrap_or_default();
                format!("ok {} {}", boot.trim(), space::state())
            }
            "shutdown" => {
                let _ = s.write_all(b"ok\n").await;
                shutdown().await;
                return;
            }
            _ => "error".into(),
        };
        if s.write_all(format!("{reply}\n").as_bytes()).await.is_err() {
            return;
        }
    }
}

fn published(proto: &str, addr: &str) -> Option<std::net::SocketAddr> {
    state::published(proto, addr.rsplit_once(':')?.1.parse().ok()?)
}

// Goes straight to the container behind a published port. The port itself is served by a docker-proxy
// process, which would copy everything once more.
async fn connect_published(addr: &str) -> Option<TcpStream> {
    if let Some(container) = published("tcp", addr) {
        if let Ok(Ok(s)) = tokio::time::timeout(DIRECT_TIMEOUT, TcpStream::connect(container)).await {
            return Some(s);
        }
    }
    TcpStream::connect(addr).await.ok()
}

async fn dial(mut s: VsockStream) {
    let Some(line) = read_line(&mut s).await else { return };
    let parts: Vec<&str> = line.splitn(3, ' ').collect();
    match parts[..] {
        ["tcp", addr] => {
            if let Some(up) = connect_published(addr).await {
                let _ = up.set_nodelay(true);
                let _ = relay::tunnel(up, s, relay::at_once, relay::as_is).await;
            }
        }
        ["udp", addr] => {
            let Ok(up) = UdpSocket::bind("0.0.0.0:0").await else { return };
            let to = published("udp", addr).map(|a| a.to_string()).unwrap_or(addr.to_string());
            if up.connect(to).await.is_ok() {
                relay::datagrams(up, s).await;
            }
        }
        // The cluster's API. What it says waits for the disk, like what Docker says.
        ["k8s"] => {
            if let Some(up) = k8s::connect().await {
                let _ = up.set_nodelay(true);
                let _ = relay::tunnel(up, s, |_| late::on_disk(), relay::as_is).await;
            }
        }
        // Not a published port, but an address in the cluster.
        ["svc", "tcp", addr] => {
            if let Ok(up) = TcpStream::connect(addr).await {
                let _ = up.set_nodelay(true);
                let _ = relay::tunnel(up, s, relay::at_once, relay::as_is).await;
            }
        }
        ["svc", "udp", addr] => {
            let Ok(up) = UdpSocket::bind("0.0.0.0:0").await else { return };
            if up.connect(addr).await.is_ok() {
                relay::datagrams(up, s).await;
            }
        }
        ["localhost", id] => localhost::connected(id, s),
        ["mtcp", name, port] => {
            let Ok(port) = port.parse() else { return };
            let Ok(fd) = machines::connect_inside(name, port, false).await else { return };
            let std = std::net::TcpStream::from(fd);
            let _ = std.set_nonblocking(true);
            if let Ok(up) = TcpStream::from_std(std) {
                let _ = up.set_nodelay(true);
                let _ = relay::tunnel(up, s, relay::at_once, relay::as_is).await;
            }
        }
        ["mudp", name, port] => {
            let Ok(port) = port.parse() else { return };
            let Ok(fd) = machines::connect_inside(name, port, true).await else { return };
            let std = StdUdp::from(fd);
            let _ = std.set_nonblocking(true);
            if let Ok(up) = UdpSocket::from_std(std) {
                relay::datagrams(up, s).await;
            }
        }
        _ => {}
    }
}

/// macOS's DNS server on the VM's network.
fn upstream_dns() -> Option<String> {
    // The VM itself asks us then, like everyone else in here (firdock-init).
    if let Some(vm) = *own::NETWORK {
        return Some(format!("{}:53", address::mac(vm)));
    }
    std::fs::read_to_string("/etc/resolv.conf").ok()?.lines().find_map(|l| {
        l.strip_prefix("nameserver").map(|ip| format!("{}:53", ip.trim()))
    })
}

fn local_answer(name: &str, vm: Ipv4Addr) -> Option<Ipv4Addr> {
    match name {
        "host.docker.internal" | "gateway.docker.internal" | "docker.for.mac.localhost"
        | "docker.for.mac.host.internal" | "host.firdock.internal" => Some(localhost::ADDRESS),
        n if dns::is_local(n) => Some(vm),
        _ => None,
    }
}

fn servfail(query: &[u8]) -> Vec<u8> {
    let mut r = query.to_vec();
    if r.len() >= 4 {
        r[2] = 0x81 | (query[2] & 1);
        r[3] = 0x82;
    }
    r
}

/// Answers a query for addresses with those of `all` that are of the kind it asks for. If none are, that's what it
/// says: the name exists.
fn addresses(query: &[u8], end: usize, qtype: u16, all: &[IpAddr]) -> Vec<u8> {
    let mut r = dns::answer(query, end, 0, [0; 4]);
    // More wouldn't fit into what the oldest clients read.
    for ip in all.iter().filter(|ip| qtype == if ip.is_ipv4() { A } else { AAAA }).take(8) {
        let data = match ip {
            IpAddr::V4(ip) => ip.octets().to_vec(),
            IpAddr::V6(ip) => ip.octets().to_vec(),
        };
        r[7] += 1;
        r.extend_from_slice(&[0xc0, 0x0c, 0, qtype as u8, 0, 1, 0, 0, 0, 5, 0, data.len() as u8]);
        r.extend_from_slice(&data);
    }
    r
}

/// Asks macOS's DNS server, and again whenever there's no answer for a while: a datagram can get lost.
async fn ask_upstream(up: &str, query: &[u8]) -> Option<Vec<u8>> {
    let u = UdpSocket::bind("0.0.0.0:0").await.ok()?;
    // A connected socket only accepts replies from the server we asked.
    u.connect(up).await.ok()?;
    let (mut r, mut wait) = (vec![0u8; 65535], DNS_LATE);
    loop {
        let _ = u.send(query).await;
        let again = tokio::time::Instant::now() + wait;
        loop {
            match tokio::time::timeout_at(again, u.recv(&mut r)).await {
                Ok(Ok(n)) if n >= 2 && r[..2] == query[..2] => {
                    r.truncate(n);
                    UPSTREAM_ANSWERS.store(true, Ordering::Relaxed);
                    return Some(r);
                }
                Ok(Ok(_)) => {}
                // Nobody listens there yet.
                Ok(Err(_)) => tokio::time::sleep_until(again).await,
                Err(_) => break,
            }
        }
        wait = (wait * 2).min(Duration::from_secs(1));
    }
}

/// A network of our own is made anew with each start, and it takes macOS a second or two until its DNS server answers
/// there. Until it has for the first time, the Mac looks names up itself (crates/firdock/src/lend.rs).
async fn ask_mac(query: &[u8], name: &str, end: usize, qtype: u16) -> Option<Vec<u8>> {
    let is_plain = name.contains('.') && !name.ends_with(".local") && !name.ends_with(|c: char| c.is_ascii_digit()) && name.bytes().all(|b| b.is_ascii_alphanumeric() || b"-_.".contains(&b));
    if UPSTREAM_ANSWERS.load(Ordering::Relaxed) || !is_plain || ![A, AAAA].contains(&qtype) {
        return None;
    }
    // On the network that all VMs share it's usually there already.
    if own::NETWORK.is_none() {
        tokio::time::sleep(DNS_LATE).await;
    }
    let mut said = String::new();
    BufReader::new(mac::call(&format!("look-up {name}")).await?.take(4096)).read_line(&mut said).await.ok()?;
    let all: Vec<IpAddr> = said.split_whitespace().filter_map(|a| a.parse().ok()).collect();
    // What it doesn't find may be there all the same, and the DNS server knows for sure.
    (!all.is_empty()).then(|| addresses(query, end, qtype, &all))
}

async fn look_up(query: &[u8], name: &str, end: usize, qtype: u16) -> Vec<u8> {
    let up = upstream_dns();
    let first = async {
        tokio::select! {
            Some(r) = async { ask_upstream(up.as_deref()?, query).await } => Some(r),
            Some(r) = ask_mac(query, name, end, qtype) => Some(r),
            else => None,
        }
    };
    tokio::time::timeout(Duration::from_secs(5), first).await.ok().flatten().unwrap_or_else(|| servfail(query))
}

async fn resolve(query: &[u8]) -> Option<Vec<u8>> {
    let (name, end, qtype) = dns::question(query)?;
    if k8s::is_name(&name) {
        return Some(k8s::answer(query, &name, end, qtype, false).await.unwrap_or_else(|| servfail(query)));
    }
    let vm = address::current()?;
    Some(match local_answer(&name, vm) {
        Some(a) => dns::answer(query, end, qtype, a.octets()),
        None => look_up(query, &name, end, qtype).await,
    })
}

// Clients retry over TCP when a UDP answer is truncated.
async fn serve_dns_tcp(mut c: TcpStream) {
    let Ok(Ok(n)) = tokio::time::timeout(Duration::from_secs(10), c.read_u16()).await else { return };
    let mut q = vec![0u8; n as usize];
    if c.read_exact(&mut q).await.is_err() {
        return;
    }
    if let Some((name, end, qtype)) = dns::question(&q).filter(|(name, ..)| k8s::is_name(name)) {
        let Some(r) = k8s::answer(&q, &name, end, qtype, true).await else { return };
        let _ = c.write_all(&[&(r.len() as u16).to_be_bytes()[..], &r].concat()).await;
        return;
    }
    if dns::question(&q).is_some_and(|(name, _, _)| address::current().is_some_and(|vm| local_answer(&name, vm).is_some())) {
        if let Some(r) = resolve(&q).await {
            let _ = c.write_u16(r.len() as u16).await;
            let _ = c.write_all(&r).await;
        }
        return;
    }
    let Some(up) = upstream_dns() else { return };
    if let Ok(Ok(mut u)) = tokio::time::timeout(Duration::from_secs(5), TcpStream::connect(up)).await {
        if u.write_u16(n).await.is_ok() && u.write_all(&q).await.is_ok() {
            let _ = tokio::time::timeout(Duration::from_secs(10), copy_bidirectional(&mut c, &mut u)).await;
        }
    }
}

// Container DNS: answers host and domain names, and forwards everything else.
async fn dns_server() {
    let sock = loop {
        match UdpSocket::bind(DNS_ADDR).await {
            Ok(s) => break Arc::new(s),
            Err(_) => tokio::time::sleep(Duration::from_secs(1)).await,
        }
    };
    if let Ok(l) = tokio::net::TcpListener::bind(DNS_ADDR).await {
        tokio::spawn(async move {
            loop {
                match l.accept().await {
                    Ok((c, _)) => {
                        tokio::spawn(serve_dns_tcp(c));
                    }
                    Err(_) => tokio::time::sleep(Duration::from_millis(100)).await,
                }
            }
        });
    }
    let limit = Arc::new(Semaphore::new(MAX_DNS_IN_FLIGHT));
    let mut buf = vec![0u8; 4096];
    loop {
        let Ok((n, peer)) = sock.recv_from(&mut buf).await else { continue };
        let Ok(permit) = limit.clone().try_acquire_owned() else { continue };
        let query = buf[..n].to_vec();
        let sock = sock.clone();
        tokio::spawn(async move {
            let _permit = permit;
            if let Some(r) = resolve(&query).await {
                let _ = sock.send_to(&r, peer).await;
            }
        });
    }
}

fn listen<F, Fut>(port: u32, handler: F)
where
    F: Fn(VsockStream) -> Fut + Send + 'static,
    Fut: std::future::Future<Output = ()> + Send + 'static,
{
    tokio::spawn(async move {
        let l = VsockListener::bind(VsockAddr::new(VMADDR_CID_ANY, port)).expect("vsock bind");
        loop {
            match l.accept().await {
                // Machines and containers can open vsock too. Only the host may call in.
                Ok((s, addr)) if addr.cid() == HOST_CID => {
                    tokio::spawn(handler(s));
                }
                Ok(_) => {}
                Err(e) => {
                    eprintln!("agent: vsock accept on {port}: {e}");
                    tokio::time::sleep(Duration::from_millis(100)).await;
                }
            }
        }
    });
}

async fn agent() {
    let _ = std::fs::DirBuilder::new().mode(0o700).create(RUN_DIR);
    listen(PORT_LEND, mac::offered);
    mac::start();
    proxy::start();
    emulators::register();
    rosetta::start();
    tokio::spawn(run_engine());
    tokio::spawn(async {
        if let Err(e) = localhost::run().await {
            eprintln!("agent: containers can't reach the Mac's localhost: {e}");
        }
    });
    tokio::spawn(async {
        if let Err(e) = address::follow().await {
            eprintln!("agent: a new address of the VM will go unnoticed: {e}");
        }
    });
    tokio::spawn(async {
        if let Err(e) = serve_public_sock().await {
            eprintln!("agent: containers can't use Docker: {e}");
        }
    });
    std::thread::spawn(guard_memory);
    std::thread::spawn(space::begin);
    tokio::spawn(machines::start_autostart());
    tokio::spawn(own::follow());
    k8s::load();
    tokio::spawn(k8s::run());
    listen(PORT_CONTROL, control);
    listen(PORT_DIAL, dial);
    listen(PORT_API, |s| async move {
        if let Ok((near, far)) = UnixStream::pair() {
            let _ = tokio::join!(api::serve(near), relay::tunnel(far, s, relay::at_once, relay::as_is));
        }
    });
    listen(PORT_DOCKER, |s| async move {
        match connect_docker(down::Client::new(true)).await {
            Ok(d) => {
                let door = door::Door::default();
                let _ = relay::tunnel(d, s, |data| door.answered(data), |data| door.asked(data)).await;
            }
            Err(why) => {
                if let Ok((near, far)) = UnixStream::pair() {
                    let _ = tokio::join!(down::answer(near, &why), relay::tunnel(far, s, relay::at_once, relay::as_is));
                }
            }
        }
    });
    tokio::spawn(dns_server());
    edge::run().await;
}

// The defaults are too low: 1024 open files, and as many processes as the memory Linux starts with is good for.
fn raise_limits() {
    let set = |what, n| unsafe { libc::setrlimit(what, &libc::rlimit { rlim_cur: n, rlim_max: n }) };
    set(libc::RLIMIT_NOFILE, 1048576);
    let threads = std::fs::read_to_string("/proc/sys/kernel/threads-max").ok().and_then(|t| t.trim().parse::<u64>().ok());
    if let Some(n) = threads {
        set(libc::RLIMIT_NPROC, n / 2);
        set(libc::RLIMIT_SIGPENDING, n / 2);
    }
}

fn main() {
    if std::env::args().next().is_some_and(|name| name.ends_with("/socat")) {
        let done = k8s::socat(&std::env::args().nth(2).unwrap_or_default());
        std::process::exit(done.map_or(1, |_| 0));
    }
    let args: Vec<String> = std::env::args().skip(1).collect();
    if args.first().map(String::as_str) == Some("__run") && args.len() >= 4 {
        api::run_as_user(&args[1..]);
    }
    if args.first().map(String::as_str) == Some("__debug") {
        debug::enter(&args[1..]);
    }
    raise_limits();
    // PID 1 only reaps. The agent runs as its child, so its own commands keep their exit codes.
    let child = unsafe { libc::fork() };
    if child > 0 {
        loop {
            let pid = unsafe { libc::waitpid(-1, std::ptr::null_mut(), 0) };
            if pid == child {
                eprintln!("agent: exited, powering off");
                unsafe {
                    libc::sync();
                    libc::reboot(libc::RB_POWER_OFF);
                }
            }
            if pid < 0 {
                std::thread::sleep(Duration::from_millis(100));
            }
        }
    }
    // What this has used stays in memory, or it would have to be read back just when memory is short.
    unsafe { libc::mlockall(libc::MCL_CURRENT | libc::MCL_FUTURE | libc::MCL_ONFAULT) };
    // Machines reset this for their own processes, so a memory hog can't take the VM down.
    let _ = std::fs::write("/proc/self/oom_score_adj", "-1000");
    tokio::runtime::Builder::new_multi_thread().worker_threads(WORKERS).enable_all().build().expect("tokio runtime").block_on(agent());
}

#[cfg(test)]
mod tests {
    use super::*;

    const QUESTION: &[u8] = b"\x12\x34\x01\x00\x00\x01\x00\x00\x00\x00\x00\x01\x07example\x03com\x00\x00\x1c\x00\x01extra";

    #[test]
    fn what_the_mac_found_is_a_whole_answer() {
        let (name, end, _) = dns::question(QUESTION).unwrap();
        assert_eq!(name, "example.com");
        let all: Vec<IpAddr> = ["1.2.3.4", "2001:db8::7", "5.6.7.8"].map(|a| a.parse().unwrap()).into();
        let four = addresses(QUESTION, end, A, &all);
        assert_eq!((four[2] & 0x80, four[3] & 15, four[7], &four[end + 12..end + 16], &four[four.len() - 4..]), (0x80, 0, 2, &[1, 2, 3, 4][..], &[5, 6, 7, 8][..]));
        let six = addresses(QUESTION, end, AAAA, &all);
        assert_eq!((six[7], six[end + 3], six.len()), (1, 28, end + 28));
        // It exists, but has none of this kind. With "no such name" some programs would drop the other kind as well.
        let none = addresses(QUESTION, end, AAAA, &all[..1]);
        assert_eq!((none[3] & 15, none[7], none.len()), (0, 0, end));
    }

    #[tokio::test]
    async fn a_question_without_an_answer_is_asked_again() {
        let server = UdpSocket::bind("127.0.0.1:0").await.unwrap();
        let up = server.local_addr().unwrap().to_string();
        let asked = tokio::spawn(async move {
            let mut buf = [0; 512];
            for n in 1.. {
                let (len, from) = server.recv_from(&mut buf).await.unwrap();
                // The first two got lost, and one answer is meant for someone else.
                if n == 3 {
                    server.send_to(b"\x99\x99wrong", from).await.unwrap();
                    server.send_to(&buf[..len], from).await.unwrap();
                    return n;
                }
            }
            0
        });
        let begin = Instant::now();
        assert_eq!(ask_upstream(&up, QUESTION).await.as_deref(), Some(QUESTION));
        assert_eq!(asked.await.unwrap(), 3);
        assert!(begin.elapsed() < Duration::from_secs(1), "{:?}", begin.elapsed());
    }
}
