// `firdock machine`, `shell`, `run`, `push` and `pull`.
use crate::Paths;
use serde_json::{json, Value};
use std::io::{BufRead, BufReader, IsTerminal, Read, Write};
use std::os::unix::net::UnixStream;
use std::sync::{Arc, Mutex};
use std::time::Duration;

const STDIN: u8 = 0;
const STDOUT: u8 = 1;
const STDERR: u8 = 2;
const RESIZE: u8 = 3;
const STDIN_EOF: u8 = 4;
const EXIT: u8 = 5;

pub const USAGE: &str = "Usage: firdock machine <command>

  create [options] <distro[:release]> [name]
      --arch amd64        x86 machine through Rosetta
      --user <name>       Default user (your macOS name otherwise)
      --user-data <file>  Run cloud-init with this file
      --cpus <n>          CPU limit
      --memory <gib>      Memory limit
  list                    Show machines
  info <name>             Show details as JSON
  start | stop | restart <name>
  delete <name>
  rename <name> <new>
  clone <name> <new>      Name must be stopped
  export <name> <file>    Name must be stopped
  import <file> <name>
  default [name]          Show or set the default machine
";

/// A connection to the agent in the VM, which takes one request.
pub fn open(p: &Paths) -> Result<UnixStream, String> {
    let mut s = UnixStream::connect(&p.control_sock).map_err(|_| "Not running. Start it with: firdock start".to_string())?;
    let mut ok = [0; 3];
    match s.write_all(b"agent\n").and_then(|_| s.read_exact(&mut ok)) {
        Ok(()) if &ok == b"ok\n" => Ok(s),
        _ => Err("the VM isn't accepting requests".into()),
    }
}

fn connect(p: &Paths, req: &Value) -> Result<BufReader<UnixStream>, String> {
    let mut s = open(p)?;
    s.write_all(format!("{req}\n").as_bytes()).map_err(|e| e.to_string())?;
    Ok(BufReader::new(s))
}

// Prints progress lines and returns the final `ok` value.
pub fn call(p: &Paths, req: Value) -> Result<Value, String> {
    let mut r = connect(p, &req)?;
    loop {
        let mut line = String::new();
        if r.read_line(&mut line).map_err(|e| e.to_string())? == 0 {
            return Err("connection to the VM was lost".into());
        }
        let v: Value = serde_json::from_str(&line).map_err(|e| e.to_string())?;
        if let Some(m) = v["progress"].as_str() {
            eprintln!("{m}...");
        } else if let Some(e) = v["error"].as_str() {
            return Err(e.to_string());
        } else {
            return Ok(v["ok"].clone());
        }
    }
}

fn default_file(p: &Paths) -> String {
    format!("{}/default-machine", p.home)
}

/// The machine that was chosen as the default, or else the first one.
pub fn pick_default(p: &Paths, list: &Value) -> Option<String> {
    let chosen = std::fs::read_to_string(default_file(p)).unwrap_or_default();
    let names = || list.as_array().into_iter().flatten().filter_map(|m| m["name"].as_str());
    names().find(|n| *n == chosen.trim()).or_else(|| names().next()).map(String::from)
}

fn default_machine(p: &Paths) -> Result<String, String> {
    let list = call(p, json!({"op": "list"}))?;
    pick_default(p, &list).ok_or_else(|| "No machines yet. Create one with: firdock machine create ubuntu".to_string())
}

pub fn mac_user() -> String {
    std::env::var("USER").unwrap_or_else(|_| "user".into()).to_lowercase()
}

