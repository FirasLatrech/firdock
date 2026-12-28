// Request API on vsock: one JSON line in, JSON lines out, or binary frames for exec.
use crate::machines;
use serde_json::{json, Value};
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd, RawFd};
use std::os::unix::fs::OpenOptionsExt;
use std::process::Stdio;
use std::sync::Arc;
use std::time::Duration;
use tokio::io::unix::AsyncFd;
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};
use tokio::net::UnixStream;
use tokio::process::Command;
use tokio::sync::mpsc;

const STDIN: u8 = 0;
const STDOUT: u8 = 1;
const STDERR: u8 = 2;
const RESIZE: u8 = 3;
const STDIN_EOF: u8 = 4;
const EXIT: u8 = 5;
const TIOCGPTPEER: libc::c_ulong = 0x5441;
const DRAIN_IDLE: Duration = Duration::from_millis(200);
/// Whoever has heard how it ended hangs up at once.
const FAREWELL: Duration = Duration::from_secs(5);

pub async fn send(s: &mut UnixStream, v: Value) -> bool {
    s.write_all(format!("{v}\n").as_bytes()).await.is_ok()
}

fn done(r: Result<(), String>) -> Value {
    match r {
        Ok(()) => json!({"ok": true}),
        Err(e) => json!({"error": e}),
    }
}

// Runs a long job and passes on what it says. It keeps going if the client disconnects, so cleanup still runs.
async fn with_progress<T, F>(s: &mut UnixStream, job: impl FnOnce(mpsc::UnboundedSender<String>) -> F) -> Result<T, String>
where
    T: Send + 'static,
    F: std::future::Future<Output = Result<T, String>> + Send + 'static,
{
    let (tx, mut rx) = mpsc::unbounded_channel::<String>();
    let mut job = tokio::spawn(job(tx));
    let result = loop {
        tokio::select! {
            Some(m) = rx.recv() => { send(s, json!({"progress": m})).await; }
            r = &mut job => break r,
        }
    };
    while let Ok(m) = rx.try_recv() {
        send(s, json!({"progress": m})).await;
    }
    result.unwrap_or_else(|e| Err(e.to_string()))
}

pub async fn serve(mut s: UnixStream) {
    let Some(line) = crate::read_line(&mut s).await else { return };
    let Ok(req) = serde_json::from_str::<Value>(&line) else {
        send(&mut s, json!({"error": "bad request"})).await;
        return;
    };
    let name = req["name"].as_str().unwrap_or("").to_string();
    let op = req["op"].as_str().unwrap_or("").to_string();
    let _guard = if matches!(op.as_str(), "start" | "stop" | "restart" | "delete" | "rename" | "clone" | "export") {
        Some(machines::lock(&name).await)
    } else {
        None
    };
    let reply = match op.as_str() {
        "list" => json!({"ok": machines::list()}),
        "docker_state" => json!({"ok": crate::docker_wanted()}),
        "docker_check" => done(crate::settings::check(&name).await),
        "docker_restart" => done(crate::settings::restart().await),
        "info" => match machines::info(&name) {
            Ok(v) => json!({"ok": v}),
            Err(e) => json!({"error": e}),
        },
        "create" => {
            let req2 = req.clone();
            let job = |tx: mpsc::UnboundedSender<String>| async move {
                let mut progress = move |m: String| {
                    let _ = tx.send(m);
                };
                machines::create(&req2, &mut progress).await
            };
            match with_progress(&mut s, job).await {
                Ok(name) => json!({"ok": name}),
                Err(e) => json!({"error": e}),
            }
        }
        "k8s" => match req["do"].as_str() {
            Some("start") => match with_progress(&mut s, crate::k8s::start).await {
                Ok(v) => json!({"ok": v}),
                Err(e) => json!({"error": e}),
            },
            Some("stop") => done(crate::k8s::stop().await),
            Some("delete") => done(crate::k8s::delete().await),
            _ => json!({"ok": crate::k8s::status()}),
        },
        "start" => done(machines::start(&name).await),
        "stop" => done(machines::stop(&name).await),
        "restart" => {
            let r = machines::stop(&name).await;
            done(match r {
                Ok(()) => machines::start(&name).await,
                e => e,
            })
        }
        "delete" => done(machines::delete(&name).await),
        "rename" => done(machines::rename(&name, req["new"].as_str().unwrap_or("")).await),
        "clone" => done(machines::clone(&name, req["new"].as_str().unwrap_or("")).await),
        "export" => done(machines::export(&name, req["path"].as_str().unwrap_or("")).await),
        "import" => done(machines::import(req["path"].as_str().unwrap_or(""), &name).await),
        "files" | "read_file" | "save_file" => match crate::files::handle(&op, &req).await {
            Ok(v) => json!({"ok": v}),
            Err(e) => json!({"error": e}),
        },
        "exec" | "kubectl" | "debug" => return exec(req, s).await,
        "ssh" => return crate::ssh::serve(&req, s).await,
        _ => json!({"error": "unknown operation"}),
    };
    // These change nothing, so there's nothing to wait for. While something writes a lot, the disk takes seconds.
    if matches!(op.as_str(), "list" | "docker_state" | "info" | "files" | "read_file") {
        send(&mut s, reply).await;
        return;
    }
    // Like Docker's answers, this one comes when what it's about is on disk.
    let reply = crate::late::on_disk().await.map_or_else(|e| json!({"error": e.to_string()}), |_| reply);
    send(&mut s, reply).await;
}

