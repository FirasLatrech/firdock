// `ssh ubuntu@firdock`, and everything that's built on ssh: scp, rsync, git, Ansible and editors.
//
// There is no port. ssh runs `firdock ssh-proxy` for its connection, which asks the VM for a server inside the
// machine and hands the open socket to ssh. ssh learns that from a settings file of ours, in our own folder with
// the keys. The one line in ~/.ssh/config that leads there is only ever added by `firdock setup-ssh`.
use crate::{channel, machine, Paths};
use serde_json::{json, Value};
use std::io::{Error, ErrorKind, Read, Result, Write};
use std::net::Shutdown;
use std::os::fd::{AsFd, AsRawFd};
use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt, PermissionsExt};
use std::os::unix::net::UnixStream;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::Arc;
use tokio::sync::watch;

const NOTE: &str = "# Firdock's Linux machines. To take this out again: firdock setup-ssh --remove";
/// The name that ssh sends when none is given, see `settings`.
const NOBODY: &str = "default";

fn folder(home: &str) -> PathBuf {
    Path::new(home).join("ssh")
}

/// Puts a file in place at once, so that no ssh ever reads half of it.
fn write(path: &Path, mode: u32, text: &str) -> Result<()> {
    let new = path.with_extension(format!("new-{}", std::process::id()));
    let _ = std::fs::remove_file(&new);
    let written = std::fs::OpenOptions::new().write(true).create_new(true).mode(mode).open(&new).and_then(|mut f| {
        f.write_all(text.as_bytes())?;
        f.set_permissions(std::fs::Permissions::from_mode(mode))?;
        f.sync_all()
    });
    written.and_then(|_| std::fs::rename(&new, path)).inspect_err(|_| {
        let _ = std::fs::remove_file(&new);
    })
}

/// A key pair without a passphrase, at `path` and `path`.pub.
fn make_key(path: &Path, comment: &str) -> Result<()> {
    if path.exists() {
        return Ok(());
    }
    let out = Command::new("/usr/bin/ssh-keygen").args(["-q", "-t", "ed25519", "-N", "", "-C", comment, "-f"]).arg(path).stdin(Stdio::null()).output()?;
    if out.status.success() { Ok(()) } else { Err(Error::other(format!("ssh-keygen: {}", String::from_utf8_lossy(&out.stderr).trim()))) }
}

/// In quotes, for ssh's settings. A percent sign means something there.
fn quote(path: &str) -> String {
    format!("\"{}\"", path.replace('%', "%%"))
}

fn shell_quote(s: &str) -> String {
    format!("'{}'", s.replace('\'', "'\\''").replace('%', "%%"))
}

/// Host names of their own let editors list the machines. ssh itself only needs the last part.
fn settings(dir: &Path, proxy: &str, host: &str, machines: &[String]) -> String {
    let file = |name: &str| quote(&dir.join(name).display().to_string());
    let names: String = machines.iter().map(|m| format!("Host {m}.{host}\n")).collect();
    format!(
        "# Made by {app}, and made again when machines change. Put settings of your own into ~/.ssh/config.\n\
         #   ssh ubuntu@{host}        your user in the machine \"ubuntu\"\n\
         #   ssh root@ubuntu@{host}   another user\n\
         #   ssh ubuntu.{host}        the same machine, for programs that want a host name\n\
         #   ssh {host}               the default machine\n\
         {names}\n\
         Host {host}\n  User {NOBODY}\n\n\
         Host {host} *.{host}\n  \
         IdentityFile {key}\n  \
         IdentitiesOnly yes\n  \
         UserKnownHostsFile {known}\n  \
         HostKeyAlias {host}\n  \
         StrictHostKeyChecking yes\n  \
         SendEnv COLORTERM\n  \
         ProxyUseFdpass yes\n  \
         ProxyCommand {proxy} ssh-proxy '%n' '%r'\n",
        app = channel::name(),
        key = file("id_ed25519"),
        known = file("known_hosts"),
    )
}

/// How ssh starts this very program, whoever runs ssh.
fn proxy() -> Result<String> {
    let exe = shell_quote(&std::env::current_exe()?.display().to_string());
    Ok(match std::env::var("FIRDOCK_HOME") {
        Ok(home) => format!("env FIRDOCK_HOME={} {exe}", shell_quote(&home)),
        Err(_) => exe,
    })
}

fn make(home: &str, machines: &[String]) -> Result<()> {
    let dir = folder(home);
    std::fs::DirBuilder::new().recursive(true).mode(0o700).create(&dir)?;
    make_key(&dir.join("id_ed25519"), "firdock")?;
    make_key(&dir.join("host_ed25519"), "firdock machines")?;
    let public = std::fs::read_to_string(dir.join("host_ed25519.pub"))?;
    write(&dir.join("known_hosts"), 0o600, &format!("{} {public}", channel::context()))?;
    write_settings(home, machines)
}

