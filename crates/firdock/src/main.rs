// What the daemon says gets a time in front, so everything goes through here.
macro_rules! eprintln {
    ($($text:tt)*) => { crate::log::line(format_args!($($text)*)) };
}

mod comeback;
mod daemon;
mod disk;
mod home;
mod import;
mod lend;
mod lists;
mod localhost;
mod log;
mod machine;
mod macos;
mod ports;
mod problems;
mod pulse;
mod vm;
mod watch;
mod writers;
#[path = "../../../common/dns.rs"]
mod dns;
#[path = "../../../common/relay.rs"]
mod relay;
#[path = "../../../common/channel.rs"]
pub mod channel;

use std::io::{Read, Write};
use std::os::unix::net::UnixStream;
use std::os::unix::process::CommandExt;
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

const CONTROL_TIMEOUT: Duration = Duration::from_secs(60);
const START_TIMEOUT: Duration = Duration::from_secs(120);
// More than the daemon gives the VM before it switches it off.
const STOP_TIMEOUT: Duration = Duration::from_secs(60);
const USAGE: &str = "Firdock: containers on macOS

Usage: firdock <command>

  start         Start the VM and Docker Engine
  stop          Shut down cleanly
  status        Show whether it is running
  logs          Print the VM console log
  repair        Repair Docker's disk when it's damaged. The old one is kept
  setup         Create the `firdock` Docker context
  setup-domains Print the commands that enable *.firdock.local
  ca            Print the local HTTPS CA certificate
  version       Print the version and which VM image is used
  docker ...    Run docker against this engine
  import        Copy images, volumes and containers from OrbStack or Docker Desktop

  machine ...   Create and manage Linux machines (see `firdock machine`)
  shell [name]  Open a shell in a machine (-u user, -w dir)
  run <cmd>     Run a command in a machine (-m machine, -u user, -w dir)
  push <a> <b>  Copy a macOS path into a machine (-m machine)
  pull <a> <b>  Copy a machine path to macOS (-m machine)
";

pub struct Paths {
    pub home: String,
    pub kernel: String,
    pub rootfs: String,
    pub data: String,
    pub config_dir: String,
    pub console_log: String,
    pub daemon_log: String,
    pub mac_file: String,
    pub docker_sock: String,
    pub control_sock: String,
    pub lock: String,
}

impl Paths {
    fn new() -> Paths {
        let home = channel::home();
        let f = |p: &str| format!("{home}/{p}");
        let image = image_dir(&home);
        Paths {
            kernel: format!("{image}/vmlinux"),
            rootfs: format!("{image}/rootfs.img"),
            data: f("data.img"),
            config_dir: f("config"),
            console_log: f("log/console.log"),
            daemon_log: f("log/daemon.log"),
            mac_file: f("mac"),
            docker_sock: f("run/docker.sock"),
            control_sock: f("run/control.sock"),
            lock: f("lock"),
            home,
        }
    }
}

// `FIRDOCK_IMAGE_DIR` wins, then the image inside the app, then, for a dev build, the repo's
// image/out from scripts/build-image.sh, then `<home>/image`. The VM only reads it.
fn image_dir(home: &str) -> String {
    if let Ok(dir) = std::env::var("FIRDOCK_IMAGE_DIR") {
        return dir;
    }
    let bundled = std::env::current_exe()
        .and_then(std::fs::canonicalize)
        .ok()
        .and_then(|exe| Some(exe.parent()?.parent()?.join("Resources/image")))
        .filter(|dir| dir.join("rootfs.img").exists());
    if let Some(dir) = bundled {
        return dir.display().to_string();
    }
    let repo = concat!(env!("CARGO_MANIFEST_DIR"), "/../../image/out");
    if !channel::stable() && std::path::Path::new(repo).join("rootfs.img").exists() {
        return std::fs::canonicalize(repo).map(|p| p.display().to_string()).unwrap_or(repo.to_string());
    }
    format!("{home}/image")
}

// The daemon closes the connection after replying. No reply at all means it isn't serving.
fn ask(p: &Paths, cmd: &str) -> Option<String> {
    ask_within(p, cmd, CONTROL_TIMEOUT)
}

fn ask_within(p: &Paths, cmd: &str, most: Duration) -> Option<String> {
    let mut s = UnixStream::connect(&p.control_sock).ok()?;
    s.set_read_timeout(Some(most)).ok()?;
    s.write_all(format!("{cmd}\n").as_bytes()).ok()?;
    let mut out = String::new();
    s.read_to_string(&mut out).ok()?;
    (!out.is_empty()).then_some(out)
}

/// Whether a daemon runs. It holds this lock for as long as it lives.
fn is_alive(p: &Paths) -> bool {
    let locked = std::fs::File::open(&p.lock).is_ok_and(|f| f.try_lock_shared().is_err());
    locked || UnixStream::connect(&p.control_sock).is_ok()
}

// The daemon replies before it exits. A `start` right after `stop` must not race it.
fn wait_for_exit(p: &Paths, most: Duration) -> bool {
    let begin = Instant::now();
    while is_alive(p) {
        if begin.elapsed() > most {
            return false;
        }
        std::thread::sleep(Duration::from_millis(20));
    }
    true
}

