// Linux machines: full distros with their own init, each a runc container in the VM.
use crate::ssh;
use serde_json::{json, Value};
use std::collections::HashMap;
use std::os::unix::fs::{chown, PermissionsExt};
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio::process::Command;

const ROOT: &str = "/data/machines";
const IMAGES: &str = "https://images.linuxcontainers.org";
const RUNC_ROOT: &str = "/run/firdock-runc";
const PIDS: &str = "/run/firdock-machines";
const AGENT_DIR: &str = "/opt/firdock/bin";
// mDNS, LLMNR and SSDP belong to the distro, not to anything a user wants on localhost.
const INCOMPLETE: &str = ".incomplete";
const SKIP_PORTS: [u16; 3] = [5353, 5355, 1900];

static MACHINES: Mutex<Option<HashMap<String, Value>>> = Mutex::new(None);

type Res<T = ()> = Result<T, String>;

fn dir(name: &str) -> PathBuf {
    Path::new(ROOT).join(name)
}

pub fn valid_name(n: &str) -> bool {
    !n.is_empty()
        && n.len() <= 48
        && n.starts_with(|c: char| c.is_ascii_lowercase() || c.is_ascii_digit())
        && n.chars().all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-' || c == '.')
        && !n.ends_with('.')
        && !n.contains("..")
}

fn valid_user(n: &str) -> bool {
    !n.is_empty()
        && n.len() <= 32
        && n.starts_with(|c: char| c.is_ascii_alphabetic() || c == '_')
        && n.chars().all(|c| c.is_ascii_alphanumeric() || "_.-".contains(c))
}

fn load() -> HashMap<String, Value> {
    let mut out = HashMap::new();
    for e in std::fs::read_dir(ROOT).into_iter().flatten().flatten() {
        if let Ok(s) = std::fs::read(e.path().join("machine.json")) {
            if let Ok(v) = serde_json::from_slice::<Value>(&s) {
                out.insert(e.file_name().to_string_lossy().into_owned(), v);
            }
        }
    }
    out
}

fn all() -> HashMap<String, Value> {
    let mut m = MACHINES.lock().unwrap();
    m.get_or_insert_with(load).clone()
}

fn get(name: &str) -> Res<Value> {
    all().remove(name).ok_or_else(|| format!("machine '{name}' not found"))
}

// A crash mid-write mustn't leave an empty file, which would hide the machine.
fn write_config(name: &str, cfg: &Value) -> Res {
    use std::io::Write;
    let tmp = dir(name).join("machine.json.tmp");
    let mut f = std::fs::File::create(&tmp).map_err(|e| e.to_string())?;
    f.write_all(cfg.to_string().as_bytes()).and_then(|_| f.sync_all()).map_err(|e| e.to_string())?;
    std::fs::rename(&tmp, dir(name).join("machine.json")).map_err(|e| e.to_string())
}

fn save(name: &str, cfg: &Value) -> Res {
    write_config(name, cfg)?;
    let mut m = MACHINES.lock().unwrap();
    m.get_or_insert_with(load).insert(name.to_string(), cfg.clone());
    drop(m);
    crate::state::changed();
    Ok(())
}

fn forget(name: &str) {
    MACHINES.lock().unwrap().get_or_insert_with(load).remove(name);
    crate::state::changed();
}

async fn run(cmd: &str, args: &[&str]) -> Res<String> {
    let out = Command::new(cmd)
        .args(args)
        .stdin(Stdio::null())
        .output()
        .await
        .map_err(|e| format!("{cmd}: {e}"))?;
    if out.status.success() {
        Ok(String::from_utf8_lossy(&out.stdout).into_owned())
    } else {
        Err(format!("{cmd} {}: {}", args.join(" "), String::from_utf8_lossy(&out.stderr).trim()))
    }
}

pub fn pid_of(name: &str) -> Option<i32> {
    let pid: i32 = std::fs::read_to_string(format!("{PIDS}/{name}.pid")).ok()?.trim().parse().ok()?;
    let stat = std::fs::read_to_string(format!("/proc/{pid}/stat")).ok()?;
    let state = stat.rsplit(')').next()?.trim().chars().next()?;
    // Pids get reused. Only trust this one if it's really inside the machine's cgroup.
    let cgroup = std::fs::read_to_string(format!("/proc/{pid}/cgroup")).ok()?;
    let want = format!("/firdock-machines/{name}");
    let inside = cgroup.lines().any(|l| l.split(':').nth(2).is_some_and(|p| p == want || p.starts_with(&format!("{want}/"))));
    (state != 'Z' && inside).then_some(pid)
}

