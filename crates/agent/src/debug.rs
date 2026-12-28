// `firdock debug web`: a shell with tools in any container, also in one that has no shell. It's this VM's own shell,
// with curl, ip, ss, tcpdump, strace and the like, but in the container's network and among its processes. The
// container's files are in /container. Nothing is installed in the container or changed about it.
use crate::state::docker_get;
use serde_json::{json, Value};
use std::ffi::CStr;
use std::fs::File;
use std::io::{Error, Result as Io};
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};
use std::os::unix::process::CommandExt;
use tokio::process::Command;

const FILES: &CStr = c"/container";
// Its processes need a /proc that shows them.
const SHELL: &str = r#"mount -t proc proc /proc; cd /container; exec "$@""#;
const SYS_OPEN_TREE: libc::c_long = 428;
const SYS_MOVE_MOUNT: libc::c_long = 429;
const OPEN_TREE_CLONE: libc::c_int = 1;
const AT_RECURSIVE: libc::c_int = 0x8000;
const MOVE_MOUNT_F_EMPTY_PATH: libc::c_int = 4;

/// Notes down the first process of the container that's asked for, by its name or ID.
pub async fn find(req: &mut Value) -> Result<(), String> {
    let name = req["name"].as_str().unwrap_or("").to_string();
    // As Docker allows them, so that nothing else gets into the request.
    if name.is_empty() || !name.bytes().all(|b| b.is_ascii_alphanumeric() || b"_.-".contains(&b)) {
        return Err(format!("'{name}' is no name of a container"));
    }
    let info = docker_get(&format!("/containers/{name}/json")).await.ok_or("Docker doesn't answer")?;
    if let Some(e) = info["message"].as_str() {
        return Err(e.to_lowercase());
    }
    match info["State"]["Pid"].as_i64() {
        Some(pid) if pid > 0 => {
            (req["pid"], req["title"]) = (json!(pid), json!(info["Name"].as_str().unwrap_or(&name).trim_start_matches('/')));
            Ok(())
        }
        _ => Err(format!("container '{name}' isn't running. Start it with: docker start {name}")),
    }
}

pub fn command(req: &Value) -> Command {
    let mut c = Command::new("/proc/self/exe");
    c.args(["__debug", &req["pid"].to_string()]);
    let argv: Vec<&str> = req["argv"].as_array().into_iter().flatten().filter_map(Value::as_str).collect();
    c.args(if argv.is_empty() { vec!["sh"] } else { argv });
    c.env_clear().env("PATH", "/usr/sbin:/usr/bin:/sbin:/bin").env("HOME", "/root");
    c.env("TERM", req["term"].as_str().unwrap_or("dumb")).env("PS1", format!("{} \\w # ", req["title"].as_str().unwrap_or("")));
    c.kill_on_drop(true);
    c
}

/// Runs a command in a container's namespaces, all but its files, in a process that's there for nothing else.
pub fn enter(args: &[String]) -> ! {
    let pid = args.first().map_or("", String::as_str);
    let failed = match bring_files(pid) {
        Ok(()) => std::process::Command::new("nsenter").args(["-t", pid, "-n", "-p", "-i", "-u", "sh", "-c", SHELL, "sh"]).args(&args[1..]).exec(),
        Err(e) => e,
    };
    eprintln!("firdock: the container's files can't be opened: {failed}");
    std::process::exit(126)
}

fn done(r: i64) -> Io<i64> {
    if r < 0 { Err(Error::last_os_error()) } else { Ok(r) }
}

/// Mounts a container's root folder, with all that's mounted in it, where only this process and its children see it.
/// A mount can't be taken from another namespace, but a copy of it that's made in there can.
fn bring_files(pid: &str) -> Io<()> {
    unsafe {
        done(libc::unshare(libc::CLONE_NEWNS).into())?;
        done(libc::mount(std::ptr::null(), c"/".as_ptr(), std::ptr::null(), libc::MS_REC | libc::MS_PRIVATE, std::ptr::null()).into())?;
        let (here, there) = (File::open("/proc/self/ns/mnt")?, File::open(format!("/proc/{pid}/ns/mnt"))?);
        done(libc::setns(there.as_raw_fd(), libc::CLONE_NEWNS).into())?;
        let files = OwnedFd::from_raw_fd(done(libc::syscall(SYS_OPEN_TREE, libc::AT_FDCWD, c"/".as_ptr(), OPEN_TREE_CLONE | AT_RECURSIVE | libc::O_CLOEXEC))? as i32);
        done(libc::setns(here.as_raw_fd(), libc::CLONE_NEWNS).into())?;
        done(libc::syscall(SYS_MOVE_MOUNT, files.as_raw_fd(), c"".as_ptr(), libc::AT_FDCWD, FILES.as_ptr(), MOVE_MOUNT_F_EMPTY_PATH)).map(|_| ())
    }
}