fn absolute(path: &str) -> Result<String, String> {
    let p = std::path::Path::new(path);
    let full = if p.is_absolute() { p.to_path_buf() } else { std::env::current_dir().map_err(|e| e.to_string())?.join(p) };
    let parent = full.parent().ok_or("invalid path")?;
    let parent = std::fs::canonicalize(parent).map_err(|e| format!("{}: {e}", parent.display()))?;
    let out = parent.join(full.file_name().ok_or("invalid path")?);
    let s = out.to_str().ok_or("path isn't valid UTF-8")?;
    if !(s.starts_with("/Users/") || s.starts_with("/private/") || s.starts_with("/Volumes/")) {
        return Err(format!("{s} isn't in a folder shared with the VM (/Users, /private or /Volumes)"));
    }
    Ok(s.to_string())
}

pub fn command(p: &Paths, args: &[String]) -> Result<(), String> {
    let arg = |i: usize| args.get(i).map(String::as_str).ok_or_else(|| USAGE.to_string());
    match args.first().map(String::as_str) {
        Some("create") => create(p, &args[1..]),
        Some("list" | "ls") => {
            let list = call(p, json!({"op": "list"}))?;
            println!("{:<20} {:<10} {:<20} {:<7} {}", "NAME", "STATE", "DISTRO", "ARCH", "IP");
            for m in list.as_array().into_iter().flatten() {
                let distro = format!("{} {}", m["distro"].as_str().unwrap_or(""), m["release"].as_str().unwrap_or(""));
                println!(
                    "{:<20} {:<10} {:<20} {:<7} {}",
                    m["name"].as_str().unwrap_or(""),
                    m["state"].as_str().unwrap_or(""),
                    distro,
                    m["arch"].as_str().unwrap_or(""),
                    m["ip"].as_str().unwrap_or("")
                );
            }
            Ok(())
        }
        Some("info") => {
            println!("{}", serde_json::to_string_pretty(&call(p, json!({"op": "info", "name": arg(1)?}))?).unwrap_or_default());
            Ok(())
        }
        Some(op @ ("start" | "stop" | "restart" | "delete")) => call(p, json!({"op": op, "name": arg(1)?})).map(|_| ()),
        Some("rm") => call(p, json!({"op": "delete", "name": arg(1)?})).map(|_| ()),
        Some(op @ ("rename" | "clone")) => call(p, json!({"op": op, "name": arg(1)?, "new": arg(2)?})).map(|_| ()),
        Some("export") => call(p, json!({"op": "export", "name": arg(1)?, "path": absolute(arg(2)?)?})).map(|_| ()),
        Some("import") => call(p, json!({"op": "import", "path": absolute(arg(1)?)?, "name": arg(2)?})).map(|_| ()),
        Some("default") => {
            match args.get(1) {
                Some(n) => {
                    call(p, json!({"op": "info", "name": n}))?;
                    std::fs::write(default_file(p), n).map_err(|e| e.to_string())?;
                }
                None => println!("{}", default_machine(p)?),
            }
            Ok(())
        }
        _ => {
            print!("{USAGE}");
            Ok(())
        }
    }
}

fn create(p: &Paths, args: &[String]) -> Result<(), String> {
    let mut req = json!({
        "op": "create", "arch": "arm64", "user": mac_user(),
        "uid": unsafe { libc::getuid() },
    });
    let mut pos = Vec::new();
    let mut it = args.iter();
    while let Some(a) = it.next() {
        let mut val = || it.next().cloned().ok_or_else(|| format!("{a} needs a value"));
        match a.as_str() {
            "--arch" => {
                req["arch"] = json!(match val()?.as_str() {
                    "amd64" | "x86_64" | "x86" => "amd64",
                    "arm64" | "aarch64" => "arm64",
                    other => return Err(format!("unsupported architecture '{other}'")),
                })
            }
            "--user" => req["user"] = json!(val()?),
            "--user-data" => {
                let f = val()?;
                req["user_data"] = json!(std::fs::read_to_string(&f).map_err(|e| format!("{f}: {e}"))?);
            }
            "--cpus" => req["cpus"] = json!(val()?.parse::<u64>().map_err(|_| "--cpus needs a number")?),
            "--memory" => req["memory_gib"] = json!(val()?.parse::<u64>().map_err(|_| "--memory needs a number in GiB")?),
            o if o.starts_with('-') => return Err(format!("unknown option {o}")),
            _ => pos.push(a.clone()),
        }
    }
    let image = pos.first().ok_or(USAGE)?;
    req["image"] = json!(image);
    req["name"] = json!(pos.get(1).cloned().unwrap_or_default());
    // Not always what was asked for: `arch` is called archlinux.
    let made = call(p, req)?;
    eprintln!("Created. Open a shell with: firdock shell {}", made.as_str().unwrap_or(image));
    Ok(())
}