fn stuck(p: &Paths) -> String {
    let pid = std::fs::read_to_string(&p.lock).unwrap_or_default();
    if !std::path::Path::new(&p.control_sock).exists() {
        return format!("Firdock is running (process {pid}), but nothing can reach it: something has deleted {}. Start it again: firdock stop; firdock start", p.control_sock);
    }
    format!("Firdock is running (process {pid}) but doesn't answer. If that doesn't change, end it with `kill -9 {pid}` and start it again. What containers have saved stays.")
}

/// Why it didn't start, from what its log says after `from`.
fn why(p: &Paths, from: u64) -> String {
    log::ended_with(&p.daemon_log, from).map_or_else(|| format!("the VM didn't start. See {}", p.daemon_log), |(_, error)| error)
}

fn log_size(p: &Paths) -> u64 {
    std::fs::metadata(&p.daemon_log).map_or(0, |m| m.len())
}

// The VM is up and the socket exists. Docker itself starts on the first request to it.
fn ready(p: &Paths) -> bool {
    ask(p, "status").is_some_and(|s| s.starts_with("running"))
}

fn start(p: &Paths) -> Result<(), String> {
    let begin = Instant::now();
    home::prepare(p)?;
    while begin.elapsed() < START_TIMEOUT {
        let said = ask(p, "status").unwrap_or_default();
        match said.split_whitespace().next() {
            Some("running") => {
                println!("Already running.");
                return Ok(());
            }
            // Then it's gone, or asleep, or there with a new VM.
            Some("stopping") => std::thread::sleep(Duration::from_millis(50)),
            // It's asleep, or someone else is starting it right now.
            Some(state) => {
                let from = log_size(p);
                if ask_within(p, "wake", START_TIMEOUT).is_some_and(|s| s.starts_with("running")) {
                    match state {
                        "asleep" => println!("Woke up in {:.1}s. Socket: {}", begin.elapsed().as_secs_f32(), p.docker_sock),
                        _ => println!("Already running."),
                    }
                    return Ok(());
                }
                return Err(why(p, from));
            }
            None if is_alive(p) && begin.elapsed() > Duration::from_secs(5) && !std::path::Path::new(&p.control_sock).exists() => break,
            // It has only just begun, or changes from one VM to the next.
            None if is_alive(p) => std::thread::sleep(Duration::from_millis(50)),
            None => return launch(p, begin),
        }
    }
    Err(stuck(p))
}

fn launch(p: &Paths, begin: Instant) -> Result<(), String> {
    let log = log::open(&p.daemon_log).map_err(|e| home::unusable(p, &e))?;
    let from = log_size(p);
    let err = log.try_clone().map_err(|e| e.to_string())?;
    let exe = std::env::current_exe().map_err(|e| e.to_string())?;
    let mut cmd = Command::new(exe);
    cmd.arg("daemon").stdin(Stdio::null()).stdout(log).stderr(err);
    unsafe {
        cmd.pre_exec(|| {
            libc::setsid();
            Ok(())
        });
    }
    let mut child = cmd.spawn().map_err(|e| e.to_string())?;
    while begin.elapsed() < START_TIMEOUT {
        if ready(p) {
            println!("Started in {:.1}s. Socket: {}", begin.elapsed().as_secs_f32(), p.docker_sock);
            return Ok(());
        }
        match child.try_wait() {
            // If someone else started it at the same moment, only one of the two goes on.
            Ok(Some(_)) if is_alive(p) => {}
            Ok(Some(s)) if s.success() => return Err("it was stopped again before it was ready.".into()),
            Ok(Some(_)) => return Err(why(p, from)),
            _ => {}
        }
        std::thread::sleep(Duration::from_millis(50));
    }
    // It goes on without us, if Docker's disk has to be checked for example.
    let now = ask(p, "status").unwrap_or_default();
    Err(format!("the VM isn't ready after {} seconds. Look again with `firdock status`: {}\nSee {} and {}", START_TIMEOUT.as_secs(), now.trim(), p.daemon_log, p.console_log))
}

fn stop(p: &Paths) -> Result<(), String> {
    if !is_alive(p) {
        println!("Not running.");
        return Ok(());
    }
    let begin = Instant::now();
    // It can miss the question while it changes from one VM to the next.
    while ask(p, "stop").is_none() && is_alive(p) {
        if begin.elapsed() > Duration::from_secs(3) {
            // Its socket may have been deleted. A signal gets there without, and it still shuts down cleanly.
            let pid = std::fs::read_to_string(&p.lock).ok().and_then(|t| t.trim().parse::<i32>().ok()).filter(|p| *p > 1);
            if let Some(pid) = pid {
                unsafe { libc::kill(pid, libc::SIGTERM) };
            }
            break;
        }
        std::thread::sleep(Duration::from_millis(50));
    }
    if !wait_for_exit(p, STOP_TIMEOUT) {
        return Err(stuck(p));
    }
    println!("Stopped.");
    Ok(())
}