async fn write_frame<W: AsyncWrite + Unpin>(w: &mut W, kind: u8, data: &[u8]) -> std::io::Result<()> {
    let mut f = Vec::with_capacity(5 + data.len());
    f.push(kind);
    f.extend_from_slice(&(data.len() as u32).to_be_bytes());
    f.extend_from_slice(data);
    w.write_all(&f).await
}

async fn read_frame<R: AsyncRead + Unpin>(r: &mut R) -> std::io::Result<(u8, Vec<u8>)> {
    let kind = r.read_u8().await?;
    let n = r.read_u32().await? as usize;
    if n > 1 << 20 {
        return Err(std::io::ErrorKind::InvalidData.into());
    }
    let mut d = vec![0u8; n];
    r.read_exact(&mut d).await?;
    Ok((kind, d))
}

/// Runs what is added to it in all of a machine's namespaces, and within the machine's limits.
pub fn inside(name: &str, pid: i32) -> Command {
    let mut c = Command::new("nsenter");
    c.env_clear();
    c.args(["-t", &pid.to_string(), "-m", "-u", "-i", "-n", "-p", "-C", "-r", "-w", "--"]);
    let procs = machines::exec_cgroup(name);
    unsafe {
        c.pre_exec(move || {
            // Best effort: a machine with no cgroup still runs the command.
            let _ = std::fs::write(&procs, "0");
            Ok(())
        });
    }
    c
}

fn exec_command(req: &Value, pid: i32, user: &str) -> Command {
    match req["op"].as_str() {
        Some("kubectl") => return crate::k8s::kubectl(req),
        Some("debug") => return crate::debug::command(req),
        _ => {}
    }
    let mut c = inside(req["name"].as_str().unwrap_or(""), pid);
    if let Some(t) = req["term"].as_str() {
        c.env("TERM", t);
    }
    c.args([&format!("{}/firdock-agent", machines::agent_dir()), "__run", user]);
    c.arg(req["cwd"].as_str().unwrap_or(""));
    c.arg(if req["login"] == true { "1" } else { "0" });
    for a in req["argv"].as_array().into_iter().flatten() {
        c.arg(a.as_str().unwrap_or(""));
    }
    c.kill_on_drop(true);
    c
}

struct Pty(AsyncFd<OwnedFd>);