struct RawMode(libc::termios);

impl RawMode {
    fn enable() -> Option<RawMode> {
        unsafe {
            let mut t = std::mem::zeroed();
            if libc::tcgetattr(0, &mut t) != 0 {
                return None;
            }
            let saved = t;
            libc::cfmakeraw(&mut t);
            libc::tcsetattr(0, libc::TCSANOW, &t);
            Some(RawMode(saved))
        }
    }
}

impl Drop for RawMode {
    fn drop(&mut self) {
        unsafe { libc::tcsetattr(0, libc::TCSANOW, &self.0) };
    }
}

fn window_size() -> (u16, u16) {
    unsafe {
        let mut w: libc::winsize = std::mem::zeroed();
        if libc::ioctl(1, libc::TIOCGWINSZ, &mut w) == 0 && w.ws_row > 0 {
            (w.ws_row, w.ws_col)
        } else {
            (24, 80)
        }
    }
}

fn frame(s: &Mutex<UnixStream>, kind: u8, d: &[u8]) -> std::io::Result<()> {
    let mut f = Vec::with_capacity(5 + d.len());
    f.push(kind);
    f.extend_from_slice(&(d.len() as u32).to_be_bytes());
    f.extend_from_slice(d);
    s.lock().unwrap().write_all(&f)
}

// Returns the remote exit code.
pub fn exec(p: &Paths, machine: &str, user: &str, cwd: &str, login: bool, argv: &[String]) -> Result<i32, String> {
    run_there(p, json!({"op": "exec", "name": machine, "user": user, "cwd": cwd, "login": login, "argv": argv}))
}

/// Runs a command in the VM as if it ran here.
pub fn run_there(p: &Paths, mut req: Value) -> Result<i32, String> {
    let tty = std::io::stdin().is_terminal() && std::io::stdout().is_terminal();
    let (rows, cols) = window_size();
    req["tty"] = tty.into();
    (req["rows"], req["cols"]) = (rows.into(), cols.into());
    req["term"] = std::env::var("TERM").unwrap_or_else(|_| "xterm-256color".into()).into();
    let mut r = connect(p, &req)?;
    let mut line = String::new();
    r.read_line(&mut line).map_err(|e| e.to_string())?;
    let v: Value = serde_json::from_str(&line).map_err(|e| e.to_string())?;
    if let Some(e) = v["error"].as_str() {
        return Err(e.to_string());
    }
    let writer = Arc::new(Mutex::new(r.get_ref().try_clone().map_err(|e| e.to_string())?));
    let raw = if tty { RawMode::enable() } else { None };

    let w = writer.clone();
    std::thread::spawn(move || {
        let mut buf = [0u8; 16384];
        let mut stdin = std::io::stdin();
        loop {
            match stdin.read(&mut buf) {
                Ok(0) | Err(_) => {
                    let _ = frame(&w, STDIN_EOF, &[]);
                    return;
                }
                Ok(n) => {
                    if frame(&w, STDIN, &buf[..n]).is_err() {
                        return;
                    }
                }
            }
        }
    });
    if tty {
        let w = writer.clone();
        std::thread::spawn(move || {
            let mut last = (rows, cols);
            loop {
                std::thread::sleep(Duration::from_millis(200));
                let now = window_size();
                if now != last {
                    last = now;
                    let mut d = now.0.to_be_bytes().to_vec();
                    d.extend_from_slice(&now.1.to_be_bytes());
                    if frame(&w, RESIZE, &d).is_err() {
                        return;
                    }
                }
            }
        });
    }

    let (mut out, mut err) = (std::io::stdout(), std::io::stderr());
    let code = loop {
        let mut head = [0u8; 5];
        if r.read_exact(&mut head).is_err() {
            break 255;
        }
        let n = u32::from_be_bytes([head[1], head[2], head[3], head[4]]) as usize;
        let mut d = vec![0u8; n];
        if r.read_exact(&mut d).is_err() {
            break 255;
        }
        match head[0] {
            // `run yes | head -1`: nobody is reading any more, so end like any other command.
            STDOUT => {
                if out.write_all(&d).and_then(|_| out.flush()).is_err() {
                    break 141;
                }
            }
            STDERR => {
                let _ = err.write_all(&d);
            }
            EXIT if d.len() == 4 => break i32::from_be_bytes([d[0], d[1], d[2], d[3]]),
            _ => {}
        }
    };
    drop(raw);
    Ok(code)
}

