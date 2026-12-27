mod config;
mod daemon;
mod daemon_json;
mod import;
mod lend;
mod lists;
mod localhost;
mod machine;
mod macos;
mod moves;
mod owner;
mod reset;
mod settings;
mod setup;
mod vm;
mod watch;
mod writers;
#[path = "../../../common/dns.rs"]
mod dns;
#[path = "../../../common/json_text.rs"]
mod json_text;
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
const USAGE: &str = "Firdock: containers on macOS

Usage: firdock <command>

  start         Start the VM and Docker Engine
  stop          Shut down cleanly
  restart       Both, for settings that count from the next start
  status        Show whether it is running
  logs          Print the VM console log
  setup         Get this Mac ready: docker, your terminal, domains, login. --undo puts it all back
  config        Show or change settings, also Docker's own (see `firdock config --help`)
  reset         Delete all containers, images, volumes and machines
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
            home,
        }
    }
    fn create_dirs(&self) -> std::io::Result<()> {
        for d in ["image", "config", "log", "run"] {
            std::fs::create_dir_all(format!("{}/{d}", self.home))?;
        }
        Ok(())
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
    let mut s = UnixStream::connect(&p.control_sock).ok()?;
    s.set_read_timeout(Some(CONTROL_TIMEOUT)).ok()?;
    s.write_all(format!("{cmd}\n").as_bytes()).ok()?;
    let mut out = String::new();
    s.read_to_string(&mut out).ok()?;
    (!out.is_empty()).then_some(out)
}

// The daemon replies before it exits, and it holds its lock until then. A `start` right after
// `stop` must not race it.
fn wait_for_exit(p: &Paths) {
    let Ok(lock) = std::fs::File::create(format!("{}/lock", p.home)) else { return };
    let begin = Instant::now();
    while lock.try_lock().is_err() && begin.elapsed() < Duration::from_secs(10) {
        std::thread::sleep(Duration::from_millis(20));
    }
}

// The VM is up and the socket exists. Docker itself starts on the first request to it.
fn ready(p: &Paths) -> bool {
    ask(p, "status").is_some_and(|s| s.starts_with("running"))
}

/// Whether it was running.
fn stop(p: &Paths) -> bool {
    let running = ask(p, "stop").is_some();
    if running {
        wait_for_exit(p);
    }
    running
}

fn start(p: &Paths) -> Result<(), String> {
    let begin = Instant::now();
    setup::refresh(p);
    match ask(p, "status").as_deref().map(str::trim) {
        Some("asleep") => {
            ask(p, "wake").filter(|s| s.starts_with("running")).ok_or(format!("the VM didn't start. See {}", p.daemon_log))?;
            println!("Woke up in {:.1}s. Socket: {}", begin.elapsed().as_secs_f32(), p.docker_sock);
            return Ok(());
        }
        Some(s) if s.starts_with("running") => {
            println!("Already running.");
            return Ok(());
        }
        // Someone else is starting it right now.
        Some(_) => {
            let running = ask(p, "wake").is_some_and(|s| s.starts_with("running"));
            println!("{}", if running { "Already running." } else { "It didn't start." });
            return Ok(());
        }
        None => {}
    }
    p.create_dirs().map_err(|e| e.to_string())?;
    let log = std::fs::File::create(&p.daemon_log).map_err(|e| e.to_string())?;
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
    while begin.elapsed() < Duration::from_secs(120) {
        if ready(p) {
            println!("Started in {:.1}s. Socket: {}", begin.elapsed().as_secs_f32(), p.docker_sock);
            config::notes(p);
            return Ok(());
        }
        if let Ok(Some(_)) = child.try_wait() {
            let log = std::fs::read_to_string(&p.daemon_log).unwrap_or_default();
            return Err(format!("daemon exited during start:\n{log}"));
        }
        std::thread::sleep(Duration::from_millis(50));
    }
    Err(format!("timed out waiting for the VM. See {} and {}", p.daemon_log, p.console_log))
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
        Some("daemon") => tokio::runtime::Runtime::new()
            .map_err(|e| e.to_string())
            .and_then(|rt| rt.block_on(daemon::run(p))),
        // For read_certificates in macos.rs.
        Some("__certificates") => {
            print!("{}", macos::certificates());
            Ok(())
        }
        Some("start") => start(&p),
        Some("stop") => {
            println!("{}", if stop(&p) { "Stopped." } else { "Not running." });
            Ok(())
        }
        Some("restart") => {
            stop(&p);
            start(&p)
        }
        Some("status") => {
            match ask(&p, "status") {
                Some(s) if s.trim() == "asleep" => println!("asleep (starts by itself when Docker or a machine is used)"),
                Some(s) => print!("{s}"),
                None => println!("stopped"),
            }
            config::notes(&p);
            Ok(())
        }
        Some("logs") => std::fs::read_to_string(&p.console_log)
            .map(|s| print!("{s}"))
            .map_err(|e| e.to_string()),
        Some("ca") => ask(&p, "ca")
            .map(|s| print!("{s}"))
            .ok_or_else(|| "Not running.".to_string()),
        Some("setup") => setup::command(&p, &args[1..]),
        Some("config") => config::command(&p, &args[1..]),
        Some("reset") => reset::command(&p, &args[1..]),
        Some("import") => import::command(&p, &args[1..]),
        Some("machine") => machine::command(&p, &args[1..]),
        Some("shell") => exit_with(machine::shell(&p, &args[1..])),
        Some("run") => exit_with(machine::run(&p, &args[1..])),
        Some("push") => exit_with(machine::transfer(&p, &args[1..], true)),
        Some("pull") => exit_with(machine::transfer(&p, &args[1..], false)),
        // What it was called before.
        Some("setup-domains") => setup::command(&p, &["domains".into()]),
        Some("docker") => {
            let e = Command::new(setup::docker_command().unwrap_or("docker".into()))
                .env("DOCKER_HOST", format!("unix://{}", p.docker_sock))
                .env_remove("DOCKER_CONTEXT")
                .args(&args[1..])
                .exec();
            Err(format!("could not run docker: {e}"))
        }
        _ => {
            print!("{USAGE}");
            Ok(())
        }
    };
    if let Err(e) = result {
        eprintln!("firdock: {e}");
        std::process::exit(1);
    }
}
