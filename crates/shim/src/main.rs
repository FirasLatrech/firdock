// Stands where containerd looks for its shim, which it runs once to start a container and once after its end.
//
// The real shim is a Go program that needs 3 ms to get going each time. So one that is ready to serve waits in
// `POOL`: `start` hands it out, and sees to the next one after it has answered. containerd also has every
// container deleted a second time, in case its shim died. After a normal end there's nothing left to delete.
// Together that takes about 9 ms off a `docker run`. Whatever isn't the usual case goes to the real shim.
use std::ffi::OsString;
use std::fs::{self, File, OpenOptions};
use std::io::Write;
use std::os::fd::{AsRawFd, IntoRawFd, RawFd};
use std::os::unix::fs::{symlink, DirBuilderExt, MetadataExt, PermissionsExt};
use std::os::unix::net::{UnixListener, UnixStream};
use std::os::unix::process::CommandExt;
use std::path::Path;
use std::process::{exit, Command, Stdio};

const REAL: &str = "/usr/libexec/containerd-shim-runc-v2";
const POOL: &str = "/run/containerd/shims";
const F_SETFD: i32 = 2;
const LOCK_EX: i32 = 2;

extern "C" {
    fn fork() -> i32;
    fn setsid() -> i32;
    fn dup2(a: RawFd, b: RawFd) -> i32;
    fn fcntl(fd: RawFd, what: i32, ...) -> i32;
    fn close(fd: RawFd) -> i32;
    fn getppid() -> i32;
    fn getpid() -> i32;
    fn _exit(code: i32) -> !;
    fn flock(fd: RawFd, what: i32) -> i32;
}

struct Args {
    all: Vec<OsString>,
    namespace: String,
    address: String,
    id: String,
    action: String,
    usual: bool,
}

fn args() -> Args {
    let all: Vec<OsString> = std::env::args_os().skip(1).collect();
    let mut a = Args { namespace: String::new(), address: String::new(), id: String::new(), action: String::new(), usual: true, all };
    let words: Vec<String> = a.all.iter().map(|w| w.to_string_lossy().into_owned()).collect();
    let mut words = words.into_iter();
    while let Some(w) = words.next() {
        let mut value = || words.next().unwrap_or_default();
        match w.as_str() {
            "-namespace" => a.namespace = value(),
            "-address" => a.address = value(),
            "-id" => a.id = value(),
            "-publish-binary" | "-bundle" => drop(value()),
            "start" | "delete" => a.action = w,
            _ => a.usual = false,
        }
    }
    a.usual &= !a.namespace.is_empty() && !a.id.is_empty() && !a.namespace.contains('/') && !a.id.contains('/');
    a
}

fn real(a: &Args) -> ! {
    let e = Command::new(REAL).args(&a.all).exec();
    eprintln!("{REAL}: {e}");
    exit(1)
}

/// A server that isn't anyone's yet, listening on a socket of its own.
fn spawn(a: &Args, oom: &str) -> std::io::Result<String> {
    let n = format!("{}-{}", unsafe { getpid() }, std::time::UNIX_EPOCH.elapsed().map_or(0, |d| d.as_nanos()));
    let sock = format!("{POOL}/{n}.sock");
    let listener = UnixListener::bind(&sock)?;
    fs::set_permissions(&sock, fs::Permissions::from_mode(0o600))?;
    let fd = listener.into_raw_fd();
    let mut c = Command::new(REAL);
    c.args(["-namespace", &a.namespace, "-id", &n, "-address", &a.address]);
    c.env("GOMAXPROCS", "4").current_dir(POOL).stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null()).process_group(0);
    // It expects the socket as its first extra file. A copy stays open in the new program, the original doesn't.
    unsafe {
        c.pre_exec(move || {
            let copied = if fd == 3 { fcntl(fd, F_SETFD, 0) } else { dup2(fd, 3) };
            if copied < 0 { Err(std::io::Error::last_os_error()) } else { Ok(()) }
        });
    }
    let child = c.spawn()?;
    unsafe { close(fd) };
    let _ = fs::write(format!("/proc/{}/oom_score_adj", child.id()), oom);
    Ok(sock)
}

fn ready(sock: &str) -> bool {
    UnixStream::connect(sock).is_ok()
}

/// Takes one that waits. A name can only be taken once.
fn take(a: &Args) -> Option<String> {
    for (path, n) in waiting(a) {
        if fs::remove_file(path).is_ok() {
            let sock = format!("{POOL}/{n}.sock");
            if ready(&sock) {
                return Some(sock);
            }
            let _ = fs::remove_file(sock);
        }
    }
    None
}

