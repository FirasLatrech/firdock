// Read-only file access for the app's file browser. It goes through /proc/<pid>/root, so it works
// on images with no shell. Paths resolve inside that root, so a symlink can't lead out of it.
use crate::state::docker_get;
use crate::machines;
use serde_json::{json, Value};
use std::fs::File;
use std::io::Read;
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};
use std::os::unix::fs::{MetadataExt, OpenOptionsExt};
use std::path::{Path, PathBuf};

const SYS_OPENAT2: libc::c_long = 437;
const RESOLVE_IN_ROOT: u64 = 0x10;
const MAX_ENTRIES: usize = 5000;
const PREVIEW_BYTES: u64 = 256 * 1024;

#[repr(C)]
struct OpenHow {
    flags: u64,
    mode: u64,
    resolve: u64,
}

fn valid_container(id: &str) -> bool {
    !id.is_empty() && id.bytes().all(|b| b.is_ascii_hexdigit())
}

fn valid_volume(n: &str) -> bool {
    !n.is_empty() && !n.starts_with('.') && n.bytes().all(|b| b.is_ascii_alphanumeric() || b"_.-".contains(&b))
}

async fn root_of(kind: &str, name: &str) -> Result<PathBuf, String> {
    match kind {
        "container" if valid_container(name) => {
            let info = docker_get(&format!("/containers/{name}/json")).await.ok_or("container not found")?;
            match info["State"]["Pid"].as_i64() {
                Some(pid) if pid > 0 => Ok(format!("/proc/{pid}/root").into()),
                _ => Err("the container isn't running".into()),
            }
        }
        "machine" if machines::valid_name(name) => machines::pid_of(name).map(|p| format!("/proc/{p}/root").into()).ok_or_else(|| "the machine isn't running".to_string()),
        "volume" if valid_volume(name) => Ok(format!("/var/lib/docker/volumes/{name}/_data").into()),
        _ => Err("invalid target".into()),
    }
}

fn open_in(root: &Path, path: &str, flags: i32) -> Result<OwnedFd, String> {
    let root = std::fs::OpenOptions::new().read(true).custom_flags(libc::O_DIRECTORY | libc::O_PATH).open(root).map_err(|e| e.to_string())?;
    let c = std::ffi::CString::new(path.trim_start_matches('/')).map_err(|_| "invalid path")?;
    let how = OpenHow { flags: (flags | libc::O_CLOEXEC) as u64, mode: 0, resolve: RESOLVE_IN_ROOT };
    // An empty path means the root itself.
    let name = if c.as_bytes().is_empty() { c".".as_ptr() } else { c.as_ptr() };
    let fd = unsafe { libc::syscall(SYS_OPENAT2, root.as_raw_fd(), name, &how as *const OpenHow, std::mem::size_of::<OpenHow>()) };
    if fd < 0 {
        return Err(std::io::Error::last_os_error().to_string());
    }
    Ok(unsafe { OwnedFd::from_raw_fd(fd as i32) })
}

fn list_blocking(root: &Path, path: &str) -> Result<Value, String> {
    let fd = open_in(root, path, libc::O_RDONLY | libc::O_DIRECTORY)?;
    let dir = format!("/proc/self/fd/{}", fd.as_raw_fd());
    let mut entries: Vec<Value> = Vec::new();
    let mut truncated = false;
    for e in std::fs::read_dir(&dir).map_err(|e| e.to_string())?.flatten() {
        if entries.len() >= MAX_ENTRIES {
            truncated = true;
            break;
        }
        let Ok(m) = std::fs::symlink_metadata(e.path()) else { continue };
        let t = m.file_type();
        let kind = if t.is_dir() {
            "dir"
        } else if t.is_symlink() {
            "link"
        } else if t.is_file() {
            "file"
        } else {
            "other"
        };
        let target = if t.is_symlink() { std::fs::read_link(e.path()).ok().map(|p| p.display().to_string()) } else { None };
        entries.push(json!({"name": e.file_name().to_string_lossy(), "kind": kind, "size": m.size(), "target": target}));
    }
    entries.sort_by_key(|e| (e["kind"] != "dir", e["name"].as_str().unwrap_or("").to_lowercase()));
    Ok(json!({"entries": entries, "truncated": truncated}))
}

// O_NONBLOCK so that opening a FIFO can't hang. Only regular files are read.
pub fn open_regular(root: &Path, path: &str) -> Result<File, String> {
    let f = File::from(open_in(root, path, libc::O_RDONLY | libc::O_NONBLOCK)?);
    if !f.metadata().map_err(|e| e.to_string())?.is_file() {
        return Err("not a regular file".into());
    }
    Ok(f)
}

fn read_blocking(root: &Path, path: &str) -> Result<Value, String> {
    let f = open_regular(root, path)?;
    let size = f.metadata().map_err(|e| e.to_string())?.len();
    let mut data = Vec::new();
    f.take(PREVIEW_BYTES).read_to_end(&mut data).map_err(|e| e.to_string())?;
    if data.contains(&0) {
        return Ok(json!({"binary": true, "size": size}));
    }
    Ok(json!({"text": String::from_utf8_lossy(&data), "size": size, "truncated": size > PREVIEW_BYTES}))
}

// Copies into a folder on the Mac, never replacing an existing file.
fn save_blocking(root: &Path, path: &str, dest_dir: &str) -> Result<Value, String> {
    if !dest_dir.starts_with("/Users/") || dest_dir.split('/').any(|c| c == "..") {
        return Err("can only save into your home folder".into());
    }
    let name = path.rsplit('/').next().filter(|n| !n.is_empty() && *n != "..").ok_or("invalid file name")?;
    let mut src = open_regular(root, path)?;
    for i in 0..1000 {
        let candidate = if i == 0 { format!("{dest_dir}/{name}") } else { format!("{dest_dir}/{name} {}", i + 1) };
        match std::fs::OpenOptions::new().write(true).create_new(true).mode(0o644).open(&candidate) {
            Ok(mut out) => {
                std::io::copy(&mut src, &mut out).map_err(|e| e.to_string())?;
                return Ok(json!({"path": candidate}));
            }
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => continue,
            Err(e) => return Err(e.to_string()),
        }
    }
    Err("too many files with that name".into())
}

pub async fn handle(op: &str, req: &Value) -> Result<Value, String> {
    let kind = req["kind"].as_str().unwrap_or("");
    let name = req["name"].as_str().unwrap_or("");
    let root = root_of(kind, name).await?;
    let path = req["path"].as_str().unwrap_or("/").to_string();
    let dest = req["dest"].as_str().unwrap_or("").to_string();
    let op = op.to_string();
    // These can be slow, and must not hold up the agent's workers.
    tokio::task::spawn_blocking(move || match op.as_str() {
        "files" => list_blocking(&root, &path),
        "read_file" => read_blocking(&root, &path),
        _ => save_blocking(&root, &path, &dest),
    })
    .await
    .map_err(|e| e.to_string())?
}