// Returns listening (proto, port, reachable on the machine's IP) from its network namespace.
fn listening(name: &str, pid: i32) -> Vec<(&'static str, u16, bool)> {
    let mut out = Vec::new();
    let ssh = ssh::sockets(name);
    for (file, proto, want) in [("tcp", "tcp", "0A"), ("tcp6", "tcp", "0A"), ("udp", "udp", "07"), ("udp6", "udp", "07")] {
        let Ok(text) = std::fs::read_to_string(format!("/proc/{pid}/net/{file}")) else { continue };
        for line in text.lines().skip(1) {
            let f: Vec<&str> = line.split_whitespace().collect();
            if f.len() < 10 || f[3] != want || f[9].parse().is_ok_and(|socket| ssh.contains(&socket)) {
                continue;
            }
            let Some((addr, port)) = f[1].split_once(':') else { continue };
            let Ok(port) = u16::from_str_radix(port, 16) else { continue };
            let wildcard = addr.chars().all(|c| c == '0');
            let loopback = addr == "0100007F" || addr == "00000000000000000000000001000000";
            if wildcard || loopback {
                out.push((proto, port, wildcard));
            }
        }
    }
    out.sort();
    out.dedup();
    out
}

// Ports a Mac user would expect on localhost. Low system ports stay inside the machine.
pub fn ports() -> Value {
    let mut out = Vec::new();
    // In a fixed order, so the same ports always give the same answer.
    let mut names: Vec<String> = all().into_keys().collect();
    names.sort();
    for name in &names {
        let Some(pid) = pid_of(name) else { continue };
        for (proto, port, _) in listening(name, pid) {
            let web = proto == "tcp" && (port == 80 || port == 443);
            if (port >= 1024 || web) && !SKIP_PORTS.contains(&port) {
                out.push(json!({"machine": name, "proto": proto, "port": port}));
            }
        }
    }
    Value::Array(out)
}

// Maps `name.firdock.local` and its subdomains to the machine, for the edge proxy.
pub fn route(host: &str, suffix: &str) -> Option<(String, Vec<u16>)> {
    let base = host.strip_suffix(&format!(".{suffix}"))?;
    let machines = all();
    // Names may contain dots, so `b.a` must beat `a`.
    let (name, cfg) = machines.iter().filter(|(n, _)| base == n.as_str() || base.ends_with(&format!(".{n}"))).max_by_key(|(n, _)| n.len())?;
    let pid = pid_of(name)?;
    let mut ports: Vec<u16> =
        listening(name, pid).into_iter().filter(|(p, n, wild)| *p == "tcp" && *wild && *n != 443 && *n != 22).map(|(_, n, _)| n).collect();
    ports.sort_by_key(|p| (*p != 80, *p));
    if ports.is_empty() {
        ports.push(80);
    }
    Some((cfg["ip"].as_str()?.to_string(), ports))
}

// Opens a socket inside the machine's network namespace, so loopback-only servers work too.
pub async fn connect_inside(name: &str, port: u16, udp: bool) -> Res<std::os::fd::OwnedFd> {
    use std::os::fd::{AsRawFd, OwnedFd};
    let ns = std::fs::File::open(format!("/run/netns/{name}")).map_err(|e| e.to_string())?;
    tokio::task::spawn_blocking(move || -> Res<OwnedFd> {
        // A dedicated thread, because setns must not leak into the runtime's pool.
        std::thread::spawn(move || -> Res<OwnedFd> {
            if unsafe { libc::setns(ns.as_raw_fd(), libc::CLONE_NEWNET) } != 0 {
                return Err(std::io::Error::last_os_error().to_string());
            }
            if udp {
                let s = std::net::UdpSocket::bind("127.0.0.1:0").map_err(|e| e.to_string())?;
                s.connect(("127.0.0.1", port)).map_err(|e| e.to_string())?;
                return Ok(s.into());
            }
            std::net::TcpStream::connect(("127.0.0.1", port))
                .or_else(|_| std::net::TcpStream::connect(("::1", port)))
                .map(Into::into)
                .map_err(|e| e.to_string())
        })
        .join()
        .map_err(|_| "connect thread panicked".to_string())?
    })
    .await
    .map_err(|e| e.to_string())?
}

// Picks an address and records the machine under one lock, so two creates can't share one.
fn save_new(name: &str, cfg: &mut Value) -> Res {
    let mut guard = MACHINES.lock().unwrap();
    let machines = guard.get_or_insert_with(load);
    let ip = (10..=254)
        .map(|i| format!("198.19.250.{i}"))
        .find(|ip| !machines.values().any(|m| m["ip"] == ip.as_str()))
        .ok_or("no free machine addresses")?;
    cfg["ip"] = json!(ip);
    write_config(name, cfg)?;
    machines.insert(name.to_string(), cfg.clone());
    drop(guard);
    crate::state::changed();
    Ok(())
}

fn mark_incomplete(d: &Path) -> Res {
    std::fs::write(d.join(INCOMPLETE), "").map_err(|e| e.to_string())
}

// First everything goes to the disk, then the mark goes, and that lasts too. Otherwise a power cut a moment later could
// leave half a machine that looks whole, or take away a whole one.
async fn mark_complete(d: &Path) -> Res {
    let d = d.to_path_buf();
    let work = move || {
        let dir = std::fs::File::open(&d)?;
        if unsafe { libc::syncfs(std::os::fd::AsRawFd::as_raw_fd(&dir)) } != 0 {
            return Err(std::io::Error::last_os_error());
        }
        std::fs::remove_file(d.join(INCOMPLETE))?;
        dir.sync_all()
    };
    tokio::task::spawn_blocking(work).await.map_err(|e| e.to_string())?.map_err(|e| format!("the machine couldn't be saved: {e}"))
}