impl Pty {
    async fn read(&self, buf: &mut [u8]) -> std::io::Result<usize> {
        loop {
            let mut g = self.0.readable().await?;
            match g.try_io(|f| {
                let n = unsafe { libc::read(f.as_raw_fd(), buf.as_mut_ptr().cast(), buf.len()) };
                if n < 0 { Err(std::io::Error::last_os_error()) } else { Ok(n as usize) }
            }) {
                Ok(r) => return r,
                Err(_) => continue,
            }
        }
    }
    async fn write_all(&self, mut data: &[u8]) -> std::io::Result<()> {
        while !data.is_empty() {
            let mut g = self.0.writable().await?;
            match g.try_io(|f| {
                let n = unsafe { libc::write(f.as_raw_fd(), data.as_ptr().cast(), data.len()) };
                if n < 0 { Err(std::io::Error::last_os_error()) } else { Ok(n as usize) }
            }) {
                Ok(Ok(n)) => data = &data[n..],
                Ok(Err(e)) => return Err(e),
                Err(_) => continue,
            }
        }
        Ok(())
    }
}

fn set_size(fd: RawFd, data: &[u8]) {
    if data.len() == 4 {
        let ws = libc::winsize {
            ws_row: u16::from_be_bytes([data[0], data[1]]),
            ws_col: u16::from_be_bytes([data[2], data[3]]),
            ws_xpixel: 0,
            ws_ypixel: 0,
        };
        unsafe { libc::ioctl(fd, libc::TIOCSWINSZ, &ws) };
    }
}

// Once the command has exited, only a background job can still hold the pipe open, so an idle pipe
// means we're done. Data still flowing, however slow the client, is never cut off.
async fn pump<R: AsyncRead + Unpin + Send + 'static>(mut r: R, kind: u8, tx: mpsc::Sender<(u8, Vec<u8>)>, exited: Arc<tokio::sync::Notify>) {
    let mut buf = vec![0u8; 32768];
    let mut done = std::pin::pin!(exited.notified());
    done.as_mut().enable();
    let mut finished = false;
    loop {
        let n = if finished {
            match tokio::time::timeout(DRAIN_IDLE, r.read(&mut buf)).await {
                Ok(Ok(n)) => n,
                _ => break,
            }
        } else {
            tokio::select! {
                _ = done.as_mut() => { finished = true; continue; }
                n = r.read(&mut buf) => match n { Ok(n) => n, Err(_) => break },
            }
        };
        if n == 0 || tx.send((kind, buf[..n].to_vec())).await.is_err() {
            break;
        }
    }
}

/// The machine a command goes to, and the user there.
fn machine(req: &Value) -> Result<(i32, String), String> {
    let name = req["name"].as_str().unwrap_or("");
    let pid = machines::pid_of(name).ok_or_else(|| machines::not_running(name))?;
    let user = req["user"].as_str().filter(|u| !u.is_empty()).map(String::from);
    Ok((pid, user.map_or_else(|| machines::default_user(name), Ok)?))
}

async fn exec(mut req: Value, mut s: UnixStream) {
    let target = match req["op"].as_str() {
        Some("kubectl") => crate::k8s::wake().await.map(|_| (1, "root".into())),
        Some("debug") => crate::debug::find(&mut req).await.map(|_| (1, "root".into())),
        _ => machine(&req),
    };
    let (pid, user) = match target {
        Ok(t) => t,
        Err(e) => {
            send(&mut s, json!({"error": e})).await;
            return;
        }
    };
    if !send(&mut s, json!({"ok": true})).await {
        return;
    }
    let (mut rd, mut wr) = tokio::io::split(s);
    let (tx, mut rx) = mpsc::channel::<(u8, Vec<u8>)>(8);
    let writer = tokio::spawn(async move {
        while let Some((k, d)) = rx.recv().await {
            let stop = k == EXIT;
            if write_frame(&mut wr, k, &d).await.is_err() || stop {
                break;
            }
        }
        let _ = wr.shutdown().await;
    });
    let code = if req["tty"] == true {
        exec_tty(&req, pid, &user, &mut rd, tx.clone()).await
    } else {
        exec_pipes(&req, pid, &user, &mut rd, tx.clone()).await
    };
    let _ = tx.send((EXIT, code.to_be_bytes().to_vec())).await;
    drop(tx);
    let _ = writer.await;
    // A short command ends before all of its input is here. If that stayed unread, closing the connection would take
    // the output along.
    let mut rest = [0; 4096];
    let _ = tokio::time::timeout(FAREWELL, async { while rd.read(&mut rest).await.is_ok_and(|n| n > 0) {} }).await;
}

