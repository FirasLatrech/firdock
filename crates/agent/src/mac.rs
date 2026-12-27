// What the Mac lends the VM (crates/firdock/src/lend.rs): its user's SSH agent and the certificates they trust.
// Their proxies are in proxy.rs.
use crate::relay;
use serde_json::Value;
use std::ffi::CStr;
use std::fs::{self, DirBuilder, Permissions};
use std::io::{ErrorKind, Result};
use std::os::unix::fs::{symlink, DirBuilderExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::sync::LazyLock;
use std::time::Duration;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::UnixListener;
use tokio::sync::{mpsc, watch, Mutex};
use tokio_vsock::VsockStream;

const PATIENCE: Duration = Duration::from_secs(5);
// Reading certificates takes the Mac some 30 ms. If something is wrong there, Docker does without them.
const CERTIFICATES_LATE: Duration = Duration::from_secs(2);
const MAX_CERTIFICATES: usize = 16 * 1024 * 1024;

/// Docker Desktop has the agent here too, so commands and Compose files made for it work.
pub const SSH_DIR: &str = "/run/host-services";
pub const SSH_SOCK: &str = "/run/host-services/ssh-auth.sock";

const BUNDLE: &CStr = c"/etc/ssl/certs/ca-certificates.crt";
const OUR_BUNDLE: &CStr = c"/run/firdock/ca-certificates.crt";
/// What /etc/docker/certs.d leads to. Docker looks here each time it contacts a registry, so what changes counts at
/// once: first in the folder with the registry's name, then in this one.
const REGISTRIES: &str = "/run/firdock/certs.d";
const EVERY_REGISTRY: &str = "_default";

type Offers = (mpsc::Sender<VsockStream>, Mutex<mpsc::Receiver<VsockStream>>);

static OFFERS: LazyLock<Offers> = LazyLock::new(|| {
    let (offer, offers) = mpsc::channel(1);
    (offer, Mutex::new(offers))
});
static HAS_CERTIFICATES: LazyLock<watch::Sender<bool>> = LazyLock::new(|| watch::Sender::new(false));

/// The Mac always keeps one connection open for whatever is needed next.
pub async fn offered(s: VsockStream) {
    let _ = OFFERS.0.send(s).await;
}

/// Asks the Mac for something. The answer comes on the connection, or it leads to what was asked for.
pub async fn call(what: &str) -> Option<VsockStream> {
    let next = async { OFFERS.1.lock().await.recv().await };
    let mut s = tokio::time::timeout(PATIENCE, next).await.ok()??;
    s.write_all(format!("{what}\n").as_bytes()).await.ok()?;
    Some(s)
}

/// Has to come before machines start, because they're given the folder.
pub fn start() {
    match listen_for_ssh() {
        Ok(l) => {
            tokio::spawn(lend_ssh_agent(l));
            tokio::spawn(lend_it_there_too());
        }
        Err(e) => eprintln!("agent: the Mac's SSH agent can't be used: {e}"),
    }
    tokio::spawn(update_certificates());
}

fn listen_for_ssh() -> Result<UnixListener> {
    DirBuilder::new().mode(0o755).create(SSH_DIR)?;
    let l = UnixListener::bind(SSH_SOCK)?;
    // A container's user can be anyone. It only gets here if the container was given the socket.
    fs::set_permissions(SSH_SOCK, Permissions::from_mode(0o666))?;
    Ok(l)
}

async fn lend_ssh_agent(l: UnixListener) {
    loop {
        match l.accept().await {
            Ok((c, _)) => {
                tokio::spawn(async move {
                    if let Some(agent) = call("ssh").await {
                        let _ = relay::tunnel(c, agent, relay::at_once, relay::as_is).await;
                    }
                });
            }
            Err(_) => tokio::time::sleep(Duration::from_millis(100)).await,
        }
    }
}

/// The folder in here that stands for the one of a socket on the Mac. launchd and ssh-agent make one for their socket
/// alone, so covering it hides nothing. The Mac's /var/run isn't shared, and in here that's /run.
fn folder_of(sock: &Path) -> Option<PathBuf> {
    let folder = sock.parent()?;
    let name = folder.file_name()?.to_str()?;
    let theirs = name.starts_with("com.apple.launchd.") || name.starts_with("ssh-");
    theirs.then(|| folder.strip_prefix("/var/run").map_or(folder.into(), |f| Path::new("/run").join(f)))
}

/// Commands made for Linux mount what SSH_AUTH_SOCK names, and that's a path on the Mac. So the agent is there too.
async fn lend_it_there_too() -> Option<()> {
    let path = crate::read_line(&mut call("ssh-path").await?).await?;
    let folder = folder_of(Path::new(&path))?;
    if folder.starts_with("/run") {
        fs::create_dir_all(&folder).ok()?;
    }
    let at = std::ffi::CString::new(folder.to_str()?).ok()?;
    if unsafe { libc::mount(c"tmpfs".as_ptr(), at.as_ptr(), c"tmpfs".as_ptr(), 0, c"mode=755".as_ptr().cast()) } != 0 {
        return None;
    }
    symlink(SSH_SOCK, folder.join(Path::new(&path).file_name()?)).ok()
}

async fn ask_for_certificates() -> Option<String> {
    let mut s = call("certificates").await?;
    let n = crate::read_line(&mut s).await?.parse::<usize>().ok().filter(|n| *n <= MAX_CERTIFICATES)?;
    let mut all = vec![0; n];
    s.read_exact(&mut all).await.ok()?;
    String::from_utf8(all).ok()
}

/// Gets the certificates that the Mac trusts, now and again whenever it says that they've changed.
pub async fn update_certificates() {
    static ONE_AT_A_TIME: Mutex<()> = Mutex::const_new(());
    let _one = ONE_AT_A_TIME.lock().await;
    match ask_for_certificates().await {
        Some(all) => {
            if let Err(e) = trust(&all) {
                eprintln!("agent: the Mac's certificates can't be used: {e}");
            }
        }
        None => eprintln!("agent: the Mac didn't say which certificates it trusts"),
    }
    HAS_CERTIFICATES.send_replace(true);
}

/// Returns when Docker can trust what the Mac does. That's long before Docker has started.
pub async fn has_certificates() {
    let _ = tokio::time::timeout(CERTIFICATES_LATE, HAS_CERTIFICATES.subscribe().wait_for(|has| *has)).await;
}

fn write_whole(path: &str, text: &[u8]) -> Result<()> {
    let new = format!("{path}.new");
    fs::write(&new, text)?;
    fs::rename(new, path)
}

// Go reads the bundle once, when Docker first contacts a registry over TLS. Everything else, like git, reads it
// each time. The root disk is read-only, so ours is mounted over it.
fn trust(all: &str) -> Result<()> {
    unsafe { libc::umount2(BUNDLE.as_ptr(), libc::MNT_DETACH) };
    let every = format!("{REGISTRIES}/{EVERY_REGISTRY}");
    if all.is_empty() {
        return fs::remove_dir_all(every).or_else(|e| if e.kind() == ErrorKind::NotFound { Ok(()) } else { Err(e) });
    }
    DirBuilder::new().recursive(true).mode(0o755).create(&every)?;
    write_whole(&format!("{every}/macos.crt"), all.as_bytes())?;
    write_whole(&OUR_BUNDLE.to_string_lossy(), &[&fs::read(BUNDLE.to_string_lossy().as_ref())?[..], b"\n", all.as_bytes()].concat())?;
    match unsafe { libc::mount(OUR_BUNDLE.as_ptr(), BUNDLE.as_ptr(), std::ptr::null(), libc::MS_BIND, std::ptr::null()) } {
        0 => Ok(()),
        _ => Err(std::io::Error::last_os_error()),
    }
}

/// The registry that a login is for, as the name of its folder.
fn registry(login: &[u8]) -> Option<String> {
    let login: Value = serde_json::from_slice(login).ok()?;
    let address = login["serveraddress"].as_str()?;
    let address = address.split_once("://").map_or(address, |(_, a)| a);
    let host = address.split('/').next()?;
    let plain = !host.is_empty() && !host.starts_with(['.', '_']) && host.bytes().all(|b| b.is_ascii_alphanumeric() || b".-_:[]".contains(&b));
    plain.then(|| host.to_string())
}

/// To be called before a login goes on to Docker, which then only looks in the folder of that registry.
pub fn before_login(login: &[u8]) {
    if let Some(host) = registry(login).filter(|_| fs::exists(format!("{REGISTRIES}/{EVERY_REGISTRY}")).unwrap_or(false)) {
        let _ = symlink(EVERY_REGISTRY, format!("{REGISTRIES}/{host}"));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_folders_made_for_a_socket_are_covered() {
        let f = |p: &str| folder_of(Path::new(p)).map(|f| f.display().to_string());
        assert_eq!(f("/var/run/com.apple.launchd.x1/Listeners").as_deref(), Some("/run/com.apple.launchd.x1"));
        assert_eq!(f("/private/tmp/com.apple.launchd.x1/Listeners").as_deref(), Some("/private/tmp/com.apple.launchd.x1"));
        assert_eq!(f("/tmp/ssh-abc/agent.12").as_deref(), Some("/tmp/ssh-abc"));
        for other in ["", "agent", "/agent", "/tmp/agent", "/Users/me/.gnupg/S.gpg-agent.ssh", "/Users/me/Library/Group Containers/x/t/agent.sock"] {
            assert_eq!(f(other), None, "{other:?}");
        }
    }

    #[test]
    fn logins_name_their_registry() {
        let r = |address: &str| registry(format!(r#"{{"username":"u","password":"p","serveraddress":"{address}"}}"#).as_bytes());
        assert_eq!(r("registry.corp:5000").as_deref(), Some("registry.corp:5000"));
        assert_eq!(r("https://index.docker.io/v1/").as_deref(), Some("index.docker.io"));
        assert_eq!(r("[fd00::1]:5000").as_deref(), Some("[fd00::1]:5000"));
        for odd in ["", "..", "../../etc", "_default", "a b", "https://"] {
            assert_eq!(r(odd), None, "{odd:?}");
        }
        assert_eq!(registry(b"{}"), None);
        assert_eq!(registry(b"not json"), None);
    }
}