// Replaces a file without following a symlink a machine or tarball may have left there.
fn write_fresh(path: &Path, contents: &str) -> Res {
    use std::io::Write;
    let _ = std::fs::remove_file(path);
    let mut f = std::fs::OpenOptions::new().write(true).create_new(true).open(path).map_err(|e| format!("{}: {e}", path.display()))?;
    f.write_all(contents.as_bytes()).map_err(|e| e.to_string())
}

fn is_real_dir(p: &Path) -> bool {
    std::fs::symlink_metadata(p).is_ok_and(|m| m.file_type().is_dir())
}

// A clone must not share its identity with the original.
fn set_identity(rootfs: &Path, name: &str) -> Res {
    if !is_real_dir(&rootfs.join("etc")) {
        return Err("machine has no /etc directory".into());
    }
    write_fresh(&rootfs.join("etc/hostname"), &format!("{name}\n"))?;
    let _ = write_fresh(&rootfs.join("etc/machine-id"), "");
    Ok(())
}

static LOCKS: Mutex<Option<HashMap<String, Arc<tokio::sync::Mutex<()>>>>> = Mutex::new(None);

// Serializes changes to one machine. Autostart racing a CLI start would otherwise tear down
// each other's network.
pub async fn lock(name: &str) -> tokio::sync::OwnedMutexGuard<()> {
    let m = LOCKS.lock().unwrap().get_or_insert_with(HashMap::new).entry(name.to_string()).or_default().clone();
    m.lock_owned().await
}

fn mac_for(ip: &str) -> String {
    let last: u8 = ip.rsplit('.').next().and_then(|s| s.parse().ok()).unwrap_or(0);
    format!("02:d0:c5:00:00:{last:02x}")
}

fn write_dhcp(name: &str, cfg: &Value) -> Res {
    let line = format!("{},{}\n", mac_for(cfg["ip"].as_str().unwrap_or("")), cfg["ip"].as_str().unwrap_or(""));
    std::fs::write(format!("{ROOT}/.dhcp/{name}"), line).map_err(|e| e.to_string())
}

fn default_release(distro: &str) -> Option<&'static str> {
    Some(match distro {
        "ubuntu" => "resolute",
        "debian" => "trixie",
        "fedora" => "44",
        "alpine" => "3.24",
        "archlinux" | "arch" => "current",
        "rockylinux" | "rocky" => "10",
        "almalinux" | "alma" => "10",
        "centos" => "9-Stream",
        "opensuse" => "tumbleweed",
        "kali" => "current",
        "voidlinux" | "void" => "current",
        "devuan" => "excalibur",
        "gentoo" => "current",
        _ => return None,
    })
}

async fn image_dir(distro: &str, release: Option<&str>, arch: &str, variant: &str) -> Res<(String, String)> {
    let index = run("curl", &["-fsSL", "--proto-redir", "=https", "--retry", "3", &format!("{IMAGES}/meta/1.0/index-system")]).await?;
    let release = release.or(default_release(distro));
    let hit = index.lines().rev().find(|l| {
        let f: Vec<&str> = l.split(';').collect();
        f.len() >= 6 && f[0] == distro && f[2] == arch && f[3] == variant && release.is_none_or(|r| f[1] == r)
    });
    let Some(hit) = hit else {
        let mut known: Vec<&str> = index
            .lines()
            .filter(|l| l.contains(&format!(";{arch};{variant};")) && l.starts_with(&format!("{distro};")))
            .filter_map(|l| l.split(';').nth(1))
            .collect();
        known.dedup();
        return Err(if known.is_empty() {
            format!("no {arch} {variant} image for '{distro}'")
        } else {
            format!("no release '{}' of {distro}. Available: {}", release.unwrap_or(""), known.join(", "))
        });
    };
    let f: Vec<&str> = hit.split(';').collect();
    Ok((f[1].to_string(), f[5].to_string()))
}

fn add_line(path: &Path, line: &str) -> Res {
    use std::io::Write;
    let mut f = std::fs::OpenOptions::new().append(true).create(true).open(path).map_err(|e| format!("{}: {e}", path.display()))?;
    f.write_all(format!("{line}\n").as_bytes()).map_err(|e| e.to_string())
}