async fn exec_tty<R: AsyncRead + Unpin>(req: &Value, pid: i32, user: &str, mut rd: R, tx: mpsc::Sender<(u8, Vec<u8>)>) -> i32 {
    // Allocate from the machine's own devpts. A VM terminal isn't visible in there, and tty(1)
    // and ttyname() would report "not a tty".
    let Ok(ptmx) = std::fs::OpenOptions::new().read(true).write(true).custom_flags(libc::O_NOCTTY).open(format!("/proc/{pid}/root/dev/pts/ptmx")) else {
        return 126;
    };
    let master = OwnedFd::from(ptmx);
    let unlock: libc::c_int = 0;
    let peer = unsafe {
        libc::ioctl(master.as_raw_fd(), libc::TIOCSPTLCK, &unlock);
        libc::ioctl(master.as_raw_fd(), TIOCGPTPEER as _, libc::O_RDWR | libc::O_NOCTTY)
    };
    if peer < 0 {
        return 126;
    }
    let slave = unsafe { OwnedFd::from_raw_fd(peer) };
    let rows = req["rows"].as_u64().unwrap_or(24) as u16;
    let cols = req["cols"].as_u64().unwrap_or(80) as u16;
    let mut size = rows.to_be_bytes().to_vec();
    size.extend_from_slice(&cols.to_be_bytes());
    set_size(master.as_raw_fd(), &size);
    unsafe {
        let flags = libc::fcntl(master.as_raw_fd(), libc::F_GETFL);
        libc::fcntl(master.as_raw_fd(), libc::F_SETFL, flags | libc::O_NONBLOCK);
    }
    let mut c = exec_command(req, pid, user);
    let dup = |f: &OwnedFd| f.try_clone().map(Stdio::from);
    let (Ok(i), Ok(o), Ok(e)) = (dup(&slave), dup(&slave), dup(&slave)) else { return 126 };
    c.stdin(i).stdout(o).stderr(e);
    unsafe {
        c.pre_exec(|| {
            libc::setsid();
            if libc::ioctl(0, libc::TIOCSCTTY as _, 0) != 0 {
                return Err(std::io::Error::last_os_error());
            }
            Ok(())
        });
    }
    let Ok(mut child) = c.spawn() else { return 126 };
    drop(slave);
    // Safe: `master` is an owned PTY descriptor that AsyncFd keeps alive until it deregisters.
    let Ok(afd) = (unsafe { AsyncFd::register(master) }) else { return 126 };
    let pty = Arc::new(Pty(afd));
    let mut reader = {
        let (pty, tx) = (pty.clone(), tx);
        tokio::spawn(async move {
            let mut buf = vec![0u8; 32768];
            while let Ok(n) = pty.read(&mut buf).await {
                if n == 0 || tx.send((STDOUT, buf[..n].to_vec())).await.is_err() {
                    break;
                }
            }
        })
    };
    let code = loop {
        tokio::select! {
            f = read_frame(&mut rd) => match f {
                Ok((STDIN, d)) => { let _ = pty.write_all(&d).await; }
                Ok((RESIZE, d)) => set_size(pty.0.get_ref().as_raw_fd(), &d),
                Ok((STDIN_EOF, _)) => { let _ = pty.write_all(&[4]).await; }
                Ok(_) => {}
                // Client is gone: the reader holds the master too, so stop it to hang up.
                Err(_) => {
                    reader.abort();
                    return 130;
                }
            },
            st = child.wait() => break st.ok().and_then(|s| s.code()).unwrap_or(1),
        }
    };
    // Background jobs can hold the slave open forever, so only drain briefly.
    if tokio::time::timeout(DRAIN_IDLE, &mut reader).await.is_err() {
        reader.abort();
    }
    code
}

