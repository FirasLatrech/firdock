// `ssh ubuntu@firdock`, and everything that's built on ssh: scp, rsync, git, Ansible and editors.
//
// There is no port. ssh runs `firdock ssh-proxy` for its connection, which asks the VM for a server inside the
// machine and carries what the two say. ssh learns that from a settings file of ours, in our own folder with the
// keys. The one line in ~/.ssh/config that leads there is only ever added by `firdock setup ssh`.
use crate::{channel, machine, Paths};
use serde_json::{json, Value};
use std::io::{Error, Read, Result, Write};
use std::net::Shutdown;
use std::os::fd::AsFd;
use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt, PermissionsExt};
use std::os::unix::net::UnixStream;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::Arc;
use tokio::sync::watch;

/// The name that ssh sends when none is given, see `settings`.
const NOBODY: &str = "default";

pub fn folder(home: &str) -> PathBuf {
    Path::new(home).join("ssh")
}

pub fn is_ready(home: &str) -> bool {
    folder(home).join("config").exists()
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
         ProxyCommand {proxy} ssh-proxy '%h' '%r'\n",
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

/// The keys and the settings, in Firdock's own folder.
pub fn make(home: &str, machines: &[String]) -> Result<()> {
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

pub fn names(machines: &Value) -> Option<Vec<String>> {
    Some(machines.as_array()?.iter().filter_map(|m| m["name"].as_str().map(String::from)).collect())
}

/// Keeps the names in our settings right, for the daemon. Whoever hasn't set ssh up has no such file.
pub async fn follow(home: String, mut guest: watch::Receiver<Arc<Value>>) {
    let mut known = None;
    loop {
        let now = names(&guest.borrow_and_update()["machines"]);
        if now.is_some() && now != known && is_ready(&home) {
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
    let [host, name] = args else { return Err("ssh runs this by itself. Set it up with: firdock setup ssh".into()) };
    let list = machine::call(p, json!({"op": "list"}))?;
    let text = |m: &Value, key: &str| m[key].as_str().unwrap_or("").to_string();
    let machines: Vec<(String, String)> = list.as_array().into_iter().flatten().map(|m| (text(m, "name"), text(m, "user"))).collect();
    let (machine, user) = who(host, name, &machine::mac_user(), &machines, machine::pick_default(p, &list).as_deref())?;

    let key = |file: &str| std::fs::read_to_string(folder(&p.home).join(file)).map_err(|e| format!("{file}: {e}. Run: firdock setup ssh"));
    let req = json!({"op": "ssh", "name": machine, "user": user, "host_key": key("host_ed25519")?, "key": key("id_ed25519.pub")?});
    let mut s = machine::open(p)?;
    let answer = s.write_all(format!("{req}\n").as_bytes()).and_then(|_| read_line(&mut s)).map_err(|e| e.to_string())?;
    let answer: Value = serde_json::from_str(&answer).map_err(|_| "connection to the VM was lost")?;
    if let Some(e) = answer["error"].as_str() {
        // A single name can be either.
        return Err(if host == channel::context() && user == *name { format!("there's no machine '{name}', and {e}") } else { e.into() });
    }
    carry(s).map(|_| 0).map_err(|e| e.to_string())
}

/// ssh talks through stdin and stdout. It could take over the socket itself (`ProxyUseFdpass`), but that isn't any
/// faster, Apple's complains about it each time, and some editors don't know the setting.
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
        assert!(text.contains("ProxyCommand '/it'\\''s/50%%' x ssh-proxy '%h' '%r'\n"));
        assert!(text.contains("\nHost ubuntu.firdock\n"));
    }
}