// Edits account files directly so the same steps work on every distro.
async fn provision_files(rootfs: &Path, name: &str, user: &str, uid: u32) -> Res {
    let etc = rootfs.join("etc");
    std::fs::write(etc.join("hostname"), format!("{name}\n")).map_err(|e| e.to_string())?;
    add_line(&etc.join("hosts"), &format!("127.0.1.1 {name}"))?;

    let passwd = std::fs::read_to_string(etc.join("passwd")).unwrap_or_default();
    if passwd.lines().any(|l| l.split(':').nth(2) == Some(uid.to_string().as_str()) || l.starts_with(&format!("{user}:"))) {
        return Err(format!("user '{user}' or uid {uid} already exists in this image"));
    }
    let shell = ["bin/bash", "usr/bin/bash", "bin/sh"]
        .iter()
        .find(|s| rootfs.join(s).exists())
        .map(|s| format!("/{s}"))
        .unwrap_or_else(|| "/bin/sh".into());
    let home = format!("/home/{user}");
    add_line(&etc.join("passwd"), &format!("{user}:x:{uid}:{uid}::{home}:{shell}"))?;
    add_line(&etc.join("shadow"), &format!("{user}:*:19000:0:99999:7:::"))?;
    let gshadow = etc.join("gshadow");
    if gshadow.exists() {
        add_line(&gshadow, &format!("{user}:!::"))?;
    }

    // Join the usual admin groups where they exist.
    let group = std::fs::read_to_string(etc.join("group")).unwrap_or_default();
    let mut updated = String::new();
    for l in group.lines() {
        let g = l.split(':').next().unwrap_or("");
        if ["sudo", "wheel", "adm", "docker"].contains(&g) {
            let sep = if l.ends_with(':') { "" } else { "," };
            updated += &format!("{l}{sep}{user}\n");
        } else {
            updated += l;
            updated.push('\n');
        }
    }
    updated += &format!("{user}:x:{uid}:\n");
    std::fs::write(etc.join("group"), updated).map_err(|e| e.to_string())?;

    // Netplan's unit fails only on reloading udev, which doesn't run in a machine, and that
    // would otherwise report the whole system as degraded.
    if rootfs.join("usr/lib/systemd/system/netplan-configure.service").exists() {
        let dropin = etc.join("systemd/system/netplan-configure.service.d");
        std::fs::create_dir_all(&dropin).map_err(|e| e.to_string())?;
        std::fs::write(dropin.join("firdock.conf"), "[Service]\nExecStart=\nExecStart=-/usr/libexec/netplan/configure\nExecStartPost=\n").map_err(|e| e.to_string())?;
    }

    let sudoers = etc.join("sudoers.d");
    std::fs::create_dir_all(&sudoers).map_err(|e| e.to_string())?;
    let rule = sudoers.join("firdock");
    std::fs::write(&rule, format!("{user} ALL=(ALL) NOPASSWD:ALL\n")).map_err(|e| e.to_string())?;
    std::fs::set_permissions(&rule, std::fs::Permissions::from_mode(0o440)).map_err(|e| e.to_string())?;

    let host_home = rootfs.join("home").join(user);
    std::fs::create_dir_all(&host_home).map_err(|e| e.to_string())?;
    let skel = etc.join("skel");
    if skel.is_dir() {
        let _ = run("cp", &["-a", &format!("{}/.", skel.display()), &host_home.display().to_string()]).await;
    }
    run("chown", &["-R", &format!("{uid}:{uid}"), &host_home.display().to_string()]).await?;
    chown(&host_home, Some(uid), Some(uid)).map_err(|e| e.to_string())?;
    Ok(())
}

const INSTALL_SUDO: &str = r#"
for i in $(seq 1 100); do
    ip route 2>/dev/null | grep -q default && [ -s /etc/resolv.conf ] && break
    sleep 0.2
done
# Arch makes its list of trusted keys during the first start. Until that's done nothing can be installed, and if the
# machine stops meanwhile, it's never finished.
if [ -f /etc/systemd/system/pacman-init.service ]; then timeout 300 systemctl start pacman-init.service; fi
command -v sudo >/dev/null && exit 0
if command -v apt-get >/dev/null; then
    export DEBIAN_FRONTEND=noninteractive; apt-get update -qq && apt-get install -y -qq sudo
elif command -v apk >/dev/null; then apk add -q sudo
elif command -v dnf >/dev/null; then dnf install -y -q sudo
elif command -v pacman >/dev/null; then pacman -Sy --noconfirm --needed sudo
elif command -v zypper >/dev/null; then zypper -n install sudo
elif command -v xbps-install >/dev/null; then xbps-install -Sy sudo
fi
"#;

/// Makes a machine and returns its name.
pub async fn create(req: &Value, progress: &mut (dyn FnMut(String) + Send)) -> Res<String> {
    let image = req["image"].as_str().unwrap_or("");
    let (distro, release) = match image.split_once(':') {
        Some((d, r)) => (d, Some(r)),
        None => (image, None),
    };
    let distro = match distro {
        "arch" => "archlinux",
        "rocky" => "rockylinux",
        "alma" => "almalinux",
        "void" => "voidlinux",
        d => d,
    };
    if distro == "nixos" {
        return Err("NixOS manages its own accounts declaratively and isn't supported yet".into());
    }
    let name = req["name"].as_str().filter(|n| !n.is_empty()).unwrap_or(distro);
    if !valid_name(name) {
        return Err(format!("invalid machine name '{name}': use lowercase letters, digits, '-' and '.'"));
    }
    let d = dir(name);
    // Atomic, so of two racing creates only one continues, and the loser removes nothing.
    match std::fs::create_dir(&d) {
        Ok(()) => {}
        Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => return Err(format!("machine '{name}' already exists")),
        Err(e) => return Err(e.to_string()),
    }
    let result = create_in(req, name, distro, release, &d, progress).await;
    if result.is_err() {
        let _ = stop_process(name).await;
        forget(name);
        let _ = std::fs::remove_file(format!("{ROOT}/.dhcp/{name}"));
        let _ = std::fs::remove_dir_all(&d);
    }
    result.map(|_| name.to_string())
}

