// Docker syncs after every step of its bookkeeping, 70 times for one `docker run`, and each time takes a Mac's
// disk 5 to 10 ms. The kernel only keeps those steps in order (image/kernel/patches/21-ext4-sync-late.patch),
// and whatever Docker says waits here until everything it did before is on disk. So what it has confirmed
// survives a power cut, as it does with a sync after every step.
//
// That takes being at every door of Docker. If someone's own daemon.json opens another one, nothing is late.
// Who talks to containerd itself, past Docker, can be up to 5 seconds ahead of the disk.

use serde_json::{json, Value};
use std::fs::{self, DirBuilder, File, OpenOptions};
use std::io::{self, ErrorKind, Result};
use std::os::fd::AsRawFd;
use std::os::unix::fs::{chown, DirBuilderExt, FileExt, OpenOptionsExt, PermissionsExt};
use std::path::Path;
use std::sync::OnceLock;
use std::time::{Duration, Instant};

const SYNC_LATE: &str = "/sys/fs/ext4/vdb/sync_late";
const COMMIT_LATE: &str = "/sys/fs/ext4/vdb/commit_late";
// A file journals its data if it has done so from the start, like all that are made in the second folder.
const PLAIN: &str = "/data/firdock";
const JOURNALED: &str = "/data/firdock/journaled";
const JOURNAL_DATA: libc::c_int = 0x4000;
// Docker's databases, which it changes in place, with the modes it gives them and their folders. One that is
// missing here is only slower: whatever was synced before has to be on disk when such a file is changed.
const DATABASES: [(&str, u32, &str, u32); 8] = [
    ("/data/docker/containerd/daemon/io.containerd.snapshotter.v1.overlayfs", 0o700, "metadata.db", 0o600),
    ("/data/docker/containerd/daemon/io.containerd.metadata.v1.bolt", 0o711, "meta.db", 0o644),
    ("/data/docker/network/files", 0o750, "local-kv.db", 0o644),
    ("/data/docker/volumes", 0o701, "metadata.db", 0o600),
    ("/data/docker/buildkit", 0o711, "cache.db", 0o600),
    ("/data/docker/buildkit", 0o711, "history_c8d.db", 0o600),
    ("/data/docker/buildkit/containerd-overlayfs", 0o700, "metadata_v2.db", 0o600),
    ("/data/docker/image", 0o700, "identity-cache.db", 0o600),
];

// When the disk fails, what Docker is just doing may take this long to end.
const LAST_ANSWERS: Duration = Duration::from_secs(10);

// The same file, to ask and to wait. One open file does only one thing at a time.
static PENDING: OnceLock<File> = OnceLock::new();
static COMMIT: OnceLock<File> = OnceLock::new();
static FAILED: OnceLock<Instant> = OnceLock::new();

fn flags(f: &File) -> Result<libc::c_int> {
    let mut flags = 0;
    match unsafe { libc::ioctl(f.as_raw_fd(), 0x80086601u32 as _, &mut flags) } {
        0 => Ok(flags),
        _ => Err(io::Error::last_os_error()),
    }
}

/// Replaces a database by a copy that journals its data, or by one that doesn't.
fn journal(on: bool, dir: &str, dir_mode: u32, name: &str, mode: u32) -> Result<()> {
    let db = Path::new(dir).join(name);
    let old = match File::open(&db) {
        Ok(f) if (flags(&f)? & JOURNAL_DATA != 0) == on => return Ok(()),
        Ok(f) => Some(f),
        Err(e) if e.kind() != ErrorKind::NotFound => return Err(e),
        Err(_) if !on => return Ok(()),
        Err(_) => None,
    };
    DirBuilder::new().recursive(true).mode(dir_mode).create(dir)?;
    let new = Path::new(if on { JOURNALED } else { PLAIN }).join("new.db");
    let _ = fs::remove_file(&new);
    let mut f = OpenOptions::new().write(true).create_new(true).mode(mode).open(&new)?;
    let copied = old.map_or(Ok(0), |mut old| io::copy(&mut old, &mut f)).and_then(|_| f.sync_all());
    if copied.is_err() {
        let _ = fs::remove_file(&new);
    }
    copied?;
    fs::rename(new, db)?;
    File::open(dir)?.sync_all()
}

/// Files made in this folder from now on journal their data.
pub fn journal_folder(dir: &str) -> Result<()> {
    let folder = File::open(dir)?;
    let set = flags(&folder)? | JOURNAL_DATA;
    match unsafe { libc::ioctl(folder.as_raw_fd(), 0x40086602u32 as _, &set) } {
        0 => Ok(()),
        _ => Err(io::Error::last_os_error()),
    }
}

/// Has to come before Docker starts. With `on` its syncs are late, and `on_disk` waits until they're done.
pub fn start(on: bool) -> Result<()> {
    let (pending, commit) = (File::open(COMMIT_LATE)?, OpenOptions::new().write(true).open(COMMIT_LATE)?);
    DirBuilder::new().recursive(true).mode(0o700).create(JOURNALED)?;
    journal_folder(JOURNALED)?;
    for (dir, dir_mode, name, mode) in DATABASES {
        journal(on, dir, dir_mode, name, mode)?;
    }
    if on {
        let _ = COMMIT.set(commit);
        let _ = PENDING.set(pending);
        fs::write(SYNC_LATE, "1")?;
    }
    Ok(())
}