async fn exec_pipes<R: AsyncRead + Unpin>(req: &Value, pid: i32, user: &str, mut rd: R, tx: mpsc::Sender<(u8, Vec<u8>)>) -> i32 {
    let mut c = exec_command(req, pid, user);
    c.stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::piped());
    let Ok(mut child) = c.spawn() else { return 126 };
    let mut stdin = child.stdin.take();
    let exited = Arc::new(tokio::sync::Notify::new());
    let out = tokio::spawn(pump(child.stdout.take().unwrap(), STDOUT, tx.clone(), exited.clone()));
    let err = tokio::spawn(pump(child.stderr.take().unwrap(), STDERR, tx, exited.clone()));
    let mut client_open = true;
    let code = loop {
        tokio::select! {
            f = read_frame(&mut rd), if client_open => match f {
                Ok((STDIN, d)) => {
                    if let Some(w) = stdin.as_mut() { let _ = w.write_all(&d).await; }
                }
                Ok((STDIN_EOF, _)) => stdin = None,
                Ok(_) => {}
                Err(_) => { client_open = false; let _ = child.start_kill(); }
            },
            st = child.wait() => break st.ok().and_then(|s| s.code()).unwrap_or(1),
        }
    };
    exited.notify_waiters();
    let _ = out.await;
    let _ = err.await;
    code
}

// Runs inside the machine via nsenter: drop to the user, then exec. Reads the machine's own
// account files, so it needs no tools from the distro.
pub fn run_as_user(args: &[String]) -> ! {
    use std::os::unix::process::CommandExt;
    let fail = |m: String| -> ! {
        eprintln!("firdock: {m}");
        std::process::exit(126)
    };
    let (user, cwd, login, argv) = (&args[0], &args[1], &args[2] == "1", &args[3..]);
    let passwd = std::fs::read_to_string("/etc/passwd").unwrap_or_default();
    let Some(entry) = passwd.lines().map(|l| l.split(':').collect::<Vec<_>>()).find(|f| f.len() >= 7 && f[0] == user) else {
        fail(format!("no such user '{user}' in this machine"))
    };
    let (Ok(uid), Ok(gid)) = (entry[2].parse::<u32>(), entry[3].parse::<u32>()) else {
        fail(format!("invalid account entry for '{user}'"))
    };
    let (home, shell) = (entry[5].to_string(), entry[6].to_string());
    let shell = if shell.is_empty() { "/bin/sh".to_string() } else { shell };
    let mut groups: Vec<u32> = vec![gid];
    for l in std::fs::read_to_string("/etc/group").unwrap_or_default().lines() {
        let f: Vec<&str> = l.split(':').collect();
        if f.len() >= 4 && f[3].split(',').any(|u| u == user) {
            if let Ok(g) = f[2].parse() {
                groups.push(g);
            }
        }
    }
    unsafe {
        if libc::setgroups(groups.len(), groups.as_ptr()) != 0 || libc::setgid(gid) != 0 || libc::setuid(uid) != 0 {
            fail(format!("could not switch to '{user}': {}", std::io::Error::last_os_error()));
        }
    }
    // nsenter's fork is our parent. If the client leaves and it's killed, take the command with it.
    unsafe { libc::prctl(libc::PR_SET_PDEATHSIG, libc::SIGKILL) };
    if cwd.is_empty() || std::env::set_current_dir(cwd).is_err() {
        let _ = std::env::set_current_dir(&home);
    }
    let name = shell.rsplit('/').next().unwrap_or("sh").to_string();
    let mut c = if argv.is_empty() {
        let mut c = std::process::Command::new(&shell);
        if login {
            c.arg0(format!("-{name}"));
        }
        c
    } else {
        let mut c = std::process::Command::new(&argv[0]);
        c.args(&argv[1..]);
        c
    };
    c.env("HOME", &home)
        .env("USER", user)
        .env("LOGNAME", user)
        .env("SHELL", &shell)
        .env("LANG", "C.UTF-8")
        .env("PATH", "/usr/local/sbin:/usr/local/bin:/usr/sbin:/usr/bin:/sbin:/bin")
        .env("SSH_AUTH_SOCK", crate::mac::SSH_SOCK);
    fail(format!("{}: {}", argv.first().unwrap_or(&shell), c.exec()))
}