async fn create_in(req: &Value, name: &str, distro: &str, release: Option<&str>, d: &Path, progress: &mut (dyn FnMut(String) + Send)) -> Res {
    mark_incomplete(d)?;
    let user = req["user"].as_str().unwrap_or("");
    if !valid_user(user) {
        return Err(format!("invalid user name '{user}'"));
    }
    let uid = req["uid"].as_u64().unwrap_or(1000) as u32;
    let arch = req["arch"].as_str().unwrap_or("arm64");
    if arch != "arm64" && arch != "amd64" {
        return Err(format!("unsupported architecture '{arch}'"));
    }
    if arch == "amd64" && !Path::new("/proc/sys/fs/binfmt_misc/rosetta").exists() {
        return Err("x86 machines need Rosetta. Install it with: softwareupdate --install-rosetta".into());
    }
    let user_data = req["user_data"].as_str();
    let variant = if user_data.is_some() { "cloud" } else { "default" };

    progress(format!("Finding {distro} image"));
    let (release, path) = image_dir(distro, release, arch, variant).await?;

    {
        let rootfs = d.join("rootfs");
        std::fs::create_dir_all(&rootfs).map_err(|e| e.to_string())?;
        let tarball = d.join("rootfs.tar.xz");
        progress(format!("Downloading {distro} {release} ({arch})"));
        let url = format!("{IMAGES}{path}rootfs.tar.xz");
        run("curl", &["-fsSL", "--proto-redir", "=https", "--retry", "3", "-o", &tarball.display().to_string(), &url]).await?;
        let sums = run("curl", &["-fsSL", "--proto-redir", "=https", "--retry", "3", &format!("{IMAGES}{path}SHA256SUMS")]).await?;
        let want = sums
            .lines()
            .find(|l| l.trim_end().ends_with("rootfs.tar.xz"))
            .and_then(|l| l.split_whitespace().next())
            .ok_or("image has no published checksum")?
            .to_string();
        let got = run("sha256sum", &[&tarball.display().to_string()]).await?;
        if !got.starts_with(&want) {
            return Err("downloaded image failed its checksum".to_string());
        }
        progress("Unpacking".to_string());
        run("tar", &["--numeric-owner", "--xattrs", "--xattrs-include=*", "-xJf", &tarball.display().to_string(), "-C", &rootfs.display().to_string()]).await?;
        let _ = std::fs::remove_file(&tarball);
        provision_files(&rootfs, name, user, uid).await?;
        if let Some(ud) = user_data {
            // Cloud images ship with cloud-init switched off for LXC.
            let _ = std::fs::remove_file(rootfs.join("etc/cloud/cloud-init.disabled"));
            let seed = rootfs.join("var/lib/cloud/seed/nocloud");
            std::fs::create_dir_all(&seed).map_err(|e| e.to_string())?;
            std::fs::write(seed.join("user-data"), ud).map_err(|e| e.to_string())?;
            std::fs::write(seed.join("meta-data"), format!("instance-id: {name}\nlocal-hostname: {name}\n")).map_err(|e| e.to_string())?;
        }
        let mut cfg = json!({
            "name": name, "distro": distro, "release": release, "arch": arch, "user": user, "uid": uid,
            "running": true, "cpus": req["cpus"], "memory_gib": req["memory_gib"],
        });
        save_new(name, &mut cfg)?;
        write_dhcp(name, &cfg)?;
        progress("Starting".to_string());
        start(name).await?;
        progress("Finishing setup".to_string());
        if let Err(e) = run_as_root(name, INSTALL_SUDO).await {
            progress(format!("Warning: could not install sudo: {e}"));
        }
        mark_complete(d).await
    }
}

async fn run_as_root(name: &str, script: &str) -> Res<String> {
    let pid = pid_of(name).ok_or("machine is not running")?.to_string();
    run("nsenter", &["-t", &pid, "-m", "-u", "-i", "-n", "-p", "-C", "-r", "-w", "--", "/bin/sh", "-c", script]).await
}

fn all_caps() -> Value {
    json!([
        "CAP_AUDIT_CONTROL","CAP_AUDIT_READ","CAP_AUDIT_WRITE","CAP_BLOCK_SUSPEND","CAP_BPF","CAP_CHECKPOINT_RESTORE",
        "CAP_CHOWN","CAP_DAC_OVERRIDE","CAP_DAC_READ_SEARCH","CAP_FOWNER","CAP_FSETID","CAP_IPC_LOCK","CAP_IPC_OWNER",
        "CAP_KILL","CAP_LEASE","CAP_LINUX_IMMUTABLE","CAP_MAC_ADMIN","CAP_MAC_OVERRIDE","CAP_MKNOD","CAP_NET_ADMIN",
        "CAP_NET_BIND_SERVICE","CAP_NET_BROADCAST","CAP_NET_RAW","CAP_PERFMON","CAP_SETFCAP","CAP_SETGID","CAP_SETPCAP",
        "CAP_SETUID","CAP_SYSLOG","CAP_SYS_ADMIN","CAP_SYS_BOOT","CAP_SYS_CHROOT","CAP_SYS_MODULE","CAP_SYS_NICE",
        "CAP_SYS_PACCT","CAP_SYS_PTRACE","CAP_SYS_RAWIO","CAP_SYS_RESOURCE","CAP_SYS_TIME","CAP_SYS_TTY_CONFIG",
        "CAP_WAKE_ALARM"
    ])
}