fn write_settings(home: &str, machines: &[String]) -> Result<()> {
    let dir = folder(home);
    let text = settings(&dir, &proxy()?, channel::context(), machines);
    match std::fs::read_to_string(dir.join("config")) {
        Ok(old) if old == text => Ok(()),
        _ => write(&dir.join("config"), 0o600, &text),
    }
}

fn names(machines: &Value) -> Option<Vec<String>> {
    Some(machines.as_array()?.iter().filter_map(|m| m["name"].as_str().map(String::from)).collect())
}

/// Keeps the names in our settings right, for the daemon. Whoever hasn't set ssh up has no such file.
pub async fn follow(home: String, mut guest: watch::Receiver<Arc<Value>>) {
    let mut known = None;
    loop {
        let now = names(&guest.borrow_and_update()["machines"]);
        if now.is_some() && now != known && folder(&home).join("config").exists() {
            if let Err(e) = write_settings(&home, now.as_deref().unwrap_or_default()) {
                eprintln!("ssh's settings: {e}");
            }
        }
        known = now;
        if guest.changed().await.is_err() {
            return;
        }
    }
}

fn starts_block(line: &str) -> bool {
    let word = line.trim_start().split(|c: char| c.is_whitespace() || c == '=').next().unwrap_or("");
    word.eq_ignore_ascii_case("host") || word.eq_ignore_ascii_case("match")
}

/// ~/.ssh/config with our line in front, because after a `Host` it would only count for that one. None if it's
/// there already.
fn with_line(text: &str, line: &str) -> Option<String> {
    let there = text.lines().take_while(|l| !starts_block(l)).any(|l| l.trim() == line);
    (!there).then(|| format!("{NOTE}\n{line}\n{}{text}", if text.is_empty() { "" } else { "\n" }))
}

fn without_line(text: &str, line: &str) -> Option<String> {
    let ours = |l: &str| l.trim() == line || l.trim() == NOTE;
    let mut lines = text.split_inclusive('\n').peekable();
    let (mut out, mut found) = (String::new(), false);
    while let Some(l) = lines.next() {
        if !ours(l) {
            out += l;
            continue;
        }
        found = true;
        // And the empty line that came with it.
        if !lines.peek().is_some_and(|l| ours(l)) {
            lines.next_if(|l| l.trim().is_empty());
        }
    }
    found.then_some(out)
}

/// Changes ~/.ssh/config in place. Many people keep the real file somewhere else, behind a link.
fn change(file: &Path, new: &str) -> Result<()> {
    if let Some(dir) = file.parent() {
        std::fs::DirBuilder::new().recursive(true).mode(0o700).create(dir)?;
    }
    let file = match std::fs::canonicalize(file) {
        Err(e) if e.kind() == ErrorKind::NotFound && std::fs::symlink_metadata(file).is_err() => file.to_path_buf(),
        real => real?,
    };
    let mode = std::fs::metadata(&file).map_or(0o600, |m| m.permissions().mode() & 0o777);
    write(&file, mode, new)
}

const SETUP_USAGE: &str = "Usage: firdock setup-ssh [--show | --remove]

  (no option)  Add one line to ~/.ssh/config, so ssh and editors reach your machines
  --show       Only show that line
  --remove     Take it out again
";