fn waiting(a: &Args) -> impl Iterator<Item = (std::path::PathBuf, String)> {
    let mine = format!("ready-{}-", a.namespace);
    let all = fs::read_dir(POOL).into_iter().flatten().flatten();
    all.filter_map(move |e| Some((e.path(), e.file_name().to_str()?.strip_prefix(&mine)?.to_string())))
}

/// One waits, also after many containers were started at once.
fn refill(a: &Args, oom: &str) -> std::io::Result<()> {
    let lock = File::create(format!("{POOL}/lock"))?;
    unsafe { flock(lock.as_raw_fd(), LOCK_EX) };
    if waiting(a).next().is_none() {
        let sock = spawn(a, oom)?;
        let n = Path::new(&sock).file_stem().unwrap_or_default().to_string_lossy().into_owned();
        File::create(format!("{POOL}/ready-{}-{n}", a.namespace))?;
    }
    Ok(())
}

fn start(a: &Args) -> std::io::Result<()> {
    let _ = fs::DirBuilder::new().mode(0o711).create(POOL);
    let _ = symlink("/dev/console", format!("{POOL}/log"));
    // Like the real one: a bit more likely to be killed for memory than containerd.
    let mine = fs::read_to_string(format!("/proc/{}/oom_score_adj", unsafe { getppid() }))?;
    let oom = (mine.trim().parse::<i32>().unwrap_or(0) + 1).min(1000).to_string();
    let sock = match take(a) {
        Some(s) => s,
        None => spawn(a, &oom)?,
    };
    print!(r#"{{"version":3,"address":"unix://{sock}","protocol":"ttrpc"}}"#);
    std::io::stdout().flush()?;
    // containerd waits for the end of this process and for its output to be closed. The rest is nobody's wait.
    if unsafe { fork() } == 0 {
        unsafe {
            setsid();
            if let Ok(null) = OpenOptions::new().read(true).write(true).open("/dev/null") {
                for fd in 0..3 {
                    dup2(null.as_raw_fd(), fd);
                }
            }
        }
        let _ = refill(a, &oom);
        unsafe { _exit(0) };
    }
    Ok(())
}

/// Whether this container has something only the real shim deals with: a group to join, or settings of its own.
fn unusual() -> bool {
    let spec = fs::read("config.json").unwrap_or_default();
    let has = |what: &[u8]| spec.windows(what.len()).any(|w| w == what);
    spec.is_empty() || std::env::var_os("SCHED_CORE").is_some() || has(b"io.containerd.runc.v2.group") || has(b"io.kubernetes.cri.sandbox-id")
}

/// After a normal end the runtime knows nothing of the container any more, and nothing is mounted.
fn gone(a: &Args) -> bool {
    let options = fs::read_to_string("options.json").unwrap_or_default();
    let Some(root) = options.split(r#""root":""#).nth(1).and_then(|r| r.split('"').next()) else { return false };
    let mounted = match (fs::metadata("rootfs"), fs::metadata(".")) {
        (Ok(r), Ok(b)) => r.dev() != b.dev(),
        _ => false,
    };
    !root.contains('\\') && !Path::new(root).join(&a.namespace).join(&a.id).exists() && !mounted
}

fn varint(out: &mut Vec<u8>, mut n: u64) {
    while n > 127 {
        out.push(n as u8 | 128);
        n >>= 7;
    }
    out.push(n as u8);
}

fn deleted() {
    let pid = fs::read_to_string("init.pid").ok().and_then(|p| p.trim().parse().ok()).unwrap_or(0);
    let now = std::time::UNIX_EPOCH.elapsed().unwrap_or_default();
    let mut at = vec![8];
    varint(&mut at, now.as_secs());
    at.push(16);
    varint(&mut at, now.subsec_nanos() as u64);
    // DeleteResponse: the process, how it ended (as if killed, like the real shim says), and when.
    let mut out = vec![8];
    varint(&mut out, pid);
    out.push(16);
    varint(&mut out, 137);
    out.push(26);
    varint(&mut out, at.len() as u64);
    out.extend(at);
    let _ = std::io::stdout().write_all(&out);
}

/// The server has ended, and leaves its socket behind.
fn remove_socket() {
    let params = fs::read_to_string("bootstrap.json").unwrap_or_default();
    if let Some(sock) = params.split("unix://").nth(1).and_then(|s| s.split('"').next()).filter(|s| s.starts_with(POOL)) {
        let _ = fs::remove_file(sock);
    }
}

fn main() {
    let a = args();
    if a.action == "delete" {
        remove_socket();
    }
    match a.action.as_str() {
        "delete" if a.usual && gone(&a) => deleted(),
        "start" if a.usual && !unusual() => {
            if start(&a).is_err() {
                real(&a);
            }
        }
        _ => real(&a),
    }
}