fn oci_config(name: &str, cfg: &Value) -> Value {
    let caps = all_caps();
    let bind = |src: &str, dst: &str, ro: bool| {
        let mode = if ro { "ro" } else { "rw" };
        json!({"destination": dst, "type": "bind", "source": src, "options": ["rbind", mode, "rslave"]})
    };
    let mut resources = json!({"devices": [{"allow": true, "access": "rwm"}]});
    if let Some(gib) = cfg["memory_gib"].as_u64().filter(|g| *g > 0) {
        let bytes = gib * 1024 * 1024 * 1024;
        // `swap` counts memory and swap together. Without it the VM's compressed swap has no limit, and
        // a machine keeps growing into it.
        resources["memory"] = json!({"limit": bytes, "swap": bytes});
    }
    if let Some(cpus) = cfg["cpus"].as_u64().filter(|c| *c > 0) {
        resources["cpu"] = json!({"quota": cpus * 100_000, "period": 100_000});
    }
    let device = |path: &str, major: i64, minor: i64| {
        json!({"path": path, "type": "c", "major": major, "minor": minor, "fileMode": 0o666, "uid": 0, "gid": 0})
    };
    json!({
        "ociVersion": "1.0.2",
        "process": {
            "terminal": false,
            "user": {"uid": 0, "gid": 0},
            "args": ["/sbin/init"],
            "env": ["PATH=/usr/local/sbin:/usr/local/bin:/usr/sbin:/usr/bin:/sbin:/bin", "container=lxc", "TERM=linux"],
            "cwd": "/",
            "noNewPrivileges": false,
            "capabilities": {"bounding": caps, "effective": caps, "permitted": caps, "inheritable": caps, "ambient": caps},
            "rlimits": [{"type": "RLIMIT_NOFILE", "hard": 1048576, "soft": 1048576}],
            "oomScoreAdj": 0,
        },
        "root": {"path": "rootfs", "readonly": false},
        "hostname": name,
        "mounts": [
            {"destination": "/proc", "type": "proc", "source": "proc", "options": ["nosuid", "noexec", "nodev"]},
            {"destination": "/dev", "type": "tmpfs", "source": "tmpfs", "options": ["nosuid", "strictatime", "mode=755", "size=65536k"]},
            {"destination": "/dev/pts", "type": "devpts", "source": "devpts", "options": ["nosuid", "noexec", "newinstance", "ptmxmode=0666", "mode=0620", "gid=5"]},
            {"destination": "/dev/shm", "type": "tmpfs", "source": "shm", "options": ["nosuid", "noexec", "nodev", "mode=1777"]},
            {"destination": "/dev/mqueue", "type": "mqueue", "source": "mqueue", "options": ["nosuid", "noexec", "nodev"]},
            {"destination": "/sys", "type": "sysfs", "source": "sysfs", "options": ["nosuid", "noexec", "nodev", "ro"]},
            {"destination": "/sys/fs/cgroup", "type": "cgroup2", "source": "cgroup2", "options": ["nosuid", "noexec", "nodev", "rw"]},
            {"destination": "/run", "type": "tmpfs", "source": "tmpfs", "options": ["nosuid", "nodev", "mode=755"]},
            {"destination": "/tmp", "type": "tmpfs", "source": "tmpfs", "options": ["nosuid", "nodev", "mode=1777"]},
            bind("/mnt/mac/Users", "/Users", false),
            bind("/mnt/mac/Volumes", "/Volumes", false),
            bind("/mnt/mac/private", "/private", false),
            bind("/mnt/mac", "/mnt/mac", false),
            bind(AGENT_DIR, AGENT_DIR, true),
            bind(ssh::DIR, ssh::DIR, true),
            bind(ssh::KEYS, &format!("{}/keys", ssh::DIR), true),
            bind(crate::mac::SSH_DIR, crate::mac::SSH_DIR, true),
        ],
        "linux": {
            "namespaces": [
                {"type": "pid"}, {"type": "mount"}, {"type": "ipc"}, {"type": "uts"}, {"type": "cgroup"},
                {"type": "network", "path": format!("/run/netns/{name}")}
            ],
            "cgroupsPath": format!("/firdock-machines/{name}"),
            "resources": resources,
            "devices": [device("/dev/fuse", 10, 229), device("/dev/net/tun", 10, 200), device("/dev/loop-control", 10, 237)],
            "maskedPaths": [],
            "readonlyPaths": [],
            "rootfsPropagation": "rslave",
        },
    })
}