pub fn setup(p: &Paths, args: &[String]) -> std::result::Result<(), String> {
    let user = std::env::var("HOME").map_err(|_| "HOME isn't set")?;
    let file = Path::new(&user).join(".ssh/config");
    let ours = folder(&p.home).join("config").display().to_string();
    let line = match ours.strip_prefix(&format!("{user}/")) {
        Some(rest) if !rest.contains([' ', '"']) => format!("Include ~/{rest}"),
        _ => format!("Include \"{ours}\""),
    };
    let text = match std::fs::read_to_string(&file) {
        Ok(t) => t,
        Err(e) if e.kind() == ErrorKind::NotFound => String::new(),
        Err(e) => return Err(format!("{}: {e}", file.display())),
    };
    let failed = |e: Error| format!("couldn't change {}: {e}. Change it yourself: this line belongs at its top, before any Host.\n\n  {line}\n", file.display());
    if args.first().map(String::as_str) == Some("--remove") {
        match without_line(&text, &line) {
            Some(new) => {
                change(&file, &new).map_err(failed)?;
                println!("Took this line out of {}:\n\n  {line}", file.display());
            }
            None => println!("{} doesn't have this line:\n\n  {line}", file.display()),
        }
        return Ok(());
    }
    if !matches!(args, [] | [_]) || args.first().is_some_and(|a| a != "--show") {
        return Err(SETUP_USAGE.into());
    }
    let machines = machine::call(p, json!({"op": "list"})).ok().and_then(|l| names(&l)).unwrap_or_default();
    make(&p.home, &machines).map_err(|e| e.to_string())?;
    match with_line(&text, &line) {
        None => println!("{} has this line already:\n\n  {line}", file.display()),
        Some(_) if !args.is_empty() => println!("This line belongs at the top of {}, before any Host. `firdock setup-ssh` adds it.\n\n  {line}", file.display()),
        Some(new) => {
            change(&file, &new).map_err(failed)?;
            println!("Added this line to the top of {}:\n\n  {line}", file.display());
        }
    }
    let (host, name) = (channel::context(), machines.first().map_or("ubuntu", String::as_str));
    println!("\nWith it, ssh, scp, rsync, git and editors know your machines:\n\n  ssh {name}@{host}\n  ssh root@{name}@{host}\n\nPrograms that ask for a host name take {name}.{host}.");
    Ok(())
}

/// Which machine ssh wants, and as whom: "" is the machine's default user. `name` is what stands in front of the @,
/// or the Mac user's name if there was none.
fn who(host: &str, name: &str, mac_user: &str, machines: &[(String, String)], default: Option<&str>) -> std::result::Result<(String, String), String> {
    let user_of = |m: &str| machines.iter().find(|(n, _)| n == m).map(|(_, u)| u.as_str());
    let missing = |m: &str| format!("there's no machine '{m}'. See: firdock machine list");
    if let Some(m) = host.strip_suffix(&format!(".{}", channel::context())) {
        let user = user_of(m).ok_or_else(|| missing(m))?;
        // Nobody types their own name, so the machine's default user is meant, whatever it's called.
        let user = if name.eq_ignore_ascii_case(mac_user) { user } else { name };
        return Ok((m.into(), user.into()));
    }
    if let Some((user, m)) = name.rsplit_once('@') {
        return if user_of(m).is_some() { Ok((m.into(), user.into())) } else { Err(missing(m)) };
    }
    if user_of(name).is_some() {
        return Ok((name.into(), String::new()));
    }
    let default = default.ok_or("No machines yet. Create one with: firdock machine create ubuntu")?;
    Ok((default.into(), if name == NOBODY { String::new() } else { name.into() }))
}

/// Reads one line and nothing after it, because that's for ssh.
fn read_line(s: &mut UnixStream) -> Result<String> {
    let (mut line, mut b) = (Vec::new(), [0]);
    while s.read(&mut b)? == 1 && b[0] != b'\n' {
        line.push(b[0]);
    }
    String::from_utf8(line).map_err(Error::other)
}

/// ssh's `ProxyCommand`.
pub fn proxy_command(p: &Paths, args: &[String]) -> std::result::Result<i32, String> {
    let [host, name] = args else { return Err("ssh runs this by itself. Set it up with: firdock setup-ssh".into()) };
    let list = machine::call(p, json!({"op": "list"}))?;
    let text = |m: &Value, key: &str| m[key].as_str().unwrap_or("").to_string();
    let machines: Vec<(String, String)> = list.as_array().into_iter().flatten().map(|m| (text(m, "name"), text(m, "user"))).collect();
    let (machine, user) = who(host, name, &machine::mac_user(), &machines, machine::pick_default(p, &list).as_deref())?;

    let key = |file: &str| std::fs::read_to_string(folder(&p.home).join(file)).map_err(|e| format!("{file}: {e}. Run: firdock setup-ssh"));
    let req = json!({"op": "ssh", "name": machine, "user": user, "host_key": key("host_ed25519")?, "key": key("id_ed25519.pub")?});
    let mut s = machine::open(p)?;
    let answer = s.write_all(format!("{req}\n").as_bytes()).and_then(|_| read_line(&mut s)).map_err(|e| e.to_string())?;
    let answer: Value = serde_json::from_str(&answer).map_err(|_| "connection to the VM was lost")?;
    if let Some(e) = answer["error"].as_str() {
        return Err(e.into());
    }
    if ssh_takes_sockets() { hand_over(&s) } else { carry(s) }.map(|_| 0).map_err(|e| e.to_string())
}