fn repair(p: &Paths) -> Result<(), String> {
    if is_alive(p) {
        return Err("Firdock is running. Stop it first: firdock stop".into());
    }
    let copy = disk::keep_copy(&p.data)?;
    println!("Repairing Docker's disk. As it was, it's kept in {copy}");
    std::env::set_var(disk::REPAIR, "1");
    start(p)?;
    println!("Look whether everything is there. If so, delete the old disk, which takes more and more space: rm '{copy}'\nIf not, go back to it: firdock stop; mv '{copy}' '{}'", p.data);
    Ok(())
}

fn status(p: &Paths) {
    let begin = Instant::now();
    let mut said = None;
    // It can miss the question while it changes from one VM to the next.
    while said.is_none() && is_alive(p) && begin.elapsed() < Duration::from_secs(5) {
        said = ask_within(p, "status", Duration::from_secs(5));
        if said.is_none() {
            std::thread::sleep(Duration::from_millis(50));
        }
    }
    match said {
        Some(s) if s.starts_with("asleep") => print!("{}", s.replacen("asleep", "asleep (starts by itself when Docker or a machine is used)", 1)),
        Some(s) => print!("{s}"),
        None if is_alive(p) => println!("not answering\n{}", stuck(p)),
        None => {
            println!("stopped");
            if let Some((time, error)) = log::ended_with(&p.daemon_log, 0) {
                println!("It ended by itself at {time}: {error}");
            }
        }
    }
}

fn setup(p: &Paths) -> Result<(), String> {
    let host = format!("host=unix://{}", p.docker_sock);
    let ok = Command::new("docker")
        .args(["context", "create", channel::context(), "--description", channel::name(), "--docker", &host])
        .status()
        .map_err(|e| format!("docker client not found: {e}"))?;
    if !ok.success() {
        println!("Context may already exist. Check with: docker context ls");
    }
    println!("Use it with: docker --context {} ps", channel::context());
    println!("Your current Docker context was not changed.");
    Ok(())
}

fn exit_with(code: Result<i32, String>) -> Result<(), String> {
    std::process::exit(code?)
}

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let p = Paths::new();
    let result: Result<(), String> = match args.first().map(String::as_str) {
        Some("version" | "--version" | "-V") => {
            println!("{} {}", channel::name(), env!("CARGO_PKG_VERSION"));
            println!("data  {}", p.home);
            println!("image {}", std::path::Path::new(&p.rootfs).parent().map(|d| d.display().to_string()).unwrap_or_default());
            Ok(())
        }
        Some("daemon") => {
            log::of_daemon();
            tokio::runtime::Runtime::new().map_err(|e| e.to_string()).and_then(|rt| rt.block_on(daemon::run(p)))
        }
        // For read_certificates in macos.rs.
        Some("__certificates") => {
            print!("{}", macos::certificates());
            Ok(())
        }
        Some("start") => start(&p),
        Some("repair") => repair(&p),
        Some("stop") => stop(&p),
        Some("status") => {
            status(&p);
            Ok(())
        }
        Some("logs") => std::fs::read_to_string(&p.console_log)
            .map(|s| print!("{s}"))
            .map_err(|e| e.to_string()),
        Some("ca") => ask(&p, "ca")
            .map(|s| print!("{s}"))
            .ok_or_else(|| "Not running.".to_string()),
        Some("setup") => setup(&p),
        Some("import") => import::command(&p, &args[1..]),
        Some("machine") => machine::command(&p, &args[1..]),
        Some("shell") => exit_with(machine::shell(&p, &args[1..])),
        Some("run") => exit_with(machine::run(&p, &args[1..])),
        Some("push") => exit_with(machine::transfer(&p, &args[1..], true)),
        Some("pull") => exit_with(machine::transfer(&p, &args[1..], false)),
        Some("setup-domains") => {
            println!(
                "Run these yourself. The first needs your password, the second asks to trust the CA.\n\n\
                 sudo mkdir -p /etc/resolver\n\
                 printf 'nameserver 127.0.0.1\\nport {port}\\n' | sudo tee /etc/resolver/{suffix}\n\
                 firdock ca > {home}/ca.pem\n\
                 security add-trusted-cert -r trustRoot -p ssl -k ~/Library/Keychains/login.keychain-db {home}/ca.pem",
                port = channel::dns_port(),
                home = p.home,
                suffix = dns::SUFFIX
            );
            Ok(())
        }
        Some("docker") => {
            let e = Command::new("docker")
                .env("DOCKER_HOST", format!("unix://{}", p.docker_sock))
                .env_remove("DOCKER_CONTEXT")
                .args(&args[1..])
                .exec();
            Err(format!("could not run docker: {e}"))
        }
        None | Some("help" | "--help" | "-h") => {
            print!("{USAGE}");
            Ok(())
        }
        Some(other) => Err(format!("there's no command '{other}'. `firdock help` lists them")),
    };
    if let Err(e) = result {
        eprintln!("firdock: {e}");
        std::process::exit(1);
    }
}