pub async fn start(name: &str) -> Res {
    let mut cfg = get(name)?;
    if pid_of(name).is_some() {
        return Ok(());
    }
    let d = dir(name);
    std::fs::create_dir_all(PIDS).map_err(|e| e.to_string())?;
    std::fs::create_dir_all(RUNC_ROOT).map_err(|e| e.to_string())?;
    std::fs::create_dir_all(ssh::KEYS).map_err(|e| e.to_string())?;
    let _ = run("runc", &["--root", RUNC_ROOT, "delete", "-f", name]).await;

    let _ = run("ip", &["netns", "del", name]).await;
    run("ip", &["netns", "add", name]).await?;
    let ip = cfg["ip"].as_str().unwrap_or("").to_string();
    let host_if = format!("dm{}", ip.rsplit('.').next().unwrap_or("0"));
    let _ = run("ip", &["link", "del", &host_if]).await;
    run("ip", &["link", "add", &host_if, "type", "veth", "peer", "name", "eth0", "address", &mac_for(&ip), "netns", name]).await?;
    run("ip", &["link", "set", &host_if, "master", "firdock0", "up"]).await?;
    run("ip", &["-n", name, "link", "set", "lo", "up"]).await?;

    std::fs::write(d.join("config.json"), oci_config(name, &cfg).to_string()).map_err(|e| e.to_string())?;
    let pid_file = format!("{PIDS}/{name}.pid");
    let _ = std::fs::remove_file(&pid_file);
    // Init inherits runc's stdio and may never close it, so a pipe would hang here.
    let log = format!("{PIDS}/{name}.log");
    let out = std::fs::File::create(&log).map_err(|e| e.to_string())?;
    let err = out.try_clone().map_err(|e| e.to_string())?;
    let status = Command::new("runc")
        .args(["--root", RUNC_ROOT, "run", "-d", "--pid-file", &pid_file, "-b", &d.display().to_string(), name])
        .stdin(Stdio::null())
        .stdout(out)
        .stderr(err)
        .status()
        .await
        .map_err(|e| e.to_string())?;
    if !status.success() {
        return Err(format!("runc: {}", std::fs::read_to_string(&log).unwrap_or_default().trim()));
    }
    cfg["running"] = json!(true);
    save(name, &cfg)
}