/// With `ProxyUseFdpass`, stdin and stdout are one and the same socket. Programs that don't know the setting give
/// this command two pipes, and expect what comes from the machine there.
fn ssh_takes_sockets() -> bool {
    let what = |fd| unsafe {
        let mut st: libc::stat = std::mem::zeroed();
        (libc::fstat(fd, &mut st) == 0 && st.st_mode & libc::S_IFMT == libc::S_IFSOCK).then_some((st.st_dev, st.st_ino))
    };
    what(0).is_some() && what(0) == what(1)
}

/// Gives ssh the socket itself, so nothing stands between it and the daemon from then on.
fn hand_over(s: &UnixStream) -> Result<()> {
    let (mut byte, fd) = ([0u8; 1], s.as_raw_fd());
    let mut data = libc::iovec { iov_base: byte.as_mut_ptr().cast(), iov_len: 1 };
    let mut room = [0u64; 4];
    unsafe {
        let mut msg: libc::msghdr = std::mem::zeroed();
        (msg.msg_iov, msg.msg_iovlen) = (&mut data, 1);
        (msg.msg_control, msg.msg_controllen) = (room.as_mut_ptr().cast(), libc::CMSG_SPACE(4) as _);
        let head = &mut *libc::CMSG_FIRSTHDR(&msg);
        (head.cmsg_level, head.cmsg_type, head.cmsg_len) = (libc::SOL_SOCKET, libc::SCM_RIGHTS, libc::CMSG_LEN(4) as _);
        libc::CMSG_DATA(head).cast::<libc::c_int>().write_unaligned(fd);
        if libc::sendmsg(1, &msg, 0) == 1 { Ok(()) } else { Err(Error::last_os_error()) }
    }
}

fn carry(s: UnixStream) -> Result<()> {
    let mut up = s.try_clone()?;
    std::thread::spawn(move || {
        let _ = std::io::copy(&mut std::io::stdin().lock(), &mut up);
        let _ = up.shutdown(Shutdown::Write);
    });
    // Straight to the pipe: Rust's own stdout holds everything back until a line ends.
    let mut out = std::fs::File::from(std::io::stdout().as_fd().try_clone_to_owned()?);
    let _ = std::io::copy(&mut &s, &mut out);
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_line_goes_first_and_leaves_no_trace() {
        let line = "Include ~/.firdock/ssh/config";
        for old in ["", "Host a\n  User b\n", "\n\n# mine\nInclude other\nHost *\n  Compression yes", "Host x\n  Include ~/.firdock/ssh/config\n"] {
            let new = with_line(old, line).unwrap();
            assert!(new.starts_with(&format!("{NOTE}\n{line}\n")) && new.ends_with(old));
            assert_eq!(with_line(&new, line), None, "once is enough");
            if !old.contains(line) {
                assert_eq!(without_line(&new, line).as_deref(), Some(old));
            }
        }
        assert_eq!(without_line("Host a\n", line), None);
        assert_eq!(with_line("Include ~/.firdock/ssh/config\nHost a\n", line), None, "added by hand");
        assert!(starts_block("  host a") && starts_block("MATCH all") && starts_block("Host=a") && !starts_block("HostName x"));
    }

    #[test]
    fn a_name_picks_the_machine_and_the_user() {
        let host = channel::context();
        let machines = [("ubuntu".to_string(), "me".to_string()), ("dev.box".into(), "dev".into())];
        let ask = |h: &str, name: &str| who(h, name, "me", &machines, Some("ubuntu"));
        let is = |m: &str, u: &str| Ok((m.to_string(), u.to_string()));
        assert_eq!(ask(host, "ubuntu"), is("ubuntu", ""));
        assert_eq!(ask(host, "root@dev.box"), is("dev.box", "root"));
        assert_eq!(ask(host, NOBODY), is("ubuntu", ""));
        assert_eq!(ask(host, "root"), is("ubuntu", "root"), "a user of the default machine");
        assert_eq!(ask(&format!("dev.box.{host}"), "me"), is("dev.box", "dev"), "no name was given");
        assert_eq!(ask(&format!("dev.box.{host}"), "root"), is("dev.box", "root"));
        assert!(ask(&format!("gone.{host}"), "me").is_err() && ask(host, "root@gone").is_err());
        assert!(who(host, NOBODY, "me", &[], None).is_err());
    }

    #[test]
    fn paths_are_safe_in_settings() {
        let text = settings(Path::new("/a b/100%"), &format!("{} x", shell_quote("/it's/50%")), "firdock", &["ubuntu".into()]);
        assert!(text.contains("IdentityFile \"/a b/100%%/id_ed25519\"\n"));
        assert!(text.contains("ProxyCommand '/it'\\''s/50%%' x ssh-proxy '%n' '%r'\n"));
        assert!(text.contains("\nHost ubuntu.firdock\n"));
    }
}