/// Asked whenever Docker starts: with settings that open another door, nothing may be late.
pub fn follow(only_door: bool) {
    if PENDING.get().is_some() {
        let _ = fs::write(SYNC_LATE, if only_door { "1" } else { "0" });
    }
}

/// Waits until everything Docker has synced is on disk. If that fails, what Docker says mustn't go out.
pub async fn on_disk() -> Result<()> {
    let (Some(pending), Some(commit)) = (PENDING.get(), COMMIT.get()) else { return Ok(()) };
    if let Some(failed) = FAILED.get() {
        // The disk is read-only since then. Whatever Docker has begun later says so itself.
        return if failed.elapsed() < LAST_ANSWERS { Err(ErrorKind::ReadOnlyFilesystem.into()) } else { Ok(()) };
    }
    let mut some = [0];
    pending.read_exact_at(&mut some, 0)?;
    if some[0] == b'0' {
        return Ok(());
    }
    let r = tokio::task::spawn_blocking(|| commit.write_all_at(b"1", 0)).await?;
    r.inspect_err(|e| {
        eprintln!("agent: held Docker's answer back, because the disk can't be written: {e}");
        if e.raw_os_error() == Some(libc::EIO) {
            let _ = FAILED.set(Instant::now());
        }
    })
}

/// Docker's settings, with a socket of ours for it to listen on.
pub struct Settings {
    pub text: String,
    /// That socket is the only door.
    pub only_door: bool,
    /// They name a containerd of their own.
    pub containerd: bool,
    /// They say which proxies to use, or none.
    pub proxies: bool,
    pub group: Option<String>,
}

impl Settings {
    /// None if Docker wouldn't take them either. It does take an empty file.
    pub fn parse(file: &[u8], sock: &str) -> Option<Settings> {
        let text = String::from_utf8_lossy(file);
        let text = text.trim_start_matches('\u{feff}').trim();
        let config = if text.is_empty() { Value::Null } else { serde_json::from_str(text).ok()? };
        let mut config = if config.is_null() { json!({}) } else { config };
        let ours = |h: &Value| matches!(h.as_str(), Some("unix:///var/run/docker.sock" | "unix:///run/docker.sock"));
        let hosts = config.get("hosts").and_then(Value::as_array).into_iter().flatten();
        let mut hosts: Vec<Value> = hosts.filter(|h| !ours(h)).cloned().collect();
        let containerd = config.get("containerd").is_some();
        let proxies = config.get("proxies").is_some();
        let only_door = hosts.is_empty() && !containerd;
        hosts.insert(0, json!(format!("unix://{sock}")));
        config.as_object_mut()?.insert("hosts".into(), hosts.into());
        let group = config["group"].as_str().map(String::from);
        Some(Settings { text: config.to_string(), only_door, containerd, proxies, group })
    }
}

/// Gives a socket the owner and mode that Docker gives its own.
pub fn like_dockers(sock: &str, group: Option<&str>) -> Result<()> {
    let name = group.unwrap_or("docker");
    let groups = fs::read_to_string("/etc/group")?;
    let known = || groups.lines().find_map(|l| l.strip_prefix(name)?.strip_prefix(':')?.split(':').nth(1)?.parse().ok());
    chown(sock, Some(0), Some(name.parse().ok().or_else(known).unwrap_or(0)))?;
    fs::set_permissions(sock, fs::Permissions::from_mode(0o660))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn docker_gets_one_door() {
        let parse = |c: &str| Settings::parse(c.as_bytes(), "/run/x");
        let door = |c| parse(c).map(|s| (serde_json::from_str::<Value>(&s.text).unwrap(), s.only_door)).unwrap();
        for empty in ["{}", "", " \n", "\u{feff}", "null"] {
            assert_eq!(door(empty), (json!({"hosts": ["unix:///run/x"]}), true), "{empty:?}");
        }
        let ours = door("\u{feff}{\"hosts\": [\"unix:///var/run/docker.sock\"], \"debug\": true}\n");
        assert_eq!(ours, (json!({"hosts": ["unix:///run/x"], "debug": true}), true));
        let two = door(r#"{"hosts": ["tcp://0.0.0.0:2375", "unix:///run/docker.sock"]}"#);
        assert_eq!(two, (json!({"hosts": ["unix:///run/x", "tcp://0.0.0.0:2375"]}), false));
        let own = parse(r#"{"containerd": "/run/mine.sock", "group": "1000"}"#).unwrap();
        assert!(!own.only_door && own.containerd && !own.proxies && own.group.as_deref() == Some("1000"));
        assert!(parse(r#"{"proxies": {"no-proxy": "*"}}"#).unwrap().proxies);
        assert!(parse("not json").is_none() && parse("[]").is_none());
    }
}