pub fn shared_cwd() -> String {
    std::env::current_dir()
        .ok()
        .and_then(|d| d.to_str().map(String::from))
        .filter(|d| d.starts_with("/Users/") || d.starts_with("/private/") || d.starts_with("/Volumes/"))
        .unwrap_or_default()
}

struct Target {
    machine: String,
    user: String,
    cwd: String,
    rest: Vec<String>,
}

// Parses leading -m, -u, -w and stops at the first other argument.
fn target(p: &Paths, args: &[String], positional_machine: bool) -> Result<Target, String> {
    let (mut machine, mut user, mut cwd) = (None, String::new(), shared_cwd());
    let mut i = 0;
    while i < args.len() {
        let a = args[i].as_str();
        match a {
            "-m" | "-u" | "-w" => {
                let v = args.get(i + 1).ok_or_else(|| format!("{a} needs a value"))?.clone();
                match a {
                    "-m" => machine = Some(v),
                    "-u" => user = v,
                    _ => cwd = v,
                }
                i += 2;
            }
            "--" => {
                i += 1;
                break;
            }
            o if o.starts_with('-') && positional_machine => return Err(format!("unknown option {o}")),
            _ if positional_machine && machine.is_none() => {
                machine = Some(a.to_string());
                i += 1;
            }
            _ => break,
        }
    }
    let machine = match machine {
        Some(m) => m,
        None => default_machine(p)?,
    };
    Ok(Target { machine, user, cwd, rest: args[i..].to_vec() })
}

/// A shell, or the command behind the machine's name, as with `ssh`.
pub fn shell(p: &Paths, args: &[String]) -> Result<i32, String> {
    let t = target(p, args, true)?;
    exec(p, &t.machine, &t.user, &t.cwd, t.rest.is_empty(), &t.rest)
}

pub fn run(p: &Paths, args: &[String]) -> Result<i32, String> {
    let t = target(p, args, false)?;
    if t.rest.is_empty() {
        return Err("Usage: firdock run [-m machine] [-u user] [-w dir] <command> [args...]".into());
    }
    exec(p, &t.machine, &t.user, &t.cwd, false, &t.rest)
}

pub fn transfer(p: &Paths, args: &[String], push: bool) -> Result<i32, String> {
    let t = target(p, args, false)?;
    let [from, to] = &t.rest[..] else {
        return Err(format!("Usage: firdock {} [-m machine] <from> <to>", if push { "push" } else { "pull" }));
    };
    let (from, to) = if push { (absolute(from)?, to.clone()) } else { (from.clone(), absolute(to)?) };
    let argv: Vec<String> = ["cp", "-R", "--", &from, &to].iter().map(|s| s.to_string()).collect();
    exec(p, &t.machine, &t.user, "", false, &argv)
}