async fn stop_process(name: &str) -> Res {
    let Some(pid) = pid_of(name) else {
        let _ = run("runc", &["--root", RUNC_ROOT, "delete", "-f", name]).await;
        let _ = run("ip", &["netns", "del", name]).await;
        return Ok(());
    };
    // `poweroff` is the one way to stop init that every distro understands.
    let _ = tokio::time::timeout(Duration::from_secs(5), run_as_root(name, "poweroff")).await;
    for _ in 0..100 {
        if pid_of(name) != Some(pid) {
            break;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    let _ = run("runc", &["--root", RUNC_ROOT, "delete", "-f", name]).await;
    let _ = run("ip", &["netns", "del", name]).await;
    Ok(())
}

pub async fn stop(name: &str) -> Res {
    let mut cfg = get(name)?;
    stop_process(name).await?;
    cfg["running"] = json!(false);
    save(name, &cfg)
}

// Used at VM shutdown. Leaves `running` set so the machines come back on next boot.
pub async fn stop_all() {
    let tasks: Vec<_> = all().into_keys().map(|n| tokio::spawn(async move { stop_process(&n).await })).collect();
    for t in tasks {
        let _ = t.await;
    }
}

pub async fn start_autostart() {
    // A marker means the VM stopped during a create, clone or import. Its absence never does:
    // a lost config file must not cost someone their machine.
    for e in std::fs::read_dir(ROOT).into_iter().flatten().flatten() {
        if e.path().join(INCOMPLETE).exists() {
            let name = e.file_name().to_string_lossy().into_owned();
            eprintln!("agent: removing incomplete machine {name}");
            forget(&name);
            let _ = std::fs::remove_file(format!("{ROOT}/.dhcp/{name}"));
            let _ = std::fs::remove_dir_all(e.path());
        }
    }
    for (name, cfg) in all() {
        if cfg["running"] == true {
            if let Err(e) = start(&name).await {
                eprintln!("agent: machine {name} failed to start: {e}");
            }
        }
    }
}

pub async fn delete(name: &str) -> Res {
    get(name)?;
    stop_process(name).await?;
    forget(name);
    let _ = std::fs::remove_file(format!("{ROOT}/.dhcp/{name}"));
    let d = dir(name);
    std::fs::remove_dir_all(&d).map_err(|e| format!("{}: {e}", d.display()))
}

fn require_stopped(name: &str) -> Res {
    if pid_of(name).is_some() {
        return Err(format!("stop '{name}' first"));
    }
    Ok(())
}

pub async fn rename(name: &str, new: &str) -> Res {
    let mut cfg = get(name)?;
    require_stopped(name)?;
    if !valid_name(new) || dir(new).exists() {
        return Err(format!("name '{new}' is invalid or already used"));
    }
    std::fs::rename(dir(name), dir(new)).map_err(|e| e.to_string())?;
    let _ = write_fresh(&dir(new).join("rootfs/etc/hostname"), &format!("{new}\n"));
    forget(name);
    let _ = std::fs::remove_file(format!("{ROOT}/.dhcp/{name}"));
    cfg["name"] = json!(new);
    cfg["running"] = json!(false);
    save(new, &cfg)?;
    write_dhcp(new, &cfg)
}

pub async fn clone(name: &str, new: &str) -> Res {
    let mut cfg = get(name)?;
    require_stopped(name)?;
    if !valid_name(new) || dir(new).exists() {
        return Err(format!("name '{new}' is invalid or already used"));
    }
    let d = dir(new);
    std::fs::create_dir(&d).map_err(|e| e.to_string())?;
    let result = async {
        mark_incomplete(&d)?;
        run("cp", &["-a", &dir(name).join("rootfs").display().to_string(), &d.display().to_string()]).await?;
        set_identity(&d.join("rootfs"), new)?;
        cfg["name"] = json!(new);
        cfg["running"] = json!(false);
        save_new(new, &mut cfg)?;
        write_dhcp(new, &cfg)?;
        mark_complete(&d).await
    }
    .await;
    if result.is_err() {
        forget(new);
        let _ = std::fs::remove_dir_all(&d);
    }
    result
}

pub async fn export(name: &str, path: &str) -> Res {
    let cfg = get(name)?;
    require_stopped(name)?;
    let d = dir(name);
    std::fs::write(d.join("export.json"), cfg.to_string()).map_err(|e| e.to_string())?;
    let r = run("tar", &["--numeric-owner", "--xattrs", "--xattrs-include=*", "--use-compress-program=pigz", "-cf", path, "-C", &d.display().to_string(), "export.json", "rootfs"]).await;
    let _ = std::fs::remove_file(d.join("export.json"));
    r.map(|_| ())
}

pub async fn import(path: &str, name: &str) -> Res {
    if !valid_name(name) || dir(name).exists() {
        return Err(format!("name '{name}' is invalid or already used"));
    }
    let d = dir(name);
    std::fs::create_dir(&d).map_err(|e| e.to_string())?;
    let result = async {
        mark_incomplete(&d)?;
        // Extract only the two expected entries, and check them before trusting anything inside:
        // a crafted tarball could otherwise make them symlinks to files outside the machine.
        run("tar", &["--numeric-owner", "--xattrs", "--xattrs-include=*", "--use-compress-program=pigz", "-xf", path, "-C", &d.display().to_string(), "export.json", "rootfs"]).await?;
        let meta = d.join("export.json");
        if !std::fs::symlink_metadata(&meta).is_ok_and(|m| m.file_type().is_file()) || !is_real_dir(&d.join("rootfs")) {
            return Err("not a machine export".to_string());
        }
        let raw = std::fs::read(&meta).map_err(|_| "not a machine export".to_string())?;
        let mut cfg: Value = serde_json::from_slice(&raw).map_err(|e| e.to_string())?;
        if !cfg.is_object() {
            return Err("not a machine export".to_string());
        }
        let _ = std::fs::remove_file(&meta);
        set_identity(&d.join("rootfs"), name)?;
        cfg["name"] = json!(name);
        cfg["running"] = json!(false);
        save_new(name, &mut cfg)?;
        write_dhcp(name, &cfg)?;
        mark_complete(&d).await
    }
    .await;
    if result.is_err() {
        forget(name);
        let _ = std::fs::remove_dir_all(&d);
    }
    result
}

pub fn list() -> Value {
    let mut v: Vec<Value> = all()
        .into_iter()
        .map(|(name, mut cfg)| {
            cfg["state"] = json!(if pid_of(&name).is_some() { "running" } else { "stopped" });
            cfg
        })
        .collect();
    v.sort_by_key(|m| m["name"].as_str().unwrap_or("").to_string());
    Value::Array(v)
}

pub fn names() -> Vec<String> {
    all().into_keys().collect()
}

pub fn any_running() -> bool {
    all().into_iter().any(|(name, _)| pid_of(&name).is_some())
}

pub fn info(name: &str) -> Res<Value> {
    let mut cfg = get(name)?;
    cfg["state"] = json!(if pid_of(name).is_some() { "running" } else { "stopped" });
    Ok(cfg)
}

pub fn not_running(name: &str) -> String {
    match get(name) {
        Ok(_) => format!("machine '{name}' is not running. Start it with: firdock machine start {name}"),
        Err(e) => e,
    }
}

pub fn default_user(name: &str) -> Res<String> {
    Ok(get(name)?["user"].as_str().unwrap_or("root").to_string())
}

pub fn agent_dir() -> &'static str {
    AGENT_DIR
}

// Commands enter the machine's namespaces but not its cgroup, so without this `firdock run` would
// escape the machine's limits. It uses a child group because systemd owns the machine's root.
pub fn exec_cgroup(name: &str) -> std::path::PathBuf {
    let p = Path::new("/sys/fs/cgroup/firdock-machines").join(name).join("firdock-exec");
    let _ = std::fs::create_dir_all(&p);
    p.join("cgroup.procs")
}
