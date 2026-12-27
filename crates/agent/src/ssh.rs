// ssh into a machine. Each connection gets an OpenSSH server of its own (image/Dockerfile), started inside the
// machine on the very socket that leads to `ssh` on the Mac. So nothing waits in a machine that nobody is
// connected to, and nothing listens on any network: whoever gets here can open Firdock's socket on the Mac.
use crate::{api, files, machines};
use serde_json::{json, Value};
use std::collections::HashSet;
use std::io::{Read, Result, Write};
use std::os::fd::OwnedFd;
use std::os::unix::fs::OpenOptionsExt;
use std::path::Path;
use std::process::Stdio;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Mutex;
use tokio::net::UnixStream;

/// The server, as machines see it.
pub const DIR: &str = "/opt/firdock/ssh";
/// The keys, which the Mac makes and sends along. Every machine sees this folder as DIR/keys, and can't change it.
pub const KEYS: &str = "/run/firdock-ssh";

static WRITING: Mutex<()> = Mutex::new(());
static OPEN: AtomicUsize = AtomicUsize::new(0);

fn put(name: &str, mode: u32, text: &str) -> Result<()> {
    let _one_at_a_time = WRITING.lock().unwrap();
    let path = Path::new(KEYS).join(name);
    if std::fs::read(&path).is_ok_and(|t| t == text.as_bytes()) {
        return Ok(());
    }
    let new = path.with_extension("new");
    let _ = std::fs::remove_file(&new);
    std::fs::OpenOptions::new().write(true).create_new(true).mode(mode).open(&new)?.write_all(text.as_bytes())?;
    std::fs::rename(new, path)
}

fn has_account(pid: i32, user: &str) -> bool {
    let mut accounts = String::new();
    let read = files::open_regular(Path::new(&format!("/proc/{pid}/root")), "/etc/passwd").map(|mut f| f.read_to_string(&mut accounts));
    matches!(read, Ok(Ok(_))) && accounts.lines().any(|l| l.split(':').next() == Some(user))
}

fn prepare(req: &Value) -> std::result::Result<(String, i32, String), String> {
    let text = |key: &str| req[key].as_str().unwrap_or("").to_string();
    let (name, mut user) = (text("name"), text("user"));
    let Some(pid) = machines::pid_of(&name) else { return Err(machines::not_running(&name)) };
    if user.is_empty() {
        user = machines::default_user(&name)?;
    }
    if !has_account(pid, &user) {
        return Err(format!("no user '{user}' in machine '{name}'"));
    }
    // The server reads the second one as the user who logs in.
    put("host_key", 0o600, &text("host_key")).and_then(|_| put("authorized_keys", 0o644, &text("key"))).map_err(|e| format!("keys: {e}"))?;
    Ok((name, pid, user))
}

pub async fn serve(req: &Value, mut s: UnixStream) {
    let (name, pid, user) = match prepare(req) {
        Ok(to) => to,
        Err(e) => {
            api::send(&mut s, json!({"error": e})).await;
            return;
        }
    };
    // From here on the connection belongs to ssh.
    if api::send(&mut s, json!({"ok": true})).await {
        if let Err(e) = run(&name, pid, &user, s).await {
            eprintln!("agent: ssh into {name}: {e}");
        }
    }
}

async fn run(name: &str, pid: i32, user: &str, s: UnixStream) -> Result<()> {
    let s = s.into_std()?;
    s.set_nonblocking(false)?;
    let s = OwnedFd::from(s);
    let mut c = api::inside(name, pid);
    c.args([&format!("{DIR}/sshd"), "-i", "-f", &format!("{DIR}/sshd_config")]);
    c.env("FIRDOCK_USER", user).env("SSH_AUTH_SOCK", crate::mac::SSH_SOCK);
    let mut server = c.stdin(Stdio::from(s.try_clone()?)).stdout(Stdio::from(s)).spawn()?;
    // The command still holds the socket, and ssh would wait for that.
    drop(c);
    OPEN.fetch_add(1, Ordering::SeqCst);
    let ended = server.wait().await;
    OPEN.fetch_sub(1, Ordering::SeqCst);
    ended.map(|_| ())
}

/// The sockets of a machine's ssh servers, by their number. What listens there for `ssh -R` leads to the Mac. Offered
/// to the Mac like the ports of other programs, it would lead there in a circle.
pub fn sockets(name: &str) -> HashSet<u64> {
    let mut out = HashSet::new();
    if OPEN.load(Ordering::SeqCst) == 0 {
        return out;
    }
    let pids = std::fs::read_to_string(machines::exec_cgroup(name)).unwrap_or_default();
    for pid in pids.lines().filter(|p| std::fs::read_link(format!("/proc/{p}/exe")).is_ok_and(|e| e.ends_with("ssh/sshd-session"))) {
        for f in std::fs::read_dir(format!("/proc/{pid}/fd")).into_iter().flatten().flatten() {
            let to = std::fs::read_link(f.path()).unwrap_or_default();
            out.extend(to.to_str().and_then(|t| t.strip_prefix("socket:[")?.strip_suffix(']')?.parse::<u64>().ok()));
        }
    }
    out
}
